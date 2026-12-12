//! A modal dialog can suspend an in-flight renderer command until the
//! client answers it. Keep the browser connection usable for that answer.
use super::invalid_response;
use crate::{request::MAX_PROMPT_BYTES, Error, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
};

pub(super) const OPEN: &str = "BROWSER_DIALOG_OPEN";
const MESSAGE_LIMIT: usize = 1024;
const PENDING_LIMIT: usize = 64;

#[derive(Clone, Serialize)]
pub(crate) struct Dialog {
    pub(crate) dialog_id: String,
    pub(crate) kind: String,
    pub(crate) message: String,
}

#[derive(Default)]
pub(super) struct Dialogs {
    active: HashMap<String, Dialog>,
    // Only an interrupted request may produce a late response. Correlate
    // each response with both the original command and the original tab.
    interrupted: HashMap<u64, String>,
    salt: RandomState,
    sequence: u64,
}

pub(super) fn stale() -> Error {
    Error::new(
        "BROWSER_STALE_DIALOG",
        "Inspect the current dialog in this tab before responding",
    )
}

impl Dialogs {
    pub(super) fn guard_reconnect(&self) -> Result<()> {
        // Detaching the only debugger can implicitly dismiss a pending modal.
        // Leave a known open dialog under the current session's control.
        if self.active.is_empty() {
            Ok(())
        } else {
            Err(Error::new(
                OPEN,
                "Resolve pending dialogs before reconnecting",
            ))
        }
    }

    pub(super) fn get(&self, session: &str) -> Option<&Dialog> {
        self.active.get(session)
    }

    pub(super) fn guard(&self, session: Option<&str>) -> Result<()> {
        if session.is_some_and(|id| self.active.contains_key(id)) {
            return Err(Error::new(
                OPEN,
                "Inspect and resolve the dialog before continuing",
            ));
        }
        Ok(())
    }

    pub(super) fn event(&mut self, packet: &Value, id: u64, waiting: Option<&str>) -> Result<()> {
        let params = &packet["params"];
        let session = packet["sessionId"].as_str();
        match packet["method"].as_str() {
            Some("Page.javascriptDialogOpening") => {
                let session = session
                    .filter(|s| !s.is_empty())
                    .ok_or_else(invalid_response)?;
                let kind = match params["type"].as_str() {
                    Some(kind @ ("alert" | "confirm" | "prompt" | "beforeunload")) => kind,
                    _ => return Err(invalid_response()),
                };
                let message = params["message"].as_str().ok_or_else(invalid_response)?;
                if self.active.len() >= PENDING_LIMIT && !self.active.contains_key(session) {
                    return Err(invalid_response());
                }
                self.sequence += 1;
                // Never retain the URL, defaultPrompt or any userInput.
                self.active.insert(
                    session.to_owned(),
                    Dialog {
                        dialog_id: format!(
                            "dialog-{:016x}-{}",
                            self.salt.hash_one((session, self.sequence)),
                            self.sequence
                        ),
                        kind: kind.to_owned(),
                        message: message.chars().take(MESSAGE_LIMIT).collect(),
                    },
                );
                if waiting == Some(session) {
                    if self.interrupted.len() >= PENDING_LIMIT {
                        return Err(invalid_response());
                    }
                    self.interrupted.insert(id, session.to_owned());
                    return Err(Error::unknown(
                        OPEN,
                        "A dialog interrupted the command. Inspect the dialog and verify the outcome before continuing.",
                    ));
                }
            }
            Some(
                "Page.javascriptDialogClosed" | "Inspector.detached" | "Inspector.targetCrashed",
            ) => {
                if let Some(session) = session {
                    self.active.remove(session);
                }
            }
            Some("Target.detachedFromTarget") => {
                if let Some(child) = params["sessionId"].as_str() {
                    self.active.remove(child);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn take_interrupted(&mut self, id: u64) -> Option<String> {
        self.interrupted.remove(&id)
    }

    pub(super) fn answer(
        &self,
        session: &str,
        id: &str,
        accept: bool,
        prompt: Option<&str>,
    ) -> Result<Value> {
        let current = self
            .get(session)
            .filter(|d| d.dialog_id == id)
            .ok_or_else(stale)?;
        let mut params = json!({"accept":accept});
        if let Some(text) = prompt {
            if !accept || current.kind != "prompt" || text.len() > MAX_PROMPT_BYTES {
                return Err(Error::new(
                    "INVALID_ARGUMENTS",
                    format!("prompt_text requires accepting a prompt and at most {MAX_PROMPT_BYTES} UTF-8 bytes"),
                ));
            }
            params["promptText"] = json!(text);
        }
        Ok(params)
    }

    pub(super) fn answered(&mut self, session: &str, id: &str) {
        if self
            .get(session)
            .is_some_and(|current| current.dialog_id == id)
        {
            self.active.remove(session);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::response;
    use super::*;

    fn opening(tab: &str, kind: &str) -> Value {
        json!({"method":"Page.javascriptDialogOpening","sessionId":tab,
            "params":{"type":kind,"url":"https://private.test","defaultPrompt":"private",
                      "message":"提".repeat(MESSAGE_LIMIT + 1)}})
    }

    #[test]
    fn opening_interrupts_only_its_page_and_sanitizes_payload() {
        let mut dialogs = Dialogs::default();
        let opening = opening("a", "prompt");
        let error = response(&opening.to_string(), 1, Some("a"), &mut dialogs).unwrap_err();
        assert_eq!(error.code, OPEN);
        assert!(error.outcome_unknown);
        let blocked = dialogs.guard(Some("a")).unwrap_err();
        assert_eq!(blocked.code, OPEN);
        assert!(!blocked.outcome_unknown);
        dialogs.guard(None).unwrap();
        dialogs.guard(Some("b")).unwrap();
        let dialog = dialogs.get("a").unwrap();
        assert_eq!(
            serde_json::to_value(dialog).unwrap(),
            json!({
                "dialog_id":dialog.dialog_id, "kind":"prompt",
                "message":"提".repeat(MESSAGE_LIMIT)
            })
        );
        assert!(dialogs.answer("b", &dialog.dialog_id, true, None).is_err());
        let text = "🌱".repeat(MAX_PROMPT_BYTES / 4);
        assert_eq!(
            dialogs
                .answer("a", &dialog.dialog_id, true, Some(&text))
                .unwrap(),
            json!({"accept":true,"promptText":text})
        );
        for (accept, value) in [(false, "x"), (true, &format!("{text}x"))] {
            assert_eq!(
                dialogs
                    .answer("a", &dialog.dialog_id, accept, Some(value))
                    .unwrap_err()
                    .code,
                "INVALID_ARGUMENTS"
            );
        }
    }

    #[test]
    fn interrupted_replies_are_skipped_exactly_once_and_only_in_their_session() {
        let mut dialogs = Dialogs::default();
        let event = opening("a", "alert").to_string();
        response(&event, 1, Some("a"), &mut dialogs).unwrap_err();
        // A late response is unrelated to a pending browser-level refresh.
        let reply = json!({"id":1,"sessionId":"a","result":{}}).to_string();
        assert!(response(&reply, 2, None, &mut dialogs).unwrap().is_none());
        let refresh = json!({"id":2,"result":{"targetInfos":[]}}).to_string();
        assert_eq!(
            response(&refresh, 2, None, &mut dialogs).unwrap(),
            Some(json!({"targetInfos":[]}))
        );
        assert_eq!(
            response(&reply, 3, None, &mut dialogs).unwrap_err().code,
            "BROWSER_PROTOCOL_ERROR"
        );
        response(&event, 4, Some("a"), &mut dialogs).unwrap_err();
        let mismatched = json!({"id":4,"sessionId":"b","result":{}}).to_string();
        assert_eq!(
            response(&mismatched, 5, None, &mut dialogs)
                .unwrap_err()
                .code,
            "BROWSER_PROTOCOL_ERROR"
        );
    }

    #[test]
    fn a_follow_up_dialog_survives_the_previous_acknowledgment() {
        let mut dialogs = Dialogs::default();
        dialogs
            .event(&opening("a", "confirm"), 1, Some("b"))
            .unwrap();
        let first = dialogs.get("a").unwrap().dialog_id.clone();
        assert!(dialogs.answer("a", &first, true, Some("text")).is_err());
        assert_eq!(
            dialogs.answer("a", &first, false, None).unwrap(),
            json!({"accept":false})
        );
        let close = json!({"method":"Page.javascriptDialogClosed","sessionId":"a",
            "params":{"result":false,"userInput":"private"}});
        dialogs.event(&close, 2, Some("a")).unwrap();
        assert!(dialogs.get("a").is_none());
        let second = opening("a", "beforeunload");
        assert_eq!(dialogs.event(&second, 2, Some("a")).unwrap_err().code, OPEN);
        dialogs.answered("a", &first);
        let next = dialogs.get("a").unwrap().dialog_id.clone();
        assert_ne!(first, next);
        assert_eq!(
            dialogs.answer("a", &first, true, None).unwrap_err().code,
            "BROWSER_STALE_DIALOG"
        );
        let late = json!({"id":2,"sessionId":"a","result":{}}).to_string();
        assert!(response(&late, 3, None, &mut dialogs).unwrap().is_none());
        assert!(dialogs.answer("a", &next, true, None).is_ok());
        dialogs.answered("a", &next);
        assert!(dialogs.get("a").is_none());
    }

    #[test]
    fn detach_only_invalidates_the_matching_tab() {
        let mut dialogs = Dialogs::default();
        dialogs.event(&opening("a", "alert"), 1, None).unwrap();
        dialogs.event(&opening("b", "confirm"), 1, None).unwrap();
        let detached = json!({"method":"Target.detachedFromTarget","sessionId":"b",
            "params":{"sessionId":"a"}});
        dialogs.event(&detached, 1, None).unwrap();
        assert!(dialogs.get("a").is_none());
        assert!(dialogs.get("b").is_some());
        let detached = json!({"method":"Inspector.detached","sessionId":"b"});
        dialogs.event(&detached, 1, None).unwrap();
        assert!(dialogs.get("b").is_none());
        assert!(dialogs.event(&opening("c", "unknown"), 2, None).is_err());
    }
}

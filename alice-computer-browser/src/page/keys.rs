//! Browser-scoped key events. No global key injection or arbitrary chords.
use super::{node_handle, resolution, stale, uncertain, unsupported, Snapshot};
use crate::{transport::Transport, Result};
use serde_json::{json, Value};

struct Key {
    value: String,
    code: String,
    virtual_key: u8,
    shift: bool,
    text: Option<char>,
}

impl Key {
    fn named(name: &str) -> Result<Self> {
        let vk = match name {
            "Backspace" => 8,
            "Tab" | "Shift+Tab" => 9,
            "Enter" => 13,
            "Escape" => 27,
            "Space" => 32,
            "End" => 35,
            "Home" => 36,
            "ArrowLeft" => 37,
            "ArrowUp" => 38,
            "ArrowRight" => 39,
            "ArrowDown" => 40,
            "Delete" => 46,
            _ => return Err(unsupported()),
        };
        let code = name.strip_prefix("Shift+").unwrap_or(name);
        Ok(Self {
            value: if name == "Space" { " " } else { code }.into(),
            code: code.into(),
            virtual_key: vk,
            shift: name == "Shift+Tab",
            text: match name {
                "Enter" => Some('\r'),
                "Space" => Some(' '),
                _ => None,
            },
        })
    }
    fn printable(ch: char) -> Result<Self> {
        // A single, explicit US layout keeps codes stable across platforms.
        let (code, virtual_key, shift) = if ch.is_ascii_alphabetic() {
            let upper = ch.to_ascii_uppercase();
            (format!("Key{upper}"), upper as u8, ch.is_ascii_uppercase())
        } else if let Some(digit) = "0123456789".find(ch).or_else(|| ")!@#$%^&*(".find(ch)) {
            (
                format!("Digit{digit}"),
                b'0' + digit as u8,
                !ch.is_ascii_digit(),
            )
        } else if ch == ' ' {
            return Self::named("Space");
        } else {
            let (keys, code, vk) = [
                ("\x60~", "Backquote", 192),
                ("-_", "Minus", 189),
                ("=+", "Equal", 187),
                ("[{", "BracketLeft", 219),
                ("]}", "BracketRight", 221),
                ("\\|", "Backslash", 220),
                (";:", "Semicolon", 186),
                ("'\"", "Quote", 222),
                (",<", "Comma", 188),
                (".>", "Period", 190),
                ("/?", "Slash", 191),
            ]
            .into_iter()
            .find(|(pair, _, _)| pair.contains(ch))
            .ok_or_else(unsupported)?;
            (code.into(), vk, keys.ends_with(ch))
        };
        Ok(Self {
            value: ch.to_string(),
            code,
            virtual_key,
            shift,
            text: Some(ch),
        })
    }
    fn event(&self, kind: &str) -> Value {
        let mut args = json!({"type":kind, "key":self.value,"code":self.code,
            "windowsVirtualKeyCode":self.virtual_key, "modifiers":if self.shift {8} else {0}});
        if kind == "char" {
            args["text"] = json!(self.text);
        }
        args
    }
}

impl Snapshot {
    fn dispatch_key(
        &self,
        cdp: &mut Transport,
        reference: &str,
        key: &Key,
        typing: bool,
    ) -> Result<()> {
        let send = |cdp: &mut Transport, kind: &str| {
            cdp.call(
                Some(self.tab_session()),
                "Input.dispatchKeyEvent",
                key.event(kind),
            )
            .map(|_| ())
            .map_err(uncertain)
        };
        let guard = |cdp: &mut Transport, start| -> Result<bool> {
            self.check_point(cdp, reference, if typing { "type" } else { "key" })?;
            self.verify_focus(cdp)?;
            let reply = resolution(self.call_on_snapshot(
                cdp,
                "function(ref,start,typing){return this.keyPhase(ref,start,typing)}",
                json!([{"value":reference},{"value":start},{"value":typing}]),
                true,
            )?)?;
            if start && reply["result"]["value"] == "ready" {
                return Ok(true);
            }
            reply["result"]["value"]["canceled"]
                .as_bool()
                .map(|v| !v)
                .ok_or_else(stale)
        };
        if key.text.is_some() {
            guard(cdp, true).map_err(uncertain)?;
        }
        send(cdp, "rawKeyDown")?;
        let result = if key.text.is_some() {
            guard(cdp, false).map_err(uncertain).and_then(|allowed| {
                if allowed {
                    send(cdp, "char")
                } else {
                    Ok(())
                }
            })
        } else {
            Ok(())
        };
        // Release a held key even when a handler moved focus. A failed
        // release is never grounds to repeat the keypress.
        let release = send(cdp, "keyUp");
        result.and(release)
    }

    pub(super) fn press_key(&self, cdp: &mut Transport, reference: &str, key: &str) -> Result<()> {
        let event = Key::named(key)?;
        self.check_point(cdp, reference, "key")?;
        let target = |cdp: &mut Transport, focus: bool| {
            resolution(self.call_on_snapshot(
                cdp,
                "function(ref,focus){return this.keyTarget(ref,focus)}",
                json!([{"value":reference},{"value":focus}]),
                !focus,
            )?)
        };
        let node = target(cdp, true)?;
        let object = node_handle(&node)?;
        cdp.call(Some(&self.session), "DOM.focus", json!({"objectId":object}))
            .map_err(uncertain)?;
        if target(cdp, false).map_err(uncertain)?["result"]["value"] != "ready" {
            return Err(uncertain(stale()));
        }
        self.check_point(cdp, reference, "key").map_err(uncertain)?;
        self.verify_focus(cdp).map_err(uncertain)?;
        self.dispatch_key(cdp, reference, &event, false)
    }

    pub(super) fn keystrokes(
        &self,
        cdp: &mut Transport,
        reference: &str,
        text: &str,
    ) -> Result<()> {
        for ch in text.chars() {
            self.dispatch_key(cdp, reference, &Key::printable(ch)?, true)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn printable_and_special_keys_have_matching_release_events() {
        for ch in ' '..='~' {
            let key = Key::printable(ch).unwrap();
            assert_eq!(key.event("char")["text"], json!(ch));
            assert!(key.event("keyUp").get("text").is_none());
            assert_eq!(key.event("rawKeyDown")["key"], key.event("keyUp")["key"]);
        }
        for key in crate::PRESS_KEYS {
            Key::named(key).unwrap();
        }
        assert_eq!(
            Key::named("Shift+Tab").unwrap().event("rawKeyDown")["modifiers"],
            8
        );
        assert_eq!(
            Key::printable('?').unwrap().event("rawKeyDown")["code"],
            "Slash"
        );
        assert!(Key::named("Meta+Q").is_err());
        assert!(Key::printable('é').is_err());
    }
}

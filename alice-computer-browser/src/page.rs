//! A snapshot owns an isolated-world object and, for opted-in remote frames,
//! the exact iframe owner that led to that object.
//! Re-resolve references on that object only, never by selector or by index.
mod drop_files;
mod keys;
mod scopes;
mod stability;
use crate::{transport::Transport, Error, Result, TypeMode};
pub(crate) use scopes::{frame_origins, Scan, Selection};
use serde_json::{json, Value};

const OBJECT_GROUP: &str = "alice-snapshot";
const SNAPSHOT: &str = include_str!("page/snapshot.js");
const RESOLVE: &str =
    "function(ref,action,phase,replace){return this.resolve(ref,action,phase,replace)}";

pub(crate) struct Snapshot {
    pub(crate) data: Value,
    pub(crate) url: String,
    session: String,
    object_id: String,
    frame: Option<scopes::Frame>,
    query: Option<String>,
    limit: usize,
    continuation: Option<String>,
    frame_refs: Vec<Value>,
}

pub(crate) enum Action<'a> {
    Click {
        reference: &'a str,
    },
    Type {
        reference: &'a str,
        text: &'a str,
        replace: bool,
        mode: TypeMode,
    },
    PressKey {
        reference: &'a str,
        key: &'a str,
    },
    Pointer {
        reference: &'a str,
        kind: &'a str,
        delta_x: i32,
        delta_y: i32,
        destination_ref: Option<&'a str>,
    },
}

pub(crate) fn stale() -> Error {
    Error::new(
        "BROWSER_REF_STALE",
        "The page or control changed. Take a new snapshot.",
    )
}

fn unavailable() -> Error {
    Error::new("BROWSER_PAGE_UNAVAILABLE", "Cannot read the browser page")
}

fn unsupported() -> Error {
    Error::new(
        "BROWSER_ACTION_UNAVAILABLE",
        "The control does not support this action",
    )
}

fn uncertain(error: Error) -> Error {
    // A modal dialog may be the effect of the input. Preserve its actionable
    // error code and the transport's knowledge of dispatch uncertainty.
    if error.code == "BROWSER_DIALOG_OPEN" {
        return error;
    }
    Error::unknown(
        "BROWSER_OUTCOME_UNKNOWN",
        "Input may have changed the page. Verify before continuing.",
    )
}

fn same_document(before: &Value, after: &Value) -> bool {
    let first = &before["frameTree"]["frame"];
    let last = &after["frameTree"]["frame"];
    first["id"].is_string()
        && first["loaderId"].is_string()
        && ["id", "loaderId", "url", "urlFragment"]
            .iter()
            .all(|key| first[*key] == last[*key])
}

pub(crate) fn snapshot(cdp: &mut Transport, session: &str, config: &Scan<'_>) -> Result<Snapshot> {
    let frame = cdp.call(Some(session), "Page.getFrameTree", json!({}))?;
    let main = &frame["frameTree"]["frame"];
    let url = crate::request::safe_url(main["url"].as_str().unwrap_or(""));
    if main["unreachableUrl"].is_string() || url.is_empty() {
        return Err(unavailable());
    }
    let id = main["id"].as_str().ok_or_else(unavailable)?;
    // An iframe can replace its initial about:blank document between
    // creating the isolated object and reading its data. No handles have
    // escaped yet. Rebuild a fresh top-level read once, on the same loader.
    let mut retry_child = true;
    loop {
        cdp.call(
            Some(session),
            "Runtime.releaseObjectGroup",
            json!({"objectGroup":OBJECT_GROUP}),
        )?;
        let view = match scopes::capture(cdp, session, id, url.clone(), config, None) {
            Ok(view) => Some(view),
            Err(e) if retry_child && e.code == "BROWSER_REF_STALE" && !e.outcome_unknown => None,
            Err(e) => return Err(e),
        };
        let current = cdp.call(Some(session), "Page.getFrameTree", json!({}))?;
        if !same_document(&frame, &current) {
            return Err(stale());
        }
        if let Some(view) = view {
            return Ok(view);
        }
        retry_child = false;
    }
}

fn resolution(response: Value) -> Result<Value> {
    if response.get("exceptionDetails").is_some() {
        return Err(stale());
    }
    let result = &response["result"];
    match result["value"].as_str() {
        Some("covered") => Err(Error::new(
            "BROWSER_TARGET_COVERED",
            "Control is obscured or outside the viewport",
        )),
        Some("unstable") => Err(stability::unstable()),
        Some("unsupported" | "unfocused") => Err(unsupported()),
        Some("ready") | None if result.is_object() => Ok(response),
        _ => Err(stale()),
    }
}

fn node_handle(response: &Value) -> Result<&str> {
    let result = &response["result"];
    result["objectId"]
        .as_str()
        .filter(|id| !id.is_empty() && result["subtype"] == "node")
        .ok_or_else(stale)
}

fn same_origin_download(page: &str, response: &Value) -> Result<String> {
    let raw = response["result"]["value"]["url"]
        .as_str()
        .ok_or_else(stale)?;
    let page = crate::request::parse_url(page)?;
    let link = crate::request::parse_url(raw)?;
    if page.origin() != link.origin() {
        return Err(unsupported());
    }
    // The event matcher needs the exact link, including query parameters.
    // Never include it in snapshot metadata, diagnostics or action results.
    Ok(raw.to_owned())
}

fn mouse_event(kind: &str, x: f64, y: f64, button: &str, count: u8) -> Value {
    let buttons = match (kind, button) {
        ("mouseReleased", _) | (_, "none") => 0,
        (_, "right") => 2,
        _ => 1,
    };
    json!({"type":kind, "x":x, "y":y, "button":button, "clickCount":count, "buttons":buttons})
}

#[derive(serde::Deserialize, PartialEq, Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
}

#[derive(serde::Deserialize, PartialEq, Clone, Copy)]
struct DragPath {
    from: Point,
    to: Point,
}

impl DragPath {
    fn movement(self) -> impl Iterator<Item = Value> {
        (1..=8).map(move |step| {
            let fraction = f64::from(step) / 8.;
            let x = self.from.x + (self.to.x - self.from.x) * fraction;
            let y = self.from.y + (self.to.y - self.from.y) * fraction;
            mouse_event("mouseMoved", x, y, "left", 0)
        })
    }
}

impl Snapshot {
    /// Reject a screenshot if a page transition occurred after reading its refs.
    pub(crate) fn verify_page(&self, cdp: &mut Transport) -> Result<()> {
        if let Some(frame) = &self.frame {
            frame.check_owner(cdp)?;
        }
        let check = self.call_on_snapshot(
            cdp,
            "function(){return this.data !== null}",
            json!([]),
            true,
        )?;
        if check["result"]["value"] != true || check.get("exceptionDetails").is_some() {
            return Err(stale());
        }
        Ok(())
    }

    fn call_on_snapshot(
        &self,
        cdp: &mut Transport,
        function: &str,
        args: Value,
        by_value: bool,
    ) -> Result<Value> {
        cdp.call(
            Some(&self.session),
            "Runtime.callFunctionOn",
            json!({
                "objectId": self.object_id, "functionDeclaration": function,
                "arguments": args, "returnByValue": by_value,
            }),
        )
        .map_err(|error| {
            if error.code == "BROWSER_CDP_ERROR" {
                stale()
            } else {
                error
            }
        })
    }

    fn resolve(
        &self,
        cdp: &mut Transport,
        reference: &str,
        action: &str,
        phase: &str,
        replace: bool,
    ) -> Result<Value> {
        let args = json!([{"value":reference},{"value":action},{"value":phase},{"value":replace}]);
        let response = self.call_on_snapshot(cdp, RESOLVE, args, phase != "focus")?;
        let mut response = resolution(response)?;
        if self.frame.is_some() && phase == "point" {
            self.translate(cdp, &mut response["result"]["value"])?;
        }
        Ok(response)
    }

    fn transfer(
        &self,
        cdp: &mut Transport,
        session: &str,
        reference: &str,
        action: &str,
        count: usize,
    ) -> Result<Value> {
        if self.frame.is_some() {
            return Err(unsupported());
        }
        if session != self.session {
            return Err(stale());
        }
        resolution(self.call_on_snapshot(
            cdp,
            "function(ref,action,count){return this.transfer(ref,action,count)}",
            json!([{"value":reference},{"value":action},{"value":count}]),
            action == "download",
        )?)
    }

    pub(crate) fn upload(
        &self,
        cdp: &mut Transport,
        session: &str,
        reference: &str,
        files: &[String],
    ) -> Result<()> {
        if files.is_empty()
            || files
                .iter()
                .any(|file| file.contains('\0') || !std::path::Path::new(file).is_absolute())
        {
            return Err(unsupported());
        }
        // Pass only a count to the renderer. The already approved local paths
        // are supplied directly to CDP against this exact, live node handle.
        let node = self.transfer(cdp, session, reference, "upload", files.len())?;
        let object_id = node_handle(&node)?;
        cdp.call(
            Some(session),
            "DOM.setFileInputFiles",
            json!({"objectId":object_id,"files":files}),
        )
        .map_err(uncertain)?;
        Ok(())
    }

    pub(crate) fn download_url(
        &self,
        cdp: &mut Transport,
        session: &str,
        reference: &str,
    ) -> Result<String> {
        let result = self.transfer(cdp, session, reference, "download", 0)?;
        same_origin_download(&self.url, &result)
    }

    fn type_text(
        &self,
        cdp: &mut Transport,
        reference: &str,
        text: &str,
        replace: bool,
        mode: TypeMode,
    ) -> Result<()> {
        self.check_point(cdp, reference, "type")?;
        let node = self.resolve(cdp, reference, "type", "focus", false)?;
        let object = node["result"]["objectId"].as_str().ok_or_else(stale)?;
        cdp.call(Some(&self.session), "DOM.focus", json!({"objectId":object}))
            .map_err(uncertain)?;
        // A page's focus handler can synchronously replace the target, change
        // its type or redirect focus. Never send text before checking again.
        let ready = self
            .resolve(cdp, reference, "type", "edit", replace)
            .map_err(uncertain)?;
        if ready["result"]["value"] != "ready" {
            return Err(uncertain(stale()));
        }
        self.check_point(cdp, reference, "type")
            .map_err(uncertain)?;
        self.verify_focus(cdp).map_err(uncertain)?;
        if mode == TypeMode::Keystrokes {
            return self.keystrokes(cdp, reference, text);
        }
        cdp.call(
            Some(self.tab_session()),
            "Input.insertText",
            json!({"text":text}),
        )
        .map_err(uncertain)?;
        Ok(())
    }

    fn drag(&self, cdp: &mut Transport, source: &str, destination: &str) -> Result<()> {
        let resolve = |cdp: &mut Transport| -> Result<DragPath> {
            let mut result = resolution(self.call_on_snapshot(
                cdp,
                "function(a,b){return this.drag(a,b)}",
                json!([{"value":source},{"value":destination}]),
                true,
            )?)?;
            if self.frame.is_some() {
                for k in ["from", "to"] {
                    self.translate(cdp, &mut result["result"]["value"][k])?;
                }
            }
            serde_json::from_value(result["result"]["value"].take()).map_err(|_| stale())
        };
        let send = |cdp: &mut Transport, event| {
            cdp.call(Some(self.tab_session()), "Input.dispatchMouseEvent", event)
                .map(|_| ())
        };
        let path = resolve(cdp)?;
        let DragPath { from, to } = path;
        send(cdp, mouse_event("mouseMoved", from.x, from.y, "none", 0)).map_err(uncertain)?;
        if resolve(cdp).map_err(uncertain)? != path {
            return Err(uncertain(stale()));
        }
        let held = (|| {
            send(cdp, mouse_event("mousePressed", from.x, from.y, "left", 1))?;
            for event in path.movement() {
                send(cdp, event)?;
            }
            // The source may move during a drag. Never drop onto a changed
            // destination, even if the replacement has the same label.
            let mut hit = self.resolve(cdp, destination, "drag", "point", false)?;
            let current: Point =
                serde_json::from_value(hit["result"]["value"].take()).map_err(|_| stale())?;
            if current != to {
                return Err(stale());
            }
            Ok(())
        })();
        if let Err(error) = held {
            // Best-effort release outside the viewport. A dialog or closed
            // transport may prevent cleanup. Never retry any business action.
            let _ = send(cdp, mouse_event("mouseReleased", -1., -1., "left", 1));
            return Err(uncertain(error));
        }
        send(cdp, mouse_event("mouseReleased", to.x, to.y, "left", 1)).map_err(uncertain)
    }

    fn pointer(
        &self,
        cdp: &mut Transport,
        reference: &str,
        kind: &str,
        dx: i32,
        dy: i32,
    ) -> Result<()> {
        let (button, clicks) = match kind {
            "click" => ("left", 1),
            "double_click" => ("left", 2),
            "right_click" => ("right", 1),
            "hover" | "scroll" => ("none", 1),
            _ => return Err(unsupported()),
        };
        for count in 1..=clicks {
            let point = self
                .resolve(cdp, reference, kind, "point", false)
                .map_err(|e| if count > 1 { uncertain(e) } else { e })?;
            let point = &point["result"]["value"];
            let (Some(x), Some(y)) = (point["x"].as_f64(), point["y"].as_f64()) else {
                return Err(if count > 1 {
                    uncertain(stale())
                } else {
                    stale()
                });
            };
            let send = |cdp: &mut Transport, params| {
                cdp.call(Some(self.tab_session()), "Input.dispatchMouseEvent", params)
                    .map_err(uncertain)
            };
            match kind {
                "hover" => {
                    send(cdp, mouse_event("mouseMoved", x, y, button, 0))?;
                }
                "scroll" => {
                    // Establish the tab's pointer target before Chromium routes
                    // the wheel event. A hover handler may change the layout.
                    send(cdp, mouse_event("mouseMoved", x, y, button, 0))?;
                    let after_hover = self
                        .resolve(cdp, reference, kind, "point", false)
                        .map_err(uncertain)?;
                    if after_hover["result"]["value"] != *point {
                        return Err(uncertain(stale()));
                    }
                    send(
                        cdp,
                        json!({"type":"mouseWheel","x":x,"y":y,"deltaX":dx,"deltaY":dy}),
                    )?;
                }
                _ => {
                    send(cdp, mouse_event("mousePressed", x, y, button, count))?;
                    send(cdp, mouse_event("mouseReleased", x, y, button, count))?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn perform(
        &self,
        cdp: &mut Transport,
        session: &str,
        action: Action<'_>,
        wait_ms: u32,
    ) -> Result<Value> {
        if session != self.tab_session() {
            return Err(stale());
        }
        // Only read-only probes are retried. A focus, hover or button press
        // can already have effects even if a later command fails.
        let wait = self.wait_for_action(cdp, &action, wait_ms)?;
        match action {
            Action::Type {
                reference,
                text,
                replace,
                mode,
            } => self.type_text(cdp, reference, text, replace, mode)?,
            Action::PressKey { reference, key } => self.press_key(cdp, reference, key)?,
            Action::Click { reference } => self.pointer(cdp, reference, "click", 0, 0)?,
            Action::Pointer {
                reference,
                kind: "drag",
                destination_ref: Some(destination),
                delta_x: 0,
                delta_y: 0,
            } => self.drag(cdp, reference, destination)?,
            Action::Pointer {
                reference,
                kind,
                delta_x,
                delta_y,
                destination_ref: None,
            } => self.pointer(cdp, reference, kind, delta_x, delta_y)?,
            Action::Pointer { .. } => return Err(unsupported()),
        }
        Ok(json!({"effect":"dispatched","input_route":"cdp","wait":wait}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_input_preserves_dialog_and_dispatch_status() {
        for error in [
            Error::new("BROWSER_DIALOG_OPEN", "blocked"),
            Error::unknown("BROWSER_DIALOG_OPEN", "blocked after dispatch"),
        ] {
            let was_unknown = error.outcome_unknown;
            let mapped = uncertain(error);
            assert_eq!(mapped.code, "BROWSER_DIALOG_OPEN");
            assert_eq!(mapped.outcome_unknown, was_unknown);
        }
    }

    #[test]
    fn navigation_or_same_url_reload_invalidates_a_snapshot() {
        let before = json!({"frameTree":{"frame":{"id":"frame","loaderId":"a","url":"https://example.org/"}}});
        assert!(same_document(&before, &before));
        for key in ["id", "loaderId", "url", "urlFragment"] {
            let mut after = before.clone();
            after["frameTree"]["frame"][key] = json!("changed");
            assert!(!same_document(&before, &after));
        }
        assert!(!same_document(&before, &Value::Null));
    }

    #[test]
    fn child_swap_preserves_main_document_identity() {
        let mut frame = json!({"frameTree":{"frame":{"id":"frame","loaderId":"a","url":"https://example.org/"},
            "childFrames":[{"frame":{"id":"child","loaderId":"c","url":"about:blank"}}]}});
        let before = frame.clone();
        frame["frameTree"]["childFrames"][0]["frame"] =
            json!({"id":"child","loaderId":"d","url":"https://other.example.org/"});
        assert!(same_document(&before, &frame));
        frame["frameTree"]["frame"]["loaderId"] = json!("b");
        assert!(!same_document(&before, &frame));
    }

    #[test]
    fn refused_refs_never_become_input_points() {
        for (reason, code) in [
            ("stale", "BROWSER_REF_STALE"),
            ("covered", "BROWSER_TARGET_COVERED"),
            ("unstable", "BROWSER_TARGET_UNSTABLE"),
            ("unsupported", "BROWSER_ACTION_UNAVAILABLE"),
            ("unfocused", "BROWSER_ACTION_UNAVAILABLE"),
        ] {
            let error = resolution(json!({"result":{"value":reason}})).unwrap_err();
            assert_eq!(error.code, code);
            assert!(!error.outcome_unknown);
            assert!(uncertain(error).outcome_unknown);
        }
        assert!(
            resolution(json!({"result":{"objectId":"remote error"},"exceptionDetails":{}}))
                .is_err()
        );
    }

    #[test]
    fn upload_requires_a_live_remote_dom_node() {
        let response = json!({"result":{"objectId":"file-handle","subtype":"node"}});
        assert_eq!(node_handle(&response).unwrap(), "file-handle");
        for result in [
            json!({"objectId":"other","subtype":"array"}),
            json!({"subtype":"node","objectId":""}),
            json!({"value":{"objectId":"forged","subtype":"node"}}),
        ] {
            let error = node_handle(&json!({"result":result})).unwrap_err();
            assert_eq!(error.code, "BROWSER_REF_STALE");
        }
    }

    #[test]
    fn download_requires_an_exact_same_origin_http_link() {
        let page = "https://example.org/app";
        let response = |url: &str| json!({"result":{"value":{"url":url}}});
        let link = "https://example.org/export?token=private%2Ffile#part";
        assert_eq!(same_origin_download(page, &response(link)).unwrap(), link);
        for denied in [
            "https://example.org:8080/private",
            "http://example.org/private",
            "https://example.org.invalid/private",
            "https://u:private@example.org/path",
            "data:text/plain,private",
            "blob:https://example.org/private",
            "/private",
        ] {
            let error = same_origin_download(page, &response(denied)).unwrap_err();
            assert!(!error.message.contains("private"));
        }
        assert!(same_origin_download("about:blank", &response(link)).is_err());
        assert!(same_origin_download(page, &Value::Null).is_err());
    }

    #[test]
    fn pointer_masks_match_button_and_phase() {
        for (button, mask) in [("left", 1), ("right", 2)] {
            let press = mouse_event("mousePressed", 10., 20., button, 2);
            let release = mouse_event("mouseReleased", 10., 20., button, 2);
            assert_eq!(press["buttons"], mask);
            assert_eq!(release["buttons"], 0);
            assert_eq!(press["clickCount"], 2);
            assert_eq!(release["clickCount"], 2);
        }
    }

    #[test]
    fn drag_moves_hold_left_and_land_on_the_exact_destination() {
        let path = DragPath {
            from: Point { x: 1.5, y: 170. },
            to: Point { x: 97.5, y: 10. },
        };
        let steps: Vec<_> = path.movement().collect();
        assert_eq!(steps.len(), 8);
        for (index, event) in steps.iter().enumerate() {
            assert_eq!(event["type"], "mouseMoved");
            assert_eq!(event["button"], "left");
            assert_eq!(event["buttons"], 1);
            assert_eq!(event["x"], 1.5 + (index + 1) as f64 * 12.);
            assert_eq!(event["y"], 170. - (index + 1) as f64 * 20.);
        }
        assert_eq!(mouse_event("mouseMoved", 2., 3., "none", 0)["buttons"], 0);
    }
}

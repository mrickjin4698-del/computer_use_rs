//! Keep section and pagination requests on their original isolated-world
//! object. Cross-origin frames use a separate world with ordinary permissions.
use super::{node_handle, resolution, stale, unavailable, Snapshot, OBJECT_GROUP, SNAPSHOT};
use crate::{request::parse_url, transport::Transport, Error, Result};
use serde_json::{json, Value};

pub(crate) struct Scan<'a> {
    pub token: &'a str,
    pub query: Option<&'a str>,
    pub limit: usize,
    pub allow_upload: bool,
    pub allow_drop: bool,
    pub allow_download: bool,
    pub origins: &'a [String],
}

pub(crate) struct Selection {
    pub scope_ref: Option<String>,
    pub continuation: Option<String>,
}

impl Selection {
    pub fn scoped(&self) -> bool {
        self.scope_ref.is_some() || self.continuation.is_some()
    }
}

pub(super) struct Frame {
    parent: Box<Snapshot>,
    reference: String,
    id: String,
    origin: String,
    depth: u64,
    shadow_depth: u64,
}

pub(crate) fn frame_origins() -> Vec<String> {
    parse_origins(&std::env::var("ALICE_COMPUTER_BROWSER_FRAME_ORIGINS").unwrap_or_default())
}

fn parse_origins(input: &str) -> Vec<String> {
    let mut origins = Vec::new();
    for part in input.split(',').map(str::trim).take(32) {
        if let Ok(url) = parse_url(part) {
            let origin = url.origin().ascii_serialization();
            if part.strip_suffix('/').unwrap_or(part) == origin && !origins.contains(&origin) {
                origins.push(origin);
            }
        }
    }
    origins
}

fn denied() -> Error {
    Error::new(
        "BROWSER_FRAME_DENIED",
        "The selected frame does not match a host-authorized HTTP(S) origin",
    )
}

fn find_frame<'a>(tree: &'a Value, id: &str) -> Option<&'a Value> {
    if tree["frame"]["id"] == id {
        return Some(&tree["frame"]);
    }
    tree["childFrames"]
        .as_array()?
        .iter()
        .find_map(|t| find_frame(t, id))
}

fn check_origin(frame: &Value, expected: &str) -> Result<()> {
    let actual = parse_url(frame["url"].as_str().unwrap_or_default()).map_err(|_| denied())?;
    if actual.origin().ascii_serialization() != expected
        || frame["securityOrigin"] != expected
        || frame["unreachableUrl"].is_string()
    {
        return Err(denied());
    }
    Ok(())
}

fn frame_tree(cdp: &mut Transport, session: &str) -> Result<Value> {
    let mut value = cdp.call(Some(session), "Page.getFrameTree", json!({}))?;
    Ok(value["frameTree"].take())
}

impl Frame {
    fn owner_id(parent: &Snapshot, cdp: &mut Transport, reference: &str) -> Result<String> {
        let result = resolution(parent.call_on_snapshot(
            cdp,
            "function(ref){return this.frame(ref,null,null)}",
            json!([{"value":reference}]),
            false,
        )?)?;
        let node = node_handle(&result)?;
        let description = cdp.call(
            Some(&parent.session),
            "DOM.describeNode",
            json!({"objectId":node,"depth":0}),
        );
        cdp.call(
            Some(&parent.session),
            "Runtime.releaseObject",
            json!({"objectId":node}),
        )?;
        let description = description?;
        let node = &description["node"];
        if node["localName"] != "iframe" {
            return Err(stale());
        }
        node["frameId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(stale)
    }

    pub(super) fn check_owner(&self, cdp: &mut Transport) -> Result<()> {
        if Self::owner_id(&self.parent, cdp, &self.reference)? != self.id {
            return Err(stale());
        }
        Ok(())
    }

    fn open(
        self,
        cdp: &mut Transport,
        config: &Scan<'_>,
        child: &mut Option<String>,
    ) -> Result<Snapshot> {
        // In-process cross-origin frames appear in the parent tree. Site
        // isolation gives a remote frame its own CDP iframe target. Only
        // attach by the browser's ID for the exact selected owner node.
        let mut session = self.parent.session.clone();
        let mut tree = frame_tree(cdp, &session)?;
        if find_frame(&tree, &self.id).is_none() {
            let info = cdp.call(None, "Target.getTargetInfo", json!({"targetId":self.id}))?;
            if info["targetInfo"]["type"] != "iframe" || info["targetInfo"]["targetId"] != self.id {
                return Err(stale());
            }
            let result = cdp.call(
                None,
                "Target.attachToTarget",
                json!({"targetId":self.id,"flatten":true}),
            )?;
            session = result["sessionId"].as_str().ok_or_else(stale)?.to_owned();
            *child = Some(session.clone());
            tree = frame_tree(cdp, &session)?;
            if tree["frame"]["id"] != self.id {
                return Err(stale());
            }
        }
        let before = find_frame(&tree, &self.id).ok_or_else(stale)?;
        check_origin(before, &self.origin)?;
        let id = self.id.clone();
        let view = capture(
            cdp,
            &session,
            &id,
            self.parent.url.clone(),
            config,
            Some(self),
        )?;
        let after = frame_tree(cdp, &session)?;
        let actual = find_frame(&after, &id).ok_or_else(stale)?;
        if !before["loaderId"].is_string()
            || before["loaderId"] != actual["loaderId"]
            || before["url"] != actual["url"]
            || before["securityOrigin"] != actual["securityOrigin"]
        {
            return Err(stale());
        }
        view.verify_page(cdp)?;
        Ok(view)
    }
}

pub(super) fn capture(
    cdp: &mut Transport,
    session: &str,
    id: &str,
    url: String,
    config: &Scan<'_>,
    frame: Option<Frame>,
) -> Result<Snapshot> {
    let world = cdp.call(
        Some(session),
        "Page.createIsolatedWorld",
        json!({"frameId":id,"worldName":"alice-computer-observation"}),
    )?;
    let context = world["executionContextId"]
        .as_i64()
        .ok_or_else(unavailable)?;
    let main = frame.is_none();
    let origins = if main { config.origins } else { &[] };
    let expected_origin = frame.as_ref().map(|f| f.origin.as_str());
    let remote=cdp.call(Some(session),"Runtime.callFunctionOn",json!({
        "executionContextId":context,"objectGroup":OBJECT_GROUP,"functionDeclaration":SNAPSHOT,
        "arguments":[{"value":config.token},{"value":config.query},{"value":config.limit},
        {"value":main && config.allow_upload},{"value":main && config.allow_download},{"value":origins},
        {"value":expected_origin},{"value":main && config.allow_drop}],
        "returnByValue":false
    }))?;
    let object_id = remote["result"]["objectId"]
        .as_str()
        .filter(|_| remote.get("exceptionDetails").is_none())
        .ok_or_else(unavailable)?
        .to_owned();
    let mut view = Snapshot {
        data: Value::Null,
        url,
        session: session.to_owned(),
        object_id,
        frame,
        query: config.query.map(str::to_owned),
        limit: config.limit,
        continuation: None,
        frame_refs: Vec::new(),
    };
    view.read_data(cdp)?;
    Ok(view)
}

impl Snapshot {
    pub(crate) fn tab_session(&self) -> &str {
        self.frame
            .as_ref()
            .map_or(&self.session, |f| &f.parent.session)
    }

    pub(crate) fn is_cross_origin(&self) -> bool {
        self.frame.is_some()
    }

    fn read_data(&mut self, cdp: &mut Transport) -> Result<()> {
        let mut result =
            self.call_on_snapshot(cdp, "function(){return this.data}", json!([]), true)?;
        let mut data = result["result"]["value"].take();
        if !data["outline"].is_string()
            || !data["refs"].is_array()
            || !data["content_refs"].is_array()
            || !data["truncated"].is_boolean()
        {
            return Err(stale());
        }
        self.continuation = data["continuation"].as_str().map(str::to_owned);
        if let Some(frame) = &self.frame {
            data["frame_origin"] = json!(frame.origin);
            for field in ["refs", "content_refs"] {
                for r in data[field].as_array_mut().ok_or_else(stale)? {
                    r["frame_depth"] =
                        json!(frame.depth + r["frame_depth"].as_u64().ok_or_else(stale)?);
                    r["shadow_depth"] =
                        json!(frame.shadow_depth + r["shadow_depth"].as_u64().ok_or_else(stale)?);
                }
            }
        }
        self.frame_refs = data["content_refs"]
            .as_array()
            .ok_or_else(stale)?
            .iter()
            .filter(|r| r["role"] == "iframe")
            .cloned()
            .collect();
        self.data = data;
        Ok(())
    }

    pub(crate) fn rescan(
        mut self,
        cdp: &mut Transport,
        config: &Scan<'_>,
        selection: &Selection,
        child: &mut Option<String>,
    ) -> Result<Self> {
        if let Some(reference) = &selection.scope_ref {
            if let Some(r) = self.frame_refs.iter().find(|r| r["ref"] == *reference) {
                let origin = r["origin"].as_str().ok_or_else(denied)?.to_owned();
                if self.frame.is_some() || !config.origins.contains(&origin) {
                    return Err(denied());
                }
                let id = Frame::owner_id(&self, cdp, reference)?;
                let frame = Frame {
                    id,
                    origin,
                    reference: reference.clone(),
                    depth: r["frame_depth"].as_u64().ok_or_else(stale)? + 1,
                    shadow_depth: r["shadow_depth"].as_u64().ok_or_else(stale)?,
                    parent: Box::new(self),
                };
                return frame.open(cdp, config, child);
            }
            self.query = config.query.map(str::to_owned);
            self.limit = config.limit;
        } else if self.continuation.is_none() || self.continuation != selection.continuation {
            return Err(stale());
        }
        let remote = self.call_on_snapshot(
            cdp,
            "function(...args){return this.rescan(...args)}",
            json!([{"value":config.token},{"value":self.query},{"value":self.limit},
                {"value":selection.scope_ref},{"value":selection.continuation}]),
            false,
        )?;
        let object_id = remote["result"]["objectId"]
            .as_str()
            .filter(|_| remote.get("exceptionDetails").is_none())
            .ok_or_else(stale)?;
        cdp.call(
            Some(&self.session),
            "Runtime.releaseObject",
            json!({"objectId":self.object_id}),
        )?;
        self.object_id = object_id.to_owned();
        self.read_data(cdp)?;
        self.verify_page(cdp)?;
        Ok(self)
    }

    pub(super) fn translate(&self, cdp: &mut Transport, point: &mut Value) -> Result<()> {
        let Some(frame) = &self.frame else {
            return Ok(());
        };
        let (x, y) = (
            point["x"].as_f64().ok_or_else(stale)?,
            point["y"].as_f64().ok_or_else(stale)?,
        );
        let mut result = resolution(frame.parent.call_on_snapshot(
            cdp,
            "function(ref,x,y){return this.frame(ref,x,y)}",
            json!([{"value":frame.reference},{"value":x},{"value":y}]),
            true,
        )?)?;
        *point = result["result"]["value"].take();
        if !point["x"].is_number() || !point["y"].is_number() {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn check_point(
        &self,
        cdp: &mut Transport,
        reference: &str,
        action: &str,
    ) -> Result<()> {
        if self.frame.is_some() {
            self.resolve(cdp, reference, action, "point", false)?;
        }
        Ok(())
    }

    pub(super) fn verify_focus(&self, cdp: &mut Transport) -> Result<()> {
        if let Some(frame) = &self.frame {
            let result = resolution(frame.parent.call_on_snapshot(
                cdp,
                "function(ref){return this.frameFocused(ref)}",
                json!([{"value":frame.reference}]),
                true,
            )?)?;
            if result["result"]["value"] != "ready" {
                return Err(stale());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_web_origins_can_be_opted_in() {
        assert_eq!(parse_origins("*, https://example.org/, http://127.0.0.1:3000, https://example.org/a, https://u:p@test.org, data:, https://example.org"),vec!["https://example.org","http://127.0.0.1:3000"]);
        let mut valid =
            json!({"url":"https://example.org/a?q=yes","securityOrigin":"https://example.org"});
        check_origin(&valid, "https://example.org").unwrap();
        valid["securityOrigin"] = json!("null");
        assert_eq!(
            check_origin(&valid, "https://example.org")
                .unwrap_err()
                .code,
            "BROWSER_FRAME_DENIED"
        );
        valid["securityOrigin"] = json!("https://example.org");
        valid["url"] = json!("https://other.org/");
        assert!(check_origin(&valid, "https://example.org").is_err());
    }
}

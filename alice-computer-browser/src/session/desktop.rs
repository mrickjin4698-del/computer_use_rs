//! Link a tab to the child process we launched. A CDP windowId is not
//! an OS window handle. Only the desktop broker can resolve the latter.
use super::{identifier, stale_tab, stale_target, unavailable, Browser, BrowserSession};
use crate::{request::check, Error, Result};
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopProbe {
    Inspect,
    Activate,
    BeforeInput,
}

pub struct DesktopTab {
    pub process_id: u32,
    pub visible: bool,
    /// CDP device-independent units in left, top, width, height order.
    pub bounds: [i32; 4],
}

impl BrowserSession {
    pub fn desktop(&mut self, target: &str, id: &str, probe: DesktopProbe) -> Result<DesktopTab> {
        check(target)?;
        check(id)?;
        let b = self
            .browser
            .as_mut()
            .filter(|b| b.id == target)
            .ok_or_else(stale_target)?;
        if b.headless {
            return Err(Error::new(
                "BROWSER_DESKTOP_UNAVAILABLE",
                "Use a host-enabled visible isolated browser for desktop integration",
            ));
        }
        if b.needs_rebind || !b.transport.is_alive() {
            return Err(Error::new(
                "BROWSER_DISCONNECTED",
                "Reconnect and select a current tab",
            ));
        }
        b.refresh()?;
        b.require_unblocked(id)?;
        let tab = b.tabs.get(id).ok_or_else(stale_tab)?;
        if tab.url.is_empty() {
            return Err(unavailable());
        }
        let target_id = tab.cdp_id.clone();
        let session = b.attach(id)?;
        let activate = probe == DesktopProbe::Activate;
        if probe != DesktopProbe::Inspect {
            // Native keyboard shortcuts can change a different tab. Do not
            // leave any previous action handles or continuation usable.
            for tab in b.tabs.values_mut() {
                tab.snapshot = None;
            }
        }
        if activate {
            b.transport
                .call(None, "Target.activateTarget", json!({"targetId":target_id}))?;
        }
        let start = Instant::now();
        loop {
            let visible = b.tab_visible(&session).map_err(|mut e| {
                e.outcome_unknown |= activate;
                e
            })?;
            if visible || !activate || start.elapsed() >= Duration::from_millis(750) {
                return b.desktop_tab(&target_id, visible).map_err(|mut e| {
                    e.outcome_unknown |= activate;
                    e
                });
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Browser {
    fn desktop_tab(&mut self, target: &str, visible: bool) -> Result<DesktopTab> {
        let window = self.transport.call(
            None,
            "Browser.getWindowForTarget",
            json!({"targetId":target}),
        )?;
        let value = &window["bounds"];
        let field = |name: &str| {
            value[name]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(unavailable)
        };
        let bounds = [
            field("left")?,
            field("top")?,
            field("width")?,
            field("height")?,
        ];
        if bounds[2] <= 0 || bounds[3] <= 0 {
            return Err(unavailable());
        }
        Ok(DesktopTab {
            process_id: self.transport.owned_pid().ok_or_else(stale_target)?,
            visible: visible && value["windowState"] != "minimized",
            bounds,
        })
    }

    fn tab_visible(&mut self, session: &str) -> Result<bool> {
        let transport = &mut self.transport;
        let frame = transport.call(Some(session), "Page.getFrameTree", json!({}))?;
        let main = &frame["frameTree"]["frame"];
        if main["unreachableUrl"].is_string()
            || crate::request::safe_url(main["url"].as_str().unwrap_or("")).is_empty()
        {
            return Err(unavailable());
        }
        let world = transport.call(
            Some(session),
            "Page.createIsolatedWorld",
            json!({
                "frameId":identifier(main,"id")?, "worldName":"alice-computer-desktop"
            }),
        )?;
        let context = world["executionContextId"]
            .as_i64()
            .ok_or_else(unavailable)?;
        // The page's main world may have overridden document.visibilityState.
        let result = transport.call(
            Some(session),
            "Runtime.callFunctionOn",
            json!({
                "executionContextId":context, "returnByValue":true,
                "functionDeclaration":"function(){return document.visibilityState === 'visible'}"
            }),
        )?;
        result["result"]["value"].as_bool().ok_or_else(unavailable)
    }
}

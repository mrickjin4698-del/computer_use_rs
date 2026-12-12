//! A session binds one browser. CDP target and execution-context IDs
//! stay private. Explicit tab selection never falls back to the visible tab.
mod events;

mod desktop;
use crate::{
    files::Transfers,
    page::{self, Action, Snapshot},
    request::{invalid, parse_url, safe_url},
    transport::Transport,
    BrowserProfile, DialogAction, Error, Output, Request, Result,
};
pub use desktop::{DesktopProbe, DesktopTab};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    hash::{BuildHasher, RandomState},
    thread,
    time::{Duration, Instant},
};

pub(crate) const TAB_LIMIT: usize = 32;

enum FileTarget {
    Input,
    DropZone,
}

#[derive(Default)]
pub struct BrowserSession {
    browser: Option<Browser>,
}

struct Browser {
    transport: Transport,
    transfers: Transfers,
    profile: BrowserProfile,
    headless: bool,
    frame_origins: Vec<String>,
    needs_rebind: bool,
    id: String,
    sequence: u64,
    tabs: BTreeMap<String, Tab>,
    tabs_truncated: bool,
}

#[derive(Default)]
struct Tab {
    cdp_id: String,
    session: Option<String>,
    title: String,
    url: String,
    snapshot: Option<Snapshot>,
    frame_session: Option<String>,
}

fn unavailable() -> Error {
    Error::new(
        "BROWSER_PAGE_UNAVAILABLE",
        "The page is unavailable. Inspect the tabs and snapshot again.",
    )
}

fn stale_tab() -> Error {
    Error::new(
        "BROWSER_TAB_STALE",
        "Select a current tab_id returned by get_browser_state",
    )
}

fn dialog_open() -> Error {
    Error::new(
        "BROWSER_DIALOG_OPEN",
        "Inspect the pending browser_dialog for this tab before continuing.",
    )
}

fn stale_target() -> Error {
    Error::new(
        "BROWSER_TARGET_STALE",
        "This target_id is not bound to the current browser session",
    )
}

fn identifier(result: &Value, key: &str) -> Result<String> {
    result[key]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(unavailable)
}

impl BrowserSession {
    pub fn execute(&mut self, request: Request) -> Result<Output> {
        request.validate()?;
        if self
            .browser
            .as_mut()
            .is_some_and(|b| !b.transport.can_reconnect())
        {
            self.browser = None;
        }
        let Some(target) = request.target() else {
            let Request::BrowserPrepare {
                profile, headless, ..
            } = request
            else {
                unreachable!("only prepare can omit target_id");
            };
            if self.browser.is_some() {
                return Err(Error::new(
                    "BROWSER_ALREADY_OPEN",
                    "Close the existing browser before preparing another",
                ));
            }
            let owned = !matches!(profile, BrowserProfile::Existing {});
            let headless = headless.unwrap_or(true);
            let mut browser = Browser {
                transport: Transport::launch(&profile, headless)?,
                headless,
                profile,
                frame_origins: if owned {
                    page::frame_origins()
                } else {
                    Vec::new()
                },
                needs_rebind: false,
                transfers: if owned {
                    Transfers::configured()
                } else {
                    Transfers::default()
                },
                id: format!("browser-{:016x}", RandomState::new().hash_one("target")),
                sequence: 0,
                tabs: BTreeMap::new(),
                tabs_truncated: false,
            };
            let output = browser.binding(true)?;
            self.browser = Some(browser);
            return Ok(output);
        };
        let browser = self
            .browser
            .as_mut()
            .filter(|b| b.id == target)
            .ok_or_else(stale_target)?;
        if matches!(request, Request::BrowserClose { .. }) {
            self.browser = None;
            return Ok(json!({"closed":true}).into());
        }
        if matches!(request, Request::BrowserReconnect { .. }) {
            return browser.reconnect();
        }
        if browser.needs_rebind || !browser.transport.is_alive() {
            return Err(Error::new(
                "BROWSER_DISCONNECTED",
                "Use browser_reconnect with this target_id. Do not replay input.",
            ));
        }
        let result = browser.run(request);
        if result.is_err() && !browser.transport.can_reconnect() {
            self.browser = None;
        }
        result
    }
}

impl Browser {
    fn binding(&mut self, initial: bool) -> Result<Output> {
        let (mode, owned, persistent) = match self.profile {
            BrowserProfile::IsolatedNew {} => ("isolated_new", true, false),
            BrowserProfile::IsolatedNamed { .. } => ("isolated_named", true, true),
            BrowserProfile::Existing {} => ("existing", false, true),
        };
        self.refresh()?;
        let mut selected = self
            .tabs
            .iter()
            .find(|(_, tab)| tab.url == "about:blank")
            .map(|(id, _)| id.clone());
        if selected.is_none() && initial && owned {
            selected = Some(self.new_tab()?);
        }
        let tab_id = selected
            .or_else(|| {
                self.tabs
                    .iter()
                    .find(|(_, t)| !t.url.is_empty())
                    .map(|(id, _)| id.clone())
            })
            .ok_or_else(unavailable)?;
        Ok(json!({"target_id":self.id,"tab_id":tab_id,"tabs":self.list(),"tabs_truncated":self.tabs_truncated,
            "profile":mode,"headless":owned.then_some(self.headless),
            "lifecycle":{"process_ends_with_session":owned,"profile_persists_after_session":persistent}}).into())
    }

    fn reconnect(&mut self) -> Result<Output> {
        if self.transport.is_alive() && !self.needs_rebind {
            // The first read may itself discover a broken idle socket.
            // This explicit reconnect may proceed, but never replay a command.
            if let Err(error) = self.refresh() {
                if self.transport.is_alive() {
                    return Err(error);
                }
            } else {
                for id in self.tabs.keys() {
                    self.require_unblocked(id)?;
                }
            }
        }
        self.transport.reconnect()?;
        self.tabs.clear();
        let previous = std::mem::replace(
            &mut self.id,
            format!("browser-{:016x}", RandomState::new().hash_one("reconnect")),
        );
        let result = self.binding(false);
        self.needs_rebind = result.is_err();
        if self.needs_rebind {
            self.id = previous;
            self.tabs.clear();
        }
        result
    }

    fn next_id(&mut self, kind: &str) -> String {
        self.sequence += 1;
        format!("{}-{kind}-{}", self.id, self.sequence)
    }

    fn register(&mut self, cdp_id: &str) -> String {
        if let Some((id, _)) = self.tabs.iter().find(|(_, tab)| tab.cdp_id == cdp_id) {
            return id.clone();
        }
        let id = self.next_id("tab");
        // Discovery may have delivered a public ID before this tab's first refresh.
        let id = self.transport.event_tab(cdp_id, id);
        self.tabs.insert(
            id.clone(),
            Tab {
                cdp_id: cdp_id.into(),
                ..Tab::default()
            },
        );
        id
    }

    fn refresh(&mut self) -> Result<()> {
        let result = self.transport.call(None, "Target.getTargets", json!({}))?;
        let targets = result["targetInfos"].as_array().ok_or_else(unavailable)?;
        let pages: Vec<_> = targets
            .iter()
            .filter(|t| t["type"] == "page" && t["subtype"].as_str().unwrap_or("").is_empty())
            .filter_map(|t| Some((t["targetId"].as_str()?, t)))
            .collect();
        let ids: HashSet<_> = pages.iter().map(|(id, _)| *id).collect();
        self.tabs_truncated = ids.len() > TAB_LIMIT;
        self.tabs.retain(|_, tab| ids.contains(tab.cdp_id.as_str()));
        for (id, info) in pages {
            if self.tabs.len() >= TAB_LIMIT && !self.tabs.values().any(|t| t.cdp_id == id) {
                continue;
            }
            let public = self.register(id);
            self.transport.observe_tab(id, info);
            let tab = self.tabs.get_mut(&public).ok_or_else(stale_tab)?;
            if info["attached"] == false {
                tab.session = None;
                tab.snapshot = None;
            }
            if tab
                .session
                .as_deref()
                .is_some_and(|s| self.transport.dialog(s).is_some())
            {
                // A modal may have appeared asynchronously since the last observation.
                tab.snapshot = None;
            }
            let raw_url = info["url"].as_str().unwrap_or("");
            tab.url = safe_url(raw_url);
            tab.title = safe_title(raw_url, info["title"].as_str().unwrap_or(""));
            if tab.url.is_empty() {
                tab.title.clear();
                tab.snapshot = None;
            }
        }
        self.transport.sync_network()
    }

    fn list(&self) -> Vec<Value> {
        self.tabs
            .iter()
            .map(|(id, t)| json!({"tab_id":id,"title":t.title,"url":t.url}))
            .collect()
    }

    fn new_tab(&mut self) -> Result<String> {
        if self.tabs.len() >= TAB_LIMIT {
            return Err(Error::new(
                "BROWSER_TAB_LIMIT",
                "Close an existing tab before opening another",
            ));
        }
        let reply = self.transport.call(
            None,
            "Target.createTarget",
            json!({"url":"about:blank","background":true}),
        )?;
        let id = identifier(&reply, "targetId")?;
        Ok(self.register(&id))
    }

    fn attach(&mut self, id: &str) -> Result<String> {
        let tab = self.tabs.get_mut(id).ok_or_else(stale_tab)?;
        if let Some(session) = &tab.session {
            return Ok(session.clone());
        }
        let reply = self.transport.call(
            None,
            "Target.attachToTarget",
            json!({"targetId":tab.cdp_id,"flatten":true}),
        )?;
        let session = identifier(&reply, "sessionId")?;
        tab.session = Some(session.clone());
        // Subscribe before navigating or executing input. A synchronous modal
        // can pause the renderer before it acknowledges a command.
        if let Err(error) = self
            .transport
            .call(Some(&session), "Page.enable", json!({}))
        {
            if error.code != "BROWSER_DIALOG_OPEN" {
                tab.session = None;
                return Err(error);
            }
        }
        Ok(session)
    }

    fn require_unblocked(&self, id: &str) -> Result<()> {
        let tab = self.tabs.get(id).ok_or_else(stale_tab)?;
        if tab
            .session
            .as_deref()
            .is_some_and(|s| self.transport.dialog(s).is_some())
        {
            return Err(dialog_open());
        }
        Ok(())
    }

    fn close_tab(&mut self, id: &str) -> Result<()> {
        self.require_unblocked(id)?;
        if self.tabs.len() == 1 {
            return Err(invalid("Use browser_close to end the final tab"));
        }
        let session = self.attach(id)?;
        self.tabs.get_mut(id).ok_or_else(stale_tab)?.snapshot = None;
        // Page.close honors beforeunload. Retain the original tab and its
        // dialog binding until discovery confirms the page actually closed.
        self.transport
            .call(Some(&session), "Page.close", json!({}))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.refresh()
                .map_err(|error| Error::unknown(error.code, error.message))?;
            if !self.tabs.contains_key(id) {
                return Ok(());
            }
            if self.transport.dialog(&session).is_some() {
                return Err(Error::unknown(
                    "BROWSER_DIALOG_OPEN",
                    "Inspect browser_dialog to resolve the pending tab close.",
                ));
            }
            if Instant::now() >= deadline {
                return Err(Error::unknown(
                    "BROWSER_OUTCOME_UNKNOWN",
                    "The close request was sent. Check the list of tabs before continuing.",
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn run(&mut self, request: Request) -> Result<Output> {
        self.refresh()?;
        let id = match request {
            Request::BrowserEvents {
                action,
                tab_id,
                network,
                after,
                limit,
                wait_ms,
                ..
            } => {
                return self.events(
                    &action,
                    tab_id,
                    network.unwrap_or(false),
                    after,
                    limit.unwrap_or(64),
                    wait_ms.unwrap_or(0),
                );
            }
            Request::GetBrowserState {
                tab_id,
                query,
                scope_ref,
                continuation,
                wait_ms,
                max_elements,
                include_screenshot,
                ..
            } => {
                return self.state(
                    tab_id,
                    query,
                    wait_ms,
                    max_elements.unwrap_or(128),
                    include_screenshot.unwrap_or(false),
                    page::Selection {
                        scope_ref,
                        continuation,
                    },
                );
            }
            Request::BrowserSetInputFiles {
                tab_id,
                reference,
                files,
                ..
            } => return self.send_files(&tab_id, &reference, &files, FileTarget::Input),
            Request::BrowserDropFiles {
                tab_id,
                reference,
                files,
                ..
            } => return self.send_files(&tab_id, &reference, &files, FileTarget::DropZone),
            Request::BrowserDownload {
                tab_id,
                reference,
                destination_root,
                ..
            } => {
                let (snapshot, session) = self.take_snapshot(&tab_id)?;
                let dir = self.transfers.destination(&destination_root)?;
                let url = snapshot.download_url(&mut self.transport, &session, &reference)?;
                let (download_id, bytes) = self.transport.download(&session, url, dir, |cdp| {
                    snapshot
                        .perform(
                            cdp,
                            &session,
                            Action::Click {
                                reference: &reference,
                            },
                            0,
                        )
                        .map(|_| ())
                })?;
                return Ok(
                    json!({"target_id":self.id,"tab_id":tab_id,"effect":"dispatched",
                    "download_id":download_id,"bytes":bytes})
                    .into(),
                );
            }
            Request::BrowserDialog {
                tab_id,
                action,
                dialog_id,
                prompt_text,
                ..
            } => {
                if self.tabs.get(&tab_id).ok_or_else(stale_tab)?.url.is_empty() {
                    return Err(unavailable());
                }
                let session = self.attach(&tab_id)?;
                if action == DialogAction::Inspect {
                    return Ok(json!({"target_id":self.id,"tab_id":tab_id,
                        "dialog":self.transport.dialog(&session)})
                    .into());
                }
                self.transport.handle_dialog(
                    &session,
                    dialog_id
                        .as_deref()
                        .ok_or_else(|| invalid("Missing dialog_id"))?,
                    action == DialogAction::Accept,
                    prompt_text.as_deref(),
                )?;
                tab_id
            }
            Request::BrowserTab { action, tab_id, .. } if action == "close" => {
                let id = tab_id.ok_or_else(stale_tab)?;
                self.close_tab(&id)?;
                id
            }
            Request::BrowserTab { .. } => self.new_tab()?,
            Request::BrowserNavigate { tab_id, url, .. } => {
                self.require_unblocked(&tab_id)?;
                let session = self.attach(&tab_id)?;
                self.tabs.get_mut(&tab_id).ok_or_else(stale_tab)?.snapshot = None;
                navigate(&mut self.transport, &session, &url)?;
                tab_id
            }
            Request::BrowserClick {
                tab_id,
                reference,
                wait_ms,
                ..
            } => {
                return self.perform(
                    &tab_id,
                    Action::Click {
                        reference: &reference,
                    },
                    wait_ms,
                )
            }
            Request::BrowserPressKey {
                tab_id,
                reference,
                key,
                wait_ms,
                ..
            } => {
                return self.perform(
                    &tab_id,
                    Action::PressKey {
                        reference: &reference,
                        key: &key,
                    },
                    wait_ms,
                )
            }
            Request::BrowserType {
                tab_id,
                reference,
                text,
                replace,
                mode,
                wait_ms,
                ..
            } => {
                return self.perform(
                    &tab_id,
                    Action::Type {
                        reference: &reference,
                        text: &text,
                        replace,
                        mode,
                    },
                    wait_ms,
                )
            }
            Request::BrowserPointer {
                tab_id,
                reference,
                kind,
                destination_ref,
                delta_x,
                delta_y,
                wait_ms,
                ..
            } => {
                return self.perform(
                    &tab_id,
                    Action::Pointer {
                        reference: &reference,
                        kind: &kind,
                        destination_ref: destination_ref.as_deref(),
                        delta_x: delta_x.unwrap_or(0),
                        delta_y: delta_y.unwrap_or(0),
                    },
                    wait_ms,
                )
            }
            Request::BrowserPrepare { .. }
            | Request::BrowserClose { .. }
            | Request::BrowserReconnect { .. } => {
                unreachable!("session lifecycle handled first")
            }
        };
        Ok(json!({"target_id":self.id,"tab_id":id,"effect":"dispatched"}).into())
    }

    fn send_files(
        &mut self,
        tab_id: &str,
        reference: &str,
        files: &[String],
        target: FileTarget,
    ) -> Result<Output> {
        let (snapshot, session) = self.take_snapshot(tab_id)?;
        let (selection, result) = match target {
            FileTarget::Input => {
                let staged = self.transfers.stage(files)?;
                let result =
                    snapshot.upload(&mut self.transport, &session, reference, &staged.files);
                (staged, result)
            }
            FileTarget::DropZone => {
                let staged = self.transfers.stage_drop(files)?;
                let result =
                    snapshot.drop_files(&mut self.transport, &session, reference, &staged.files);
                (staged, result)
            }
        };
        if result.is_ok() || result.as_ref().is_err_and(|e| e.outcome_unknown) {
            self.transfers.retain(selection);
        }
        result?;
        Ok(
            json!({"target_id":self.id,"tab_id":tab_id,"effect":"dispatched",
                 "file_count":files.len()})
            .into(),
        )
    }

    fn take_snapshot(&mut self, id: &str) -> Result<(Snapshot, String)> {
        self.require_unblocked(id)?;
        let tab = self.tabs.get_mut(id).ok_or_else(stale_tab)?;
        // Consume the generation before input. No retry on timeout or on an
        // ambiguous response, even if the UI appears unchanged.
        let snapshot = tab
            .snapshot
            .take()
            .ok_or_else(|| Error::new("BROWSER_REF_STALE", "Snapshot this tab before acting"))?;
        let session = tab.session.clone().ok_or_else(stale_tab)?;
        Ok((snapshot, session))
    }

    fn perform(&mut self, id: &str, action: Action<'_>, wait_ms: Option<u32>) -> Result<Output> {
        let (snapshot, session) = self.take_snapshot(id)?;
        let mut output = snapshot.perform(
            &mut self.transport,
            &session,
            action,
            wait_ms.unwrap_or(1000),
        )?;
        output["target_id"] = json!(self.id);
        output["tab_id"] = json!(id);
        Ok(output.into())
    }

    fn state(
        &mut self,
        tab_id: Option<String>,
        query: Option<String>,
        wait_ms: Option<u32>,
        limit: usize,
        screenshot: bool,
        selection: page::Selection,
    ) -> Result<Output> {
        let mut data = json!({"target_id":self.id,"tabs_truncated":self.tabs_truncated});
        let Some(id) = tab_id else {
            data["tabs"] = Value::Array(self.list());
            return Ok(data.into());
        };
        self.require_unblocked(&id)?;
        let tab = self.tabs.get_mut(&id).ok_or_else(stale_tab)?;
        let mut prior = tab.snapshot.take();
        if tab.url.is_empty() {
            return Err(unavailable());
        }
        if !selection.scoped() {
            if let Some(child) = tab.frame_session.take() {
                // A removed OOPIF can have detached before the next read.
                if let Err(e) =
                    self.transport
                        .call(None, "Target.detachFromTarget", json!({"sessionId":child}))
                {
                    if e.code != "BROWSER_CDP_ERROR" {
                        return Err(e);
                    }
                }
            }
        }
        let session = self.attach(&id)?;
        let deadline = Instant::now() + Duration::from_millis(wait_ms.unwrap_or(0).into());
        let mut attempts = 0;
        let mut snapshot = loop {
            attempts += 1;
            // A fresh nonce also keeps refs short when repeated in the outline.
            let token = format!("r{:016x}", RandomState::new().hash_one(&id));
            let config = page::Scan {
                token: &token,
                query: query.as_deref(),
                limit,
                allow_upload: self.transfers.can_upload(),
                allow_drop: self.transfers.can_drop(),
                allow_download: self.transfers.can_download(),
                origins: &self.frame_origins,
            };
            let read = if selection.scoped() {
                let previous = prior.take().ok_or_else(page::stale)?;
                if previous.tab_session() != session {
                    return Err(page::stale());
                }
                let child = &mut self.tabs.get_mut(&id).ok_or_else(stale_tab)?.frame_session;
                previous.rescan(&mut self.transport, &config, &selection, child)
            } else {
                page::snapshot(&mut self.transport, &session, &config)
            };
            // Accepting a beforeunload prompt resumes a pending navigation.
            // While waiting for a query, a renderer swap may invalidate the
            // read itself. Only retry observation, never the preceding input.
            let view = match read {
                Err(error)
                    if matches!(
                        error.code,
                        "BROWSER_REF_STALE" | "BROWSER_PAGE_UNAVAILABLE" | "BROWSER_CDP_ERROR"
                    ) && wait_to_poll(deadline) =>
                {
                    continue
                }
                result => result?,
            };
            let found = view.data["content_refs"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
                || view.data["outline"].as_str().is_some_and(|s| !s.is_empty())
                || view.data["refs"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty());
            if !found && wait_to_poll(deadline) {
                continue;
            }
            if let Some(budget) = wait_ms {
                data["wait"] = json!({"attempts":attempts,"timed_out":budget>0 && !found});
            }
            break view;
        };
        if attempts > 1 {
            self.refresh()?;
            data["tabs_truncated"] = json!(self.tabs_truncated);
            if self.tabs.get(&id).and_then(|t| t.session.as_ref()) != Some(&session) {
                return Err(stale_tab());
            }
            snapshot.verify_page(&mut self.transport)?;
        }
        let png_base64 = if screenshot {
            let mut image = self.transport.call(
                Some(&session),
                "Page.captureScreenshot",
                json!({"format":"png","fromSurface":true,"captureBeyondViewport":false}),
            )?;
            snapshot.verify_page(&mut self.transport)?;
            match image["data"].take() {
                Value::String(bytes) if bytes.starts_with("iVBORw0KGgo") => Some(bytes),
                _ => return Err(unavailable()),
            }
        } else {
            None
        };
        // Redirects can race Target.getTargets. Use the committed document's
        // own URL and title for this row, never the previous page's origin.
        let tab = self.tabs.get_mut(&id).ok_or_else(stale_tab)?;
        tab.url.clone_from(&snapshot.url);
        if !snapshot.is_cross_origin() {
            tab.title = safe_title(
                &tab.url,
                snapshot.data["title"].as_str().unwrap_or_default(),
            );
            snapshot.data["title"] = json!(tab.title);
        }
        data["snapshot"] = std::mem::take(&mut snapshot.data);
        data["tab_id"] = json!(id);
        tab.snapshot = Some(snapshot);
        data["tabs"] = Value::Array(self.list());
        Ok(Output { data, png_base64 })
    }
}

fn wait_to_poll(deadline: Instant) -> bool {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return false;
    }
    thread::sleep(remaining.min(Duration::from_millis(100)));
    Instant::now() < deadline
}

fn safe_title(url: &str, title: &str) -> String {
    // Chromium synthesizes a title from the URL for untitled documents.
    let address = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let title = if title == url
        || title == address
        || title.starts_with("https://")
        || title.starts_with("http://")
    {
        title.split(['?', '#']).next().unwrap_or_default()
    } else {
        title
    };
    title.chars().take(256).collect()
}

fn navigate(cdp: &mut Transport, session: &str, raw: &str) -> Result<()> {
    let url = parse_url(raw)?;
    let result = cdp.call(Some(session), "Page.navigate", json!({"url":url.as_str()}))?;
    if result.get("errorText").is_some() || result["isDownload"] == true {
        return Err(Error::new(
            "BROWSER_NAVIGATION_FAILED",
            "Chromium could not navigate to the requested page",
        ));
    }
    // A frame commit can lag behind Page.navigate. Do not snapshot the old
    // document or wait for unrelated network-idle events.
    let Some(loader) = result["loaderId"].as_str() else {
        return Ok(());
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let tree = cdp
            .call(Some(session), "Page.getFrameTree", json!({}))
            .map_err(|error| {
                if error.code == "BROWSER_DIALOG_OPEN" {
                    Error::unknown(error.code, error.message)
                } else {
                    navigation_unknown()
                }
            })?;
        let frame = &tree["frameTree"]["frame"];
        if frame["loaderId"] == loader {
            if frame["unreachableUrl"].is_string()
                || safe_url(frame["url"].as_str().unwrap_or("")).is_empty()
            {
                return Err(unavailable());
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(navigation_unknown());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn navigation_unknown() -> Error {
    Error::unknown(
        "BROWSER_OUTCOME_UNKNOWN",
        "Navigation was sent but its document could not be confirmed. Inspect the tab.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthesized_titles_do_not_restore_redacted_url_components() {
        let url = "https://example.org/start?query=secret#token";
        assert_eq!(safe_title(url, url), "https://example.org/start");
        assert_eq!(
            safe_title(url, "example.org/start?query=secret#token"),
            "example.org/start"
        );
        assert_eq!(safe_title(url, "What is next?"), "What is next?");
    }
}

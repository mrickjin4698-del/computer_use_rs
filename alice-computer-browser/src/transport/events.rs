//! A passive, bounded stream on the current CDP connection. Discard wire
//! packets immediately after extracting allowlisted fields. In particular,
//! never keep headers, bodies, URL paths, query strings, titles or error text.
use super::Transport;
use crate::{request::invalid, session::TAB_LIMIT, Error, Result};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    hash::{BuildHasher, RandomState},
};
use url::Url;

const CAPACITY: usize = 512;
const MAX_IN_FLIGHT: usize = 512;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

struct Pending {
    id: u64,
    started: Option<f64>,
}

fn nonnegative(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|n| (0.0..=MAX_SAFE_INTEGER).contains(n))
}

impl Pending {
    fn duration_ms(&self, end: &Value) -> Option<u64> {
        // CDP timestamps are monotonic seconds. Compare before rounding
        // so a small backwards jump cannot be reported as zero latency.
        let ms = (nonnegative(end)? - self.started?) * 1000.0;
        (0.0..=MAX_SAFE_INTEGER)
            .contains(&ms)
            .then(|| ms.round() as u64)
    }
}

struct Page {
    id: String,
    signature: Option<u64>,
    session: Option<String>,
}

impl Page {
    fn new(id: String) -> Self {
        Self {
            id,
            signature: None,
            session: None,
        }
    }
}

pub(super) struct Journal {
    target: String,
    tab_id: Option<String>,
    network: bool,
    salt: RandomState,
    pages: HashMap<String, Page>,
    // Network request IDs are only unique within a session. A redirect can
    // also reuse one ID for multiple distinct HTTP exchanges.
    requests: HashMap<(String, String), Pending>,
    queue: VecDeque<Value>,
    sequence: u64,
    tabs_truncated: bool,
    network_partial: bool,
}

fn inactive() -> Error {
    Error::new(
        "BROWSER_EVENTS_INACTIVE",
        "Start browser_events on this binding first",
    )
}

fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| (1..=128).contains(&id.len()))
}

fn origin(value: &Value) -> Option<String> {
    let url = Url::parse(value.as_str()?).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let result = url.origin().ascii_serialization();
    (result.len() <= 512).then_some(result)
}

fn method(value: &Value) -> &str {
    match value.as_str() {
        Some(name @ ("GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "OPTIONS" | "PATCH")) => name,
        _ => "OTHER",
    }
}

fn resource_type(value: &Value) -> &str {
    match value.as_str() {
        Some(
            name @ ("Document" | "Stylesheet" | "Image" | "Media" | "Font" | "Script" | "TextTrack"
            | "XHR" | "Fetch" | "Prefetch" | "EventSource" | "Manifest" | "SignedExchange"
            | "Ping" | "CSPViolationReport" | "Preflight"),
        ) => name,
        _ => "Other",
    }
}

impl Journal {
    fn new(target: &str, tab_id: Option<&str>, network: bool) -> Self {
        Self {
            target: target.into(),
            tab_id: tab_id.map(str::to_owned),
            network,
            salt: RandomState::new(),
            pages: HashMap::new(),
            requests: HashMap::new(),
            queue: VecDeque::new(),
            sequence: 0,
            tabs_truncated: false,
            network_partial: false,
        }
    }

    fn push(&mut self, tab: &str, kind: &str, mut item: Value) {
        self.sequence += 1;
        item["seq"] = json!(self.sequence);
        item["tab_id"] = json!(tab);
        item["kind"] = json!(kind);
        if self.queue.len() == CAPACITY {
            self.queue.pop_front();
        }
        self.queue.push_back(item);
    }

    fn read(&self, after: u64, limit: usize, waited: bool, truncated: bool) -> Value {
        let retired = self.sequence - self.queue.len() as u64;
        let offset = after.saturating_sub(retired) as usize;
        let events: Vec<_> = self.queue.iter().skip(offset).take(limit).collect();
        let next = after.max(retired) + events.len() as u64;
        json!({
            "active":true, "network":self.network, "tab_id":self.tab_id,
            "events":events, "next_after":next, "has_more":next < self.sequence,
            "dropped":retired.saturating_sub(after), "timed_out":waited && events.is_empty(),
            "tabs_truncated":truncated || self.tabs_truncated, "network_partial":self.network_partial,
        })
    }

    fn record_page(&mut self, cdp_id: &str, info: &Value, fallback: Option<String>) {
        let current = self
            .salt
            .hash_one((info["url"].as_str(), info["title"].as_str()));
        let (tab, kind) = if let Some(page) = self.pages.get_mut(cdp_id) {
            // Discovery sends an initial targetCreated for each existing
            // page. Attaching and detaching sessions can also generate
            // targetInfoChanged packets without a title or URL change.
            if page
                .signature
                .replace(current)
                .is_none_or(|old| old == current)
            {
                return;
            }
            (page.id.clone(), "tab_changed")
        } else {
            if self.tab_id.is_some() {
                return;
            }
            if self.pages.len() == TAB_LIMIT {
                self.tabs_truncated = true;
                return;
            }
            let known = fallback.is_some();
            let id = fallback.unwrap_or_else(|| {
                format!(
                    "{}-tab-e{:016x}",
                    self.target,
                    self.salt.hash_one((cdp_id, self.sequence))
                )
            });
            let mut page = Page::new(id.clone());
            if !known {
                page.signature = Some(current);
            }
            self.pages.insert(cdp_id.into(), page);
            (id, "tab_opened")
        };
        let mut details = json!({});
        if let Some(origin) = origin(&info["url"]) {
            details["origin"] = json!(origin);
        }
        self.push(&tab, kind, details);
    }

    fn forget_session(&mut self, session: &str) {
        self.requests.retain(|(id, _), _| id != session);
        for page in self.pages.values_mut() {
            if page.session.as_deref() == Some(session) {
                page.session = None;
            }
        }
    }

    pub(super) fn record(&mut self, packet: &Value) {
        let Some(kind) = packet["method"].as_str() else {
            return;
        };
        let data = &packet["params"];
        if let Some(session) = packet["sessionId"].as_str() {
            if self.network
                && matches!(
                    kind,
                    "Network.requestWillBeSent"
                        | "Network.responseReceived"
                        | "Network.loadingFailed"
                        | "Network.loadingFinished"
                )
            {
                self.record_network(session, kind, data);
            }
            return;
        }
        match kind {
            "Target.targetCreated" | "Target.targetInfoChanged" => {
                let info = &data["targetInfo"];
                if info["type"] == "page" && info["subtype"].as_str().unwrap_or("").is_empty() {
                    if let Some(id) = identifier(&info["targetId"]) {
                        self.record_page(id, info, None);
                    }
                }
            }
            "Target.targetDestroyed" => {
                if let Some(page) =
                    identifier(&data["targetId"]).and_then(|id| self.pages.remove(id))
                {
                    if let Some(session) = page.session {
                        self.forget_session(&session);
                    }
                    self.push(&page.id, "tab_closed", json!({}));
                }
            }
            "Target.detachedFromTarget" => {
                if let Some(session) = identifier(&data["sessionId"]) {
                    self.forget_session(session);
                }
            }
            _ => {}
        }
    }

    fn response(&mut self, tab: &str, request: u64, response: &Value) {
        let mut details = json!({"request_id":format!("request-{request}")});
        if let Some(code) = response["status"]
            .as_u64()
            .filter(|n| (100..=599).contains(n))
        {
            details["status"] = json!(code);
        }
        // Prefetch and service-worker caches are distinct from disk cache.
        if let Some(cached) = response["fromDiskCache"].as_bool() {
            details["from_disk_cache"] = json!(cached);
        }
        self.push(tab, "response", details);
    }

    fn record_network(&mut self, session: &str, kind: &str, data: &Value) {
        let Some(page) = self
            .pages
            .values()
            .find(|p| p.session.as_deref() == Some(session))
        else {
            return;
        };
        let Some(id) = identifier(&data["requestId"]) else {
            return;
        };
        let tab = page.id.clone();
        let key = (session.to_owned(), id.to_owned());
        if kind == "Network.requestWillBeSent" {
            if let Some(old) = self.requests.remove(&key) {
                if data["redirectResponse"].is_object() {
                    self.response(&tab, old.id, &data["redirectResponse"]);
                    // A redirect lacks a loadingFinished packet. The next
                    // request's timestamp is not the first one's end time.
                    self.push(
                        &tab,
                        "finished",
                        json!({"request_id":format!("request-{}",old.id)}),
                    );
                }
            }
            let request = &data["request"];
            let Some(origin) = origin(&request["url"]) else {
                return;
            };
            if self.requests.len() >= MAX_IN_FLIGHT {
                self.network_partial = true;
                return;
            }
            let n = self.sequence + 1;
            self.requests.insert(
                key,
                Pending {
                    id: n,
                    started: nonnegative(&data["timestamp"]),
                },
            );
            self.push(&tab, "request", json!({"request_id":format!("request-{n}"),
                "origin":origin, "method":method(&request["method"]), "resource_type":resource_type(&data["type"])}));
        } else if kind == "Network.responseReceived" {
            if let Some(pending) = self.requests.get(&key) {
                self.response(&tab, pending.id, &data["response"]);
            }
        } else if let Some(pending) = self.requests.remove(&key) {
            let mut details = json!({"request_id":format!("request-{}", pending.id)});
            if let Some(ms) = pending.duration_ms(&data["timestamp"]) {
                details["duration_ms"] = json!(ms);
            }
            let outcome = if kind == "Network.loadingFinished" {
                if let Some(length) =
                    nonnegative(&data["encodedDataLength"]).filter(|n| n.fract() == 0.0)
                {
                    details["encoded_bytes"] = json!(length as u64);
                }
                "finished"
            } else {
                "failed"
            };
            self.push(&tab, outcome, details);
        }
    }
}

impl Transport {
    fn journal(&self) -> Result<&Journal> {
        self.connection
            .as_ref()
            .and_then(|conn| conn.events.as_ref())
            .ok_or_else(inactive)
    }

    fn journal_mut(&mut self) -> Result<&mut Journal> {
        self.connection
            .as_mut()
            .and_then(|conn| conn.events.as_mut())
            .ok_or_else(inactive)
    }

    pub(crate) fn event_tab(&mut self, cdp_id: &str, fallback: String) -> String {
        let Some(journal) = self
            .connection
            .as_mut()
            .and_then(|conn| conn.events.as_mut())
        else {
            return fallback;
        };
        if let Some(page) = journal.pages.get(cdp_id) {
            return page.id.clone();
        }
        journal.record_page(cdp_id, &Value::Null, Some(fallback.clone()));
        fallback
    }

    pub(crate) fn observe_tab(&mut self, cdp_id: &str, info: &Value) {
        // Chromium need not send targetInfoChanged for a title-only change.
        // Reconcile getTargets with the same signature used by discovery.
        if let Some(journal) = self
            .connection
            .as_mut()
            .and_then(|conn| conn.events.as_mut())
        {
            if journal.pages.contains_key(cdp_id) {
                journal.record_page(cdp_id, info, None);
            }
        }
    }

    pub(crate) fn has_events(&self, after: u64) -> Result<bool> {
        let sequence = self.journal()?.sequence;
        if after > sequence {
            return Err(invalid("Use next_after from this event subscription"));
        }
        Ok(after < sequence)
    }

    pub(crate) fn read_events(
        &self,
        after: u64,
        limit: usize,
        waited: bool,
        truncated: bool,
    ) -> Result<Value> {
        Ok(self.journal()?.read(after, limit, waited, truncated))
    }

    pub(crate) fn start_events<'a>(
        &mut self,
        target: &str,
        tab_id: Option<&str>,
        network: bool,
        pages: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> Result<()> {
        if self
            .connection
            .as_ref()
            .is_some_and(|conn| conn.events.is_some())
        {
            return Err(Error::new(
                "BROWSER_EVENTS_ACTIVE",
                "Stop the current subscription before starting another",
            ));
        }
        let mut journal = Journal::new(target, tab_id, network);
        for (cdp, public) in pages {
            if tab_id.is_none_or(|selected| public == selected) {
                journal
                    .pages
                    .insert(cdp.to_owned(), Page::new(public.to_owned()));
            }
        }
        self.connection.as_mut().ok_or_else(inactive)?.events = Some(journal);
        let result = self
            .call(None, "Target.setDiscoverTargets", json!({"discover":true}))
            .and_then(|_| self.sync_network());
        if result.is_err() {
            let _ = self.stop_events();
        }
        result
    }

    pub(crate) fn stop_events(&mut self) -> Result<()> {
        let journal = self
            .connection
            .as_mut()
            .and_then(|conn| conn.events.take())
            .ok_or_else(inactive)?;
        let result = self.call(None, "Target.setDiscoverTargets", json!({"discover":false}));
        for session in journal.pages.into_values().filter_map(|p| p.session) {
            self.detach_monitor(&session)?;
        }
        result.map(|_| ())
    }

    fn detach_monitor(&mut self, session: &str) -> Result<()> {
        // A closing page can already have detached its monitor.
        match self.call(
            None,
            "Target.detachFromTarget",
            json!({"sessionId":session}),
        ) {
            Err(e) if e.code != "BROWSER_CDP_ERROR" => Err(e),
            _ => Ok(()),
        }
    }

    // Dedicated Network sessions avoid changing Page/dialog handling on
    // previously unattached tabs. Never pause a popup to wait for attachment.
    pub(crate) fn sync_network(&mut self) -> Result<()> {
        let Some(journal) = self
            .connection
            .as_ref()
            .and_then(|c| c.events.as_ref())
            .filter(|j| j.network)
        else {
            return Ok(());
        };
        let pending: Vec<_> = journal
            .pages
            .iter()
            .filter(|(_, p)| p.session.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        for target in pending {
            let reply = match self.call(
                None,
                "Target.attachToTarget",
                json!({"targetId":target,"flatten":true}),
            ) {
                Err(e) if e.code == "BROWSER_CDP_ERROR" => {
                    self.journal_mut()?.network_partial = true;
                    continue;
                }
                result => result?,
            };
            let session = identifier(&reply["sessionId"]).ok_or_else(super::invalid_response)?;
            let Some(page) = self.journal_mut()?.pages.get_mut(&target) else {
                self.detach_monitor(session)?;
                continue;
            };
            page.session = Some(session.into());
            if let Err(e) = self.call(
                Some(session),
                "Network.enable",
                json!({"maxPostDataSize":0}),
            ) {
                if e.code != "BROWSER_CDP_ERROR" {
                    return Err(e);
                }
                let journal = self.journal_mut()?;
                journal.network_partial = true;
                journal.forget_session(session);
                self.detach_monitor(session)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discovery(target: &str, path: &str) -> Value {
        json!({"method":"Target.targetCreated","params":{"targetInfo":{
            "type":"page","targetId":target,"url":format!("https://user:private@site.test:8020/{path}?private#private"),
            "title":"private"
        }}})
    }

    fn request(session: &str, id: &str) -> Value {
        json!({"method":"Network.requestWillBeSent","sessionId":session,"params":{
            "requestId":id,"type":"Fetch","request":{"url":"https://user:private@site.test/private?token=private#private",
            "method":"POST","postData":"private","headers":{"Cookie":"private"}}
        }})
    }

    fn tracking() -> Journal {
        let mut log = Journal::new("browser", None, true);
        for tab in ["first", "second"] {
            let mut page = Page::new(tab.into());
            page.session = Some(format!("private-{tab}"));
            log.pages.insert(format!("target-{tab}"), page);
        }
        log
    }

    #[test]
    fn discovery_excludes_existing_pages_other_targets_and_attachment_changes() {
        let mut log = Journal::new("browser", Some("one"), false);
        log.pages.insert("existing".into(), Page::new("one".into()));
        let mut baseline = discovery("existing", "private");
        log.record(&baseline);
        baseline["method"] = json!("Target.targetInfoChanged");
        baseline["params"]["targetInfo"]["attached"] = json!(true);
        log.record(&baseline);
        log.record(&discovery("another", "private"));
        log.record(&request("private", "private"));
        assert!(log.queue.is_empty());
        baseline["params"]["targetInfo"]["title"] = json!("changed private");
        log.record(&baseline);
        log.record(&baseline);
        log.record(&json!({"method":"Target.targetDestroyed","params":{"targetId":"existing"}}));
        assert_eq!(
            log.read(0, 5, false, false)["events"],
            json!([
                {"seq":1,"tab_id":"one","kind":"tab_changed","origin":"https://site.test:8020"},
                {"seq":2,"tab_id":"one","kind":"tab_closed"},
            ])
        );
        assert!(log.pages.is_empty());
    }

    #[test]
    fn short_lived_pages_get_consistent_ids_and_unsupported_types_never_register() {
        let mut log = Journal::new("browser", None, false);
        let mut page = discovery("private", "private");
        page["params"]["targetInfo"]["type"] = json!("iframe");
        log.record(&page);
        page["params"]["targetInfo"]["type"] = json!("page");
        page["params"]["targetInfo"]["subtype"] = json!("prerender");
        log.record(&page);
        assert!(log.pages.is_empty());
        log.record(&discovery("private", "private"));
        let public = log.pages["private"].id.clone();
        log.record(&json!({"method":"Target.targetDestroyed","params":{"targetId":"private"}}));
        let result = log.read(0, 5, false, false);
        assert!(!result.to_string().contains("private"));
        assert_eq!(
            result["events"],
            json!([
                {"seq":1,"tab_id":public,"kind":"tab_opened","origin":"https://site.test:8020"},
                {"seq":2,"tab_id":public,"kind":"tab_closed"},
            ])
        );
    }

    #[test]
    fn journal_is_bounded_and_pagination_is_repeatable_even_after_loss() {
        let mut log = Journal::new("browser", None, false);
        for _ in 0..CAPACITY + 17 {
            log.push("tab", "tab_changed", json!({}));
        }
        assert_eq!(log.queue.len(), CAPACITY);
        let first = log.read(5, 3, false, false);
        assert_eq!(first["dropped"], 12);
        assert_eq!(first["has_more"], true);
        assert_eq!(first["next_after"], 20);
        assert_eq!(first, log.read(5, 3, false, false));
        let next = log.read(20, 1, false, false);
        assert_eq!(next["dropped"], 0);
        assert_eq!(next["events"][0]["seq"], 21);
        let last = log.read(log.sequence, 10, true, false);
        assert_eq!(last["has_more"], false);
        assert_eq!(last["timed_out"], true);
        assert_eq!(last["events"], json!([]));
    }

    #[test]
    fn requests_correlate_only_within_the_monitor_session_and_scrub_private_data() {
        let mut log = tracking();
        log.record(&request("unknown", "private"));
        for url in [
            "file:///private",
            "data:text/plain,private",
            "chrome://settings",
            "blob:https://site.test/private",
        ] {
            let mut data = request("private-first", "private");
            data["params"]["request"]["url"] = json!(url);
            log.record(&data);
        }
        assert!(log.queue.is_empty());
        log.record(&request("private-first", "private"));
        let mut other = request("private-second", "private");
        other["params"]["request"]["method"] = json!("private");
        other["params"]["type"] = json!("private");
        log.record(&other);
        log.record(
            &json!({"method":"Network.loadingFailed","sessionId":"private-second",
            "params":{"requestId":"private","errorText":"private"}}),
        );
        log.record(&json!({"method":"Network.responseReceived","sessionId":"private-first",
            "params":{"requestId":"private","response":{"status":204,"headers":{"Set-Cookie":"private"}}}}));
        log.record(&json!({"method":"Network.loadingFinished","sessionId":"private-first","params":{"requestId":"private"}}));
        assert!(log.requests.is_empty());
        let result = log.read(0, 10, false, false);
        assert!(!result.to_string().contains("private"));
        assert_eq!(
            result["events"],
            json!([
                {"seq":1,"tab_id":"first","kind":"request","origin":"https://site.test","method":"POST","resource_type":"Fetch","request_id":"request-1"},
                {"seq":2,"tab_id":"second","kind":"request","origin":"https://site.test","method":"OTHER","resource_type":"Other","request_id":"request-2"},
                {"seq":3,"tab_id":"second","kind":"failed","request_id":"request-2"},
                {"seq":4,"tab_id":"first","kind":"response","status":204,"request_id":"request-1"},
                {"seq":5,"tab_id":"first","kind":"finished","request_id":"request-1"}
            ])
        );
    }

    #[test]
    fn metrics_use_each_sessions_monotonic_times_and_only_explicit_cache_flags() {
        let mut log = tracking();
        for (session, ts) in [("private-first", 1.0), ("private-second", 5.0)] {
            let mut event = request(session, "same");
            event["params"]["timestamp"] = json!(ts);
            log.record(&event);
        }
        log.record(&json!({"method":"Network.responseReceived","sessionId":"private-first",
            "params":{"requestId":"same","response":{"status":200,"fromDiskCache":true,"encodedDataLength":1234}}}));
        log.record(&json!({"method":"Network.responseReceived","sessionId":"private-second",
            "params":{"requestId":"same","response":{"status":200,"fromDiskCache":false,"fromPrefetchCache":true}}}));
        log.record(&json!({"method":"Network.loadingFailed","sessionId":"private-second",
            "params":{"requestId":"same","timestamp":5.0016,"encodedDataLength":99,"errorText":"private"}}));
        log.record(
            &json!({"method":"Network.loadingFinished","sessionId":"private-first",
            "params":{"requestId":"same","timestamp":1.1254,"encodedDataLength":42.0}}),
        );
        let events = log.read(2, 5, false, false);
        assert_eq!(
            events["events"],
            json!([
                {"seq":3,"tab_id":"first","kind":"response","status":200,"from_disk_cache":true,"request_id":"request-1"},
                {"seq":4,"tab_id":"second","kind":"response","status":200,"from_disk_cache":false,"request_id":"request-2"},
                {"seq":5,"tab_id":"second","kind":"failed","duration_ms":2,"request_id":"request-2"},
                {"seq":6,"tab_id":"first","kind":"finished","duration_ms":125,"encoded_bytes":42,"request_id":"request-1"}
            ])
        );
    }

    #[test]
    fn malformed_missing_or_unsafe_metrics_remain_absent() {
        for (start, end, length) in [
            (json!(-1), json!(1), json!(-1)),
            (json!(1), json!(0.9999), json!(2.25)),
            (json!(1), json!(1.0e13), json!(9_007_199_254_740_992_u64)),
            (json!(null), json!(1), json!("private")),
            (json!(0), json!("private"), json!(null)),
        ] {
            let mut log = tracking();
            let mut event = request("private-first", "same");
            event["params"]["timestamp"] = start;
            log.record(&event);
            log.record(&json!({"method":"Network.responseReceived","sessionId":"private-first",
                "params":{"requestId":"same","response":{"fromDiskCache":"private","fromPrefetchCache":true}}}));
            log.record(
                &json!({"method":"Network.loadingFinished","sessionId":"private-first",
                "params":{"requestId":"same","timestamp":end,"encodedDataLength":length}}),
            );
            assert_eq!(
                log.read(1, 3, false, false)["events"],
                json!([
                    {"seq":2,"tab_id":"first","kind":"response","request_id":"request-1"},
                    {"seq":3,"tab_id":"first","kind":"finished","request_id":"request-1"}
                ])
            );
        }
    }

    #[test]
    fn redirects_do_not_conflate_exchanges_and_detach_clears_pending_state() {
        let mut log = tracking();
        let mut event = request("private-first", "private");
        log.record(&event);
        event["params"]["redirectResponse"] =
            json!({"status":302,"headers":{"Location":"private"}});
        log.record(&event);
        log.record(
            &json!({"method":"Target.detachedFromTarget","params":{"sessionId":"private-first"}}),
        );
        log.record(&event);
        assert!(log.requests.is_empty());
        let batch = log.read(0, 10, false, false);
        let records = batch["events"].as_array().unwrap();
        assert_eq!(records.len(), 4);
        assert_eq!(records[1]["status"], 302);
        assert_eq!(records[2]["kind"], "finished");
        assert_eq!(records[2]["request_id"], records[0]["request_id"]);
        assert_ne!(records[3]["request_id"], records[0]["request_id"]);
        assert!(!batch.to_string().contains("private"));
    }

    #[test]
    fn concurrent_coverage_limits_are_reported_separately_from_queue_loss() {
        let mut log = tracking();
        for i in 0..TAB_LIMIT {
            log.record(&discovery(&format!("target-{i}"), "private"));
        }
        assert_eq!(log.pages.len(), TAB_LIMIT);
        assert!(log.tabs_truncated);
        for i in 0..=MAX_IN_FLIGHT {
            log.record(&request("private-first", &i.to_string()));
        }
        assert_eq!(log.requests.len(), MAX_IN_FLIGHT);
        assert!(log.network_partial);
        let batch = log.read(log.sequence, 10, false, false);
        assert_eq!(batch["network_partial"], true);
        assert_eq!(batch["tabs_truncated"], true);
        assert_eq!(batch["dropped"], 0);
    }
}

use crate::{Error, Result};
use serde::Deserialize;
use url::Url;

pub const MAX_TEXT_BYTES: usize = 16 * 1024;
pub(crate) const MAX_PROMPT_BYTES: usize = 4096;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TypeMode {
    #[default]
    InsertText,
    Keystrokes,
}

pub const PRESS_KEYS: &[&str] = &[
    "Enter",
    "Tab",
    "Shift+Tab",
    "Escape",
    "Backspace",
    "Delete",
    "ArrowUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
    "Home",
    "End",
    "Space",
];

// Empty struct variants keep deny_unknown_fields effective for every mode.
// Unit variants would silently accept extra endpoint or path arguments.
#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserProfile {
    IsolatedNew {},
    IsolatedNamed { name: String },
    Existing {},
}

impl Default for BrowserProfile {
    fn default() -> Self {
        Self::IsolatedNew {}
    }
}

pub(crate) fn valid_profile_name(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DialogAction {
    Inspect,
    Accept,
    Dismiss,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    BrowserPrepare {
        allow_launch: bool,
        headless: Option<bool>,
        #[serde(default)]
        profile: BrowserProfile,
    },
    BrowserEvents {
        target_id: String,
        action: String,
        tab_id: Option<String>,
        network: Option<bool>,
        after: Option<u64>,
        limit: Option<usize>,
        wait_ms: Option<u32>,
    },
    BrowserReconnect {
        target_id: String,
    },
    GetBrowserState {
        target_id: String,
        tab_id: Option<String>,
        query: Option<String>,
        scope_ref: Option<String>,
        continuation: Option<String>,
        wait_ms: Option<u32>,
        max_elements: Option<usize>,
        include_screenshot: Option<bool>,
    },
    BrowserNavigate {
        target_id: String,
        tab_id: String,
        url: String,
    },
    BrowserClick {
        target_id: String,
        tab_id: String,
        wait_ms: Option<u32>,
        #[serde(rename = "ref")]
        reference: String,
    },
    BrowserType {
        target_id: String,
        tab_id: String,
        wait_ms: Option<u32>,
        #[serde(rename = "ref")]
        reference: String,
        text: String,
        #[serde(default)]
        replace: bool,
        #[serde(default)]
        mode: TypeMode,
    },
    BrowserPressKey {
        target_id: String,
        tab_id: String,
        wait_ms: Option<u32>,
        #[serde(rename = "ref")]
        reference: String,
        key: String,
    },
    BrowserPointer {
        target_id: String,
        tab_id: String,
        wait_ms: Option<u32>,
        #[serde(rename = "ref")]
        reference: String,
        kind: String,
        destination_ref: Option<String>,
        delta_x: Option<i32>,
        delta_y: Option<i32>,
    },
    BrowserSetInputFiles {
        target_id: String,
        tab_id: String,
        #[serde(rename = "ref")]
        reference: String,
        files: Vec<String>,
    },
    BrowserDropFiles {
        target_id: String,
        tab_id: String,
        #[serde(rename = "ref")]
        reference: String,
        files: Vec<String>,
    },
    BrowserDownload {
        target_id: String,
        tab_id: String,
        #[serde(rename = "ref")]
        reference: String,
        destination_root: String,
    },
    BrowserDialog {
        target_id: String,
        tab_id: String,
        action: DialogAction,
        dialog_id: Option<String>,
        prompt_text: Option<String>,
    },
    BrowserTab {
        target_id: String,
        action: String,
        tab_id: Option<String>,
    },
    BrowserClose {
        target_id: String,
    },
}

pub(crate) fn invalid(message: &str) -> Error {
    Error::new("INVALID_ARGUMENTS", message)
}

pub(crate) fn check(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
    {
        return Err(invalid(
            "Use the original non-empty identifiers returned by this session",
        ));
    }
    Ok(())
}

impl Request {
    pub(crate) fn target(&self) -> Option<&str> {
        match self {
            Self::BrowserPrepare { .. } => None,
            Self::GetBrowserState { target_id, .. }
            | Self::BrowserEvents { target_id, .. }
            | Self::BrowserReconnect { target_id }
            | Self::BrowserPressKey { target_id, .. }
            | Self::BrowserNavigate { target_id, .. }
            | Self::BrowserClick { target_id, .. }
            | Self::BrowserType { target_id, .. }
            | Self::BrowserPointer { target_id, .. }
            | Self::BrowserSetInputFiles { target_id, .. }
            | Self::BrowserDropFiles { target_id, .. }
            | Self::BrowserDownload { target_id, .. }
            | Self::BrowserDialog { target_id, .. }
            | Self::BrowserTab { target_id, .. }
            | Self::BrowserClose { target_id } => Some(target_id),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(target) = self.target() {
            check(target)?;
        }
        match self {
            Self::GetBrowserState {
                tab_id: Some(id), ..
            }
            | Self::BrowserEvents {
                tab_id: Some(id), ..
            }
            | Self::BrowserTab {
                tab_id: Some(id), ..
            }
            | Self::BrowserNavigate { tab_id: id, .. }
            | Self::BrowserDialog { tab_id: id, .. } => check(id)?,
            Self::BrowserClick {
                tab_id, reference, ..
            }
            | Self::BrowserType {
                tab_id, reference, ..
            }
            | Self::BrowserPressKey {
                tab_id, reference, ..
            }
            | Self::BrowserPointer {
                tab_id, reference, ..
            }
            | Self::BrowserSetInputFiles {
                tab_id, reference, ..
            }
            | Self::BrowserDropFiles {
                tab_id, reference, ..
            }
            | Self::BrowserDownload {
                tab_id, reference, ..
            } => {
                check(tab_id)?;
                check(reference)?;
            }
            _ => {}
        }
        match self {
            Self::BrowserClick { wait_ms, .. }
            | Self::BrowserType { wait_ms, .. }
            | Self::BrowserPointer { wait_ms, .. }
            | Self::BrowserPressKey { wait_ms, .. }
                if wait_ms.is_some_and(|n| n > 10_000) =>
            {
                Err(invalid("wait_ms must be 0..10000"))
            }
            Self::BrowserEvents {
                action,
                tab_id,
                network,
                after,
                limit,
                wait_ms,
                ..
            } => {
                let options = network.is_some() || tab_id.is_some();
                let cursor = after.is_some() || limit.is_some() || wait_ms.is_some();
                match action.as_str() {
                    "start" if !cursor => Ok(()),
                    "stop" if !options && !cursor => Ok(()),
                    "read" if !options
                        && matches!(limit, None | Some(1..=256))
                        && wait_ms.unwrap_or_default() <= 10_000
                        && after.unwrap_or_default() <= 9_007_199_254_740_991 => Ok(()),
                    _ => Err(invalid("Use start with optional tab_id and network, read with optional after, limit (1..256) and wait_ms (0..10000), or stop without options.")),
                }
            }
            Self::BrowserPrepare {
                allow_launch,
                profile,
                headless,
            } => {
                if !allow_launch && headless.is_some() {
                    return Err(invalid("An existing instance cannot change headless mode"));
                }
                if *allow_launch == matches!(profile, BrowserProfile::Existing {}) {
                    return Err(invalid(
                        "Set allow_launch=false for existing and true for isolated profiles",
                    ));
                }
                if let BrowserProfile::IsolatedNamed { name } = profile {
                    if !valid_profile_name(name) {
                        return Err(invalid("Use a profile name of 1..48 ASCII letters, digits, hyphens or underscores, starting with a letter or digit"));
                    }
                }
                Ok(())
            }
            Self::BrowserSetInputFiles { files, .. } | Self::BrowserDropFiles { files, .. } => {
                if !(1..=32).contains(&files.len())
                    || !files.iter().all(|p| crate::files::valid_path(p))
                {
                    return Err(invalid("Specify 1..32 absolute paths to regular files"));
                }
                Ok(())
            }
            Self::BrowserDownload {
                destination_root, ..
            } if !crate::files::valid_path(destination_root) => {
                Err(invalid("Specify an absolute destination directory"))
            }
            Self::GetBrowserState {
                tab_id,
                query,
                scope_ref,
                continuation,
                wait_ms,
                max_elements,
                include_screenshot,
                ..
            } => {
                if tab_id.is_none()
                    && (query.is_some()
                        || max_elements.is_some()
                        || include_screenshot.is_some()
                        || scope_ref.is_some()
                        || continuation.is_some())
                {
                    return Err(invalid("Select a tab_id before requesting a page snapshot"));
                }
                if let Some(scope) = scope_ref {
                    check(scope)?;
                    if wait_ms.is_some() {
                        return Err(invalid(
                            "A scope_ref selects the latest snapshot and cannot be polled",
                        ));
                    }
                }
                if let Some(cursor) = continuation {
                    check(cursor)?;
                    if scope_ref.is_some()
                        || query.is_some()
                        || max_elements.is_some()
                        || wait_ms.is_some()
                    {
                        return Err(invalid(
                            "A continuation already specifies its scope, query and limit",
                        ));
                    }
                }
                if wait_ms.is_some_and(|duration| query.is_none() || duration > 10_000) {
                    return Err(invalid("wait_ms requires a query and must be 0..10000"));
                }
                if !matches!(max_elements, None | Some(1..=256)) {
                    return Err(invalid("max_elements must be 1..256"));
                }
                if query
                    .as_ref()
                    .is_some_and(|q| q.trim().is_empty() || q.chars().count() > 256)
                {
                    return Err(invalid("query requires 1..256 non-blank characters"));
                }
                Ok(())
            }
            Self::BrowserNavigate { url, .. } => parse_url(url).map(|_| ()),
            Self::BrowserDialog {
                action,
                dialog_id,
                prompt_text,
                ..
            } => {
                if prompt_text
                    .as_ref()
                    .is_some_and(|text| text.len() > MAX_PROMPT_BYTES)
                {
                    return Err(invalid("prompt_text must be at most 4096 UTF-8 bytes"));
                }
                match (action, dialog_id, prompt_text) {
                    (DialogAction::Inspect, None, None) => Ok(()),
                    (DialogAction::Accept, Some(id), _)
                    | (DialogAction::Dismiss, Some(id), None) => check(id),
                    _ => Err(invalid("Inspect without dialog_id, then accept or dismiss the returned dialog_id. Only accept can include prompt_text.")),
                }
            }
            Self::BrowserTab { action, tab_id, .. } => match (action.as_str(), tab_id) {
                ("new", None) | ("close", Some(_)) => Ok(()),
                _ => Err(invalid("Specify new without tab_id or close with tab_id")),
            },
            Self::BrowserPointer {
                reference,
                kind,
                destination_ref,
                delta_x,
                delta_y,
                ..
            } => {
                let deltas = (delta_x.unwrap_or(0), delta_y.unwrap_or(0));
                match (kind.as_str(), destination_ref) {
                    ("drag", Some(dest)) if delta_x.is_none() && delta_y.is_none() && dest != reference => check(dest),
                    ("drag", _) | (_, Some(_)) => Err(invalid(
                        "Only drag accepts a distinct destination_ref. Omit scroll deltas for a drag.",
                    )),
                    ("scroll", None) if deltas != (0, 0)
                        && deltas.0.unsigned_abs() <= 10000
                        && deltas.1.unsigned_abs() <= 10000 => Ok(()),
                    ("hover" | "double_click" | "right_click", None) if deltas == (0, 0) => Ok(()),
                    _ => Err(invalid("Use hover, double_click, right_click, drag, or scroll with a nonzero delta of at most 10000 CSS pixels per axis")),
                }
            }
            Self::BrowserPressKey { key, .. } if !PRESS_KEYS.contains(&key.as_str()) => {
                Err(invalid("Use one of the supported browser keys"))
            }
            Self::BrowserType {
                text,
                mode: TypeMode::Keystrokes,
                ..
            } if text.len() > 256 || !text.bytes().all(|b| (0x20..=0x7e).contains(&b)) => Err(
                invalid("keystrokes requires 1..256 printable ASCII characters"),
            ),
            Self::BrowserType { text, .. } if text.is_empty() || text.len() > MAX_TEXT_BYTES => {
                Err(invalid("text must contain 1..16384 UTF-8 bytes"))
            }
            _ => Ok(()),
        }
    }
}

pub(crate) fn parse_url(raw: &str) -> Result<Url> {
    let denied = || {
        Error::new(
            "BROWSER_URL_DENIED",
            "Use an absolute HTTP or HTTPS URL without embedded credentials",
        )
    };
    if raw.len() > 8192 || raw.contains(['\\', '\n', '\r', '\t']) || raw.trim() != raw {
        return Err(denied());
    }
    let url = Url::parse(raw).map_err(|_| denied())?;
    if !matches!(url.scheme(), "https" | "http")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || !raw
            .split_once(':')
            .is_some_and(|(_, rest)| rest.starts_with("//"))
    {
        return Err(denied());
    }
    Ok(url)
}

pub(crate) fn safe_url(raw: &str) -> String {
    if raw == "about:blank" {
        return raw.to_owned();
    }
    let Ok(mut url) = parse_url(raw) else {
        return String::new();
    };
    // Tab discovery never returns URL query strings, fragments or credentials.
    url.set_query(None);
    url.set_fragment(None);
    url.as_str().chars().take(512).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_options_are_specific_to_the_action() {
        for (mut args, valid) in [
            (json!({"action":"start","network":true,"tab_id":"t"}), true),
            (json!({"action":"start","after":0}), false),
            (json!({"action":"start","tab_id":""}), false),
            (
                json!({"action":"read","after":0,"wait_ms":10000,"limit":256}),
                true,
            ),
            (
                json!({"action":"read","after":9_007_199_254_740_992u64}),
                false,
            ),
            (json!({"action":"read","limit":0}), false),
            (json!({"action":"read","limit":257}), false),
            (json!({"action":"read","wait_ms":10001}), false),
            (json!({"action":"read","network":false}), false),
            (json!({"action":"stop","wait_ms":0}), false),
            (json!({"action":"stop"}), true),
            (json!({"action":"unknown"}), false),
        ] {
            args["target_id"] = json!("browser");
            let request: Request = serde_json::from_value(json!({"browser_events":args})).unwrap();
            assert_eq!(request.validate().is_ok(), valid, "{args}");
        }
    }

    #[test]
    fn input_waits_are_bounded_independently_of_snapshot_queries() {
        for (tool, mut args) in [
            ("browser_click", json!({})),
            ("browser_type", json!({"text":"sample"})),
            ("browser_press_key", json!({"key":"Space"})),
            ("browser_pointer", json!({"kind":"hover"})),
        ] {
            args["target_id"] = json!("a");
            args["tab_id"] = json!("b");
            args["ref"] = json!("r");
            for n in [0, 1, 10000, 10001] {
                args["wait_ms"] = json!(n);
                let request: Request = serde_json::from_value(json!({(tool):args})).unwrap();
                assert_eq!(request.validate().is_ok(), n <= 10000, "{tool}");
            }
        }
    }

    #[test]
    fn navigation_and_discovery_limit_schemes_and_redact_secrets() {
        for value in [
            "file:///tmp/private",
            "chrome://settings",
            "javascript:alert(1)",
            "data:,x",
            "https:foo",
            "https://user:secret@example.org/",
            "http://example.org/\nother",
            "ws://example.org",
            " about:blank",
        ] {
            assert_eq!(parse_url(value).unwrap_err().code, "BROWSER_URL_DENIED");
            assert_eq!(safe_url(value), "");
        }
        assert_eq!(
            safe_url("https://example.org/page?q=private#token"),
            "https://example.org/page"
        );
        assert_eq!(safe_url("about:blank"), "about:blank");
    }

    #[test]
    fn dialog_actions_require_an_explicit_decision_and_bound_text_bytes() {
        for (args, valid) in [
            (json!({"action":"inspect"}), true),
            (json!({"action":"inspect","dialog_id":"d"}), false),
            (json!({"action":"inspect","prompt_text":""}), false),
            (json!({"action":"dismiss","dialog_id":"d"}), true),
            (
                json!({"action":"dismiss","dialog_id":"d","prompt_text":"x"}),
                false,
            ),
            (json!({"action":"accept"}), false),
            (json!({"action":"accept","dialog_id":""}), false),
            (
                json!({"action":"accept","dialog_id":"d","prompt_text":""}),
                true,
            ),
            (
                json!({"action":"accept","dialog_id":"d","prompt_text":"字".repeat(1365)+"a"}),
                true,
            ),
            (
                json!({"action":"accept","dialog_id":"d","prompt_text":"字".repeat(1366)}),
                false,
            ),
        ] {
            let mut payload = args;
            payload["target_id"] = json!("t");
            payload["tab_id"] = json!("b");
            let request: Request =
                serde_json::from_value(json!({"browser_dialog":payload})).unwrap();
            assert_eq!(request.validate().is_ok(), valid);
        }
    }

    #[test]
    fn drag_accepts_only_two_distinct_references_and_no_scroll() {
        for (kind, dest, dy, valid) in [
            ("drag", Some("d"), None, true),
            ("drag", Some("r"), None, false),
            ("drag", Some(""), None, false),
            ("drag", Some("d"), Some(0), false),
            ("drag", Some("d"), Some(2), false),
            ("drag", None, None, false),
            ("scroll", Some("d"), Some(2), false),
            ("hover", Some("d"), None, false),
        ] {
            let args = json!({"target_id":"t","tab_id":"b","ref":"r",
                "kind":kind,"destination_ref":dest,"delta_y":dy});
            let request: Request = serde_json::from_value(json!({"browser_pointer":args})).unwrap();
            assert_eq!(request.validate().is_ok(), valid);
        }
    }

    #[test]
    fn profile_and_launch_permission_must_agree() {
        for (profile, launch, valid) in [
            (json!({"mode":"isolated_new"}), true, true),
            (
                json!({"mode":"isolated_named","name":"Test_01-a"}),
                true,
                true,
            ),
            (json!({"mode":"existing"}), false, true),
            (json!({"mode":"existing"}), true, false),
            (json!({"mode":"isolated_named","name":"ok"}), false, false),
            (
                json!({"mode":"isolated_named","name":"../bad"}),
                true,
                false,
            ),
            (json!({"mode":"isolated_named","name":"_bad"}), true, false),
            (
                json!({"mode":"isolated_named","name":"x".repeat(49)}),
                true,
                false,
            ),
            (
                json!({"mode":"isolated_named","name":"x".repeat(48)}),
                true,
                true,
            ),
            (
                json!({"mode":"existing","endpoint":"ws://host"}),
                false,
                false,
            ),
            (
                json!({"mode":"isolated_new","name":"unexpected"}),
                true,
                false,
            ),
        ] {
            let input = json!({"browser_prepare":{"allow_launch":launch,"profile":profile}});
            let ok = serde_json::from_value::<Request>(input)
                .is_ok_and(|request| request.validate().is_ok());
            assert_eq!(ok, valid, "{profile}");
        }
    }

    #[test]
    fn file_requests_bound_count_and_require_absolute_paths() {
        let path = std::env::current_dir().unwrap().join("fixture");
        for (files, valid) in [
            (json!([]), false),
            (json!(["relative"]), false),
            (json!([path.join("../escape")]), false),
            (json!(vec![&path; 32]), true),
            (json!(vec![&path; 33]), false),
        ] {
            for method in ["browser_set_input_files", "browser_drop_files"] {
                let request: Request = serde_json::from_value(json!({method:{
                    "target_id":"t","tab_id":"b","ref":"r","files":files
                }}))
                .unwrap();
                assert_eq!(request.validate().is_ok(), valid);
            }
        }
    }

    #[test]
    fn keyboard_contract_keeps_unicode_in_insert_mode_and_rejects_chords() {
        for (mode, text, valid) in [
            ("insert_text", "输入文本".to_owned(), true),
            ("keystrokes", "aA! ".repeat(64), true),
            ("keystrokes", "x".repeat(257), false),
            ("keystrokes", "".to_owned(), false),
            ("keystrokes", "\n".to_owned(), false),
            ("keystrokes", "é".to_owned(), false),
        ] {
            let request: Request = serde_json::from_value(json!({"browser_type":{
                "target_id":"t","tab_id":"b","ref":"r","text":text,"mode":mode
            }}))
            .unwrap();
            assert_eq!(request.validate().is_ok(), valid);
        }
        for (key, valid) in [
            ("Shift+Tab", true),
            ("Enter", true),
            ("Alt+F4", false),
            ("", false),
        ] {
            let request: Request = serde_json::from_value(json!({"browser_press_key":{
                "target_id":"t","tab_id":"b","ref":"r","key":key
            }}))
            .unwrap();
            assert_eq!(request.validate().is_ok(), valid);
        }
    }

    #[test]
    fn cursors_pin_the_query_and_cannot_be_polled() {
        for (args, valid) in [
            (json!({"continuation":"p1"}), false),
            (json!({"scope_ref":"r:s1"}), false),
            (
                json!({"tab_id":"b","continuation":"p1","include_screenshot":true}),
                true,
            ),
            (
                json!({"tab_id":"b","continuation":"p1","max_elements":1}),
                false,
            ),
            (
                json!({"tab_id":"b","continuation":"p1","query":"ok"}),
                false,
            ),
            (
                json!({"tab_id":"b","scope_ref":"r:s1","query":"ok","max_elements":3}),
                true,
            ),
            (
                json!({"tab_id":"b","scope_ref":"r:s1","query":"ok","wait_ms":10}),
                false,
            ),
            (
                json!({"tab_id":"b","scope_ref":"r:s1","continuation":"p"}),
                false,
            ),
            (json!({"tab_id":"b","scope_ref":"#selector"}), false),
        ] {
            let mut args = args;
            args["target_id"] = json!("t");
            let request: Request =
                serde_json::from_value(json!({"get_browser_state":args})).unwrap();
            assert_eq!(request.validate().is_ok(), valid);
        }
    }

    #[test]
    fn validate_before_launch_or_dispatch() {
        for value in [
            json!({"browser_prepare":{"allow_launch":false}}),
            json!({"browser_close":{"target_id":" "}}),
            json!({"browser_click":{"target_id":"t","tab_id":"b","ref":"x".repeat(129)}}),
            json!({"browser_click":{"target_id":"t","tab_id":"","ref":"a"}}),
            json!({"get_browser_state":{"target_id":"t","tab_id":"a","wait_ms":200}}),
            json!({"get_browser_state":{"target_id":"t","tab_id":"a","wait_ms":10001,"query":"OK"}}),
            json!({"browser_tab":{"action":"new","target_id":"t","tab_id":"a"}}),
            json!({"get_browser_state":{"target_id":"t","include_screenshot":true}}),
            json!({"get_browser_state":{"target_id":"t","tab_id":"a","max_elements":257}}),
            json!({"browser_pointer":{"target_id":"t","tab_id":"a","kind":"scroll","ref":"r","delta_y":i32::MIN}}),
            json!({"browser_type":{"target_id":"t","tab_id":"a","ref":"r","text":"a".repeat(16385)}}),
        ] {
            let request: Request = serde_json::from_value(value).unwrap();
            assert_eq!(request.validate().unwrap_err().code, "INVALID_ARGUMENTS");
        }
        assert!(serde_json::from_value::<Request>(
            json!({"browser_prepare":{"allow_launch":true,"executable":"other"}})
        )
        .is_err());
    }
}

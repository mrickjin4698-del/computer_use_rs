//! Chromium enables downloads for a whole browser context. Keep that window
//! short, stage into a fresh private directory, and publish only one verified
//! event sequence. Ignore server-supplied filenames and reported paths.
use super::Transport;
use crate::{
    files::{denied, MAX_DOWNLOAD_BYTES},
    Error, Result,
};
use serde_json::{json, Value};
use std::{
    fs, thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[derive(Default)]
pub(super) struct Downloads(Option<Pending>);

struct Pending {
    frame: String,
    url: String,
    guid: Option<String>,
    completed: Option<u64>,
    failed: bool,
    // A redirect or another tab can start an unintended download during
    // the short browser-wide grant. Cancel those transfers on rejection.
    unexpected: Vec<String>,
}

fn valid_guid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn failed() -> Error {
    Error::unknown(
        "BROWSER_DOWNLOAD_FAILED",
        "The download was not confirmed. Check the tab before continuing.",
    )
}

impl Downloads {
    pub(super) fn event(&mut self, packet: &Value) {
        let Some(pending) = &mut self.0 else {
            return;
        };
        if packet.get("sessionId").is_some() {
            return;
        }
        let p = &packet["params"];
        let guid = p["guid"].as_str().filter(|g| valid_guid(g));
        match packet["method"].as_str() {
            Some("Browser.downloadWillBegin") => {
                if pending.guid.is_some()
                    || guid.is_none()
                    || p["frameId"] != pending.frame
                    || p["url"] != pending.url
                {
                    pending.failed = true;
                    if let Some(id) = guid.filter(|_| pending.unexpected.len() < 8) {
                        pending.unexpected.push(id.to_owned());
                    }
                } else {
                    pending.guid = guid.map(str::to_owned);
                }
            }
            Some("Browser.downloadProgress")
                if guid.is_some() && guid == pending.guid.as_deref() =>
            {
                let received = p["receivedBytes"].as_f64().unwrap_or(-1.0);
                if !(0.0..=MAX_DOWNLOAD_BYTES as f64).contains(&received)
                    || received.fract() != 0.
                    || p["totalBytes"]
                        .as_f64()
                        .is_some_and(|v| v > MAX_DOWNLOAD_BYTES as f64)
                {
                    pending.failed = true;
                }
                match p["state"].as_str() {
                    Some("completed") => pending.completed = Some(received as u64),
                    Some("inProgress") => {}
                    _ => pending.failed = true,
                }
            }
            _ => {}
        }
    }
}

impl Transport {
    /// A managed browser is only usable while its default download policy is
    /// known. Never keep a reconnectable process with an unconfirmed grant.
    pub(super) fn deny_downloads(&mut self) -> Result<()> {
        if !self.owned() {
            return Err(denied());
        }
        let reset = self.call(
            None,
            "Browser.setDownloadBehavior",
            json!({"behavior":"deny","eventsEnabled":false}),
        );
        if let Err(error) = reset {
            self.terminate();
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn download(
        &mut self,
        session: &str,
        url: String,
        dir: TempDir,
        click: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<(String, u64)> {
        if !self.owned() {
            return Err(denied());
        }
        let frame = self.call(Some(session), "Page.getFrameTree", json!({}))?;
        let frame = frame["frameTree"]["frame"]["id"]
            .as_str()
            .ok_or_else(denied)?
            .to_owned();
        let path = dir.path().to_str().ok_or_else(denied)?;
        self.connection.as_mut().ok_or_else(failed)?.downloads.0 = Some(Pending {
            frame,
            url,
            guid: None,
            completed: None,
            failed: false,
            unexpected: Vec::new(),
        });
        // Start tracking before the grant and always restore deny, even if
        // Chromium enabled downloads but the grant acknowledgement was lost.
        let result = self
            .call(
                None,
                "Browser.setDownloadBehavior",
                json!({
                    "behavior":"allowAndName","downloadPath":path,"eventsEnabled":true
                }),
            )
            .and_then(|_| click(self))
            .and_then(|()| self.wait_download(session));
        self.deny_downloads().map_err(|_| failed())?;
        let pending = self
            .connection
            .as_mut()
            .and_then(|c| c.downloads.0.take())
            .ok_or_else(failed)?;
        if pending.unexpected.len() >= 8 {
            self.terminate();
            return Err(failed());
        }
        if result.is_err() || pending.completed.is_none() || pending.failed {
            for guid in pending.guid.iter().chain(&pending.unexpected) {
                let _ = self.call(None, "Browser.cancelDownload", json!({"guid":guid}));
            }
        }
        result?;
        if pending.failed {
            return Err(failed());
        }
        let bytes = pending.completed.ok_or_else(failed)?;
        let guid = pending.guid.ok_or_else(failed)?;
        let source = dir.path().join(&guid);
        let meta = source.symlink_metadata().map_err(|_| failed())?;
        if !meta.is_file() || meta.len() != bytes || bytes > MAX_DOWNLOAD_BYTES {
            return Err(failed());
        }
        let id = format!("download-{guid}.bin");
        // A hard link publishes the finished file atomically without replacing
        // any existing entry. The staging directory is on the same filesystem.
        fs::hard_link(&source, dir.path().parent().ok_or_else(failed)?.join(&id))
            .map_err(|_| failed())?;
        Ok((id, bytes))
    }

    fn wait_download(&mut self, session: &str) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if self.dialog(session).is_some() {
                return Err(Error::unknown(
                    "BROWSER_DIALOG_OPEN",
                    "Inspect browser_dialog before continuing.",
                ));
            }
            let pending = self
                .connection
                .as_ref()
                .and_then(|c| c.downloads.0.as_ref())
                .ok_or_else(failed)?;
            if pending.failed || Instant::now() >= deadline {
                return Err(failed());
            }
            if pending.completed.is_some() {
                return Ok(());
            }
            // Pump the same ordered WebSocket without executing page code.
            thread::sleep(Duration::from_millis(40));
            self.call(None, "Browser.getVersion", json!({}))
                .map_err(|_| failed())?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GUID: &str = "01234567-89ab-cdef-0123-456789abcdef";
    fn pending() -> Downloads {
        Downloads(Some(Pending {
            frame: "frame".into(),
            url: "https://site.test/data".into(),
            guid: None,
            completed: None,
            failed: false,
            unexpected: vec![],
        }))
    }
    fn begin(frame: &str, url: &str, guid: &str) -> Value {
        json!({"method":"Browser.downloadWillBegin","params":{"guid":guid,"frameId":frame,"url":url,"suggestedFilename":"../../ignored"}})
    }
    fn progress(guid: &str, bytes: u64) -> Value {
        json!({"method":"Browser.downloadProgress","params":{"guid":guid,"receivedBytes":bytes,"state":"completed"}})
    }
    #[test]
    fn reject_wrong_frame_url_guid_and_concurrent_events() {
        let first = begin("frame", "https://site.test/data", GUID);
        for wrong in [
            begin("other", "https://site.test/data", GUID),
            begin("frame", "https://site.test/other", GUID),
            begin("frame", "https://site.test/data", "../file"),
        ] {
            let mut d = pending();
            d.event(&wrong);
            assert!(d.0.unwrap().failed);
        }
        let mut d = pending();
        d.event(&first);
        d.event(&first);
        assert!(d.0.unwrap().failed);
    }
    #[test]
    fn bounded_completion_needs_an_exact_guid() {
        let mut d = pending();
        d.event(&begin("frame", "https://site.test/data", GUID));
        d.event(&progress("11234567-89ab-cdef-0123-456789abcdef", 1));
        assert_eq!(d.0.as_ref().unwrap().completed, None);
        d.event(&progress(GUID, 42));
        assert_eq!(d.0.as_ref().unwrap().completed, Some(42));
        d.event(&progress(GUID, MAX_DOWNLOAD_BYTES + 1));
        assert!(d.0.unwrap().failed);
    }
}

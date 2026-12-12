//! One subscription per browser binding. Reading a cursor is repeatable and
//! never consumes action refs or implicitly resumes a previous subscription.
use super::*;

impl Browser {
    pub(super) fn events(
        &mut self,
        action: &str,
        tab_id: Option<String>,
        network: bool,
        after: Option<u64>,
        limit: usize,
        wait_ms: u32,
    ) -> Result<Output> {
        let mut data = match action {
            "start" => {
                if matches!(self.profile, BrowserProfile::Existing {}) {
                    return Err(Error::new(
                        "BROWSER_EVENTS_DENIED",
                        "Event observation requires an isolated browser",
                    ));
                }
                if tab_id
                    .as_ref()
                    .is_some_and(|id| !self.tabs.contains_key(id))
                {
                    return Err(stale_tab());
                }
                self.transport.start_events(
                    &self.id,
                    tab_id.as_deref(),
                    network,
                    self.tabs
                        .iter()
                        .map(|(id, tab)| (tab.cdp_id.as_str(), id.as_str())),
                )?;
                json!({"active":true,"tab_id":tab_id,"network":network,"next_after":0})
            }
            "stop" => {
                self.transport.stop_events()?;
                json!({"active":false})
            }
            "read" => {
                let after = after.unwrap_or(0);
                let deadline = Instant::now() + Duration::from_millis(wait_ms.into());
                while !self.transport.has_events(after)? {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    // A real CDP response acts as a barrier for queued events,
                    // without abandoning an outstanding request on a timeout.
                    thread::sleep(remaining.min(Duration::from_millis(50)));
                    self.refresh()?;
                }
                self.transport
                    .read_events(after, limit, wait_ms > 0, self.tabs_truncated)?
            }
            _ => return Err(invalid("Choose start, read or stop")),
        };
        data["target_id"] = json!(self.id);
        Ok(data.into())
    }
}

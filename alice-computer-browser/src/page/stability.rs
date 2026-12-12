//! Read-only actionability checks. Poll with a monotonic host clock because
//! Chromium can throttle requestAnimationFrame in a background tab.
use super::{resolution, stale, Action, Snapshot};
use crate::{transport::Transport, Error, Result};
use serde_json::{json, Value};
use std::{
    thread,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_millis(20);
const REQUIRED_SAMPLES: u32 = 3;

pub(super) fn unstable() -> Error {
    Error::new(
        "BROWSER_TARGET_UNSTABLE",
        "The control did not remain stable. Take a new snapshot.",
    )
}

enum Sample {
    Blocked,
    Covered,
    Visible(Value),
}

#[derive(Default)]
struct Stability {
    previous: Option<Value>,
    consecutive: u32,
}

impl Stability {
    fn observe(&mut self, sample: Sample) -> bool {
        let Sample::Visible(geometry) = sample else {
            *self = Self::default();
            return false;
        };
        if self.previous.as_ref() == Some(&geometry) {
            self.consecutive += 1;
        } else {
            self.previous = Some(geometry);
            self.consecutive = 1;
        }
        self.consecutive >= REQUIRED_SAMPLES
    }
}

impl Snapshot {
    fn sample(&self, cdp: &mut Transport, args: &Value, count: usize) -> Result<Sample> {
        let response = self.call_on_snapshot(
            cdp,
            "function(...args){return this.probe(...args)}",
            args.clone(),
            true,
        )?;
        if response.get("exceptionDetails").is_none() && response["result"]["value"] == "blocked" {
            return Ok(Sample::Blocked);
        }
        let mut value = resolution(response)?["result"]["value"].take();
        let entries = value
            .as_array_mut()
            .filter(|v| v.len() == count)
            .ok_or_else(stale)?;
        for entry in entries {
            // Re-run the embedding document's hit test on each probe. Keep
            // local bounds as well as the final tab-space dispatch point.
            self.translate(cdp, &mut entry["point"])?;
            if !entry["point"]["x"].is_number()
                || !entry["point"]["y"].is_number()
                || !entry["rect"]
                    .as_array()
                    .is_some_and(|r| r.len() == 4 && r.iter().all(Value::is_number))
            {
                return Err(stale());
            }
        }
        Ok(Sample::Visible(value))
    }

    pub(super) fn wait_for_action(
        &self,
        cdp: &mut Transport,
        action: &Action<'_>,
        wait_ms: u32,
    ) -> Result<Value> {
        if wait_ms == 0 {
            return Ok(json!({"attempts":0,"elapsed_ms":0,"stable":false,"timed_out":false}));
        }
        let (source, kind, destination) = match *action {
            Action::Click { reference } => (reference, "click", None),
            Action::Type { reference, .. } => (reference, "type", None),
            Action::PressKey { reference, .. } => (reference, "press_key", None),
            Action::Pointer {
                reference,
                kind,
                destination_ref,
                ..
            } => (reference, kind, destination_ref),
        };
        self.wait_for_targets(cdp, source, kind, destination, wait_ms)
    }

    pub(super) fn wait_for_targets(
        &self,
        cdp: &mut Transport,
        source: &str,
        kind: &str,
        destination: Option<&str>,
        wait_ms: u32,
    ) -> Result<Value> {
        let args = json!([{"value":source},{"value":kind},{"value":destination}]);
        let count = if destination.is_some() { 2 } else { 1 };
        poll(wait_ms, || self.sample(cdp, &args, count))
    }
}

fn poll(wait_ms: u32, mut probe: impl FnMut() -> Result<Sample>) -> Result<Value> {
    let start = Instant::now();
    let deadline = start + Duration::from_millis(wait_ms.into());
    let mut attempts = 0;
    let mut stability = Stability::default();
    loop {
        attempts += 1;
        let sample = match probe() {
            Err(error) if error.code == "BROWSER_TARGET_COVERED" && !error.outcome_unknown => {
                Sample::Covered
            }
            result => result?,
        };
        let (code, reason) = match sample {
            Sample::Blocked => ("BROWSER_ACTION_UNAVAILABLE", "hidden or disabled"),
            Sample::Covered => ("BROWSER_TARGET_COVERED", "obscured or outside the viewport"),
            Sample::Visible(_) => ("BROWSER_TARGET_UNSTABLE", "not confirmed stable"),
        };
        let timeout = || {
            let ms = start.elapsed().as_millis();
            Error::new(code, format!("Control {reason} after {attempts} checks in {ms} ms. No input was sent. Take a new snapshot."))
        };
        let stable = stability.observe(sample);
        let now = Instant::now();
        if now >= deadline {
            return Err(timeout());
        }
        if stable {
            return Ok(
                json!({"attempts":attempts,"elapsed_ms":(now-start).as_millis(),"stable":true,"timed_out":false}),
            );
        }
        thread::sleep((deadline - now).min(INTERVAL));
        if Instant::now() >= deadline {
            return Err(timeout());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_drag_endpoints_and_bounds_must_remain_stable() {
        let mut state = Stability::default();
        let probe = |x, width| {
            Sample::Visible(json!([
                {"point":{"x":10,"y":20},"rect":[0,10,20,20]},
                {"point":{"x":x,"y":20},"rect":[80,10,width,20]}
            ]))
        };
        for (x, w) in [(90, 20), (90, 20), (91, 20), (91, 20), (91, 21), (91, 21)] {
            assert!(!state.observe(probe(x, w)));
        }
        for interruption in [Sample::Covered, Sample::Blocked] {
            assert!(!state.observe(interruption));
            assert!(!state.observe(probe(91, 21)));
            assert!(!state.observe(probe(91, 21)));
        }
        assert!(state.observe(probe(91, 21)));
    }

    #[test]
    fn stale_refs_and_ambiguous_errors_are_never_retried() {
        for error in [stale(), Error::unknown("BROWSER_TARGET_COVERED", "unknown")] {
            let mut errors = Some(error);
            let result = poll(1000, || Err(errors.take().unwrap()));
            assert!(result.is_err());
            assert!(errors.is_none());
        }
    }

    #[test]
    fn a_short_budget_cannot_bypass_stability() {
        let error = poll(1, || Ok(Sample::Visible(json!([1])))).unwrap_err();
        assert_eq!(error.code, "BROWSER_TARGET_UNSTABLE");
        assert!(!error.outcome_unknown);
    }

    #[test]
    fn timed_out_controls_preserve_the_reason_and_confirm_no_dispatch() {
        for (code, blocked) in [
            ("BROWSER_TARGET_COVERED", false),
            ("BROWSER_ACTION_UNAVAILABLE", true),
        ] {
            let error = poll(1, || {
                if blocked {
                    Ok(Sample::Blocked)
                } else {
                    Err(Error::new(code, "covered"))
                }
            })
            .unwrap_err();
            assert_eq!(error.code, code);
            assert!(error.message.contains("No input was sent"));
            assert!(!error.outcome_unknown);
        }
    }
}

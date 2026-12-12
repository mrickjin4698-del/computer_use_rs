//! File drops stay inside one owned Chromium tab. Only staged copies go to
//! CDP. The isolated-world checks receive the reference and phase alone.
use super::{resolution, stale, unsupported, Point, Snapshot};
use crate::{transport::Transport, Error, Result};
use serde_json::json;

impl Snapshot {
    fn drop_point(&self, cdp: &mut Transport, reference: &str, phase: &str) -> Result<Point> {
        let mut reply = resolution(self.call_on_snapshot(
            cdp,
            "function(ref, phase){return this.dropPoint(ref, phase)}",
            json!([{"value":reference}, {"value":phase}]),
            true,
        )?)?;
        serde_json::from_value(reply["result"]["value"].take()).map_err(|_| stale())
    }

    pub(crate) fn drop_files(
        &self,
        cdp: &mut Transport,
        session: &str,
        reference: &str,
        files: &[String],
    ) -> Result<()> {
        if self.frame.is_some() || files.is_empty() {
            return Err(unsupported());
        }
        if self.session != session {
            return Err(stale());
        }
        self.wait_for_targets(cdp, reference, "drop_files", None, 1000)?;
        let point = self.drop_point(cdp, reference, "dragEnter")?;
        let dispatch = |cdp: &mut Transport, phase: &str, files: &[String]| {
            cdp.call(
                Some(session),
                "Input.dispatchDragEvent",
                json!({
                    "type":phase, "x":point.x, "y":point.y,
                    "data":{"items":[], "files":files, "dragOperationsMask":1}
                }),
            )
            .map(|_| ())
        };
        // Even dragenter can change the document. Never retry or fall back
        // after entering the page. Recheck the original node before each phase.
        let result = (|| {
            dispatch(cdp, "dragEnter", files)?;
            for phase in ["dragOver", "drop"] {
                if self.drop_point(cdp, reference, phase)? != point {
                    return Err(stale());
                }
                dispatch(cdp, phase, files)?;
            }
            Ok::<_, Error>(())
        })();
        if let Err(error) = result {
            let cancel = dispatch(cdp, "dragCancel", &[]);
            return Err(Error::unknown(
                if error.code == "BROWSER_DIALOG_OPEN"
                    || cancel.is_err_and(|e| e.code == "BROWSER_DIALOG_OPEN")
                {
                    "BROWSER_DIALOG_OPEN"
                } else {
                    "BROWSER_OUTCOME_UNKNOWN"
                },
                "The page may have handled a drag event. Inspect the tab before continuing.",
            ));
        }
        Ok(())
    }
}

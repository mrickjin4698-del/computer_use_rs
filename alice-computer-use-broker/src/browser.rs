//! Browser-only boundary. Each MCP connection owns one browser lease.
//! The host grants named profiles, endpoint binding and file roots separately.
use crate::ComputerApprovalProfile;
use alice_computer_browser::BrowserSession;
pub use alice_computer_browser::{
    BrowserProfile, DesktopProbe, DesktopTab, DialogAction, Error, Output, Request, PRESS_KEYS,
};
use std::sync::Mutex;

pub struct BrowserBroker {
    profile: ComputerApprovalProfile,
    session: Mutex<BrowserSession>,
}

impl BrowserBroker {
    pub fn new(profile: ComputerApprovalProfile) -> Self {
        Self {
            profile,
            session: Mutex::new(BrowserSession::default()),
        }
    }

    pub fn desktop(
        &self,
        target: &str,
        tab: &str,
        probe: DesktopProbe,
    ) -> Result<DesktopTab, Error> {
        if self.profile != ComputerApprovalProfile::Autonomous {
            return Err(Error::new(
                "APPROVAL_REQUIRED",
                "Desktop integration requires an autonomous session",
            ));
        }
        self.session
            .lock()
            .map_err(|_| Error::new("BROWSER_SESSION_FAILED", "Start a new connection"))?
            .desktop(target, tab, probe)
    }

    pub fn execute(&self, request: Request) -> Result<Output, Error> {
        // Stdio has no approval-resume flow. Do not spawn or mutate a
        // browser under a profile requiring human approval. Always allow
        // closing our own disposable instance.
        if self.profile != ComputerApprovalProfile::Autonomous
            && !matches!(
                request,
                Request::GetBrowserState { .. }
                    | Request::BrowserDialog {
                        action: DialogAction::Inspect,
                        ..
                    }
                    | Request::BrowserClose { .. }
            )
        {
            return Err(Error::new(
                "APPROVAL_REQUIRED",
                "The current approval profile does not allow automatic browser operations",
            ));
        }
        self.session
            .lock()
            .map_err(|_| Error::new("BROWSER_SESSION_FAILED", "Start a new connection"))?
            .execute(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_decisions_require_mutation_access_even_when_dismissing() {
        let broker = BrowserBroker::new(ComputerApprovalProfile::Conservative);
        for action in [
            DialogAction::Inspect,
            DialogAction::Accept,
            DialogAction::Dismiss,
        ] {
            let result = broker.execute(Request::BrowserDialog {
                target_id: "t".into(),
                tab_id: "b".into(),
                action,
                dialog_id: (action != DialogAction::Inspect).then(|| "d".into()),
                prompt_text: None,
            });
            let expected = if action == DialogAction::Inspect {
                "BROWSER_TARGET_STALE"
            } else {
                "APPROVAL_REQUIRED"
            };
            assert_eq!(result.err().unwrap().code, expected);
        }
    }

    #[test]
    fn approval_gate_blocks_launch_navigation_and_input_before_any_connection() {
        let broker = BrowserBroker::new(ComputerApprovalProfile::Conservative);
        for probe in [
            DesktopProbe::Inspect,
            DesktopProbe::Activate,
            DesktopProbe::BeforeInput,
        ] {
            assert_eq!(
                broker.desktop("a", "b", probe).err().unwrap().code,
                "APPROVAL_REQUIRED"
            );
        }
        for request in [
            Request::BrowserEvents {
                target_id: "a".into(),
                action: "start".into(),
                tab_id: None,
                network: Some(true),
                after: None,
                limit: None,
                wait_ms: None,
            },
            Request::BrowserReconnect {
                target_id: "a".into(),
            },
            Request::BrowserPressKey {
                target_id: "a".into(),
                tab_id: "b".into(),
                reference: "c".into(),
                key: "Enter".into(),
                wait_ms: None,
            },
            Request::BrowserPrepare {
                allow_launch: true,
                headless: Some(false),
                profile: BrowserProfile::IsolatedNew {},
            },
            Request::BrowserPrepare {
                allow_launch: false,
                headless: None,
                profile: BrowserProfile::Existing {},
            },
            Request::BrowserSetInputFiles {
                target_id: "a".into(),
                tab_id: "b".into(),
                reference: "r".into(),
                files: vec![],
            },
            Request::BrowserDropFiles {
                target_id: "a".into(),
                tab_id: "b".into(),
                reference: "r".into(),
                files: vec![],
            },
            Request::BrowserDownload {
                target_id: "a".into(),
                tab_id: "b".into(),
                reference: "r".into(),
                destination_root: String::new(),
            },
            Request::BrowserNavigate {
                target_id: "a".into(),
                tab_id: "b".into(),
                url: "https://example.org".into(),
            },
            Request::BrowserClick {
                wait_ms: None,
                target_id: "a".into(),
                tab_id: "b".into(),
                reference: "c".into(),
            },
        ] {
            assert_eq!(
                broker.execute(request).err().unwrap().code,
                "APPROVAL_REQUIRED"
            );
        }
    }
}

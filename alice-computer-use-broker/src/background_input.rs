//! A strict background action may overlap hardware input only when the
//! platform attributes every event to a different stable foreground app.
//! Windows attribution is inferred before dispatch, not a delivery receipt.

use super::{
    interaction_action_class, ComputerExecutionIntent, ComputerExecutionRequest,
    InputActivitySnapshot, InteractionActionClass, Window,
};
use alice_computer_use_core::{ComputerAction, FileDestination};

#[cfg(any(all(test, target_os = "macos"), windows))]
pub(super) fn windows_shareable(intent: &ComputerExecutionIntent) -> bool {
    use alice_computer_use_core::SemanticAction;
    match intent {
        ComputerExecutionIntent::Semantic(action) => {
            !matches!(action, SemanticAction::Focus { .. })
        }
        ComputerExecutionIntent::Pixel {
            action,
            target_window_id: Some(_),
            target_application: None,
        } => action.is_windows_background_candidate(),
        _ => false,
    }
}

#[derive(Clone, Debug)]
pub(super) struct BackgroundInput {
    foreground: Window,
    foreground_pid: u32,
    target: Window,
    pid_scoped: bool,
}

impl BackgroundInput {
    pub(super) fn bind(
        request: &ComputerExecutionRequest,
        windows: &[Window],
        target: &Window,
    ) -> Option<Self> {
        #[cfg(windows)]
        if !windows_shareable(&request.intent) {
            return None;
        }
        let foreground = windows.iter().find(|window| window.active)?;
        let foreground_pid = foreground.process_id.filter(|pid| *pid != 0)?;
        let target_pid = target.process_id.filter(|pid| *pid != 0)?;
        if target.active || target_pid == foreground_pid {
            return None;
        }
        // Semantic owners are resolved by the sidecar. Ordinary pixel
        // requests need their own target, never an inferred foreground.
        if let ComputerExecutionIntent::Pixel {
            action,
            target_window_id,
            target_application,
        } = &request.intent
        {
            if !action.is_background_candidate() {
                return None;
            }
            // Launch Services can activate a document handler even when
            // activation was explicitly disabled. Keep interference checks.
            if matches!(
                action,
                ComputerAction::DeliverFiles {
                    destination: FileDestination::OpenDocuments,
                    ..
                }
            ) {
                return None;
            }
            match (target_window_id, target_application) {
                (Some(id), None) if id == &target.id => {}
                (None, Some(app)) if app.process_id == Some(target_pid) => {}
                _ => return None,
            }
        }

        let scope = Self {
            foreground: foreground.clone(),
            foreground_pid,
            target: target.clone(),
            // macOS PID keyboard delivery cannot choose a sibling window.
            // UIA, AX and spatial routes independently verify ownership.
            pid_scoped: request.target_application().is_some()
                || matches!(
                    interaction_action_class(request),
                    InteractionActionClass::Key | InteractionActionClass::TypeText
                ),
        };
        scope.matches(windows).then_some(scope)
    }

    fn matches(&self, windows: &[Window]) -> bool {
        let unchanged = |expected: &Window| {
            let mut candidates = windows.iter().filter(|w| w.id == expected.id);
            !expected.id.as_str().is_empty()
                && candidates.next().is_some_and(|actual| {
                    actual.process_id == expected.process_id
                        && actual.active == expected.active
                        && actual.bounds == expected.bounds
                        && actual.screen_id == expected.screen_id
                        && actual.security == expected.security
                })
                && candidates.next().is_none()
        };
        unchanged(&self.foreground)
            && unchanged(&self.target)
            && windows.iter().filter(|w| w.active).count() == 1
            && (!self.pid_scoped
                || windows
                    .iter()
                    .filter(|w| w.process_id == self.target.process_id)
                    .count()
                    == 1)
    }

    pub(super) fn permits(
        &self,
        windows: &[Window],
        baseline: &InputActivitySnapshot,
        current: &InputActivitySnapshot,
    ) -> bool {
        current.hardware_only_to(baseline, self.foreground_pid) && self.matches(windows)
    }
}

//! Windows low-level hooks run *before* dispatch, with no recipient HWND.
//! Treat matching foreground, focus, capture and hit-test owners as evidence
//! for sharing with a separate UIA target, never as a delivery receipt.

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    UI::{
        Accessibility::{SetWinEventHook, HWINEVENTHOOK},
        WindowsAndMessaging::{
            GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
            WindowFromPhysicalPoint, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GUITHREADINFO,
            GUI_INMENUMODE, GUI_INMOVESIZE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE,
            WINEVENT_OUTOFCONTEXT,
        },
    },
};

// Ephemeral only. The monitor stores a PID or zero, never a native handle.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Owner {
    root: usize,
    pid: u32,
}

struct Route {
    foreground: Owner,
    active: usize,
    focus: Owner,
    capture: Option<Owner>,
    hit: Option<Owner>,
    end: usize,
}

impl Route {
    fn pid(self) -> u32 {
        let front = self.foreground;
        if front.root == 0
            || self.active != front.root
            || self.end != front.root
            || self.focus != front
            || self.capture.is_some_and(|owner| owner != front)
            || self.hit.is_some_and(|owner| owner != front)
        {
            return 0;
        }
        front.pid
    }
}

#[cfg(windows)]
fn owner(window: HWND) -> Owner {
    let mut pid = 0;
    let root = if window.is_null() {
        0
    } else {
        // The child itself can belong to another process even if its root
        // is the foreground window, e.g. an embedded out-of-process view.
        unsafe {
            GetWindowThreadProcessId(window, &mut pid);
            GetAncestor(window, GA_ROOT) as usize
        }
    };
    Owner { root, pid }
}

#[cfg(windows)]
pub(super) fn candidate_pid(point: Option<POINT>) -> u32 {
    // No window messages, broker locks, allocations or application callbacks.
    // A missing hit must be represented by an invalid owner, not as a key.
    unsafe {
        let front = GetForegroundWindow();
        let mut info = std::mem::zeroed::<GUITHREADINFO>();
        info.cbSize = std::mem::size_of_val(&info) as u32;
        if front.is_null()
            || GetGUIThreadInfo(0, &mut info) == 0
            || info.hwndActive != front
            || !info.hwndMenuOwner.is_null()
            || !info.hwndMoveSize.is_null()
            || info.flags
                & (GUI_INMENUMODE | GUI_INMOVESIZE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE)
                != 0
        {
            return 0;
        }
        Route {
            foreground: owner(front),
            active: info.hwndActive as usize,
            focus: owner(info.hwndFocus),
            capture: (!info.hwndCapture.is_null()).then(|| owner(info.hwndCapture)),
            hit: point.map(|pt| owner(WindowFromPhysicalPoint(pt))),
            end: GetForegroundWindow() as usize,
        }
        .pid()
    }
}

#[cfg(windows)]
pub(super) fn watch_foreground() -> HWINEVENTHOOK {
    // Out-of-context events arrive on our hook thread. Remember even a
    // transient switch away and back between two broker observations.
    unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            std::ptr::null_mut(),
            Some(foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    }
}

#[cfg(windows)]
unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    use std::sync::atomic::Ordering;
    // The hook thread holds an Arc until after UnhookWinEvent.
    if let Some(monitor) = super::GLOBAL_MONITOR.load(Ordering::Acquire).as_ref() {
        monitor.foreground_epoch.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRONT: Owner = Owner { root: 1, pid: 10 };

    fn key() -> Route {
        Route {
            foreground: FRONT,
            active: FRONT.root,
            focus: FRONT,
            capture: None,
            hit: None,
            end: FRONT.root,
        }
    }

    #[test]
    fn matching_key_and_pointer_owners_can_share_input() {
        assert_eq!(key().pid(), FRONT.pid);
        let pointer = Route {
            capture: Some(FRONT),
            hit: Some(FRONT),
            ..key()
        };
        assert_eq!(pointer.pid(), FRONT.pid);
    }

    #[test]
    fn missing_foreign_or_sibling_owners_never_identify_the_user() {
        for other in [
            Owner { root: 0, pid: 0 },
            Owner { root: 1, pid: 0 },
            Owner { root: 1, pid: 42 },
            Owner { root: 2, pid: 10 },
        ] {
            assert_eq!(
                Route {
                    focus: other,
                    ..key()
                }
                .pid(),
                0
            );
            assert_eq!(
                Route {
                    capture: Some(other),
                    ..key()
                }
                .pid(),
                0
            );
            assert_eq!(
                Route {
                    hit: Some(other),
                    ..key()
                }
                .pid(),
                0
            );
        }
        assert_eq!(Route { active: 2, ..key() }.pid(), 0);
        assert_eq!(Route { end: 2, ..key() }.pid(), 0);
    }
}

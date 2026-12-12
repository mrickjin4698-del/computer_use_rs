//! Host-owned low-level input attribution.
//!
//! The hook callback does not take a broker lock, allocate, log, or send
//! messages to a target. It retains counters and a candidate destination PID
//! for the current hardware input run, never keys, coordinates or a history.

#[cfg(any(test, windows))]
mod win_route;

#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

pub const ALICE_COMPUTER_INPUT_MARKER: usize =
    alice_computer_use_core::ALICE_COMPUTER_INPUT_MARKER as usize;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputEventKind {
    Keyboard,
    MouseMove,
    MouseButton,
    MouseWheel,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputSource {
    Hardware,
    AliceInjected,
    OtherInjected,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InputActivitySnapshot {
    pub total_sequence: u64,
    pub hardware_sequence: u64,
    pub hardware_mouse_move_sequence: u64,
    pub hardware_mouse_button_sequence: u64,
    pub hardware_mouse_wheel_sequence: u64,
    pub hardware_keyboard_sequence: u64,
    pub alice_injected_sequence: u64,
    pub other_injected_sequence: u64,
    pub other_injected_mouse_move_sequence: u64,
    pub other_injected_mouse_button_sequence: u64,
    pub other_injected_mouse_wheel_sequence: u64,
    pub other_injected_keyboard_sequence: u64,
    pub unknown_sequence: u64,
    pub monitor_available: bool,
    hardware_pid: u32,
    hardware_pid_since: u64,
    #[cfg(windows)]
    foreground_epoch: u64,
}

impl InputActivitySnapshot {
    #[cfg(windows)]
    pub(super) fn foreground_changed_since(&self, baseline: &Self) -> bool {
        self.foreground_epoch != baseline.foreground_epoch
    }

    /// The last event alone cannot prove isolation: an earlier click may
    /// have reached the target before the user returned to the foreground.
    pub(super) fn hardware_only_to(&self, baseline: &Self, pid: u32) -> bool {
        #[cfg(windows)]
        if self.foreground_epoch == 0 || self.foreground_changed_since(baseline) {
            return false;
        }
        pid != 0
            && self.hardware_pid == pid
            && self.hardware_pid_since <= baseline.hardware_sequence
            && self.hardware_sequence > baseline.hardware_sequence
            && self.other_injected_sequence == baseline.other_injected_sequence
    }
}

struct InputActivityMonitorInner {
    expected_marker: usize,
    available: AtomicBool,
    running: AtomicBool,
    event_version: AtomicU64,
    hardware_sequence: AtomicU64,
    hardware_pid: AtomicU32,
    hardware_pid_since: AtomicU64,
    hardware_mouse_move_sequence: AtomicU64,
    hardware_mouse_button_sequence: AtomicU64,
    hardware_mouse_wheel_sequence: AtomicU64,
    hardware_keyboard_sequence: AtomicU64,
    alice_injected_sequence: AtomicU64,
    other_injected_sequence: AtomicU64,
    other_injected_mouse_move_sequence: AtomicU64,
    other_injected_mouse_button_sequence: AtomicU64,
    other_injected_mouse_wheel_sequence: AtomicU64,
    other_injected_keyboard_sequence: AtomicU64,
    unknown_sequence: AtomicU64,
    #[cfg(windows)]
    thread_id: AtomicU32,
    // Zero means the optional foreground observer could not be installed.
    // Ordinary takeover protection still works but sharing is unavailable.
    #[cfg(windows)]
    foreground_epoch: AtomicU64,
    #[cfg(target_os = "macos")]
    run_loop: AtomicPtr<c_void>,
}

impl InputActivityMonitorInner {
    fn new(expected_marker: usize) -> Self {
        Self {
            expected_marker,
            available: AtomicBool::new(false),
            running: AtomicBool::new(true),
            event_version: AtomicU64::new(0),
            hardware_sequence: AtomicU64::new(0),
            hardware_pid: AtomicU32::new(0),
            hardware_pid_since: AtomicU64::new(0),
            hardware_mouse_move_sequence: AtomicU64::new(0),
            hardware_mouse_button_sequence: AtomicU64::new(0),
            hardware_mouse_wheel_sequence: AtomicU64::new(0),
            hardware_keyboard_sequence: AtomicU64::new(0),
            alice_injected_sequence: AtomicU64::new(0),
            other_injected_sequence: AtomicU64::new(0),
            other_injected_mouse_move_sequence: AtomicU64::new(0),
            other_injected_mouse_button_sequence: AtomicU64::new(0),
            other_injected_mouse_wheel_sequence: AtomicU64::new(0),
            other_injected_keyboard_sequence: AtomicU64::new(0),
            unknown_sequence: AtomicU64::new(0),
            #[cfg(windows)]
            thread_id: AtomicU32::new(0),
            #[cfg(windows)]
            foreground_epoch: AtomicU64::new(0),
            #[cfg(target_os = "macos")]
            run_loop: AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    fn record(&self, source: InputSource, kind: InputEventKind) {
        self.record_to(source, kind, 0);
    }

    fn record_to(&self, source: InputSource, kind: InputEventKind, target_pid: u32) {
        // Each platform has exactly one hook thread. Publish a whole event,
        // so a snapshot cannot pair a new counter with the preceding PID.
        self.event_version.fetch_add(1, Ordering::Relaxed);
        // Pair with snapshot's acquire fence. Seeing any new counter must
        // also make the in-progress version visible on weakly ordered CPUs.
        std::sync::atomic::fence(Ordering::Release);
        match source {
            InputSource::Hardware => {
                let previous = self.hardware_sequence.fetch_add(1, Ordering::Relaxed);
                if self.hardware_pid.load(Ordering::Relaxed) != target_pid {
                    self.hardware_pid.store(target_pid, Ordering::Relaxed);
                    self.hardware_pid_since.store(previous, Ordering::Relaxed);
                }
                match kind {
                    InputEventKind::Keyboard => {
                        self.hardware_keyboard_sequence
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    InputEventKind::MouseMove => {
                        self.hardware_mouse_move_sequence
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    InputEventKind::MouseButton => {
                        self.hardware_mouse_button_sequence
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    InputEventKind::MouseWheel => {
                        self.hardware_mouse_wheel_sequence
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    InputEventKind::Unknown => {}
                }
            }
            InputSource::AliceInjected => {
                self.alice_injected_sequence.fetch_add(1, Ordering::Relaxed);
            }
            InputSource::OtherInjected => {
                self.other_injected_sequence.fetch_add(1, Ordering::Relaxed);
                match kind {
                    InputEventKind::Keyboard => {
                        self.other_injected_keyboard_sequence
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    InputEventKind::MouseMove => {
                        self.other_injected_mouse_move_sequence
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    InputEventKind::MouseButton => {
                        self.other_injected_mouse_button_sequence
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    InputEventKind::MouseWheel => {
                        self.other_injected_mouse_wheel_sequence
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    InputEventKind::Unknown => {}
                }
            }
            InputSource::Unknown => {
                self.unknown_sequence.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.event_version.fetch_add(1, Ordering::Release);
    }

    fn snapshot(&self) -> InputActivitySnapshot {
        loop {
            let version = self.event_version.load(Ordering::Acquire);
            if version & 1 == 0 {
                let snapshot = self.read_counters(version / 2);
                std::sync::atomic::fence(Ordering::Acquire);
                if self.event_version.load(Ordering::Relaxed) == version {
                    return snapshot;
                }
            }
            std::hint::spin_loop();
        }
    }

    fn read_counters(&self, total_sequence: u64) -> InputActivitySnapshot {
        InputActivitySnapshot {
            total_sequence,
            hardware_sequence: self.hardware_sequence.load(Ordering::Acquire),
            hardware_pid: self.hardware_pid.load(Ordering::Relaxed),
            hardware_pid_since: self.hardware_pid_since.load(Ordering::Relaxed),
            #[cfg(windows)]
            foreground_epoch: self.foreground_epoch.load(Ordering::Acquire),
            hardware_mouse_move_sequence: self.hardware_mouse_move_sequence.load(Ordering::Acquire),
            hardware_mouse_button_sequence: self
                .hardware_mouse_button_sequence
                .load(Ordering::Acquire),
            hardware_mouse_wheel_sequence: self
                .hardware_mouse_wheel_sequence
                .load(Ordering::Acquire),
            hardware_keyboard_sequence: self.hardware_keyboard_sequence.load(Ordering::Acquire),
            alice_injected_sequence: self.alice_injected_sequence.load(Ordering::Acquire),
            other_injected_sequence: self.other_injected_sequence.load(Ordering::Acquire),
            other_injected_mouse_move_sequence: self
                .other_injected_mouse_move_sequence
                .load(Ordering::Acquire),
            other_injected_mouse_button_sequence: self
                .other_injected_mouse_button_sequence
                .load(Ordering::Acquire),
            other_injected_mouse_wheel_sequence: self
                .other_injected_mouse_wheel_sequence
                .load(Ordering::Acquire),
            other_injected_keyboard_sequence: self
                .other_injected_keyboard_sequence
                .load(Ordering::Acquire),
            unknown_sequence: self.unknown_sequence.load(Ordering::Acquire),
            monitor_available: self.available.load(Ordering::Acquire),
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
static GLOBAL_MONITOR: AtomicPtr<InputActivityMonitorInner> = AtomicPtr::new(std::ptr::null_mut());

pub struct InputActivityMonitor {
    inner: Arc<InputActivityMonitorInner>,
    #[cfg(windows)]
    hook_thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    #[cfg(target_os = "macos")]
    event_tap_thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl InputActivityMonitor {
    pub fn new(expected_marker: usize) -> Self {
        let inner = Arc::new(InputActivityMonitorInner::new(expected_marker));

        #[cfg(windows)]
        {
            let pointer = Arc::as_ptr(&inner) as *mut InputActivityMonitorInner;
            if GLOBAL_MONITOR
                .compare_exchange(
                    std::ptr::null_mut(),
                    pointer,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                // A process owns one desktop hook monitor.  A second broker
                // must fail closed instead of silently sharing mutable state.
                inner.running.store(false, Ordering::Release);
                return Self {
                    inner,
                    hook_thread: std::sync::Mutex::new(None),
                };
            }

            let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
            let thread_inner = Arc::clone(&inner);
            let mut hook_thread = Some(std::thread::spawn(move || {
                hook_thread_main(thread_inner, ready_sender)
            }));
            let installed = ready_receiver
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap_or(false);
            if !installed {
                inner.running.store(false, Ordering::Release);
                let thread_id = inner.thread_id.load(Ordering::Acquire);
                if thread_id != 0 {
                    unsafe {
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            PostThreadMessageW, WM_QUIT,
                        };
                        let _ = PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
                    }
                }
                if let Some(thread) = hook_thread.take() {
                    let _ = thread.join();
                }
                GLOBAL_MONITOR.store(std::ptr::null_mut(), Ordering::Release);
            }
            Self {
                inner,
                hook_thread: std::sync::Mutex::new(hook_thread),
            }
        }

        #[cfg(target_os = "macos")]
        {
            let pointer = Arc::as_ptr(&inner) as *mut InputActivityMonitorInner;
            if GLOBAL_MONITOR
                .compare_exchange(
                    std::ptr::null_mut(),
                    pointer,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                inner.running.store(false, Ordering::Release);
                return Self {
                    inner,
                    event_tap_thread: std::sync::Mutex::new(None),
                };
            }

            let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
            let thread_inner = Arc::clone(&inner);
            let mut event_tap_thread = Some(std::thread::spawn(move || {
                mac_event_tap_thread_main(thread_inner, ready_sender)
            }));
            let installed = ready_receiver
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap_or(false);
            if !installed {
                inner.running.store(false, Ordering::Release);
                let run_loop = inner.run_loop.load(Ordering::Acquire);
                if !run_loop.is_null() {
                    unsafe { CFRunLoopStop(run_loop) };
                }
                if let Some(thread) = event_tap_thread.take() {
                    let _ = thread.join();
                }
                GLOBAL_MONITOR.store(std::ptr::null_mut(), Ordering::Release);
            }
            Self {
                inner,
                event_tap_thread: std::sync::Mutex::new(event_tap_thread),
            }
        }

        #[cfg(not(any(windows, target_os = "macos")))]
        {
            // There is no safe generic input-attribution implementation for
            // other platforms. Keep observation available, but fail closed
            // for side-effect actions in the broker.
            inner.available.store(false, Ordering::Release);
            Self { inner }
        }
    }

    pub fn available(&self) -> bool {
        #[cfg(target_os = "macos")]
        if !self.inner.run_loop.load(Ordering::Acquire).is_null()
            && !unsafe { CGPreflightListenEventAccess() }
        {
            // A temporary loss of access leaves a gap in every outstanding
            // baseline. Do not resume this monitor after such a gap.
            self.inner.available.store(false, Ordering::Release);
        }
        self.inner.available.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> InputActivitySnapshot {
        let available = self.available();
        let mut snapshot = self.inner.snapshot();
        snapshot.monitor_available &= available;
        snapshot
    }

    #[cfg(test)]
    pub(crate) fn for_test(available: bool) -> Self {
        let inner = Arc::new(InputActivityMonitorInner::new(ALICE_COMPUTER_INPUT_MARKER));
        inner.available.store(available, Ordering::Release);
        #[cfg(windows)]
        {
            inner.foreground_epoch.store(1, Ordering::Release);
            Self {
                inner,
                hook_thread: std::sync::Mutex::new(None),
            }
        }
        #[cfg(target_os = "macos")]
        {
            Self {
                inner,
                event_tap_thread: std::sync::Mutex::new(None),
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Self { inner }
        }
    }

    #[cfg(test)]
    pub(crate) fn record_for_test(&self, source: InputSource, kind: InputEventKind) {
        self.inner.record(source, kind);
    }

    #[cfg(all(test, any(windows, target_os = "macos")))]
    pub(super) fn hardware_for_test(&self, kind: InputEventKind, target_pid: u32) {
        self.inner
            .record_to(InputSource::Hardware, kind, target_pid);
    }

    #[cfg(all(test, any(windows, target_os = "macos")))]
    pub(super) fn disconnect_for_test(&self) {
        self.inner.available.store(false, Ordering::Release);
    }

    #[cfg(all(windows, test))]
    pub(super) fn foreground_for_test(&self, epoch: u64) {
        self.inner.foreground_epoch.store(epoch, Ordering::Release);
    }
}

#[cfg(target_os = "macos")]
impl Drop for InputActivityMonitor {
    fn drop(&mut self) {
        self.inner.running.store(false, Ordering::Release);
        GLOBAL_MONITOR.store(std::ptr::null_mut(), Ordering::Release);
        let run_loop = self.inner.run_loop.load(Ordering::Acquire);
        if !run_loop.is_null() {
            unsafe { CFRunLoopStop(run_loop) };
        }
        if let Some(thread) = self
            .event_tap_thread
            .lock()
            .expect("input monitor event tap thread poisoned")
            .take()
        {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
impl Drop for InputActivityMonitor {
    fn drop(&mut self) {
        self.inner.running.store(false, Ordering::Release);
        let thread_id = self.inner.thread_id.load(Ordering::Acquire);
        if thread_id != 0 {
            unsafe {
                use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
                let _ = PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
            }
        }
        if let Some(thread) = self
            .hook_thread
            .lock()
            .expect("input monitor hook thread poisoned")
            .take()
        {
            let _ = thread.join();
            // Only the owning broker can retire the global hooks. A second
            // (unavailable) broker must not disable an existing monitor.
            GLOBAL_MONITOR.store(std::ptr::null_mut(), Ordering::Release);
        }
    }
}

#[cfg(windows)]
fn classify(injected: bool, extra_info: usize, expected_marker: usize) -> InputSource {
    if !injected {
        InputSource::Hardware
    } else if extra_info == expected_marker {
        InputSource::AliceInjected
    } else {
        InputSource::OtherInjected
    }
}

#[cfg(windows)]
unsafe extern "system" fn low_level_input_proc(
    code: i32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::CallNextHookEx;

    if code >= 0 {
        let pointer = GLOBAL_MONITOR.load(Ordering::Acquire);
        if !pointer.is_null() {
            let monitor = &*pointer;
            if monitor.running.load(Ordering::Acquire) {
                record_hook_event(monitor, wparam as u32, lparam);
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

#[cfg(windows)]
unsafe fn record_hook_event(
    monitor: &InputActivityMonitorInner,
    message: u32,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSLLHOOKSTRUCT, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
        WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
        WM_XBUTTONUP,
    };

    if matches!(message, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
        if lparam == 0 {
            monitor.record(InputSource::Unknown, InputEventKind::Unknown);
            return;
        }
        let event = &*(lparam as *const KBDLLHOOKSTRUCT);
        let source = classify(
            event.flags & LLKHF_INJECTED != 0,
            event.dwExtraInfo,
            monitor.expected_marker,
        );
        // System keys can be consumed by the shell or a menu rather than
        // the focused control. Count them, but never grant shared input.
        let pid = if source == InputSource::Hardware && matches!(message, WM_KEYDOWN | WM_KEYUP) {
            win_route::candidate_pid(None)
        } else {
            0
        };
        monitor.record_to(source, InputEventKind::Keyboard, pid);
        return;
    }

    if matches!(
        message,
        WM_MOUSEMOVE
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
    ) {
        if lparam == 0 {
            monitor.record(InputSource::Unknown, InputEventKind::Unknown);
            return;
        }
        let event = &*(lparam as *const MSLLHOOKSTRUCT);
        let source = classify(
            event.flags & LLMHF_INJECTED != 0,
            event.dwExtraInfo,
            monitor.expected_marker,
        );
        let kind = match message {
            WM_MOUSEMOVE => InputEventKind::MouseMove,
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => InputEventKind::MouseWheel,
            _ => InputEventKind::MouseButton,
        };
        let pid = if source == InputSource::Hardware {
            win_route::candidate_pid(Some(event.pt))
        } else {
            0
        };
        monitor.record_to(source, kind, pid);
    } else {
        monitor.record(InputSource::Unknown, InputEventKind::Unknown);
    }
}

#[cfg(windows)]
fn hook_thread_main(
    inner: Arc<InputActivityMonitorInner>,
    ready_sender: std::sync::mpsc::Sender<bool>,
) {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
        MSG, WH_KEYBOARD_LL, WH_MOUSE_LL,
    };

    inner
        .thread_id
        .store(unsafe { GetCurrentThreadId() }, Ordering::Release);
    let keyboard_hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(low_level_input_proc),
            std::ptr::null_mut(),
            0,
        )
    };
    let mouse_hook = unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(low_level_input_proc),
            std::ptr::null_mut(),
            0,
        )
    };
    if keyboard_hook.is_null() || mouse_hook.is_null() {
        if !keyboard_hook.is_null() {
            unsafe { UnhookWindowsHookEx(keyboard_hook) };
        }
        if !mouse_hook.is_null() {
            unsafe { UnhookWindowsHookEx(mouse_hook) };
        }
        inner.available.store(false, Ordering::Release);
        let _ = ready_sender.send(false);
        return;
    }

    let foreground_hook = win_route::watch_foreground();
    if !foreground_hook.is_null() {
        inner.foreground_epoch.store(1, Ordering::Release);
    }
    inner.available.store(true, Ordering::Release);
    let _ = ready_sender.send(true);
    let mut message = unsafe { std::mem::zeroed::<MSG>() };
    while inner.running.load(Ordering::Acquire) {
        let result = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    unsafe {
        if !foreground_hook.is_null() {
            windows_sys::Win32::UI::Accessibility::UnhookWinEvent(foreground_hook);
        }
        UnhookWindowsHookEx(keyboard_hook);
        UnhookWindowsHookEx(mouse_hook);
    }
    inner.available.store(false, Ordering::Release);
}

#[cfg(target_os = "macos")]
type MacCGEventTapCallback = unsafe extern "C" fn(
    proxy: *const c_void,
    event_type: u32,
    event: *const c_void,
    user_info: *mut c_void,
) -> *const c_void;

#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: *const c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: *mut c_void);
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *const c_void, mode: *const c_void);
    fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: *const c_void,
        order: isize,
    ) -> *const c_void;
    fn CFRelease(value: *const c_void);
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: Option<MacCGEventTapCallback>,
        user_info: *mut c_void,
    ) -> *const c_void;
    fn CGEventTapEnable(tap: *const c_void, enable: u8);
    fn CGEventTapIsEnabled(tap: *const c_void) -> bool;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGEventGetIntegerValueField(event: *const c_void, field: u32) -> i64;
}

#[cfg(target_os = "macos")]
fn mac_source(marker: i64, expected_marker: usize, source_pid: i64) -> InputSource {
    if marker == expected_marker as i64 {
        InputSource::AliceInjected
    } else if marker != 0 || source_pid > 0 {
        // A process can post an event without setting custom user data.
        InputSource::OtherInjected
    } else if source_pid == 0 {
        InputSource::Hardware
    } else {
        InputSource::Unknown
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn mac_event_tap_callback(
    _proxy: *const c_void,
    event_type: u32,
    event: *const c_void,
    _user_info: *mut c_void,
) -> *const c_void {
    let pointer = GLOBAL_MONITOR.load(Ordering::Acquire);
    if pointer.is_null() {
        return event;
    }
    let monitor = &*pointer;
    if !monitor.running.load(Ordering::Acquire) {
        return event;
    }
    // kCGEventTapDisabledByTimeout / kCGEventTapDisabledByUserInput can
    // arrive without a CGEvent. An interrupted stream cannot prove safety.
    if matches!(event_type, 0xFFFF_FFFE | 0xFFFF_FFFF) {
        monitor.available.store(false, Ordering::Release);
        return event;
    }
    if event.is_null() {
        monitor.record(InputSource::Unknown, InputEventKind::Unknown);
        return event;
    }
    let kind = match event_type {
        5 => InputEventKind::MouseMove,
        1..=4 | 6..=9 | 25..=27 => InputEventKind::MouseButton,
        10..=12 => InputEventKind::Keyboard,
        22 => InputEventKind::MouseWheel,
        _ => {
            monitor.record(InputSource::Unknown, InputEventKind::Unknown);
            return event;
        }
    };
    const TARGET_PID: u32 = 40;
    const SOURCE_PID: u32 = 41;
    const SOURCE_USER_DATA: u32 = 42;
    let source = mac_source(
        CGEventGetIntegerValueField(event, SOURCE_USER_DATA),
        monitor.expected_marker,
        CGEventGetIntegerValueField(event, SOURCE_PID),
    );
    let target_pid = u32::try_from(CGEventGetIntegerValueField(event, TARGET_PID)).unwrap_or(0);
    monitor.record_to(source, kind, target_pid);
    event
}

#[cfg(target_os = "macos")]
fn mac_event_tap_thread_main(
    inner: Arc<InputActivityMonitorInner>,
    ready_sender: std::sync::mpsc::Sender<bool>,
) {
    const EVENT_MASK: u64 = (1u64 << 1)
        | (1u64 << 2)
        | (1u64 << 3)
        | (1u64 << 4)
        | (1u64 << 5)
        | (1u64 << 6)
        | (1u64 << 7)
        | (1u64 << 8)
        | (1u64 << 9)
        | (1u64 << 10)
        | (1u64 << 11)
        | (1u64 << 12)
        | (1u64 << 22)
        | (1u64 << 25)
        | (1u64 << 26)
        | (1u64 << 27);

    // kCGAnnotatedSessionEventTap observes Quartz's intended recipient.
    // Earlier HID taps cannot distinguish a wheel event over a background
    // window from one delivered to the front application.
    const ANNOTATED_SESSION_TAP: u32 = 2;
    let tap = unsafe {
        CGEventTapCreate(
            ANNOTATED_SESSION_TAP,
            0,
            1,
            EVENT_MASK,
            Some(mac_event_tap_callback),
            std::ptr::null_mut(),
        )
    };
    if tap.is_null() {
        inner.available.store(false, Ordering::Release);
        let _ = ready_sender.send(false);
        return;
    }
    let run_loop = unsafe { CFRunLoopGetCurrent() };
    let source = unsafe { CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0) };
    if run_loop.is_null() || source.is_null() {
        unsafe { CFRelease(tap) };
        inner.available.store(false, Ordering::Release);
        let _ = ready_sender.send(false);
        return;
    }
    inner.run_loop.store(run_loop, Ordering::Release);
    unsafe {
        CFRunLoopAddSource(run_loop, source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, 1);
    }
    let available = unsafe { CGEventTapIsEnabled(tap) && CGPreflightListenEventAccess() };
    inner.available.store(available, Ordering::Release);
    let _ = ready_sender.send(available);
    if available {
        unsafe { CFRunLoopRun() };
    }
    inner.running.store(false, Ordering::Release);
    inner.available.store(false, Ordering::Release);
    inner
        .run_loop
        .store(std::ptr::null_mut(), Ordering::Release);
    unsafe {
        CFRelease(source);
        CFRelease(tap);
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn mac_event_attribution_distinguishes_unmarked_process_input() {
    let marker = ALICE_COMPUTER_INPUT_MARKER;
    assert_eq!(
        mac_source(marker as i64, marker, 17),
        InputSource::AliceInjected
    );
    assert_eq!(mac_source(99, marker, 0), InputSource::OtherInjected);
    assert_eq!(mac_source(0, marker, 17), InputSource::OtherInjected);
    assert_eq!(mac_source(0, marker, 0), InputSource::Hardware);
    assert_eq!(mac_source(0, marker, -1), InputSource::Unknown);
}

#[test]
fn concurrent_reads_never_mix_destination_and_counters_across_events() {
    use InputEventKind::{Keyboard, MouseButton, MouseMove, MouseWheel};
    use InputSource::{AliceInjected, Hardware, OtherInjected, Unknown};

    // Every prefix of this stream has a known complete snapshot. Synchronize
    // only the start of each burst; reads inside a burst race the hook.
    let stream = [
        (Hardware, Keyboard, 20),
        (Hardware, MouseWheel, 20),
        (Hardware, MouseButton, 42),
        (Hardware, MouseMove, 0),
        (AliceInjected, Keyboard, 20),
        (OtherInjected, MouseWheel, 42),
        (Unknown, Keyboard, 0),
        (OtherInjected, Keyboard, 20),
    ];
    let monitor = InputActivityMonitorInner::new(ALICE_COMPUTER_INPUT_MARKER);
    const BURSTS: u64 = 32;
    const REPEATS: u64 = 256;
    std::thread::scope(|scope| {
        let (start, ready) = std::sync::mpsc::sync_channel(0);
        let writer = &monitor;
        scope.spawn(move || {
            for _ in 0..BURSTS {
                start.send(()).unwrap();
                for _ in 0..REPEATS {
                    for (source, kind, pid) in stream {
                        writer.record_to(source, kind, pid);
                    }
                }
            }
        });
        for burst in 0..BURSTS {
            ready.recv().unwrap();
            for _ in 0..REPEATS {
                let s = monitor.snapshot();
                let rounds = s.total_sequence / 8;
                let offset = s.total_sequence % 8;
                assert!((burst * REPEATS..=(burst + 1) * REPEATS).contains(&rounds));
                let count = |i| rounds + u64::from(offset >= i);
                assert_eq!(s.hardware_keyboard_sequence, count(1));
                assert_eq!(s.hardware_mouse_wheel_sequence, count(2));
                assert_eq!(s.hardware_mouse_button_sequence, count(3));
                assert_eq!(s.hardware_mouse_move_sequence, count(4));
                assert_eq!(s.alice_injected_sequence, count(5));
                assert_eq!(s.other_injected_mouse_wheel_sequence, count(6));
                assert_eq!(s.unknown_sequence, count(7));
                assert_eq!(s.other_injected_keyboard_sequence, rounds);
                assert_eq!(s.other_injected_sequence, count(6) + rounds);
                assert_eq!(s.hardware_sequence, rounds * 4 + offset.min(4));
                let (pid, run) = match offset {
                    1 | 2 => (20, offset),
                    3 => (42, 1),
                    _ => (0, 1),
                };
                assert_eq!(s.hardware_pid, pid);
                assert_eq!(
                    s.hardware_pid_since,
                    s.hardware_sequence.saturating_sub(run)
                );
            }
        }
    });
    assert_eq!(monitor.snapshot().total_sequence, BURSTS * REPEATS * 8);
}

#[cfg(all(test, windows))]
mod tests {
    use super::{classify, InputSource, ALICE_COMPUTER_INPUT_MARKER};

    #[test]
    fn fixed_marker_attributes_alice_input_without_treating_it_as_hardware() {
        assert_eq!(
            classify(
                true,
                ALICE_COMPUTER_INPUT_MARKER,
                ALICE_COMPUTER_INPUT_MARKER
            ),
            InputSource::AliceInjected
        );
        assert_eq!(
            classify(false, 0, ALICE_COMPUTER_INPUT_MARKER),
            InputSource::Hardware
        );
        assert_eq!(
            classify(true, 0x1234, ALICE_COMPUTER_INPUT_MARKER),
            InputSource::OtherInjected
        );
    }

    #[test]
    fn fixed_marker_from_another_host_is_not_alice_input() {
        let expected = 0xAABB_CCDD_EEFF_0011usize;
        assert_eq!(
            classify(true, ALICE_COMPUTER_INPUT_MARKER, expected),
            InputSource::OtherInjected
        );
    }
}

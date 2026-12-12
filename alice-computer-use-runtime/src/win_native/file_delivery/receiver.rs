//! Opt-in receiver for native Windows applications. Poll from the thread
//! that owns the HWNDs. Dropping the receiver closes the pipe and revokes it.
use super::*;
use windows::Win32::{
    Foundation::{ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING},
    Graphics::Gdi::ScreenToClient,
    Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
    System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
        PeekNamedPipe, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
    },
    UI::{
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{ChildWindowFromPointEx, IsChild, CWP_SKIPINVISIBLE},
    },
};

/// A local, message-mode endpoint for one window. Use a dedicated pipe name,
/// a trusted sidecar executable path, and a private directory for staged data.
/// The application owns the decision to accept a file. It must copy or finish
/// reading it before the sender closes the session.
pub struct WindowsFileReceiver {
    pipe: OwnedHandle,
    trusted: PathBuf,
    window: HWND,
    view: Option<HWND>,
    allow_open: bool,
    connected_at: Option<Instant>,
    replied: bool,
}

fn owned_window(hwnd: HWND) -> bool {
    let mut pid = 0;
    // SAFETY: Win32 validates HWNDs. We never dereference a window handle.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid)) == GetCurrentThreadId()
            && pid == GetCurrentProcessId()
    }
}

fn hit(window: HWND, view: HWND, screen: POINT) -> bool {
    // Hit-test only within the chosen top-level window, ignoring other
    // applications covering it. Never walk through a disabled child.
    let mut parent = window;
    for _ in 0..64 {
        let mut local = screen;
        // SAFETY: local is writable and HWNDs are checked on each step.
        unsafe {
            if !owned_window(parent)
                || !IsWindowEnabled(parent).as_bool()
                || !IsWindowVisible(parent).as_bool()
                || !ScreenToClient(parent, &mut local).as_bool()
            {
                return false;
            }
            let next = ChildWindowFromPointEx(parent, local, CWP_SKIPINVISIBLE);
            if next.is_invalid() {
                return false;
            }
            if next == parent {
                return parent == view;
            }
            parent = next;
        }
    }
    false
}

impl WindowsFileReceiver {
    /// Register one optional drop view and/or the app's document handler.
    /// The caller must own the windows on this thread and use physical pixels
    /// (per-monitor DPI awareness). The name is a local identifier, not a path.
    pub fn bind(
        name: &str,
        trusted: &Path,
        window: HWND,
        drop_view: Option<HWND>,
        allow_open: bool,
    ) -> io::Result<Self> {
        let name = pipe_name(name)?;
        if !trusted.is_absolute()
            || !trusted.is_file()
            || !owned_window(window)
            || (!allow_open && drop_view.is_none())
            || unsafe { GetAncestor(window, GA_ROOT) } != window
            || drop_view.is_some_and(|v| {
                !owned_window(v) || (v != window && !unsafe { IsChild(window, v) }.as_bool())
            })
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let trusted = trusted.canonicalize()?;
        Self::start_pipe(name, trusted, window, drop_view, allow_open)
    }

    fn start_pipe(
        name: HSTRING,
        trusted: PathBuf,
        window: HWND,
        drop_view: Option<HWND>,
        allow_open: bool,
    ) -> io::Result<Self> {
        // SAFETY: the name is NUL-terminated. The handle is exclusively
        // owned and not inheritable. Reject remote clients and pipe squatting.
        let pipe = unsafe {
            let handle = CreateNamedPipeW(
                &name,
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE
                    | PIPE_READMODE_MESSAGE
                    | PIPE_REJECT_REMOTE_CLIENTS
                    | PIPE_NOWAIT,
                1,
                128,
                MAX_REQUEST as u32,
                DEADLINE_MS,
                None,
            );
            if handle.is_invalid() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(handle.0)
        };
        let mut receiver = Self {
            pipe,
            trusted,
            window,
            view: drop_view,
            allow_open,
            connected_at: None,
            replied: false,
        };
        receiver.listen()?;
        Ok(receiver)
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.pipe.as_raw_handle())
    }

    fn listen(&mut self) -> io::Result<()> {
        self.connected_at = None;
        self.replied = false;
        // PIPE_NOWAIT returns immediately. ERROR_PIPE_CONNECTED includes
        // clients that connected between creation and ConnectNamedPipe.
        // A client that already left is disconnected by the next poll.
        if let Err(error) = unsafe { ConnectNamedPipe(self.handle(), None) } {
            if error.code() != ERROR_PIPE_LISTENING.to_hresult()
                && error.code() != ERROR_PIPE_CONNECTED.to_hresult()
                && error.code() != ERROR_NO_DATA.to_hresult()
            {
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn reset(&mut self) -> io::Result<bool> {
        let _ = unsafe { DisconnectNamedPipe(self.handle()) };
        self.listen()?;
        Ok(false)
    }

    fn matches(&self, request: &Delivery) -> bool {
        if self.window.0 as usize != request.window || !owned_window(self.window) {
            return false;
        }
        let mut bounds = RECT::default();
        let mut pid = 0;
        // SAFETY: only user32 queries, using stack-allocated outputs.
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground.is_invalid()
                || foreground.0 as usize != request.foreground
                || GetWindowThreadProcessId(foreground, Some(&mut pid)) == 0
                || pid == GetCurrentProcessId()
                || pid != request.foreground_pid
                || !IsWindowEnabled(self.window).as_bool()
                || !IsWindowVisible(self.window).as_bool()
                || IsIconic(self.window).as_bool()
                || GetWindowRect(self.window, &mut bounds).is_err()
                || [bounds.left, bounds.top, bounds.right, bounds.bottom] != request.bounds
            {
                return false;
            }
        }
        match request.destination {
            Destination::Open => self.allow_open,
            Destination::Drop([x, y]) => {
                let (Some(px), Some(py)) = (bounds.left.checked_add(x), bounds.top.checked_add(y))
                else {
                    return false;
                };
                x >= 0
                    && y >= 0
                    && px < bounds.right
                    && py < bounds.bottom
                    && self
                        .view
                        .is_some_and(|v| hit(self.window, v, POINT { x: px, y: py }))
            }
        }
    }

    /// Poll on the UI thread, for example from a short WM_TIMER handler.
    /// Returns true when the callback ran. The callback receives staged paths
    /// and a physical window-relative point, or None for an authorized open.
    /// Return true only on acceptance. A refusal after entering application
    /// code reports an unknown outcome so the client will not replay it.
    pub fn poll(
        &mut self,
        accept: impl FnOnce(&[String], Option<[i32; 2]>) -> bool,
    ) -> io::Result<bool> {
        let pipe = self.handle();
        // PIPE_NOWAIT reports a connected client as ERROR_PIPE_CONNECTED.
        // Keep its reply buffered until the client disconnects.
        match unsafe { ConnectNamedPipe(pipe, None) } {
            Ok(()) => return Ok(false),
            Err(e) if e.code() == ERROR_PIPE_LISTENING.to_hresult() => return Ok(false),
            Err(e) if e.code() == ERROR_NO_DATA.to_hresult() => return self.reset(),
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(e) => return Err(e.into()),
        }
        if self.connected_at.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(5) {
            return self.reset();
        }
        if self.replied {
            return Ok(false);
        }
        let mut available = 0;
        // Only this thread uses this handle. Never peek during pending I/O.
        if unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut available), None) }.is_err()
            || available as usize > MAX_REQUEST
        {
            return self.reset();
        }
        if available == 0 {
            return Ok(false);
        }
        let mut client = 0;
        if unsafe { GetNamedPipeClientProcessId(pipe, &mut client) }.is_err()
            || !executable_matches(client, &self.trusted)
        {
            return self.reset();
        }
        let mut bytes = vec![0; available as usize];
        let mut count = 0;
        if let Err(e) = unsafe { ReadFile(pipe, Some(&mut bytes), Some(&mut count), None) } {
            if e.code() == ERROR_NO_DATA.to_hresult() {
                return Ok(false);
            }
            return self.reset();
        }
        if count != available {
            return self.reset();
        }
        let Ok(request) = serde_json::from_slice::<Delivery>(&bytes) else {
            return self.reset();
        };
        let mut invoked = false;
        let reply = if !(1..=32).contains(&request.files.len())
            || !request.files.iter().all(|file| {
                let path = Path::new(file);
                path.is_absolute() && path.symlink_metadata().is_ok_and(|m| m.is_file())
            })
            || !self.matches(&request)
            || unsafe { GetTickCount64() } >= request.expires_ms
            || !matches!(unsafe { ConnectNamedPipe(pipe, None) }, Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult())
            || unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut available), None) }.is_err()
            || available != 0
        {
            UNAVAILABLE
        } else {
            let (point, success) = match request.destination {
                Destination::Open => (None, DISPATCHED),
                Destination::Drop(point) => (Some(point), ACCEPTED),
            };
            invoked = true;
            if accept(&request.files, point) && self.matches(&request) {
                success
            } else {
                UNKNOWN
            }
        };
        self.replied = true;
        let mut written = 0;
        // A lost response after the callback must never cause a second call.
        if unsafe { WriteFile(pipe, Some(reply), Some(&mut written), None) }.is_err()
            || written != reply.len() as u32
        {
            self.reset()?;
        }
        Ok(invoked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_pipe_rejects_wrong_pid_then_serves_consecutive_requests_without_a_desktop() {
        let pid = std::process::id();
        let name = format!("alice_receiver_test_{pid}");
        let trusted = std::env::current_exe().unwrap().canonicalize().unwrap();
        let mut server = WindowsFileReceiver::start_pipe(
            pipe_name(&name).unwrap(),
            trusted,
            HWND::default(),
            None,
            true,
        )
        .unwrap();
        // No HWND or files are needed to test the actual client/server
        // transport. The receiver must explicitly reject each empty request.
        assert!(connect(0, &name).is_err());
        let data = serde_json::to_vec(&Delivery {
            window: 0,
            foreground: 0,
            foreground_pid: 0,
            bounds: [0; 4],
            expires_ms: u64::MAX,
            destination: Destination::Open,
            files: Vec::new(),
        })
        .unwrap();
        let client = std::thread::spawn(move || {
            for _ in 0..2 {
                let pipe = connect(pid, &name).unwrap();
                assert_eq!(
                    transact(&pipe, &data, DISPATCHED).unwrap(),
                    ComputerExecutionOutcome::Unsupported
                );
            }
        });
        let start = Instant::now();
        while !client.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(10));
            assert!(!server
                .poll(|_, _| panic!("empty request was delivered"))
                .unwrap());
            std::thread::sleep(Duration::from_millis(2));
        }
        client.join().unwrap();
    }
}

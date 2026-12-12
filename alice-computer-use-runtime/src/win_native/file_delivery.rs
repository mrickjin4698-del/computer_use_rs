//! One bounded request to a cooperating process. No shell, synthetic drag,
//! general clipboard, global window messages, or fallback to another app.
use super::{background::BackgroundTarget, *};
use alice_computer_files::Root;
use alice_computer_use_core::FileDestination;
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
};
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{
        Foundation::{ERROR_IO_PENDING, ERROR_PIPE_BUSY, WAIT_OBJECT_0},
        Storage::FileSystem::{FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION},
        System::{
            Pipes::{
                GetNamedPipeServerProcessId, SetNamedPipeHandleState, TransactNamedPipe,
                WaitNamedPipeW, PIPE_READMODE_MESSAGE,
            },
            SystemInformation::GetTickCount64,
            Threading::{CreateEventW, WaitForSingleObject},
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        },
    },
};

mod receiver;
pub use receiver::WindowsFileReceiver;

const MAX_REQUEST: usize = 64 * 1024;
const DEADLINE_MS: u32 = 3_000;
const ACCEPTED: &[u8] = b"accepted";
const DISPATCHED: &[u8] = b"dispatched";
const UNAVAILABLE: &[u8] = b"unavailable";
const UNKNOWN: &[u8] = b"unknown";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    window: usize,
    foreground: usize,
    foreground_pid: u32,
    bounds: [i32; 4],
    expires_ms: u64,
    destination: Destination,
    files: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
enum Destination {
    Open,
    Drop([i32; 2]),
}

fn pipe_name(name: &str) -> io::Result<HSTRING> {
    if !(1..=128).contains(&name.len())
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(HSTRING::from(format!(r"\\.\pipe\alice-files-{name}")))
}

fn executable_matches(pid: u32, trusted: &Path) -> bool {
    trusted.is_absolute()
        && process_image_path(pid)
            .and_then(|path| Path::new(&path).canonicalize().ok())
            .is_some_and(|actual| actual == trusted)
}

fn denied() -> ComputerError {
    ComputerError::AccessDenied("Desktop file grant or session limit refused delivery".into())
}

fn unavailable() -> ComputerError {
    background::unavailable("No authorized file receiver for this Windows target")
}

fn connect(pid: u32, name: &str) -> Result<File, ComputerError> {
    let name = pipe_name(name).map_err(|_| unavailable())?;
    let open = || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .open(PathBuf::from(name.to_os_string()))
    };
    // An immediately preceding client may be waiting for the UI thread
    // to reset its instance. Only wait before sending any request.
    let file = match open() {
        Ok(file) => file,
        Err(e)
            if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                && unsafe { WaitNamedPipeW(&name, 300) }.as_bool() =>
        {
            open().map_err(|_| unavailable())?
        }
        Err(_) => return Err(unavailable()),
    };
    let handle = HANDLE(file.as_raw_handle());
    let mut peer = 0;
    // SAFETY: file owns the handle and peer/mode are live for the calls.
    unsafe {
        GetNamedPipeServerProcessId(handle, &mut peer).map_err(|_| unavailable())?;
        if peer != pid {
            return Err(unavailable());
        }
        SetNamedPipeHandleState(handle, Some(&PIPE_READMODE_MESSAGE), None, None)
            .map_err(|_| unavailable())?;
    }
    Ok(file)
}

// Once TransactNamedPipe starts, a timeout or malformed response cannot
// establish that no callback ran. Retain copies and never resend the message.
fn transact(
    pipe: &File,
    bytes: &[u8],
    expected: &[u8],
) -> Result<ComputerExecutionOutcome, ComputerError> {
    if bytes.len() > MAX_REQUEST {
        return Err(denied());
    }
    let handle = HANDLE(pipe.as_raw_handle());
    let mut reply = [0u8; 32];
    let mut count = 0;
    use ComputerExecutionOutcome::{OutcomeUnknown, Performed, Unsupported};
    // SAFETY: all buffers, event and OVERLAPPED live until kernel completion,
    // including when cancellation races normal completion. One operation only.
    unsafe {
        let event = CreateEventW(None, true, false, PCWSTR::null()).map_err(|_| unavailable())?;
        let _event = OwnedHandle::from_raw_handle(event.0);
        let mut task = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        if let Err(error) = TransactNamedPipe(
            handle,
            Some(bytes.as_ptr().cast()),
            bytes.len() as u32,
            Some(reply.as_mut_ptr().cast()),
            reply.len() as u32,
            &mut count,
            Some(&mut task),
        ) {
            if error.code() != ERROR_IO_PENDING.to_hresult() {
                return Ok(OutcomeUnknown);
            }
            if WaitForSingleObject(event, DEADLINE_MS + 500) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(handle, Some(&task));
                let _ = GetOverlappedResult(handle, &task, &mut count, true);
                return Ok(OutcomeUnknown);
            }
        }
        if GetOverlappedResult(handle, &task, &mut count, true).is_err() {
            return Ok(OutcomeUnknown);
        }
    }
    Ok(match &reply[..count as usize] {
        response if response == expected => Performed,
        UNAVAILABLE => Unsupported,
        _ => OutcomeUnknown,
    })
}

impl WinNativeBackend {
    pub(super) fn deliver_files_background(
        &mut self,
        session: &ComputerSessionId,
        request: &ComputerExecutionRequest,
    ) -> Result<ComputerExecutionResult, ComputerError> {
        use ComputerExecutionOutcome::{OutcomeUnknown, Performed, Unsupported};
        let start = Instant::now();
        let ComputerExecutionIntent::Pixel {
            action: ComputerAction::DeliverFiles { files, destination },
            target_window_id: Some(window),
            target_application: None,
        } = &request.intent
        else {
            return Err(unavailable());
        };
        let target = BackgroundTarget::bind(self, window)?;
        let b = target.bounds;
        let (destination, expected, detail) = match destination {
            FileDestination::OpenDocuments => {
                let grant = std::env::var_os("ALICE_COMPUTER_DESKTOP_OPEN_APP")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .and_then(|p| p.canonicalize().ok())
                    .ok_or_else(unavailable)?;
                if !executable_matches(target.pid, &grant) {
                    return Err(unavailable());
                }
                (
                    Destination::Open,
                    DISPATCHED,
                    "backend=win-native; route=background_open_files",
                )
            }
            FileDestination::DropAt(p) => {
                if !(0.0..(b.right as f64 - b.left as f64)).contains(&p.x)
                    || !(0.0..(b.bottom as f64 - b.top as f64)).contains(&p.y)
                {
                    return Err(ComputerError::InvalidCoordinate(
                        "Drop point outside window".into(),
                    ));
                }
                (
                    Destination::Drop([p.x as i32, p.y as i32]),
                    ACCEPTED,
                    "backend=win-native; route=background_drop_files",
                )
            }
        };
        let grant = Root::configured("ALICE_COMPUTER_DESKTOP_FILE_ROOT").ok_or_else(denied)?;
        let staged = self
            .deliveries
            .entry(session.clone())
            .or_default()
            .stage(&grant, files)
            .map_err(|_| denied())?;
        let name = std::env::var("ALICE_COMPUTER_DESKTOP_DROP_PIPE").map_err(|_| unavailable())?;
        let pipe = connect(target.pid, &name)?;
        let payload = serde_json::to_vec(&Delivery {
            window: target.hwnd.0 as usize,
            foreground: target.foreground.0 as usize,
            foreground_pid: target.foreground_pid,
            bounds: [b.left, b.top, b.right, b.bottom],
            expires_ms: unsafe { GetTickCount64() } + u64::from(DEADLINE_MS),
            destination,
            files: staged.files.clone(),
        })
        .map_err(|_| denied())?;
        target.check()?;
        let policy_ms = start.elapsed().as_millis();
        let call = Instant::now();
        let mut outcome = transact(&pipe, &payload, expected)?;
        if outcome != Unsupported {
            self.deliveries
                .get_mut(session)
                .expect("session store")
                .retain(staged);
            if target.check().is_err() {
                outcome = OutcomeUnknown;
            }
        }
        let verified = outcome == Performed && matches!(destination, Destination::Drop(_));
        let verification = ComputerExecutionVerification {
            verified,
            kind: verified.then_some(ComputerExecutionVerificationKind::FileDropAccepted),
            detail: Some(detail.into()),
            ..Default::default()
        };
        let elapsed = call.elapsed().as_millis();
        Ok(ComputerExecutionResult {
            requested_intent: request.intent.clone(),
            selected_strategy: request.strategy,
            attempts: vec![ComputerExecutionAttempt {
                method: ComputerExecutionMethod::PixelAction,
                outcome,
                semantic_element_id: None,
                pixel_target: None,
                verification: verification.clone(),
                generation_before: None,
                generation_after: None,
                timing_ms: elapsed,
                detail: Some(detail.into()),
            }],
            final_outcome: outcome,
            semantic_element_id: None,
            pixel_target: None,
            verification,
            fallback_used: false,
            generation_before: None,
            generation_after: None,
            timing: ComputerExecutionTiming {
                policy_ms,
                pixel_attempt_ms: elapsed,
                total_ms: start.elapsed().as_millis(),
                ..Default::default()
            },
            explanation: match outcome {
                Performed if verified => "The registered view accepted the file copies.",
                Performed => {
                    "The application accepted the open request. Check the imported documents."
                }
                Unsupported => "The receiver refused this destination.",
                _ => "File delivery outcome unknown. Inspect the recipient before continuing.",
            }
            .into(),
            security: Some(target.security),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pipe_configuration_is_a_local_name_only() {
        assert!(pipe_name("Fixture_9-abc").is_ok());
        for invalid in [
            "",
            "..",
            "a/b",
            r"\\remote\pipe\x",
            "a\0b",
            &"x".repeat(129),
        ] {
            assert!(pipe_name(invalid).is_err());
        }
    }
}

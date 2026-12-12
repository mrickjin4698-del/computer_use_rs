//! View drops have no fallback to document opening, the general pasteboard
//! or global input. Use the process and window bound by the broker.
use super::{window_capture::WindowTarget, *};
use alice_computer_files::Root;
use alice_computer_use_core::FileDestination;
use serde_json::{json, Value};
use std::{os::fd::AsRawFd, process::Stdio};

fn unavailable() -> ComputerError {
    ComputerError::Unsupported {
        capability: "background_file_delivery".into(),
        detail: "No authorized background receiver for this window and operation".into(),
    }
}

fn unknown() -> ComputerError {
    ComputerError::Backend(
        "OUTCOME_UNKNOWN: file delivery interrupted, inspect the receiving app before continuing"
            .into(),
    )
}

fn denied() -> ComputerError {
    ComputerError::AccessDenied(
        "Check the desktop file grant, session limits and application permissions".into(),
    )
}

impl MacNativeBackend {
    pub(super) fn deliver_files(
        &mut self,
        session: &ComputerSessionId,
        target: &WindowRecord,
        files: &[String],
        destination: &FileDestination,
    ) -> Result<ComputerExecutionVerification, ComputerError> {
        // Use the same observation as the broker. Both Swift routes also
        // check NSWorkspace immediately before and after delivery.
        let front = self.foreground_window()?;
        let binding = WindowTarget::parse(&target.id)?;
        if target.active
            || target.process_id == front.process_id
            || binding.pid as u32 != target.process_id
        {
            return Err(unavailable());
        }
        if let FileDestination::DropAt(p) = destination {
            if !(0.0..target.bounds.size.width).contains(&p.x)
                || !(0.0..target.bounds.size.height).contains(&p.y)
            {
                return Err(ComputerError::InvalidCoordinate(
                    "Drop point outside window".into(),
                ));
            }
        }
        let root = Root::configured("ALICE_COMPUTER_DESKTOP_FILE_ROOT").ok_or_else(denied)?;
        let staged = self
            .deliveries
            .entry(session.clone())
            .or_default()
            .stage(&root, files)
            .map_err(|_| denied())?;
        if binding.bounds()? != target.bounds || self.foreground_window()?.id != front.id {
            return Err(ComputerError::TargetUnavailable(
                "File target or foreground changed".into(),
            ));
        }

        let result = match destination {
            FileDestination::OpenDocuments => {
                open_documents(binding, front.process_id, &staged.files)
            }
            FileDestination::DropAt(point) => drop_files(
                binding,
                front.process_id,
                target.bounds.size,
                point,
                &staged.files,
            ),
        };
        // A recipient may read the files lazily even after a lost response.
        if result.is_ok()
            || result.as_ref().is_err_and(|e| {
                execution_outcome_from_error(e) == ComputerExecutionOutcome::OutcomeUnknown
            })
        {
            self.deliveries
                .get_mut(session)
                .expect("session store")
                .retain(staged);
        }
        result?;
        if !self.foreground_window().is_ok_and(|w| w.id == front.id)
            || binding.bounds().ok() != Some(target.bounds)
        {
            return Err(unknown());
        }
        match destination {
            FileDestination::OpenDocuments => Ok(pixel_execution_verification(
                "backend=mac-native; route=background_open_files",
            )),
            FileDestination::DropAt(_) => Ok(ComputerExecutionVerification {
                kind: Some(ComputerExecutionVerificationKind::FileDropAccepted),
                verified: true,
                detail: Some("backend=mac-native; route=background_drop_files".into()),
                ..Default::default()
            }),
        }
    }
}

fn open_documents(
    target: WindowTarget,
    foreground_pid: u32,
    files: &[String],
) -> Result<(), ComputerError> {
    let mut path = swift_capture_helper_path().ok_or_else(unavailable)?;
    if path.is_dir() {
        path.push("Contents/MacOS/alice-computer-native");
    }
    // Send private paths on stdin only. This capability is not part of the
    // capture service's reusable socket protocol.
    let mut child = Command::new(path)
        .arg("--open-documents")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| unavailable())?;
    let request = json!({
        "pid":target.pid, "window_id":target.number,
        "foreground_pid":foreground_pid, "files":files,
    });
    let result = (|| {
        writeln!(child.stdin.take().ok_or_else(unknown)?, "{request}").map_err(|_| unknown())?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().map_err(|_| unknown())? {
                if !status.success() {
                    return Err(unknown());
                }
                break;
            }
            if Instant::now() >= deadline {
                return Err(unknown());
            }
            thread::sleep(Duration::from_millis(10));
        }
        receipt(child.stdout.take().ok_or_else(unknown)?, "dispatched")
    })();
    if result.is_err() && child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn drop_files(
    target: WindowTarget,
    foreground_pid: u32,
    size: Size,
    point: &Point,
    files: &[String],
) -> Result<(), ComputerError> {
    let path = PathBuf::from(
        std::env::var_os("ALICE_COMPUTER_DESKTOP_DROP_SOCKET").ok_or_else(unavailable)?,
    );
    if !path.is_absolute() {
        return Err(unavailable());
    }
    let mut stream = UnixStream::connect(path).map_err(|_| unavailable())?;
    if !peer_matches(&stream, target.pid) {
        return Err(unavailable());
    }
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|_| unavailable())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .map_err(|_| unavailable())?;
    let message = json!({
        "window_id":target.number, "foreground_pid":foreground_pid,
        "width":size.width, "height":size.height,
        "x":point.x, "y":point.y, "files":files,
    });
    writeln!(stream, "{message}").map_err(|_| unknown())?;
    receipt(stream, "accepted")
}

fn peer_matches(stream: &UnixStream, expected: i32) -> bool {
    let socket = stream.as_raw_fd();
    let mut pid: libc::pid_t = 0;
    let mut uid = 0;
    let mut gid = 0;
    let mut length = std::mem::size_of_val(&pid) as libc::socklen_t;
    // SAFETY: stream owns the descriptor and each output has the system ABI type.
    unsafe {
        libc::getpeereid(socket, &mut uid, &mut gid) == 0
            && uid == libc::geteuid()
            && libc::getsockopt(
                socket,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                std::ptr::addr_of_mut!(pid).cast(),
                &mut length,
            ) == 0
            && length as usize == std::mem::size_of_val(&pid)
            && pid == expected
    }
}

fn receipt(input: impl Read, expected: &str) -> Result<(), ComputerError> {
    let mut line = String::new();
    BufReader::new(input.take(128))
        .read_line(&mut line)
        .map_err(|_| unknown())?;
    if !line.ends_with('\n') {
        return Err(unknown());
    }
    let reply: Value = serde_json::from_str(&line).map_err(|_| unknown())?;
    match reply["status"].as_str() {
        Some(status) if status == expected => Ok(()),
        Some("unavailable") => Err(unavailable()),
        Some("denied") => Err(denied()),
        _ => Err(unknown()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_receipt_or_lost_reply_never_certifies_a_drop() {
        for input in [
            "",
            "{\"status\":\"accepted\"}",
            "{\"status\":\"dispatched\"}\n",
            "private\n",
        ] {
            let error = receipt(input.as_bytes(), "accepted").unwrap_err();
            assert_eq!(
                execution_outcome_from_error(&error),
                ComputerExecutionOutcome::OutcomeUnknown
            );
            assert!(!error.to_string().contains("private"));
        }
        assert!(receipt(b"{\"status\":\"accepted\"}\n".as_slice(), "accepted").is_ok());
    }
}

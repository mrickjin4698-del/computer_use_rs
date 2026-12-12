//! A single flattened CDP connection. Only a managed Chromium process may
//! be configured globally or shut down by this transport.

mod dialog;
mod download;
mod events;
mod profile;
#[cfg(test)]
mod recovery_tests;

use crate::{request::BrowserProfile, Error, Result};
pub(crate) use dialog::Dialog;
use dialog::Dialogs;
use profile::Profile;
use serde_json::{json, Value};
use std::{
    env,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tungstenite::{client::client_with_config, protocol::WebSocketConfig, Message, WebSocket};

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST: usize = 4 * 1024 * 1024;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
const MAX_PORT_FILE: u64 = 256;

fn executable() -> Result<PathBuf> {
    let missing = || {
        Error::new(
            "BROWSER_NOT_FOUND",
            "Set ALICE_COMPUTER_BROWSER_PATH to the absolute path of a Chromium executable",
        )
    };
    if let Some(value) = env::var_os("ALICE_COMPUTER_BROWSER_PATH") {
        let path = PathBuf::from(value);
        #[cfg(windows)]
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(missing());
        }
        return (path.is_absolute() && path.is_file())
            .then_some(path)
            .ok_or_else(missing);
    }
    #[cfg(target_os = "macos")]
    let mut candidates = std::iter::once(PathBuf::from("/Applications"))
        .chain(env::var_os("HOME").map(|home| PathBuf::from(home).join("Applications")))
        .flat_map(|dir| {
            [
                "Google Chrome",
                "Microsoft Edge",
                "Chromium",
                "Brave Browser",
            ]
            .into_iter()
            .map(move |name| dir.join(format!("{name}.app/Contents/MacOS/{name}")))
        });
    #[cfg(windows)]
    let mut candidates = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(env::var_os)
        .flat_map(|dir| {
            [
                "Google/Chrome/Application/chrome.exe",
                "Microsoft/Edge/Application/msedge.exe",
                "Chromium/Application/chrome.exe",
                "BraveSoftware/Brave-Browser/Application/brave.exe",
            ]
            .into_iter()
            .map(move |name| PathBuf::from(&dir).join(name))
        });
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut candidates = [
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/microsoft-edge",
        "/usr/bin/brave-browser",
        "/snap/bin/chromium",
    ]
    .into_iter()
    .map(PathBuf::from);
    candidates
        .find(|p| p.is_absolute() && p.is_file())
        .ok_or_else(missing)
}

fn endpoint<'a>(digits: &str, path: &'a str) -> Option<(u16, &'a str)> {
    if digits.len() > 5 || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = digits.parse().ok()?;
    let guid = path.strip_prefix("/devtools/browser/")?;
    if port < 1024 || guid.len() != 36 {
        return None;
    }
    for (i, byte) in guid.bytes().enumerate() {
        let valid = match i {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        };
        if !valid {
            return None;
        }
    }
    Some((port, path))
}

/// Chrome writes a port and a browser-scoped path, never a host or a URL.
fn parse_port_file(text: &str) -> Option<(u16, &str)> {
    let mut lines = text.lines();
    let endpoint = endpoint(lines.next()?, lines.next()?)?;
    lines.next().is_none().then_some(endpoint)
}

/// Match the literal local address before parsing. URL parsers can normalize
/// alternate hosts, dot segments and whitespace into otherwise valid values.
fn parse_existing_endpoint(text: &str) -> Option<(u16, &str)> {
    let suffix = text.strip_prefix("ws://127.0.0.1:")?;
    let (port, path) = suffix.split_at(suffix.find('/')?);
    endpoint(port, path)
}

fn read_port_file(path: &Path) -> Option<(u16, String)> {
    let mut text = String::new();
    profile::open_port_file(path)
        .ok()?
        .take(MAX_PORT_FILE + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 > MAX_PORT_FILE {
        return None;
    }
    let (port, endpoint) = parse_port_file(&text)?;
    Some((port, endpoint.to_owned()))
}

fn attach_denied() -> Error {
    Error::new(
        "BROWSER_ATTACH_DENIED",
        "Existing browser access requires a host-authorized local browser endpoint",
    )
}

type Socket = WebSocket<DeadlineStream>;

/// Capture the exact port and browser UUID once, at initial authorization.
/// Neither environment variables nor profile files are recovery inputs.
struct Endpoint {
    port: u16,
    path: String,
}

fn attach() -> Result<(Endpoint, Socket)> {
    let text = env::var("ALICE_COMPUTER_BROWSER_WS_ENDPOINT").map_err(|_| attach_denied())?;
    let (port, path) = parse_existing_endpoint(&text).ok_or_else(attach_denied)?;
    let endpoint = Endpoint {
        port,
        path: path.to_owned(),
    };
    let socket = connect(&endpoint, Instant::now() + CALL_TIMEOUT).map_err(|_| {
        Error::new(
            "BROWSER_ATTACH_FAILED",
            "Could not connect to the authorized local browser",
        )
    })?;
    Ok((endpoint, socket))
}

fn launch_failed() -> Error {
    Error::new(
        "BROWSER_LAUNCH_FAILED",
        "Could not start isolated Chromium or connect to its local debugging endpoint",
    )
}

/// Own the child before waiting for its port so all early returns reap it.
struct BrowserProcess {
    child: Child,
    profile: Profile,
}

impl BrowserProcess {
    fn start(profile: Profile, headless: bool) -> Result<Self> {
        let path = executable()?;
        let mut dir = std::ffi::OsString::from("--user-data-dir=");
        dir.push(profile.path());
        let mut command = Command::new(path);
        remove_browser_env(&mut command, env::vars_os().map(|(key, _)| key));
        if headless {
            command.arg("--headless=new");
        }
        let child = command
            .arg(dir)
            .args([
                "--window-size=1280,800",
                "--remote-debugging-address=127.0.0.1",
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-sync",
                "about:blank",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| launch_failed())?;
        Ok(Self { child, profile })
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn connect(&mut self) -> Result<(Endpoint, Socket)> {
        let deadline = Instant::now() + LAUNCH_TIMEOUT;
        let file = self.profile.path().join(profile::PORT_FILE);
        let (port, path) = loop {
            if !self.running() {
                return Err(launch_failed());
            }
            if Instant::now() >= deadline {
                return Err(Error::new(
                    "BROWSER_TIMEOUT",
                    "Chromium did not publish its debugging endpoint in time",
                ));
            }
            if let Some(endpoint) = read_port_file(&file) {
                break endpoint;
            }
            thread::sleep(Duration::from_millis(25));
        };
        let endpoint = Endpoint { port, path };
        let socket = connect(&endpoint, deadline)?;
        Ok((endpoint, socket))
    }
}

fn remove_browser_env(command: &mut Command, keys: impl Iterator<Item = std::ffi::OsString>) {
    // Never pass host capabilities (including the attachment endpoint) to Chromium.
    for key in keys {
        if key
            .to_ascii_uppercase()
            .as_encoded_bytes()
            .starts_with(b"ALICE_COMPUTER_BROWSER_")
        {
            command.env_remove(key);
        }
    }
}

fn connect(endpoint: &Endpoint, deadline: Instant) -> Result<Socket> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    let socket =
        TcpStream::connect_timeout(&addr, deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| launch_failed())?;
    socket.set_nodelay(true).map_err(|_| launch_failed())?;
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_RESPONSE))
        .max_message_size(Some(MAX_RESPONSE))
        .max_write_buffer_size(MAX_REQUEST + 64 * 1024);
    // Use the connected socket directly. No proxy, origin override or redirects.
    let (ws, _) = client_with_config(
        format!("ws://{addr}{}", endpoint.path),
        DeadlineStream {
            socket: Stream::Tcp(socket),
            deadline,
        },
        Some(config),
    )
    .map_err(|_| launch_failed())?;
    Ok(ws)
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        if self.running() && self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
        // Only now release the named profile lock or remove the temporary directory.
    }
}

enum Stream {
    Tcp(TcpStream),
    #[cfg(test)]
    Scripted(recovery_tests::Script),
}

/// A fixed OS socket timeout alone resets after every fragment. Check the
/// same absolute deadline for each read and write, including the handshake.
struct DeadlineStream {
    socket: Stream,
    deadline: Instant,
}

impl DeadlineStream {
    fn remaining(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(remaining)
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        match &mut self.socket {
            Stream::Tcp(socket) => {
                socket.set_read_timeout(Some(remaining))?;
                socket.read(buf)
            }
            #[cfg(test)]
            Stream::Scripted(script) => script.read(buf),
        }
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        match &mut self.socket {
            Stream::Tcp(socket) => {
                socket.set_write_timeout(Some(remaining))?;
                socket.write(buf)
            }
            #[cfg(test)]
            Stream::Scripted(script) => script.sent.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.socket {
            Stream::Tcp(socket) => socket.flush(),
            #[cfg(test)]
            Stream::Scripted(script) => script.sent.flush(),
        }
    }
}

fn transport_error(error: tungstenite::Error) -> Error {
    match error {
        tungstenite::Error::Io(error)
            if matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            timeout()
        }
        tungstenite::Error::Capacity(_) => Error::unknown(
            "BROWSER_RESPONSE_TOO_LARGE",
            "Chromium exceeded the message limit",
        ),
        _ => Error::unknown(
            "BROWSER_DISCONNECTED",
            "Lost the browser connection during a command",
        ),
    }
}

fn timeout() -> Error {
    Error::unknown(
        "BROWSER_TIMEOUT",
        "Timed out waiting for a browser response",
    )
}

fn invalid_response() -> Error {
    Error::unknown(
        "BROWSER_PROTOCOL_ERROR",
        "Invalid or mismatched browser response",
    )
}

#[cfg(test)]
fn response(
    text: &str,
    id: u64,
    session: Option<&str>,
    dialogs: &mut Dialogs,
) -> Result<Option<Value>> {
    route_packet(
        text,
        id,
        session,
        dialogs,
        &mut download::Downloads::default(),
        None,
    )
}

fn route_packet(
    text: &str,
    id: u64,
    session: Option<&str>,
    dialogs: &mut Dialogs,
    downloads: &mut download::Downloads,
    events: Option<&mut events::Journal>,
) -> Result<Option<Value>> {
    let mut packet: Value = serde_json::from_str(text).map_err(|_| invalid_response())?;
    if packet.get("id").is_none() && packet["method"].is_string() {
        if let Some(events) = events {
            events.record(&packet);
        }
        downloads.event(&packet);
        dialogs.event(&packet, id, session)?;
        return Ok(None);
    }
    let reply_id = packet["id"].as_u64().ok_or_else(invalid_response)?;
    let late = dialogs.take_interrupted(reply_id);
    if (reply_id != id && late.is_none())
        || (packet.get("error").is_some() && packet.get("result").is_some())
    {
        return Err(invalid_response());
    }
    let session = late.as_deref().or(session);
    if let Some(actual) = packet.get("sessionId") {
        if !actual.is_string() || actual.as_str() != session {
            return Err(invalid_response());
        }
    }
    if let Some(code) = packet["error"]["code"].as_i64() {
        // A rejected command can omit sessionId if its target detached.
        if late.is_some() {
            return Ok(None);
        }
        // Chromium errors can contain page text, URLs, and script arguments.
        return Err(Error::new(
            "BROWSER_CDP_ERROR",
            format!("Chromium rejected the request ({code})"),
        ));
    }
    if packet["sessionId"].as_str() != session || !packet["result"].is_object() {
        return Err(invalid_response());
    }
    Ok(late.is_none().then(|| packet["result"].take()))
}

/// Ownership, the profile lock and the authorized endpoint outlive a socket.
struct Binding {
    endpoint: Endpoint,
    process: Option<BrowserProcess>,
}

/// Everything keyed by a CDP request or flattened session ID belongs to
/// exactly one socket. Dropping it discards pending and late replies alike.
struct Connection {
    socket: Socket,
    dialogs: Dialogs,
    downloads: download::Downloads,
    events: Option<events::Journal>,
}

impl Connection {
    fn new(socket: Socket) -> Self {
        Self {
            socket,
            dialogs: Dialogs::default(),
            downloads: download::Downloads::default(),
            events: None,
        }
    }
}

pub(crate) struct Transport {
    connection: Option<Connection>,
    binding: Option<Binding>,
    next_id: u64,
}

fn reconnect_failed() -> Error {
    Error::new(
        "BROWSER_RECONNECT_FAILED",
        "Could not reconnect to the original browser",
    )
}

impl Transport {
    pub(crate) fn launch(profile: &BrowserProfile, headless: bool) -> Result<Self> {
        if !headless && env::var("ALICE_COMPUTER_BROWSER_DESKTOP").as_deref() != Ok("1") {
            return Err(Error::new(
                "BROWSER_DESKTOP_DENIED",
                "The host has not enabled visible browser windows",
            ));
        }
        let profile = match profile {
            BrowserProfile::Existing {} => {
                let (endpoint, socket) = attach()?;
                return Ok(Self::new(endpoint, socket, None));
            }
            BrowserProfile::IsolatedNew {} => Profile::temporary()?,
            BrowserProfile::IsolatedNamed { name } => Profile::named(name)?,
        };
        let mut process = BrowserProcess::start(profile, headless)?;
        let (endpoint, socket) = process.connect()?;
        let mut transport = Self::new(endpoint, socket, Some(process));
        transport.deny_downloads()?;
        Ok(transport)
    }

    fn new(endpoint: Endpoint, socket: Socket, process: Option<BrowserProcess>) -> Self {
        Self {
            binding: Some(Binding { endpoint, process }),
            connection: Some(Connection::new(socket)),
            next_id: 1,
        }
    }

    fn owned(&self) -> bool {
        self.binding.as_ref().is_some_and(|b| b.process.is_some())
    }

    pub(crate) fn owned_pid(&mut self) -> Option<u32> {
        let process = self.binding.as_mut()?.process.as_mut()?;
        process.running().then(|| process.child.id())
    }

    fn terminate(&mut self) {
        self.connection.take();
        self.binding.take();
    }

    pub(crate) fn is_alive(&mut self) -> bool {
        self.connection.is_some() && self.can_reconnect()
    }

    /// An external process can only be checked by an explicit connection
    /// attempt. For a managed process, never redial a dead child's port.
    pub(crate) fn can_reconnect(&mut self) -> bool {
        self.binding
            .as_mut()
            .is_some_and(|b| b.process.as_mut().is_none_or(BrowserProcess::running))
    }

    pub(crate) fn reconnect(&mut self) -> Result<()> {
        self.reconnect_with(connect)
    }

    fn reconnect_with(
        &mut self,
        dial: impl FnOnce(&Endpoint, Instant) -> Result<Socket>,
    ) -> Result<()> {
        if let Some(conn) = &self.connection {
            conn.dialogs.guard_reconnect()?;
        }
        if !self.can_reconnect() {
            return Err(reconnect_failed());
        }
        // A failed handshake must not retire a healthy session. Never
        // retry the command that lost its reply, even on a fresh socket.
        let binding = self.binding.as_ref().ok_or_else(reconnect_failed)?;
        let socket = dial(&binding.endpoint, Instant::now() + CALL_TIMEOUT)
            .map_err(|_| reconnect_failed())?;
        if !self.can_reconnect() {
            return Err(reconnect_failed());
        }
        self.connection = Some(Connection::new(socket));
        if self.owned() {
            self.deny_downloads()?;
        }
        Ok(())
    }

    pub(crate) fn dialog(&self, session: &str) -> Option<Dialog> {
        self.connection.as_ref()?.dialogs.get(session).cloned()
    }

    pub(crate) fn handle_dialog(
        &mut self,
        session: &str,
        dialog_id: &str,
        accept: bool,
        prompt_text: Option<&str>,
    ) -> Result<()> {
        let params = self
            .connection
            .as_ref()
            .ok_or_else(dialog::stale)?
            .dialogs
            .answer(session, dialog_id, accept, prompt_text)?;
        self.send(Some(session), "Page.handleJavaScriptDialog", params)?;
        if let Some(conn) = self.connection.as_mut() {
            conn.dialogs.answered(session, dialog_id);
        }
        Ok(())
    }

    pub(crate) fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        if let Some(conn) = self.connection.as_ref() {
            conn.dialogs.guard(session)?;
        }
        self.send(session, method, params)
    }

    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let owned = self.owned();
        let Some(conn) = self.connection.as_mut() else {
            return Err(Error::new(
                "BROWSER_DISCONNECTED",
                "Use browser_reconnect or close this browser session",
            ));
        };
        if !owned && !allowed_attached_command(session, method) {
            return Err(attach_denied());
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut packet = json!({"id":id, "method":method});
        if let Some(session) = session {
            packet["sessionId"] = json!(session);
        }
        packet["params"] = params;
        let text = packet.to_string();
        drop(packet);
        if text.len() > MAX_REQUEST {
            return Err(Error::new(
                "BROWSER_REQUEST_TOO_LARGE",
                "Browser command exceeds 4 MiB",
            ));
        }
        let result = exchange(conn, text, id, session);
        if result
            .as_ref()
            .is_err_and(|e| e.outcome_unknown && e.code != dialog::OPEN)
        {
            // An abandoned reply must never be mistaken for another action.
            self.connection.take();
        }
        result
    }
}

fn allowed_attached_command(session: Option<&str>, method: &str) -> bool {
    if session.is_some() {
        // A flattened sessionId alone does not imply a tab-local effect.
        return matches!(
            method,
            "DOM.describeNode"
                | "DOM.focus"
                | "Input.dispatchKeyEvent"
                | "Input.dispatchMouseEvent"
                | "Input.insertText"
                | "Page.captureScreenshot"
                | "Page.close"
                | "Page.createIsolatedWorld"
                | "Page.enable"
                | "Page.getFrameTree"
                | "Page.handleJavaScriptDialog"
                | "Page.navigate"
                | "Runtime.callFunctionOn"
                | "Runtime.releaseObject"
                | "Runtime.releaseObjectGroup"
        );
    }
    matches!(
        method,
        "Target.getTargets"
            | "Target.attachToTarget"
            | "Target.detachFromTarget"
            | "Target.createTarget"
            | "Target.activateTarget"
    )
}

fn exchange(conn: &mut Connection, text: String, id: u64, session: Option<&str>) -> Result<Value> {
    let ws = &mut conn.socket;
    let deadline = Instant::now() + CALL_TIMEOUT;
    ws.get_mut().deadline = deadline;
    ws.send(Message::Text(text.into()))
        .map_err(transport_error)?;
    loop {
        if Instant::now() >= deadline {
            return Err(timeout());
        }
        match ws.read().map_err(transport_error)? {
            Message::Text(text) => {
                if let Some(result) = route_packet(
                    &text,
                    id,
                    session,
                    &mut conn.dialogs,
                    &mut conn.downloads,
                    conn.events.as_mut(),
                )? {
                    return Ok(result);
                }
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => return Err(transport_error(tungstenite::Error::ConnectionClosed)),
            _ => return Err(invalid_response()),
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        let Some(mut conn) = self.connection.take() else {
            return;
        };
        let ws = &mut conn.socket;
        // Give persistent Chromium state time to flush before the child
        // guard's kill fallback. Keep the profile lock throughout shutdown.
        let process = self.binding.as_mut().and_then(|b| b.process.as_mut());
        let grace = match process.as_ref().map(|p| &p.profile) {
            Some(Profile::Named { .. }) => Duration::from_secs(3),
            _ => Duration::from_millis(600),
        };
        let deadline = Instant::now() + grace;
        ws.get_mut().deadline = deadline;
        let Some(process) = process else {
            let _ = ws.close(None);
            return;
        };
        let close = json!({"id": self.next_id, "method":"Browser.close"});
        if ws.send(Message::Text(close.to_string().into())).is_ok() {
            while process.running() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH: &str = "/devtools/browser/e46166b1-f6c7-4001-93ea-8029c0c77bda";

    #[test]
    fn existing_requires_literal_loopback_and_a_browser_websocket() {
        let base = "ws://127.0.0.1:9222";
        let valid = format!("{base}{PATH}");
        assert_eq!(parse_existing_endpoint(&valid), Some((9222, PATH)));
        for prefix in [
            "wss://127.0.0.1:9222",
            "ws://localhost:9222",
            "ws://[::1]:9222",
            "ws://127.1:9222",
            "ws://127.0.0.2:9222",
            "ws://2130706433:9222",
            "ws://name@127.0.0.1:9222",
            "ws://127.0.0.1:9222@example.org",
            "ws://127.0.0.1:0",
            "ws://127.0.0.1:09222",
            "ws://127.0.0.1:65536",
            "ws://127.0.0.1:9222/other/..",
            "ws://127.0.0.1:9222\n",
        ] {
            assert!(parse_existing_endpoint(&format!("{prefix}{PATH}")).is_none());
        }
        for invalid in [
            format!("{valid}?token=secret"),
            format!("{valid}#fragment"),
            format!("{valid}\n"),
            valid.replace("browser", "page"),
            valid.replace('-', "%2d"),
        ] {
            assert!(parse_existing_endpoint(&invalid).is_none());
        }
    }

    #[test]
    fn attached_browser_blocks_global_settings_and_shutdown() {
        for method in [
            "Browser.close",
            "Browser.setDownloadBehavior",
            "DOM.setFileInputFiles",
            "Input.dispatchDragEvent",
            "Network.clearBrowserCache",
            "Page.setDownloadBehavior",
            "Runtime.evaluate",
        ] {
            assert!(!allowed_attached_command(None, method));
            assert!(!allowed_attached_command(Some("tab"), method));
        }
        assert!(!allowed_attached_command(None, "Target.setDiscoverTargets"));
        assert!(allowed_attached_command(None, "Target.getTargets"));
        for method in [
            "DOM.describeNode",
            "Input.dispatchKeyEvent",
            "Page.navigate",
            "Runtime.releaseObject",
        ] {
            assert!(!allowed_attached_command(None, method));
            assert!(allowed_attached_command(Some("tab"), method));
        }
    }

    #[test]
    fn strip_host_browser_capabilities_from_children() {
        let mut command = Command::new("chromium");
        let keys = [
            "ALICE_COMPUTER_BROWSER_WS_ENDPOINT",
            "ALICE_COMPUTER_BROWSER_PROFILE_ROOT",
            "alice_computer_browser_path",
            "OTHER",
        ];
        for key in keys {
            command.env(key, "value");
        }
        remove_browser_env(&mut command, keys.into_iter().map(Into::into));
        let env: Vec<_> = command
            .get_envs()
            .filter_map(|(k, v)| v.map(|_| k))
            .collect();
        assert_eq!(env, ["OTHER"]);
    }

    #[test]
    fn only_accept_browser_paths_and_ephemeral_ports() {
        for text in [format!("55678\n{PATH}"), format!("55678\r\n{PATH}\r\n")] {
            assert_eq!(parse_port_file(&text), Some((55678, PATH)));
        }
        for invalid in [
            format!("0\n{PATH}"),
            format!("443\n{PATH}"),
            format!("65536\n{PATH}"),
            format!("+8383\n{PATH}"),
            format!("8383\nws://example.org{PATH}"),
            format!("8383\n{PATH}?x"),
            format!("8383\n{PATH}\nextra"),
            format!("8383\n{}", PATH.replace("browser", "page")),
            format!("8383\n{}", PATH.replace('-', "a")),
            "8383\n/devtools/browser/".to_owned(),
        ] {
            assert_eq!(parse_port_file(&invalid), None);
        }
    }

    #[test]
    fn profiles_are_separate_private_and_cleaned_up() {
        let first = Profile::temporary().unwrap();
        let second = Profile::temporary().unwrap();
        let path = first.path().to_owned();
        assert_ne!(path, second.path());
        assert!(path.is_absolute());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        let port = path.join("DevToolsActivePort");
        std::fs::write(&port, format!("4321\n{PATH}")).unwrap();
        assert_eq!(read_port_file(&port), Some((4321, PATH.to_owned())));
        std::fs::write(&port, vec![b'x'; MAX_PORT_FILE as usize + 1]).unwrap();
        assert!(read_port_file(&port).is_none());
        drop(first);
        assert!(!path.exists());
        assert!(second.path().exists());
    }

    #[test]
    fn responses_match_request_and_target_session() {
        let mut dialogs = Dialogs::default();
        let mut response = |text, id, session| super::response(text, id, session, &mut dialogs);
        let event = r#"{"method":"Target.attachedToTarget","params":{}}"#;
        assert!(response(event, 2, Some("a")).unwrap().is_none());
        let valid = r#"{"id":2,"sessionId":"a","result":{"ok":1}}"#;
        assert_eq!(
            response(valid, 2, Some("a")).unwrap(),
            Some(json!({"ok":1}))
        );
        for invalid in [
            response(valid, 2, None),
            response(valid, 2, Some("b")),
            response(valid, 3, Some("a")),
            response(r#"{"id":2,"result":{}}"#, 2, Some("a")),
            response(r#"{"id":2,"result":{},"error":{"code":-3}}"#, 2, None),
            response("not-json", 2, None),
        ] {
            let error = invalid.unwrap_err();
            assert_eq!(error.code, "BROWSER_PROTOCOL_ERROR");
            assert!(error.outcome_unknown);
        }
    }

    #[test]
    fn errors_are_sanitized_and_transport_loss_is_uncertain() {
        let rejected = r#"{"id":2,"error":{"code":-32001,"message":"private content"}}"#;
        let error = response(rejected, 2, Some("a"), &mut Dialogs::default()).unwrap_err();
        assert_eq!(error.code, "BROWSER_CDP_ERROR");
        assert!(!error.message.contains("private content"));
        assert!(!error.outcome_unknown);
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock] {
            let error = transport_error(tungstenite::Error::Io(kind.into()));
            assert_eq!(error.code, "BROWSER_TIMEOUT");
            assert!(error.outcome_unknown);
        }
        assert!(transport_error(tungstenite::Error::ConnectionClosed).outcome_unknown);
    }
}

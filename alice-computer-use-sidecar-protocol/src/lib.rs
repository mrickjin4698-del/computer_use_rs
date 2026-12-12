//! The private, length-prefixed JSON protocol used by the Computer Use
//! sidecar and its Alice host client.
//!
//! This crate contains transport/schema code only.  It does not know about
//! Tauri, processes, Win32 handles, UIA, or model/agent behavior.

use alice_computer_use_core::{
    ApplicationCapabilityProfile, CaptureFrameMetadata, ComputerAction, ComputerError,
    ComputerExecutionRequest, ComputerExecutionResult, ComputerSessionId, DesktopSecurityContext,
    ElementId, FrameEncoding, FrameId, ProcessSecurityContext, ScreenId, Screenshot,
    SemanticAction, SemanticActionResult, SemanticObservationLimits, WindowId,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fmt,
    io::{self, Read, Write},
};

pub const PROTOCOL_VERSION: u32 = 1;
// Bumped for the explicit screenshot-pixel -> DesktopPhysical scale field.
// A client must not silently pair with an older sidecar whose Windows frame
// metadata used display DPI for that conversion.
pub const CAPABILITY_CONTRACT_VERSION: u32 = 2;
#[cfg(target_os = "windows")]
pub const BACKEND_NAME: &str = "win_native";
#[cfg(target_os = "macos")]
pub const BACKEND_NAME: &str = "mac_native";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub const BACKEND_NAME: &str = "unsupported";
pub const MAX_FRAME_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RpcRequest {
    pub request_id: String,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RpcResponse {
    pub request_id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RpcError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub outcome_unknown: bool,
}

impl RpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
            outcome_unknown: false,
        }
    }

    pub fn retryable(mut self, value: bool) -> Self {
        self.retryable = value;
        self
    }

    pub fn unknown_outcome(mut self, value: bool) -> Self {
        self.outcome_unknown = value;
        self
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HelloResult {
    pub protocol_version: u32,
    #[serde(default)]
    pub capability_contract_version: u32,
    pub sidecar_version: String,
    pub backend: String,
    pub capabilities: Vec<CapabilityInfo>,
    pub pid: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CapabilityInfo {
    pub name: String,
    pub state: String,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HealthResult {
    pub ready: bool,
    pub initialized: bool,
    /// Backend support, independent of the user's current recording permission.
    #[serde(default)]
    pub window_capture_supported: bool,
    /// Old sidecars that reject background_only must not advertise it.
    #[serde(default)]
    pub background_only_supported: bool,
    pub session_count: usize,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<ProcessSecurityContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopSecurityContext>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionResult {
    pub session_id: ComputerSessionId,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionParams {
    pub session_id: ComputerSessionId,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionCleanupResult {
    pub cleaned: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotParams {
    pub session_id: ComputerSessionId,
    pub screen_id: Option<ScreenId>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameCaptureParams {
    pub session_id: ComputerSessionId,
    pub display_id: Option<ScreenId>,
}

// Separate method so older peers cannot ignore a window selector and capture a display.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WindowFrameCaptureParams {
    pub session_id: ComputerSessionId,
    pub window_id: WindowId,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WindowFrameCaptureResult {
    pub window_id: WindowId,
    pub metadata: CaptureFrameMetadata,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FrameIdParams {
    pub session_id: ComputerSessionId,
    pub frame_id: FrameId,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FrameEncodeParams {
    pub session_id: ComputerSessionId,
    pub frame_id: FrameId,
    pub encoding: FrameEncoding,
}

/// Older servers ignore the additional flag. Older clients omit it and
/// continue to receive the original numeric byte array.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FrameEncodeRequest {
    #[serde(flatten)]
    pub params: FrameEncodeParams,
    #[serde(default)]
    pub base64: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FrameCaptureResult {
    pub metadata: CaptureFrameMetadata,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FrameEncodeResult {
    #[serde(deserialize_with = "decode_frame_image")]
    pub screenshot: Screenshot,
    pub encoding: FrameEncoding,
    pub cache_hit: bool,
    pub encode_micros: u128,
    pub transport_bytes: usize,
}

fn decode_frame_image<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Screenshot, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Bytes {
        Base64(String),
        Legacy(Vec<u8>),
    }
    #[derive(Deserialize)]
    struct Image {
        metadata: alice_computer_use_core::ScreenshotMetadata,
        bytes: Bytes,
    }
    let image = Image::deserialize(d)?;
    let bytes = match image.bytes {
        Bytes::Base64(data) => BASE64
            .decode(data)
            .map_err(|_| serde::de::Error::custom("invalid base64 frame data"))?,
        Bytes::Legacy(bytes) => bytes,
    };
    Ok(Screenshot {
        metadata: image.metadata,
        bytes,
    })
}

impl FrameEncodeResult {
    pub fn into_response(mut self, request_id: String, base64: bool) -> RpcResponse {
        // Keep the image out of the JSON Value tree until it is one string.
        // Serializing a Vec<u8> directly allocates a Value per byte at both ends.
        let data = base64.then(|| BASE64.encode(std::mem::take(&mut self.screenshot.bytes)));
        self.transport_bytes = 0;
        let mut response = ok_response(request_id, &self);
        let result = response.result.as_mut().expect("success contains a result");
        // The [] placeholder has the same encoded length as an empty string.
        // Base64 never needs JSON escaping. Count the result without building
        // another full copy of the payload for transport diagnostics.
        let header = serde_json::to_vec(result)
            .expect("valid frame result")
            .len();
        let body = header - 1 + data.as_ref().map_or(0, String::len);
        let estimate = body + body.ilog10() as usize + 1;
        let total = body + estimate.ilog10() as usize + 1;
        result["transport_bytes"] = total.into();
        if let Some(data) = data {
            result["screenshot"]["bytes"] = data.into();
        }
        response
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ActionParams {
    pub session_id: ComputerSessionId,
    pub action: ComputerAction,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SemanticObserveParams {
    pub session_id: ComputerSessionId,
    pub window_id: WindowId,
    pub max_depth: Option<u32>,
    pub max_elements: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CapabilityProbeParams {
    pub session_id: ComputerSessionId,
    pub window_id: WindowId,
}

pub type CapabilityProbeResponse = ApplicationCapabilityProfile;

impl SemanticObserveParams {
    pub fn limits(&self) -> SemanticObservationLimits {
        SemanticObservationLimits {
            max_depth: self
                .max_depth
                .unwrap_or(SemanticObservationLimits::default().max_depth),
            max_elements: self
                .max_elements
                .unwrap_or(SemanticObservationLimits::default().max_elements),
        }
        .bounded()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SemanticValidateParams {
    pub session_id: ComputerSessionId,
    pub element_id: ElementId,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SemanticActionParams {
    pub session_id: ComputerSessionId,
    pub action: SemanticAction,
}

pub type SemanticActionResponse = SemanticActionResult;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ExecutionPerformParams {
    pub session_id: ComputerSessionId,
    pub execution_request: ComputerExecutionRequest,
}

pub type ExecutionPerformResponse = ComputerExecutionResult;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ShutdownResult {
    pub closed_sessions: usize,
    pub stopped: bool,
}

#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    Truncated,
    InvalidLength(u32),
    TooLarge(usize),
    InvalidUtf8,
    InvalidJson(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "frame I/O error: {error}"),
            Self::Truncated => f.write_str("truncated length-prefixed frame"),
            Self::InvalidLength(length) => write!(f, "invalid frame length: {length}"),
            Self::TooLarge(length) => write!(f, "frame exceeds maximum size: {length}"),
            Self::InvalidUtf8 => f.write_str("frame is not UTF-8"),
            Self::InvalidJson(error) => write!(f, "invalid JSON payload: {error}"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Read one little-endian `[u32 length][payload]` frame.
///
/// `Ok(None)` means clean EOF between frames.  A partial header/payload is an
/// error and must be treated as a failed transport, never as a successful
/// request.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    let mut header = [0u8; 4];
    let first = reader.read(&mut header[..1])?;
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..]).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(error)
        }
    })?;
    let length = u32::from_le_bytes(header);
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    if length == 0 {
        return Err(FrameError::InvalidLength(0));
    }
    if length > MAX_FRAME_BYTES {
        let mut remaining = length;
        let mut discard = [0u8; 8192];
        while remaining > 0 {
            let count = remaining.min(discard.len());
            reader.read_exact(&mut discard[..count]).map_err(|error| {
                if error.kind() == io::ErrorKind::UnexpectedEof {
                    FrameError::Truncated
                } else {
                    FrameError::Io(error)
                }
            })?;
            remaining -= count;
        }
        return Err(FrameError::TooLarge(length));
    }
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(error)
        }
    })?;
    Ok(Some(payload))
}

pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), FrameError> {
    let payload =
        serde_json::to_vec(value).map_err(|error| FrameError::InvalidJson(error.to_string()))?;
    if payload.is_empty() {
        return Err(FrameError::InvalidLength(0));
    }
    if payload.len() > MAX_FRAME_BYTES || payload.len() > u32::MAX as usize {
        return Err(FrameError::TooLarge(payload.len()));
    }
    writer.write_all(&(payload.len() as u32).to_le_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

pub fn decode_json<T: DeserializeOwned>(payload: &[u8]) -> Result<T, FrameError> {
    let text = std::str::from_utf8(payload).map_err(|_| FrameError::InvalidUtf8)?;
    serde_json::from_str(text).map_err(|error| FrameError::InvalidJson(error.to_string()))
}

pub fn ok_response<T: Serialize>(request_id: impl Into<String>, value: &T) -> RpcResponse {
    RpcResponse {
        request_id: request_id.into(),
        ok: true,
        result: Some(serde_json::to_value(value).expect("RPC result must be serializable")),
        error: None,
    }
}

pub fn error_response(request_id: impl Into<String>, error: RpcError) -> RpcResponse {
    RpcResponse {
        request_id: request_id.into(),
        ok: false,
        result: None,
        error: Some(error),
    }
}

pub fn computer_error(error: ComputerError) -> RpcError {
    let (code, retryable) = match &error {
        ComputerError::InvalidAction(_) => ("INVALID_ACTION", false),
        ComputerError::InvalidWindow(_) => ("INVALID_WINDOW", false),
        ComputerError::UnknownDisplay(_) => ("UNKNOWN_DISPLAY", false),
        ComputerError::StaleDisplay(_) => ("STALE_DISPLAY", false),
        ComputerError::StaleElement(_) => ("STALE_ELEMENT", false),
        ComputerError::UnknownElement(_) => ("UNKNOWN_ELEMENT", false),
        ComputerError::InvalidCoordinate(_) => ("INVALID_COORDINATE", false),
        ComputerError::SessionClosed => ("INVALID_SESSION", false),
        ComputerError::NotInitialized => ("NOT_INITIALIZED", false),
        ComputerError::AlreadyInitialized => ("ALREADY_INITIALIZED", false),
        ComputerError::ForegroundDenied(_) => ("FOREGROUND_DENIED", false),
        ComputerError::FocusNotAcquired(_) => ("FOCUS_NOT_ACQUIRED", false),
        ComputerError::Unsupported { capability, .. } if capability == "background_only" => {
            ("BACKGROUND_UNAVAILABLE", false)
        }
        ComputerError::Unsupported { .. } => ("UNSUPPORTED", false),
        ComputerError::CapabilityGap { .. } => ("CAPABILITY_GAP", false),
        ComputerError::IntegrityMismatch(_) => ("INTEGRITY_MISMATCH", false),
        ComputerError::ElevationRequired(_) => ("ELEVATION_REQUIRED", false),
        ComputerError::UipiDenied(_) => ("UIPI_DENIED", false),
        ComputerError::ProtectedDesktop(_) => ("PROTECTED_DESKTOP", false),
        ComputerError::SecurityContextUnavailable(_) => ("SECURITY_CONTEXT_UNAVAILABLE", false),
        ComputerError::AccessDenied(_) => ("ACCESS_DENIED", false),
        ComputerError::TargetUnavailable(_) => ("TARGET_UNAVAILABLE", false),
        ComputerError::Backend(_) => ("BACKEND_ERROR", false),
    };
    let outcome_unknown = matches!(
        &error,
        ComputerError::Backend(message) if message.starts_with("OUTCOME_UNKNOWN:")
    );
    RpcError::new(code, error.to_string())
        .retryable(retryable)
        .unknown_outcome(outcome_unknown)
}

pub fn invalid_params(message: impl Into<String>) -> RpcError {
    RpcError::new("INVALID_PARAMS", message)
}

pub fn transport_error(message: impl Into<String>, unknown_outcome: bool) -> RpcError {
    RpcError::new("TRANSPORT_ERROR", message)
        .retryable(!unknown_outcome)
        .unknown_outcome(unknown_outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alice_computer_use_core::{CoordinateSpace, DpiScale, Point, ScreenshotMetadata};
    use std::io::Cursor;

    fn sample_frame() -> FrameEncodeResult {
        FrameEncodeResult {
            screenshot: Screenshot {
                metadata: ScreenshotMetadata {
                    frame_id: "frame-1".into(),
                    display_id: Some("display-2".into()),
                    width: 128,
                    height: 128,
                    mime_type: "image/png".into(),
                    coordinate_space: CoordinateSpace::ScreenshotPixel,
                    desktop_origin: Point { x: -128.0, y: 0.0 },
                    dpi: DpiScale::ONE,
                    scale: DpiScale::ONE,
                    pixel_to_desktop_scale: Some(DpiScale::ONE),
                    captured_at: None,
                },
                bytes: (0..=255).cycle().take(65536).collect(),
            },
            encoding: FrameEncoding::Png,
            cache_hit: true,
            encode_micros: 12,
            transport_bytes: 0,
        }
    }

    #[test]
    fn display_and_window_capture_selectors_are_disjoint() {
        let window = serde_json::json!({"session_id":"s", "window_id":"w"});
        assert!(serde_json::from_value::<ScreenshotParams>(window.clone()).is_err());
        assert!(serde_json::from_value::<FrameCaptureParams>(window.clone()).is_err());
        assert!(serde_json::from_value::<WindowFrameCaptureParams>(window).is_ok());
        let mixed = serde_json::json!({"session_id":"s", "window_id":"w","display_id":"d"});
        assert!(serde_json::from_value::<WindowFrameCaptureParams>(mixed).is_err());
    }

    #[test]
    fn compact_frame_transport_round_trips_and_reduces_wire_size() {
        let sample = sample_frame();
        let sizes = [false, true].map(|compact| {
            let response = sample.clone().into_response("test".into(), compact);
            let mut bytes = Vec::new();
            write_frame(&mut bytes, &response).unwrap();
            let size = bytes.len();
            let payload = read_frame(&mut Cursor::new(bytes)).unwrap().unwrap();
            let result = decode_json::<RpcResponse>(&payload)
                .unwrap()
                .result
                .unwrap();
            assert_eq!(result["screenshot"]["bytes"].is_string(), compact);
            assert_eq!(
                result["transport_bytes"],
                serde_json::to_vec(&result).unwrap().len()
            );
            let decoded: FrameEncodeResult = serde_json::from_value(result).unwrap();
            assert_eq!(decoded.screenshot, sample.screenshot);
            assert!(decoded.cache_hit);
            size
        });
        println!(
            "65536 synthetic bytes, framed RPC: legacy={}, compact={}",
            sizes[0], sizes[1]
        );
        assert!(sizes[1] * 2 < sizes[0]);
    }

    #[test]
    fn frame_encoding_is_opt_in_and_malformed_data_is_rejected() {
        let params = FrameEncodeParams {
            session_id: "session".into(),
            frame_id: "frame".into(),
            encoding: FrameEncoding::Png,
        };
        let legacy = serde_json::to_value(&params).unwrap();
        assert!(
            !serde_json::from_value::<FrameEncodeRequest>(legacy)
                .unwrap()
                .base64
        );
        let new = serde_json::to_value(FrameEncodeRequest {
            params,
            base64: true,
        })
        .unwrap();
        assert_eq!(
            serde_json::from_value::<FrameEncodeParams>(new)
                .unwrap()
                .frame_id
                .as_str(),
            "frame"
        );

        let mut value = sample_frame()
            .into_response("r".into(), true)
            .result
            .unwrap();
        value["screenshot"]["bytes"] = "not base64!".into();
        assert!(serde_json::from_value::<FrameEncodeResult>(value).is_err());
    }

    #[test]
    fn framing_round_trips_and_rejects_partial_payload() {
        let request = RpcRequest {
            request_id: "r1".into(),
            method: "health".into(),
            params: serde_json::json!({}),
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &request).unwrap();
        let payload = read_frame(&mut Cursor::new(bytes)).unwrap().unwrap();
        let decoded: RpcRequest = decode_json(&payload).unwrap();
        assert_eq!(decoded.request_id, "r1");

        let mut malformed = Vec::new();
        malformed.extend_from_slice(&3u32.to_le_bytes());
        malformed.extend_from_slice(b"{}");
        assert!(matches!(
            read_frame(&mut Cursor::new(malformed)),
            Err(FrameError::Truncated)
        ));
    }
}

//! Session-scoped Chromium control. A disposable profile is the default.

mod files;
mod page;
mod request;
mod session;
mod transport;

pub use request::{BrowserProfile, DialogAction, Request, TypeMode, PRESS_KEYS};
use serde_json::Value;
pub use session::{BrowserSession, DesktopProbe, DesktopTab};

/// PNG data stays separate from text and is forwarded to MCP without re-encoding.
pub struct Output {
    pub data: Value,
    pub png_base64: Option<String>,
}

impl From<Value> for Output {
    fn from(data: Value) -> Self {
        Self {
            data,
            png_base64: None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub outcome_unknown: bool,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            outcome_unknown: false,
        }
    }

    pub fn unknown(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            outcome_unknown: true,
            ..Self::new(code, message)
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}

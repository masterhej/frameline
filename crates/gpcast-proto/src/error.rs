use std::io;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("invalid HTTP response: {0}")]
    InvalidHttpResponse(String),
    #[error("camera returned HTTP status {status}: {body}")]
    HttpStatus { status: u16, body: String },
    #[error("camera command failed with OpenGoPro error {error}: {body}")]
    CameraCommand { error: i64, body: String },
    #[error("failed to parse camera JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("camera response is missing expected field {0}")]
    MissingField(&'static str),
    #[error("no GoPro USB device with vendor ID 2672 was found")]
    CameraNotFound,
    #[error("USB network interface {0} has no IPv4 address")]
    NoIpv4Address(String),
    #[error("nmcli failed: {0}")]
    Nmcli(String),
}

impl Error {
    pub(crate) fn invalid_http(message: impl Into<String>) -> Self {
        Self::InvalidHttpResponse(message.into())
    }

    /// Whether this is OpenGoPro `ErrCannotCapture` (`error = 4`).
    pub fn is_err_cannot_capture(&self) -> bool {
        matches!(self, Self::CameraCommand { error: 4, .. })
    }
}

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("MPEG-TS packet must be 188 bytes, got {0}")]
    BadPacketSize(usize),
    #[error("MPEG-TS sync byte is {0:#04x}, expected 0x47")]
    BadSync(u8),
    #[error("truncated MPEG-TS adaptation field")]
    BadAdaptation,
    #[error("invalid H.264 SPS ({0})")]
    BadSps(&'static str),
    #[error("invalid RTP packet ({0})")]
    BadRtp(&'static str),
    #[error("RTSP error: {0}")]
    Rtsp(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

//! MPEG-TS demux, RFC 6184 H.264 depacketization, and RTSP/TCP ingest.
//!
//! GoPro HERO13 RTSP delivers each access unit as an FU-A fragmentation
//! (`orig_type == 0`) of a PES-prefixed Annex-B picture. [`RtpH264Depacketizer`]
//! strips that PES header and emits one access unit on the RTP marker bit.

mod annexb;
mod au;
mod bits;
mod error;
mod pts;
mod rtp;
mod rtsp;
mod sps;
mod ts;

pub use annexb::{scan_annex_b_au, AnnexBScan, NalSpan};
pub use error::Error;
pub use pts::unwrap_pts_33;
pub use rtp::RtpH264Depacketizer;
pub use rtsp::RtspTcpClient;
pub use sps::{parse_sps, SpsInfo};
pub use ts::TsDemuxer;

use frameline_frame::{AccessUnit, MAX_ACCESS_UNIT_BYTES};

use crate::annexb::scan_annex_b_au;
use crate::au::AuAssembler;
use crate::error::Error;
use crate::pts::strip_pes;
use crate::sps::SpsInfo;

#[derive(Debug)]
struct FuState {
    orig: u8,
    buf: Vec<u8>,
    saw_end: bool,
}

struct RtpView {
    marker: bool,
    seq: u16,
    timestamp: u32,
    payload: Vec<u8>,
}

/// RFC 6184 H.264 RTP depacketizer.
///
/// Single NAL (types 1–23), STAP-A (24) and FU-A (28) are reassembled into
/// Annex-B access units and emitted when the RTP marker bit is set.
///
/// HERO13 passes each picture as a raw video PES packet (`00 00 01 E0 …`).
/// A picture that fits in one RTP packet is a single NAL unit whose payload
/// is those PES bytes (`nal_type == 0`). A larger picture is FU-A with
/// `orig_type == 0`: RFC 6184 consumes the leading `0x00` of the start code,
/// so the start fragment begins `00 01 E0 …`. The PES header is removed and
/// its 33-bit PTS is kept, so the access unit contains no NAL type 0.
#[derive(Debug)]
pub struct RtpH264Depacketizer {
    aus: AuAssembler,
    au_buf: Vec<u8>,
    fu: Option<FuState>,
    pending_pts: Option<u64>,
    pending_is_33: bool,
    corrupt: bool,
    discontinuity: bool,
    active_timestamp: Option<u32>,
    last_seq: Option<u16>,
}

impl Default for RtpH264Depacketizer {
    fn default() -> Self {
        Self::new()
    }
}

impl RtpH264Depacketizer {
    pub fn new() -> Self {
        Self {
            aus: AuAssembler::new(),
            au_buf: Vec::new(),
            fu: None,
            pending_pts: None,
            pending_is_33: false,
            corrupt: false,
            discontinuity: false,
            active_timestamp: None,
            last_seq: None,
        }
    }

    pub fn set_generation(&mut self, generation: u64) {
        self.aus.generation = generation;
    }

    pub fn cached_sps(&self) -> Option<&[u8]> {
        self.aus.cached_sps.as_deref()
    }

    pub fn cached_pps(&self) -> Option<&[u8]> {
        self.aus.cached_pps.as_deref()
    }

    pub fn sps_info(&self) -> Option<&SpsInfo> {
        self.aus.sps_info.as_ref()
    }

    /// Push one RTP packet. Returns an access unit when the marker bit ends it.
    pub fn push(&mut self, packet: &[u8]) -> Result<Option<AccessUnit>, Error> {
        let rtp = parse_rtp(packet)?;
        let timestamp_changed = self.active_timestamp.is_some_and(|active| active != rtp.timestamp);
        if timestamp_changed {
            self.discard_incomplete_picture();
        }
        self.active_timestamp = Some(rtp.timestamp);
        if let Some(prev) = self.last_seq {
            if rtp.seq != prev.wrapping_add(1) {
                if timestamp_changed {
                    self.discontinuity = true;
                } else {
                    self.corrupt = true;
                }
            }
        }
        self.last_seq = Some(rtp.seq);
        self.note_time(rtp.timestamp);
        if rtp.payload.is_empty() {
            return Err(Error::BadRtp("empty payload"));
        }
        let nal_type = rtp.payload[0] & 0x1F;
        match nal_type {
            // HERO13 single-packet picture: payload is the raw video PES.
            0 => self.consume_pes(&rtp.payload),
            1..=23 => self.append_nal(&rtp.payload),
            24 => self.stap_a(&rtp.payload)?,
            28 => self.fu_a(&rtp.payload, rtp.marker)?,
            _ => self.corrupt = true,
        }
        if rtp.marker {
            Ok(self.emit())
        } else {
            Ok(None)
        }
    }

    /// Drop a picture that did not finish on the previous RTP timestamp.
    ///
    /// An orphan FU-A continuation leaves `au_buf` and `fu` empty while still
    /// holding `corrupt` and `pending_pts`. Those must not leak into the next
    /// picture, including a fresh HERO13 PES IDR.
    fn discard_incomplete_picture(&mut self) {
        if self.au_buf.is_empty()
            && self.fu.is_none()
            && !self.corrupt
            && self.pending_pts.is_none()
        {
            return;
        }
        self.au_buf.clear();
        self.fu = None;
        self.pending_pts = None;
        self.pending_is_33 = false;
        self.corrupt = false;
        self.discontinuity = true;
    }

    fn note_time(&mut self, timestamp: u32) {
        if self.pending_pts.is_none() {
            self.pending_pts = Some(u64::from(timestamp));
            self.pending_is_33 = false;
        }
    }

    fn append_bytes(&mut self, data: &[u8]) {
        let room = MAX_ACCESS_UNIT_BYTES.saturating_sub(self.au_buf.len());
        if data.len() > room {
            self.au_buf.extend_from_slice(&data[..room]);
            self.corrupt = true;
        } else {
            self.au_buf.extend_from_slice(data);
        }
    }

    fn append_nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        self.append_bytes(&[0, 0, 0, 1]);
        self.append_bytes(nal);
    }

    fn stap_a(&mut self, payload: &[u8]) -> Result<(), Error> {
        let mut i = 1;
        if payload.len() < 3 {
            return Err(Error::BadRtp("short STAP-A"));
        }
        while i + 2 <= payload.len() {
            let n = u16::from_be_bytes([payload[i], payload[i + 1]]) as usize;
            i += 2;
            if n == 0 || i + n > payload.len() {
                return Err(Error::BadRtp("truncated STAP-A"));
            }
            self.append_nal(&payload[i..i + n]);
            i += n;
        }
        if i != payload.len() {
            self.corrupt = true;
        }
        Ok(())
    }

    fn fu_a(&mut self, payload: &[u8], marker: bool) -> Result<(), Error> {
        if payload.len() < 2 {
            return Err(Error::BadRtp("short FU-A"));
        }
        let indicator = payload[0];
        let header = payload[1];
        let start = header & 0x80 != 0;
        let end = header & 0x40 != 0;
        let orig = header & 0x1F;
        let frag = &payload[2..];
        let mut mark_corrupt = false;
        if start {
            if self.fu.is_some() {
                self.corrupt = true;
            }
            let mut buf = Vec::new();
            // orig_type 0 is the HERO13 PES carrier, not a real NAL header.
            // Live FU-A folds PES byte 0 into the indicator, so the start
            // fragment begins `00 01 Ex`. Put that byte back unless this
            // fragment already contains the full `00 00 01` start code
            // (synthetic fixtures, and any sender that did not strip it).
            let already_start_code = orig == 0 && frag.starts_with(&[0x00, 0x00, 0x01]);
            if !already_start_code {
                mark_corrupt |= extend_capped(&mut buf, &[(indicator & 0xE0) | orig]);
            }
            mark_corrupt |= extend_capped(&mut buf, frag);
            self.fu = Some(FuState {
                orig,
                buf,
                saw_end: end,
            });
        } else if let Some(fu) = self.fu.as_mut() {
            if fu.orig != orig {
                mark_corrupt = true;
            }
            mark_corrupt |= extend_capped(&mut fu.buf, frag);
            fu.saw_end |= end;
        } else {
            self.corrupt = true;
            return Ok(());
        }
        if mark_corrupt {
            self.corrupt = true;
        }
        if end || marker {
            if !self.fu.as_ref().map(|fu| fu.saw_end).unwrap_or(false) {
                self.corrupt = true;
            }
            self.finish_fu();
        }
        Ok(())
    }

    fn finish_fu(&mut self) {
        let Some(fu) = self.fu.take() else {
            return;
        };
        if fu.orig == 0 {
            self.consume_pes(&fu.buf);
        } else {
            self.append_nal(&fu.buf);
        }
    }

    /// Strip a video PES packet into Annex-B and keep its 33-bit PTS.
    /// Anything else with NAL type 0 stays corrupt.
    fn consume_pes(&mut self, pes: &[u8]) {
        match strip_pes(pes) {
            Some(stripped) => {
                if let Some(pts) = stripped.pts_33 {
                    self.pending_pts = Some(pts);
                    self.pending_is_33 = true;
                }
                self.au_buf.clear();
                self.append_bytes(&stripped.elementary);
            }
            None => self.corrupt = true,
        }
    }

    fn emit(&mut self) -> Option<AccessUnit> {
        if self.fu.is_some() {
            self.corrupt = true;
            self.finish_fu();
        }
        if self.au_buf.is_empty() {
            if self.corrupt {
                self.discontinuity = true;
            }
            self.corrupt = false;
            self.pending_pts = None;
            self.pending_is_33 = false;
            return None;
        }
        let data = std::mem::take(&mut self.au_buf);
        let mut corrupt = std::mem::take(&mut self.corrupt);
        let is_idr = scan_annex_b_au(&data).is_idr;
        if is_idr {
            self.discontinuity = false;
        } else if self.discontinuity {
            corrupt = true;
            self.discontinuity = false;
        }
        let pts = self.pending_pts.take();
        let is_33 = self.pending_is_33;
        self.pending_is_33 = false;
        Some(self.aus.build(data, pts, is_33, corrupt))
    }
}

/// Append `data` to an FU reassembly buffer, never past [`MAX_ACCESS_UNIT_BYTES`].
/// Returns whether any byte was dropped.
fn extend_capped(buf: &mut Vec<u8>, data: &[u8]) -> bool {
    let room = MAX_ACCESS_UNIT_BYTES.saturating_sub(buf.len());
    if data.len() > room {
        buf.extend_from_slice(&data[..room]);
        true
    } else {
        buf.extend_from_slice(data);
        false
    }
}

fn parse_rtp(packet: &[u8]) -> Result<RtpView, Error> {
    if packet.len() < 12 {
        return Err(Error::BadRtp("short header"));
    }
    if packet[0] >> 6 != 2 {
        return Err(Error::BadRtp("version"));
    }
    let padding = packet[0] & 0x20 != 0;
    let extension = packet[0] & 0x10 != 0;
    let cc = (packet[0] & 0x0F) as usize;
    let marker = packet[1] & 0x80 != 0;
    let seq = u16::from_be_bytes([packet[2], packet[3]]);
    let timestamp = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    let mut offset = 12 + cc * 4;
    if packet.len() < offset {
        return Err(Error::BadRtp("short CSRC"));
    }
    if extension {
        if packet.len() < offset + 4 {
            return Err(Error::BadRtp("short extension"));
        }
        let ext_len = usize::from(u16::from_be_bytes([packet[offset + 2], packet[offset + 3]])) * 4;
        offset += 4 + ext_len;
        if packet.len() < offset {
            return Err(Error::BadRtp("short extension body"));
        }
    }
    let mut end = packet.len();
    if padding {
        let pad = *packet.last().ok_or(Error::BadRtp("padding"))? as usize;
        if pad == 0 || end < offset + pad {
            return Err(Error::BadRtp("bad padding"));
        }
        end -= pad;
    }
    Ok(RtpView {
        marker,
        seq,
        timestamp,
        payload: packet[offset..end].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annexb::scan_annex_b_au;
    use crate::pts::pes_video;
    use crate::sps::HERO13_SPS;
    use frameline_frame::AccessUnit;

    fn rtp(payload: &[u8], marker: bool, seq: u16, ts: u32) -> Vec<u8> {
        let mut packet = Vec::with_capacity(12 + payload.len());
        packet.push(0x80);
        packet.push(if marker { 0xE0 } else { 0x60 });
        packet.extend_from_slice(&seq.to_be_bytes());
        packet.extend_from_slice(&ts.to_be_bytes());
        packet.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        packet.extend_from_slice(payload);
        packet
    }

    #[test]
    fn single_nal_and_stap_a() {
        let mut dep = RtpH264Depacketizer::new();
        let sps = rtp(&[0x67, 0x42, 0x00, 0x1E], false, 1, 90_000);
        assert!(dep.push(&sps).unwrap().is_none());
        let idr = rtp(&[0x65, 0xB8, 0x00], true, 2, 90_000);
        let au = dep.push(&idr).unwrap().unwrap();
        assert_eq!(au.pts_90k, Some(90_000));
        assert!(au.has_sps && au.is_idr);
        assert!(!au.corrupt);
        assert_eq!(&au.data[..8], &[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E]);

        let mut stap = vec![0x18];
        for nal in [&[0x68, 0xCE][..], &[0x41, 0xA0][..]] {
            stap.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            stap.extend_from_slice(nal);
        }
        let au = dep.push(&rtp(&stap, true, 3, 180_000)).unwrap().unwrap();
        assert!(au.has_pps && au.has_b_slice);
        assert!(!au.is_idr);
        assert_eq!(au.pts_90k, Some(180_000));
        let scan = scan_annex_b_au(&au.data);
        assert!(scan.nals.iter().all(|n| n.nal_type != 0));
    }

    #[test]
    fn fu_a_reassembles_idr() {
        let nal_body = [0x11, 0x22, 0x33, 0x44, 0x55];
        let mut dep = RtpH264Depacketizer::new();
        let first = {
            let mut p = vec![0x7C, 0x85];
            p.extend_from_slice(&nal_body[..2]);
            rtp(&p, false, 7, 50)
        };
        let second = {
            let mut p = vec![0x7C, 0x45];
            p.extend_from_slice(&nal_body[2..]);
            rtp(&p, true, 8, 50)
        };
        assert!(dep.push(&first).unwrap().is_none());
        let au = dep.push(&second).unwrap().unwrap();
        assert_eq!(au.data, [0, 0, 0, 1, 0x65, 0x11, 0x22, 0x33, 0x44, 0x55]);
        assert!(au.is_idr);
        assert!(!au.corrupt);
        assert_eq!(au.pts_90k, Some(50));
    }

    #[test]
    fn sequence_gap_marks_corrupt() {
        let mut dep = RtpH264Depacketizer::new();
        let _ = dep.push(&rtp(&[0x09, 0x10], false, 1, 1)).unwrap();
        let au = dep.push(&rtp(&[0x65, 0x88], true, 3, 1)).unwrap().unwrap();
        assert!(au.corrupt);
        assert!(au.is_idr);
    }

    #[test]
    fn hero13_fu_a_orig_type_0_strips_pes() {
        let mut es = vec![0, 0, 0, 1, 0x09, 0x10];
        es.extend_from_slice(&[0, 0, 0, 1]);
        es.extend_from_slice(HERO13_SPS);
        es.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]);
        es.extend_from_slice(&[0, 0, 0, 1, 0x06, 0x05, 0x00]);
        es.extend_from_slice(&[0, 0, 0, 1, 0x65, 0xB8, 0x20, 0x01]);
        let pes = pes_video(Some(90_000), &es);
        assert!(pes.starts_with(&[0x00, 0x00, 0x01, 0xE0]));

        let mut dep = RtpH264Depacketizer::new();
        let chunks: Vec<&[u8]> = pes.chunks(12).collect();
        let last = chunks.len() - 1;
        let mut au = None;
        for (i, chunk) in chunks.iter().enumerate() {
            let mut header = 0u8;
            if i == 0 {
                header |= 0x80;
            }
            if i == last {
                header |= 0x40;
            }
            // orig_type stays 0.
            let mut payload = vec![0x1C, header];
            payload.extend_from_slice(chunk);
            let marker = i == last;
            let pushed = dep
                .push(&rtp(&payload, marker, 20 + i as u16, 12_345))
                .unwrap();
            if i != last {
                assert!(pushed.is_none());
            } else {
                au = pushed;
            }
        }
        let au = au.expect("marker emits AU");
        assert_eq!(au.data, es);
        assert_eq!(au.pts_90k, Some(90_000));
        assert!(au.is_idr && au.has_sps && au.has_pps);
        assert!(!au.corrupt);
        assert!(au.vui.unwrap().video_full_range_flag);
        let scan = scan_annex_b_au(&au.data);
        assert!(scan.nals.iter().all(|n| n.nal_type != 0));
        assert!(scan.nals.iter().any(|n| n.nal_type == 5));
        assert!(scan.nals.iter().any(|n| n.nal_type == 7));
        let info = dep.sps_info().unwrap();
        assert_eq!((info.width, info.height), (1920, 1080));
        assert_eq!(info.profile_level(), "High@L4.2");
        assert_eq!(info.colour_primaries, Some(1));
        assert!(dep.cached_pps().is_some());
    }

    fn hero13_es() -> Vec<u8> {
        let mut es = vec![0, 0, 0, 1, 0x09, 0x10];
        es.extend_from_slice(&[0, 0, 0, 1]);
        es.extend_from_slice(HERO13_SPS);
        es.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]);
        es.extend_from_slice(&[0, 0, 0, 1, 0x06, 0x05, 0x00]);
        es.extend_from_slice(&[0, 0, 0, 1, 0x65, 0xB8, 0x20, 0x01]);
        es
    }

    fn assert_hero13_picture(au: &AccessUnit, es: &[u8], pts: u64) {
        assert_eq!(au.data, es);
        assert_eq!(au.pts_90k, Some(pts));
        assert!(au.is_idr && au.has_sps && au.has_pps);
        assert!(!au.corrupt);
        let scan = scan_annex_b_au(&au.data);
        assert!(scan.nals.iter().all(|n| n.nal_type != 0));
        assert!(scan.nals.iter().any(|n| n.nal_type == 5));
        assert!(scan.nals.iter().any(|n| n.nal_type == 7));
    }

    #[test]
    fn hero13_fu_a_wire_reconstructs_stripped_pes_byte() {
        let es = hero13_es();
        let pes = pes_video(Some(180_000), &es);
        assert!(pes.starts_with(&[0x00, 0x00, 0x01, 0xE0]));
        // RFC 6184 consumed PES byte 0 into the FU indicator/header.
        let carried = &pes[1..];
        assert!(carried.starts_with(&[0x00, 0x01, 0xE0]));

        let mut dep = RtpH264Depacketizer::new();
        let chunks: Vec<&[u8]> = carried.chunks(16).collect();
        assert!(
            chunks.len() >= 3,
            "fixture must cover start, middle, and end fragments"
        );
        let last = chunks.len() - 1;
        let mut au = None;
        for (i, chunk) in chunks.iter().enumerate() {
            let mut header = 0u8;
            if i == 0 {
                header |= 0x80;
            }
            if i == last {
                header |= 0x40;
            }
            let mut payload = vec![0x1C, header];
            payload.extend_from_slice(chunk);
            if i == 0 {
                assert_eq!(payload[0], 0x1C);
                assert_eq!(payload[1] & 0x80, 0x80);
                assert!(payload[2..].starts_with(&[0x00, 0x01, 0xE0]));
            }
            if i == last {
                assert_eq!(payload[1] & 0x40, 0x40);
            }
            let marker = i == last;
            let pushed = dep
                .push(&rtp(&payload, marker, 40 + i as u16, 4_321))
                .unwrap();
            if i != last {
                assert!(pushed.is_none());
            } else {
                au = pushed;
            }
        }
        let au = au.expect("marker emits AU");
        assert_hero13_picture(&au, &es, 180_000);
        assert_ne!(au.pts_90k, Some(4_321));
    }

    #[test]
    fn hero13_single_packet_pes_nal_type_0() {
        let es = hero13_es();
        let pes = pes_video(Some(270_000), &es);
        assert!(pes.starts_with(&[0x00, 0x00, 0x01, 0xE0]));
        assert_eq!(pes[0] & 0x1F, 0);

        let mut dep = RtpH264Depacketizer::new();
        let au = dep
            .push(&rtp(&pes, true, 1, 99))
            .unwrap()
            .expect("marker emits AU");
        assert_hero13_picture(&au, &es, 270_000);
        assert_ne!(au.pts_90k, Some(99));
    }

    #[test]
    fn nal_type_0_without_video_pes_marks_corrupt() {
        let mut dep = RtpH264Depacketizer::new();
        assert!(dep.push(&rtp(&[0x09, 0x50], false, 1, 7)).unwrap().is_none());
        let au = dep
            .push(&rtp(&[0x00, 0x00, 0x01, 0xBA], true, 2, 7))
            .unwrap()
            .unwrap();
        assert!(au.corrupt);
        assert!(!au.is_idr);
        let scan = scan_annex_b_au(&au.data);
        assert!(scan.nals.iter().all(|n| n.nal_type != 0));
    }

    #[test]
    fn fu_a_caps_reassembly_buffer() {
        let mut dep = RtpH264Depacketizer::new();
        let chunk = vec![0xABu8; 32 * 1024];
        let mut seq = 1u16;
        let mut sent = 0usize;
        let mut first = vec![0x7C, 0x81];
        first.extend_from_slice(&chunk);
        assert!(dep.push(&rtp(&first, false, seq, 9)).unwrap().is_none());
        sent += chunk.len() + 1;
        seq = seq.wrapping_add(1);
        while sent <= MAX_ACCESS_UNIT_BYTES {
            let mut payload = vec![0x7C, 0x01];
            payload.extend_from_slice(&chunk);
            assert!(dep.push(&rtp(&payload, false, seq, 9)).unwrap().is_none());
            sent += chunk.len();
            seq = seq.wrapping_add(1);
        }
        let au = dep
            .push(&rtp(&[0x7C, 0x41, 0x00], true, seq, 9))
            .unwrap()
            .unwrap();
        assert!(au.corrupt);
        assert!(au.data.len() <= MAX_ACCESS_UNIT_BYTES);
        assert!(au.data.starts_with(&[0, 0, 0, 1, 0x61]));
        assert!(!au.is_idr);
    }

    #[test]
    fn timestamp_change_discards_corrupt_incomplete_before_fresh_pes_idr() {
        let mut dep = RtpH264Depacketizer::new();
        assert!(dep.push(&rtp(&[0x41, 0xAA], false, 1, 100)).unwrap().is_none());
        // Reserved NAL type 30 corrupts the still-incomplete first timestamp.
        assert!(dep.push(&rtp(&[0x7E, 0x00], false, 2, 100)).unwrap().is_none());

        let es = hero13_es();
        let pes = pes_video(Some(180_000), &es);
        let au = dep
            .push(&rtp(&pes, true, 3, 200))
            .unwrap()
            .expect("fresh PES IDR emits");
        assert_hero13_picture(&au, &es, 180_000);
    }

    #[test]
    fn fu_a_start_while_unfinished_marks_corrupt() {
        let mut dep = RtpH264Depacketizer::new();
        assert!(dep.push(&rtp(&[0x7C, 0x85, 0x11], false, 1, 50)).unwrap().is_none());
        assert!(dep.push(&rtp(&[0x7C, 0x85, 0x22], false, 2, 50)).unwrap().is_none());
        let au = dep
            .push(&rtp(&[0x7C, 0x45, 0x33], true, 3, 50))
            .unwrap()
            .expect("end fragment emits");
        assert!(au.corrupt);
    }

    #[test]
    fn empty_corrupt_emit_marks_next_non_idr_corrupt_once() {
        let mut dep = RtpH264Depacketizer::new();
        assert!(
            dep.push(&rtp(&[0x7E, 0x00], true, 1, 10)).unwrap().is_none(),
            "reserved NAL with marker emits no bytes"
        );

        let au = dep
            .push(&rtp(&[0x41, 0xA0], true, 2, 11))
            .unwrap()
            .expect("next non-IDR emits");
        assert!(au.corrupt, "discontinuity must carry into the next non-IDR AU");

        let au = dep
            .push(&rtp(&[0x41, 0xA0], true, 3, 12))
            .unwrap()
            .expect("following non-IDR emits");
        assert!(!au.corrupt, "discontinuity is represented once");
    }

    #[test]
    fn empty_corrupt_emit_does_not_taint_a_fresh_idr() {
        let mut dep = RtpH264Depacketizer::new();
        assert!(dep.push(&rtp(&[0x7E, 0x00], true, 1, 10)).unwrap().is_none());
        let es = hero13_es();
        let pes = pes_video(Some(90_000), &es);
        let au = dep
            .push(&rtp(&pes, true, 2, 11))
            .unwrap()
            .expect("fresh PES IDR emits");
        assert_hero13_picture(&au, &es, 90_000);
    }

    #[test]
    fn timestamp_change_discards_stale_bytes_and_marks_next_non_idr() {
        let mut dep = RtpH264Depacketizer::new();
        assert!(dep.push(&rtp(&[0x41, 0xAA], false, 1, 10)).unwrap().is_none());
        let au = dep
            .push(&rtp(&[0x41, 0xBB], true, 2, 11))
            .unwrap()
            .expect("new timestamp emits");
        assert_eq!(au.data, [0, 0, 0, 1, 0x41, 0xBB]);
        assert!(au.corrupt);
    }

    #[test]
    fn orphan_fu_continuation_timestamp_change_does_not_taint_fresh_idrs() {
        let mut dep = RtpH264Depacketizer::new();
        // Continuation with no start fragment: marker stays clear, so nothing
        // is buffered, but the picture is already marked corrupt.
        let orphan = rtp(&[0x7C, 0x05, 0x11, 0x22], false, 1, 100);
        assert!(dep.push(&orphan).unwrap().is_none());

        let es = hero13_es();
        let pes = pes_video(Some(180_000), &es);
        let au = dep
            .push(&rtp(&pes, true, 2, 200))
            .unwrap()
            .expect("fresh PES IDR emits");
        assert_hero13_picture(&au, &es, 180_000);

        let au = dep
            .push(&rtp(&[0x65, 0xB8, 0x00], true, 3, 300))
            .unwrap()
            .expect("non-PES IDR emits");
        assert_eq!(au.data, [0, 0, 0, 1, 0x65, 0xB8, 0x00]);
        assert!(au.is_idr);
        assert!(!au.corrupt);
        assert_eq!(au.pts_90k, Some(300));
    }

}

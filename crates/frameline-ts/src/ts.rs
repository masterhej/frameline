use frameline_frame::{AccessUnit, MAX_ACCESS_UNIT_BYTES};

use crate::au::AuAssembler;
use crate::error::Error;
use crate::pts::strip_pes;
use crate::sps::SpsInfo;

/// MPEG-TS demuxer that follows PAT → PMT → H.264 (stream type `0x1B`).
///
/// Audio and private PIDs are ignored. The continuity counter of the video PID
/// is tracked modulo 16; a gap marks the access unit corrupt. PES stream id
/// `0xE0`–`0xEF` headers are stripped and the 33-bit 90 kHz PTS is unwrapped.
#[derive(Debug)]
pub struct TsDemuxer {
    aus: AuAssembler,
    program: Option<u16>,
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    last_cc: Option<u8>,
    pes_buf: Vec<u8>,
    expected_len: Option<usize>,
    pes_len_known: bool,
    corrupt: bool,
    dropping: bool,
}

impl Default for TsDemuxer {
    fn default() -> Self {
        Self::new()
    }
}

impl TsDemuxer {
    pub fn new() -> Self {
        Self {
            aus: AuAssembler::new(),
            program: None,
            pmt_pid: None,
            video_pid: None,
            last_cc: None,
            pes_buf: Vec::new(),
            expected_len: None,
            pes_len_known: false,
            corrupt: false,
            dropping: false,
        }
    }

    pub fn set_generation(&mut self, generation: u64) {
        self.aus.generation = generation;
    }

    pub fn video_pid(&self) -> Option<u16> {
        self.video_pid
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

    /// Push one 188-byte TS packet. Completed access units are returned in order.
    pub fn push(&mut self, packet: &[u8]) -> Result<Vec<AccessUnit>, Error> {
        if packet.len() != 188 {
            return Err(Error::BadPacketSize(packet.len()));
        }
        if packet[0] != 0x47 {
            return Err(Error::BadSync(packet[0]));
        }
        let parsed = parse_packet(packet)?;
        if parsed.pid == 0 {
            self.ingest_pat(parsed.payload, parsed.pusi);
            return Ok(Vec::new());
        }
        if self.pmt_pid == Some(parsed.pid) {
            self.ingest_pmt(parsed.payload, parsed.pusi);
            return Ok(Vec::new());
        }
        if self.video_pid == Some(parsed.pid) {
            return Ok(self.ingest_video(&parsed));
        }
        Ok(Vec::new())
    }

    /// Emit a trailing PES that used `PES_packet_length == 0` or was cut short.
    pub fn flush(&mut self) -> Vec<AccessUnit> {
        if self.pes_buf.is_empty() {
            return Vec::new();
        }
        let incomplete = match self.expected_len {
            Some(n) => self.pes_buf.len() < n,
            None => false,
        };
        self.finish_pes(incomplete || self.dropping)
    }

    fn ingest_pat(&mut self, payload: &[u8], pusi: bool) {
        let Some(section) = psi_section(payload, pusi) else {
            return;
        };
        if section.first().copied() != Some(0x00) || section.len() < 8 {
            return;
        }
        let mut i = 8;
        while i + 4 <= section.len() {
            let program = u16::from_be_bytes([section[i], section[i + 1]]);
            let pid = u16::from_be_bytes([section[i + 2], section[i + 3]]) & 0x1FFF;
            if program != 0 {
                if self.program != Some(program) || self.pmt_pid != Some(pid) {
                    self.program = Some(program);
                    self.pmt_pid = Some(pid);
                    self.video_pid = None;
                    self.reset_stream_state();
                }
                return;
            }
            i += 4;
        }
    }

    fn ingest_pmt(&mut self, payload: &[u8], pusi: bool) {
        let Some(section) = psi_section(payload, pusi) else {
            return;
        };
        if section.first().copied() != Some(0x02) || section.len() < 12 {
            return;
        }
        let info_len = (u16::from_be_bytes([section[10], section[11]]) & 0x0FFF) as usize;
        let mut i = 12 + info_len;
        if i > section.len() {
            return;
        }
        let mut new_video_pid = None;
        while i + 5 <= section.len() {
            let stream_type = section[i];
            let pid = u16::from_be_bytes([section[i + 1], section[i + 2]]) & 0x1FFF;
            let es_info = (u16::from_be_bytes([section[i + 3], section[i + 4]]) & 0x0FFF) as usize;
            if stream_type == 0x1B {
                new_video_pid = Some(pid);
            }
            i = i.saturating_add(5).saturating_add(es_info);
        }
        if new_video_pid != self.video_pid {
            self.reset_stream_state();
            self.video_pid = new_video_pid;
        }
    }

    fn reset_stream_state(&mut self) {
        self.last_cc = None;
        self.pes_buf.clear();
        self.expected_len = None;
        self.pes_len_known = false;
        self.corrupt = false;
        self.dropping = false;
        self.aus.cached_sps = None;
        self.aus.cached_pps = None;
        self.aus.sps_info = None;
        self.aus.last_pts_33 = None;
    }

    /// Returns `(continuity_gap, take_payload)`.
    fn observe_cc(&mut self, pkt: &Packet<'_>) -> (bool, bool) {
        let mut gap = pkt.tei;
        let take = !pkt.tei;
        if pkt.discontinuity {
            // An adaptation-only discontinuity packet does not carry a payload,
            // so its CC is not a baseline. Remembering it drops a following
            // payload that repeats that CC and flags a reset CC as a gap.
            self.last_cc = if pkt.has_payload { Some(pkt.cc) } else { None };
            return (gap || !self.pes_buf.is_empty(), take);
        }
        if !pkt.has_payload {
            return (false, false);
        }
        if let Some(last) = self.last_cc {
            let expected = last.wrapping_add(1) & 0x0F;
            if pkt.cc == last {
                return (false, false);
            }
            if pkt.cc != expected {
                gap = true;
            }
        }
        self.last_cc = Some(pkt.cc);
        (gap, take)
    }

    fn ingest_video(&mut self, pkt: &Packet<'_>) -> Vec<AccessUnit> {
        let (gap, take) = self.observe_cc(pkt);
        let mut out = Vec::new();
        let starting = pkt.pusi && take && !pkt.payload.is_empty();
        // A PUSI that begins the next PES must stamp this packet's continuity gap,
        // and a short bounded length, onto the PES being closed. `finish_pes`
        // clears both flags before the new PES is appended.
        let closed_open_pes = starting && !self.pes_buf.is_empty();
        if closed_open_pes {
            let incomplete = self.expected_len.is_some_and(|n| self.pes_buf.len() < n);
            out.extend(self.finish_pes(incomplete || gap));
        }
        if !take || pkt.payload.is_empty() {
            if gap && !self.pes_buf.is_empty() {
                self.corrupt = true;
            }
            return out;
        }
        if self.pes_buf.is_empty() && !starting {
            return out;
        }
        if gap && !closed_open_pes {
            self.corrupt = true;
        }
        if !self.dropping {
            self.append_limited(pkt.payload);
            self.note_length();
            if let Some(total) = self.expected_len {
                if self.pes_buf.len() >= total {
                    if self.pes_buf.len() > total {
                        self.pes_buf.truncate(total);
                        self.corrupt = true;
                    }
                    out.extend(self.finish_pes(false));
                }
            }
        }
        out
    }

    fn append_limited(&mut self, data: &[u8]) {
        let limit = MAX_ACCESS_UNIT_BYTES + 1024;
        if self.pes_buf.len() >= limit {
            self.dropping = true;
            self.corrupt = true;
            return;
        }
        let room = limit - self.pes_buf.len();
        if data.len() > room {
            self.pes_buf.extend_from_slice(&data[..room]);
            self.dropping = true;
            self.corrupt = true;
        } else {
            self.pes_buf.extend_from_slice(data);
        }
    }

    fn note_length(&mut self) {
        if self.pes_len_known || self.pes_buf.len() < 6 {
            return;
        }
        self.pes_len_known = true;
        if self.pes_buf[0] != 0 || self.pes_buf[1] != 0 || self.pes_buf[2] != 1 {
            return;
        }
        let plen = u16::from_be_bytes([self.pes_buf[4], self.pes_buf[5]]) as usize;
        if plen > 0 {
            self.expected_len = Some(6 + plen);
        }
    }

    fn finish_pes(&mut self, mark_incomplete: bool) -> Vec<AccessUnit> {
        if mark_incomplete {
            self.corrupt = true;
        }
        let buf = std::mem::take(&mut self.pes_buf);
        let mut corrupt = self.corrupt || self.dropping;
        self.corrupt = false;
        self.dropping = false;
        self.expected_len = None;
        self.pes_len_known = false;
        let Some(pes) = strip_pes(&buf) else {
            return Vec::new();
        };
        let mut es = pes.elementary;
        if es.len() > MAX_ACCESS_UNIT_BYTES {
            es.truncate(MAX_ACCESS_UNIT_BYTES);
            corrupt = true;
        }
        if es.is_empty() {
            return Vec::new();
        }
        vec![self.aus.build(es, pes.pts_33, true, corrupt)]
    }
}

struct Packet<'a> {
    pid: u16,
    pusi: bool,
    cc: u8,
    discontinuity: bool,
    tei: bool,
    has_payload: bool,
    payload: &'a [u8],
}

fn parse_packet(packet: &[u8]) -> Result<Packet<'_>, Error> {
    let tei = packet[1] & 0x80 != 0;
    let pusi = packet[1] & 0x40 != 0;
    let pid = u16::from_be_bytes([packet[1] & 0x1F, packet[2]]);
    let afc = (packet[3] >> 4) & 0x03;
    let cc = packet[3] & 0x0F;
    let has_adapt = afc & 0b10 != 0;
    let has_payload = afc & 0b01 != 0;
    let mut offset = 4usize;
    let mut discontinuity = false;
    if has_adapt {
        if offset >= packet.len() {
            return Err(Error::BadAdaptation);
        }
        let afl = packet[offset] as usize;
        offset += 1;
        if afl > 0 {
            if offset >= packet.len() {
                return Err(Error::BadAdaptation);
            }
            discontinuity = packet[offset] & 0x80 != 0;
        }
        if offset + afl > packet.len() {
            return Err(Error::BadAdaptation);
        }
        offset += afl;
    }
    let payload = if has_payload {
        &packet[offset..]
    } else {
        &[]
    };
    Ok(Packet {
        pid,
        pusi,
        cc,
        discontinuity,
        tei,
        has_payload,
        payload,
    })
}

fn psi_section(payload: &[u8], pusi: bool) -> Option<&[u8]> {
    if !pusi || payload.is_empty() {
        return None;
    }
    let pointer = payload[0] as usize;
    let rest = payload.get(1 + pointer..)?;
    if rest.len() < 8 {
        return None;
    }
    let section_length = ((rest[1] as usize) & 0x0F) << 8 | rest[2] as usize;
    let total = 3 + section_length;
    if section_length < 4 || rest.len() < total {
        return None;
    }
    let section = &rest[..total];
    let (body, crc_bytes) = section.split_at(section.len() - 4);
    let crc = u32::from_be_bytes(crc_bytes.try_into().ok()?);
    if mpeg_crc32(body) != crc {
        return None;
    }
    if body.len() < 6 || body[5] & 0x01 == 0 {
        return None;
    }
    Some(body)
}

fn mpeg_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            if crc & 0x8000_0000 != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pts::pes_video;
    use crate::sps::HERO13_SPS;

    fn with_crc(mut body: Vec<u8>) -> Vec<u8> {
        let crc = mpeg_crc32(&body);
        body.extend_from_slice(&crc.to_be_bytes());
        body
    }

    fn pat(pmt_pid: u16) -> Vec<u8> {
        let mut body = vec![0x00, 0xB0, 13, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01];
        let pid = 0xE000 | pmt_pid;
        body.push((pid >> 8) as u8);
        body.push(pid as u8);
        let mut payload = vec![0x00];
        payload.extend(with_crc(body));
        payload
    }

    fn pmt(streams: &[(u8, u16)]) -> Vec<u8> {
        let section_length = 13 + streams.len() * 5;
        let mut body = vec![
            0x02,
            0xB0 | ((section_length >> 8) as u8),
            (section_length & 0xFF) as u8,
            0x00,
            0x01,
            0xC1,
            0x00,
            0x00,
        ];
        let pcr = 0xE000 | streams.first().map(|s| s.1).unwrap_or(0x100);
        body.push((pcr >> 8) as u8);
        body.push(pcr as u8);
        body.push(0xF0);
        body.push(0x00);
        for &(stream_type, pid) in streams {
            body.push(stream_type);
            let epid = 0xE000 | pid;
            body.push((epid >> 8) as u8);
            body.push(epid as u8);
            body.push(0xF0);
            body.push(0x00);
        }
        let mut payload = vec![0x00];
        payload.extend(with_crc(body));
        payload
    }

    fn ts_packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> [u8; 188] {
        assert!(payload.len() <= 184);
        let mut pkt = [0xFFu8; 188];
        pkt[0] = 0x47;
        pkt[1] = ((pusi as u8) << 6) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = pid as u8;
        if payload.len() == 184 {
            pkt[3] = 0x10 | (cc & 0x0F);
            pkt[4..].copy_from_slice(payload);
            return pkt;
        }
        let afl = 183 - payload.len();
        pkt[3] = 0x30 | (cc & 0x0F);
        pkt[4] = afl as u8;
        if afl > 0 {
            pkt[5] = 0x00;
            for byte in pkt.iter_mut().skip(6).take(afl - 1) {
                *byte = 0xFF;
            }
        }
        let off = 5 + afl;
        pkt[off..off + payload.len()].copy_from_slice(payload);
        pkt
    }

    fn packets(pid: u16, mut cc: u8, data: &[u8]) -> (Vec<[u8; 188]>, u8) {
        let mut out = Vec::new();
        let mut rest = data;
        let mut first = true;
        while !rest.is_empty() {
            let n = rest.len().min(184);
            out.push(ts_packet(pid, first, cc, &rest[..n]));
            rest = &rest[n..];
            first = false;
            cc = cc.wrapping_add(1) & 0x0F;
        }
        (out, cc)
    }

    fn prime(demux: &mut TsDemuxer) {
        let pat_pkt = ts_packet(0, true, 0, &pat(0x1000));
        let pmt_pkt = ts_packet(
            0x1000,
            true,
            0,
            &pmt(&[(0x1B, 0x0101), (0x0F, 0x0102), (0x06, 0x0103)]),
        );
        assert!(demux.push(&pat_pkt).unwrap().is_empty());
        assert!(demux.push(&pmt_pkt).unwrap().is_empty());
        assert_eq!(demux.video_pid(), Some(0x0101));
    }

    #[test]
    fn rejects_bad_sync_and_size() {
        let demux = TsDemuxer::new();
        let mut demux = demux;
        assert!(matches!(demux.push(&[0u8; 10]), Err(Error::BadPacketSize(10))));
        let mut pkt = [0u8; 188];
        pkt[0] = 0x46;
        assert!(matches!(demux.push(&pkt), Err(Error::BadSync(0x46))));
    }

    #[test]
    fn demux_video_strips_pes_and_ignores_audio() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let mut es = vec![0, 0, 0, 1];
        es.extend_from_slice(HERO13_SPS);
        es.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]);
        es.extend_from_slice(&[0, 0, 0, 1, 0x65, 0xB8, 0x00, 0x10]);
        let pes = pes_video(Some(90_000), &es);
        let (pkts, _) = packets(0x0101, 0, &pes);
        let audio = pes_video(Some(1), &[0x11, 0x22, 0x33, 0x44]);
        let audio_pkt = ts_packet(0x0102, true, 0, &audio[..audio.len().min(184)]);
        let private_pkt = ts_packet(0x0103, true, 5, &[0, 0, 1, 0xBD, 0, 3, 1, 2, 3]);
        let null_pkt = ts_packet(0x1FFF, false, 1, &[0x00]);

        let mut aus = Vec::new();
        for (i, pkt) in pkts.iter().enumerate() {
            if i == 0 {
                assert!(demux.push(&audio_pkt).unwrap().is_empty());
                assert!(demux.push(&private_pkt).unwrap().is_empty());
                assert!(demux.push(&null_pkt).unwrap().is_empty());
            }
            aus.extend(demux.push(pkt).unwrap());
        }
        assert_eq!(aus.len(), 1);
        let au = &aus[0];
        assert_eq!(au.data, es);
        assert_eq!(au.pts_90k, Some(90_000));
        assert!(au.is_idr && au.has_sps && au.has_pps);
        assert!(!au.has_b_slice);
        assert!(!au.corrupt);
        assert!(au.vui.unwrap().video_full_range_flag);
        let info = demux.sps_info().unwrap();
        assert_eq!((info.width, info.height), (1920, 1080));
        assert_eq!(info.profile_level(), "High@L4.2");
        assert!(demux.cached_sps().unwrap().starts_with(&[0x67]));
        assert_eq!(demux.cached_pps().unwrap()[0] & 0x1F, 8);
    }

    #[test]
    fn continuity_gap_marks_au_corrupt_and_wraps_cleanly() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let es = [0u8, 0, 0, 1, 0x65, 0x88, 0x10];
        let pes = pes_video(Some(100), &es);
        let first = ts_packet(0x0101, true, 0, &pes);
        let aus = demux.push(&first).unwrap();
        assert_eq!(aus.len(), 1);
        assert!(!aus[0].corrupt);
        assert_eq!(aus[0].pts_90k, Some(100));

        let second = ts_packet(0x0101, true, 2, &pes);
        let aus = demux.push(&second).unwrap();
        assert_eq!(aus.len(), 1);
        assert!(aus[0].corrupt);
    }

    #[test]
    fn continuity_counter_wraps_without_false_gap() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let mut split_es = vec![0u8, 0, 0, 1, 0x65, 0x88, 0x10];
        split_es.extend(std::iter::repeat_n(0x22, 200));
        let split = pes_video(Some(200), &split_es);
        assert!(split.len() > 184);
        let (mut pkts, _) = packets(0x0101, 15, &split);
        assert_eq!(pkts[0][3] & 0x0F, 15);
        assert_eq!(pkts[1][3] & 0x0F, 0);
        let private_pkt = ts_packet(0x0103, true, 9, &[0u8; 20]);
        let mut aus = demux.push(&pkts.remove(0)).unwrap();
        assert!(aus.is_empty());
        assert!(demux.push(&private_pkt).unwrap().is_empty());
        aus.extend(demux.push(&pkts.remove(0)).unwrap());
        assert_eq!(aus.len(), 1);
        assert!(!aus[0].corrupt);
        assert_eq!(aus[0].data, split_es);
        assert_eq!(aus[0].pts_90k, Some(200));
    }

    #[test]
    fn pts_33_wraps_to_64_bit() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let es = [0u8, 0, 0, 1, 0x41, 0xA0, 0x00];
        let first_pts = (1 << 33) - 20;
        let pes1 = pes_video(Some(first_pts), &es);
        let aus = demux.push(&ts_packet(0x0101, true, 0, &pes1)).unwrap();
        assert_eq!(aus[0].pts_90k, Some(first_pts));
        assert!(aus[0].has_b_slice);
        let pes2 = pes_video(Some(30), &es);
        let aus = demux.push(&ts_packet(0x0101, true, 1, &pes2)).unwrap();
        assert_eq!(aus[0].pts_90k, Some((1 << 33) + 30));
        assert!(!aus[0].corrupt);
    }

    #[test]
    fn caps_access_unit_and_marks_corrupt() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let es = vec![0x11u8; MAX_ACCESS_UNIT_BYTES + 64];
        let pes = pes_video(None, &es);
        let (pkts, _) = packets(0x0101, 0, &pes);
        let mut aus = Vec::new();
        for pkt in &pkts {
            aus.extend(demux.push(pkt).unwrap());
        }
        aus.extend(demux.flush());
        assert_eq!(aus.len(), 1);
        assert!(aus[0].corrupt);
        assert_eq!(aus[0].data.len(), MAX_ACCESS_UNIT_BYTES);
        assert_eq!(aus[0].pts_90k, None);
        assert!(!aus[0].data.starts_with(&[0x00, 0x00, 0x01, 0xE0]));
    }

    fn pes_unbounded(pts: u64, elementary: &[u8]) -> Vec<u8> {
        let mut pes = pes_video(Some(pts), elementary);
        pes[4] = 0;
        pes[5] = 0;
        pes
    }

    #[test]
    fn unbounded_pes_cc_gap_at_pusi_marks_closing_au() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let es1 = [0u8, 0, 0, 1, 0x65, 0x88, 0x10];
        let open = pes_unbounded(1_000, &es1);
        assert!(open.len() <= 184);
        let aus = demux.push(&ts_packet(0x0101, true, 0, &open)).unwrap();
        assert!(aus.is_empty(), "length 0 stays open until the next PUSI");

        let es2 = [0u8, 0, 0, 1, 0x65, 0x88, 0x11];
        let next = pes_video(Some(2_000), &es2);
        // CC 2 skips 1, so the gap belongs to the PES that was still open.
        let aus = demux.push(&ts_packet(0x0101, true, 2, &next)).unwrap();
        assert_eq!(aus.len(), 2);
        assert!(aus[0].corrupt);
        assert_eq!(aus[0].data, es1);
        assert_eq!(aus[0].pts_90k, Some(1_000));
        assert!(!aus[1].corrupt);
        assert_eq!(aus[1].data, es2);
        assert_eq!(aus[1].pts_90k, Some(2_000));
    }

    #[test]
    fn truncated_bounded_pes_at_pusi_marks_closing_au() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let mut es = vec![0u8, 0, 0, 1, 0x65, 0x88];
        es.extend(std::iter::repeat_n(0x5A, 300));
        let pes = pes_video(Some(4_000), &es);
        assert!(pes.len() > 184);
        let (pkts, _) = packets(0x0101, 0, &pes);
        let aus = demux.push(&pkts[0]).unwrap();
        assert!(aus.is_empty());
        let next_cc = (pkts[0][3] & 0x0F).wrapping_add(1) & 0x0F;

        let es2 = [0u8, 0, 0, 1, 0x41, 0xA0, 0x00];
        let next = pes_video(Some(5_000), &es2);
        let aus = demux.push(&ts_packet(0x0101, true, next_cc, &next)).unwrap();
        assert_eq!(aus.len(), 2);
        assert!(aus[0].corrupt);
        assert!(aus[0].data.len() < es.len());
        assert!(aus[0].data.starts_with(&[0, 0, 0, 1, 0x65]));
        assert_eq!(aus[0].pts_90k, Some(4_000));
        assert!(!aus[1].corrupt);
        assert_eq!(aus[1].data, es2);
        assert!(aus[1].has_b_slice);
        assert_eq!(aus[1].pts_90k, Some(5_000));
    }

    fn pat_program(program: u16, pmt_pid: u16) -> Vec<u8> {
        let mut body = vec![0x00, 0xB0, 13, 0x00, 0x01, 0xC1, 0x00, 0x00];
        body.extend_from_slice(&program.to_be_bytes());
        let pid = 0xE000 | pmt_pid;
        body.push((pid >> 8) as u8);
        body.push(pid as u8);
        let mut payload = vec![0x00];
        payload.extend(with_crc(body));
        payload
    }

    fn adaptation_discontinuity(pid: u16, cc: u8) -> [u8; 188] {
        let mut pkt = [0xFFu8; 188];
        pkt[0] = 0x47;
        pkt[1] = ((pid >> 8) as u8) & 0x1F;
        pkt[2] = pid as u8;
        pkt[3] = 0x20 | (cc & 0x0F);
        pkt[4] = 183;
        pkt[5] = 0x80;
        pkt
    }

    fn send_single_clean_au(demux: &mut TsDemuxer, cc: u8) {
        let mut es = vec![0, 0, 0, 1];
        es.extend_from_slice(HERO13_SPS);
        es.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]);
        es.extend_from_slice(&[0, 0, 0, 1, 0x65, 0xB8, 0x00]);
        let pes = pes_video(Some(90_000), &es);
        let aus = demux.push(&ts_packet(0x0101, true, cc, &pes)).unwrap();
        assert_eq!(aus.len(), 1);
        assert!(!aus[0].corrupt);
        assert!(demux.cached_sps().is_some());
        assert!(demux.cached_pps().is_some());
        assert!(demux.sps_info().is_some());
    }

    #[test]
    fn video_pid_change_resets_partial_pes_cc_and_parameter_sets() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        send_single_clean_au(&mut demux, 0);

        let old_es = [0u8, 0, 0, 1, 0x65, 0x88, 0x10];
        let open = pes_unbounded(1_000, &old_es);
        assert!(demux.push(&ts_packet(0x0101, true, 1, &open)).unwrap().is_empty());
        assert!(!demux.pes_buf.is_empty());

        let replacement = ts_packet(0x1000, true, 1, &pmt(&[(0x1B, 0x0201), (0x0F, 0x0102)]));
        assert!(demux.push(&replacement).unwrap().is_empty());
        assert_eq!(demux.video_pid(), Some(0x0201));
        assert!(demux.pes_buf.is_empty());
        assert!(demux.last_cc.is_none());
        assert!(demux.cached_sps().is_none());
        assert!(demux.cached_pps().is_none());
        assert!(demux.sps_info().is_none());

        let new_es = [0u8, 0, 0, 1, 0x41, 0xA0, 0x00];
        let new_pes = pes_video(Some(2_000), &new_es);
        // CC 7 would be a gap from the old PID's counter. After the reset it is
        // simply the first continuity counter of the replacement video PID.
        let aus = demux.push(&ts_packet(0x0201, true, 7, &new_pes)).unwrap();
        assert_eq!(aus.len(), 1, "the stale partial PES must not close into the new stream");
        assert!(!aus[0].corrupt);
        assert_eq!(aus[0].data, new_es);
        assert_eq!(aus[0].pts_90k, Some(2_000));
    }

    #[test]
    fn replacement_pmt_without_h264_clears_video_pid_and_parameter_sets() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        send_single_clean_au(&mut demux, 0);

        let replacement = ts_packet(0x1000, true, 1, &pmt(&[(0x0F, 0x0102)]));
        assert!(demux.push(&replacement).unwrap().is_empty());
        assert_eq!(demux.video_pid(), None);
        assert!(demux.cached_sps().is_none());
        assert!(demux.cached_pps().is_none());
        assert!(demux.sps_info().is_none());

        let es = [0u8, 0, 0, 1, 0x65, 0x88, 0x10];
        let pes = pes_video(Some(3_000), &es);
        assert!(demux.push(&ts_packet(0x0101, true, 1, &pes)).unwrap().is_empty());
    }

    #[test]
    fn pat_program_or_pmt_change_resets_video_state() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        send_single_clean_au(&mut demux, 0);

        let same_pmt_new_program = ts_packet(0, true, 1, &pat_program(2, 0x1000));
        assert!(demux.push(&same_pmt_new_program).unwrap().is_empty());
        assert_eq!(demux.video_pid(), None);
        assert!(demux.cached_sps().is_none());
        assert!(demux.sps_info().is_none());

        let restore = ts_packet(0x1000, true, 2, &pmt(&[(0x1B, 0x0101)]));
        assert!(demux.push(&restore).unwrap().is_empty());
        assert_eq!(demux.video_pid(), Some(0x0101));
        send_single_clean_au(&mut demux, 9);

        let new_pmt = ts_packet(0, true, 2, &pat_program(2, 0x1001));
        assert!(demux.push(&new_pmt).unwrap().is_empty());
        assert_eq!(demux.video_pid(), None);
        assert!(demux.cached_sps().is_none());
        assert!(demux.last_cc.is_none());
    }

    #[test]
    fn adaptation_discontinuity_marks_open_pes_corrupt() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let es1 = [0u8, 0, 0, 1, 0x65, 0x88, 0x10];
        let open = pes_unbounded(1_000, &es1);
        assert!(demux.push(&ts_packet(0x0101, true, 0, &open)).unwrap().is_empty());

        assert!(demux.push(&adaptation_discontinuity(0x0101, 0)).unwrap().is_empty());

        let es2 = [0u8, 0, 0, 1, 0x41, 0xA0, 0x00];
        let next = pes_video(Some(2_000), &es2);
        let aus = demux.push(&ts_packet(0x0101, true, 1, &next)).unwrap();
        assert_eq!(aus.len(), 2);
        assert!(aus[0].corrupt);
        assert_eq!(aus[0].data, es1);
        assert!(!aus[1].corrupt);
        assert_eq!(aus[1].data, es2);
    }

    #[test]
    fn adaptation_only_discontinuity_accepts_same_cc_payload() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let es = [0u8, 0, 0, 1, 0x65, 0x88, 0x10];
        let pes = pes_video(Some(1_000), &es);
        let aus = demux.push(&ts_packet(0x0101, true, 5, &pes)).unwrap();
        assert_eq!(aus.len(), 1);
        assert!(!aus[0].corrupt);

        assert!(demux.push(&adaptation_discontinuity(0x0101, 5)).unwrap().is_empty());

        let es2 = [0u8, 0, 0, 1, 0x65, 0x88, 0x11];
        let next = pes_video(Some(2_000), &es2);
        let aus = demux.push(&ts_packet(0x0101, true, 5, &next)).unwrap();
        assert_eq!(
            aus.len(),
            1,
            "same CC after an adaptation-only discontinuity must not be dropped"
        );
        assert!(!aus[0].corrupt);
        assert_eq!(aus[0].data, es2);
        assert_eq!(aus[0].pts_90k, Some(2_000));
    }

    #[test]
    fn adaptation_only_discontinuity_accepts_reset_cc_payload() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let es = [0u8, 0, 0, 1, 0x65, 0x88, 0x10];
        let pes = pes_video(Some(1_000), &es);
        let aus = demux.push(&ts_packet(0x0101, true, 5, &pes)).unwrap();
        assert_eq!(aus.len(), 1);

        assert!(demux.push(&adaptation_discontinuity(0x0101, 5)).unwrap().is_empty());

        let es2 = [0u8, 0, 0, 1, 0x41, 0xA0, 0x00];
        let next = pes_video(Some(30), &es2);
        let aus = demux.push(&ts_packet(0x0101, true, 0, &next)).unwrap();
        assert_eq!(aus.len(), 1, "a reset CC must not be treated as a continuity gap");
        assert!(!aus[0].corrupt);
        assert_eq!(aus[0].data, es2);
        assert!(aus[0].has_b_slice);
        assert_eq!(aus[0].pts_90k, Some(30));
    }

    #[test]
    fn video_pid_change_resets_pts_unwrap_baseline() {
        let mut demux = TsDemuxer::new();
        prime(&mut demux);
        let es = [0u8, 0, 0, 1, 0x41, 0xA0, 0x00];
        let high = (1 << 33) - 20;
        let pes = pes_video(Some(high), &es);
        let aus = demux.push(&ts_packet(0x0101, true, 0, &pes)).unwrap();
        assert_eq!(aus[0].pts_90k, Some(high));

        let replacement = ts_packet(0x1000, true, 1, &pmt(&[(0x1B, 0x0201)]));
        assert!(demux.push(&replacement).unwrap().is_empty());
        assert!(demux.aus.last_pts_33.is_none());

        let pes2 = pes_video(Some(30), &es);
        let aus = demux.push(&ts_packet(0x0201, true, 0, &pes2)).unwrap();
        assert_eq!(aus.len(), 1);
        assert!(!aus[0].corrupt);
        assert_eq!(aus[0].pts_90k, Some(30));
    }

}

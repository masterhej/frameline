/// Extend a 33-bit 90 kHz PTS into a monotonic 64-bit value.
///
/// `pts_33` is masked to 33 bits. When `previous` is near the top of the 33-bit
/// range and the new sample is near zero, one modulus (`1 << 33`) is added.
pub fn unwrap_pts_33(previous: Option<u64>, pts_33: u64) -> u64 {
    const MOD: u64 = 1 << 33;
    const HALF: u64 = 1 << 32;
    let pts = pts_33 & (MOD - 1);
    let Some(prev) = previous else {
        return pts;
    };
    let mut candidate = (prev & !(MOD - 1)) | pts;
    if candidate + HALF < prev {
        candidate = candidate.wrapping_add(MOD);
    } else if candidate > prev.saturating_add(HALF) && candidate >= MOD {
        candidate -= MOD;
    }
    candidate
}

/// Decode the 5-byte MPEG-TS PTS/DTS field into a 33-bit value.
pub(crate) fn decode_pts_33(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 5 {
        return None;
    }
    let value = ((u64::from(bytes[0]) & 0x0E) << 29)
        | (u64::from(bytes[1]) << 22)
        | ((u64::from(bytes[2]) & 0xFE) << 14)
        | (u64::from(bytes[3]) << 7)
        | (u64::from(bytes[4]) >> 1);
    Some(value & ((1 << 33) - 1))
}

#[cfg(test)]
pub(crate) fn encode_pts_33(pts: u64) -> [u8; 5] {
    let pts = pts & ((1 << 33) - 1);
    let p32 = ((pts >> 30) & 0x07) as u8;
    let p29 = ((pts >> 15) & 0x7FFF) as u16;
    let p14 = (pts & 0x7FFF) as u16;
    [
        0x20 | (p32 << 1) | 0x01,
        (p29 >> 7) as u8,
        (((p29 & 0x7F) as u8) << 1) | 0x01,
        (p14 >> 7) as u8,
        (((p14 & 0x7F) as u8) << 1) | 0x01,
    ]
}

pub(crate) struct PesPayload {
    pub pts_33: Option<u64>,
    pub elementary: Vec<u8>,
}

/// Strip a leading video PES header (`00 00 01 E0..EF`), keeping Annex-B bytes.
pub(crate) fn strip_pes(pes: &[u8]) -> Option<PesPayload> {
    if pes.len() < 9 || pes[0] != 0 || pes[1] != 0 || pes[2] != 1 {
        return None;
    }
    let stream_id = pes[3];
    if !(0xE0..=0xEF).contains(&stream_id) {
        return None;
    }
    if pes[6] & 0xC0 != 0x80 {
        return None;
    }
    let header_len = pes[8] as usize;
    let es_off = 9 + header_len;
    if pes.len() < es_off {
        return None;
    }
    let flags = pes[7];
    let pts_dts = flags >> 6;
    let pts_33 = if pts_dts == 0b10 || pts_dts == 0b11 {
        if header_len < 5 {
            None
        } else {
            decode_pts_33(&pes[9..14])
        }
    } else {
        None
    };
    Some(PesPayload {
        pts_33,
        elementary: pes[es_off..].to_vec(),
    })
}

/// Build a video PES packet (stream id `0xE0`) around an Annex-B elementary stream.
#[cfg(test)]
pub(crate) fn pes_video(pts: Option<u64>, elementary: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + elementary.len());
    out.extend_from_slice(&[0x00, 0x00, 0x01, 0xE0, 0x00, 0x00]);
    if let Some(pts) = pts {
        out.push(0x80);
        out.push(0x80);
        out.push(5);
        out.extend_from_slice(&encode_pts_33(pts));
    } else {
        out.push(0x80);
        out.push(0x00);
        out.push(0);
    }
    out.extend_from_slice(elementary);
    let len = out.len() - 6;
    // Video PES uses length 0 when the packet does not fit in 16 bits.
    if len <= u16::MAX as usize {
        out[4] = (len >> 8) as u8;
        out[5] = (len & 0xFF) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pts_90000_roundtrip() {
        let bytes = encode_pts_33(90_000);
        assert_eq!(bytes, [0x21, 0x00, 0x05, 0xBF, 0x21]);
        assert_eq!(decode_pts_33(&bytes), Some(90_000));
    }

    #[test]
    fn pts_high_bit_roundtrip() {
        for pts in [0u64, 1, 90_000, 1 << 32, (1 << 33) - 1, 0x1_2345_6789] {
            assert_eq!(decode_pts_33(&encode_pts_33(pts)), Some(pts & ((1 << 33) - 1)));
        }
    }

    #[test]
    fn unwrap_crosses_33_bit_modulus() {
        assert_eq!(unwrap_pts_33(None, 90_000), 90_000);
        assert_eq!(unwrap_pts_33(Some(1_000), 990), 990);
        let prev = (1 << 33) - 10;
        assert_eq!(unwrap_pts_33(Some(prev), 5), (1 << 33) + 5);
        let extended = (1 << 33) + 100;
        assert_eq!(unwrap_pts_33(Some(extended), 150), (1 << 33) + 150);
    }

    #[test]
    fn strip_pes_extracts_pts_and_es() {
        let es = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88];
        let pes = pes_video(Some(90_000), &es);
        assert_eq!(pes.len(), 14 + es.len());
        let stripped = strip_pes(&pes).expect("pes");
        assert_eq!(stripped.pts_33, Some(90_000));
        assert_eq!(stripped.elementary, es);
    }
}

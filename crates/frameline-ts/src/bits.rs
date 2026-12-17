use crate::error::Error;

pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    pub(crate) fn read_bit(&mut self) -> Result<u8, Error> {
        let total = self.data.len().saturating_mul(8);
        if self.bit >= total {
            return Err(Error::BadSps("truncated bitstream"));
        }
        let byte = self.data[self.bit / 8];
        let shift = 7 - (self.bit % 8);
        self.bit += 1;
        Ok((byte >> shift) & 1)
    }

    pub(crate) fn read_bits(&mut self, n: u32) -> Result<u32, Error> {
        if n > 32 {
            return Err(Error::BadSps("bit width"));
        }
        let mut value = 0u64;
        for _ in 0..n {
            value = (value << 1) | u64::from(self.read_bit()?);
        }
        Ok(value as u32)
    }

    /// Unsigned Exp-Golomb (`ue(v)`), ISO/IEC 14496-10 clause 9.1.
    pub(crate) fn ue(&mut self) -> Result<u32, Error> {
        let mut zeros = 0u32;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(Error::BadSps("exp-golomb"));
            }
        }
        let suffix = if zeros == 0 {
            0
        } else {
            u64::from(self.read_bits(zeros)?)
        };
        let value = ((1u64 << zeros) - 1).saturating_add(suffix);
        u32::try_from(value).map_err(|_| Error::BadSps("exp-golomb range"))
    }

    /// Signed Exp-Golomb (`se(v)`).
    pub(crate) fn se(&mut self) -> Result<i32, Error> {
        let code = self.ue()?;
        let magnitude = ((code.saturating_add(1)) >> 1) as i32;
        if code & 1 == 0 {
            Ok(-magnitude)
        } else {
            Ok(magnitude)
        }
    }
}

/// Remove H.264 emulation-prevention bytes (`00 00 03`).
pub(crate) fn remove_emulation_prevention(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if i + 2 < src.len() && src[i] == 0 && src[i + 1] == 0 && src[i + 2] == 3 {
            out.push(0);
            out.push(0);
            i += 3;
        } else {
            out.push(src[i]);
            i += 1;
        }
    }
    out
}

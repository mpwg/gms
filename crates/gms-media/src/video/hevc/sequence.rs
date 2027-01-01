// SPDX-License-Identifier: AGPL-3.0-or-later

//! H.265 §§7.3.2.2, 7.3.3 and E.1.1. Read the subset needed to prove
//! progressive Main 10, centered chroma, narrow range and PQ before decode.

use super::{incomplete, invalid, unsupported};
use std::io;

pub(super) fn validate(rbsp: &[u8]) -> io::Result<()> {
    let mut bits = Bits {
        bytes: rbsp,
        offset: 0,
    };
    bits.read(4)?; // VPS identifier
    if bits.read(3)? != 0 {
        return Err(unsupported());
    } // one temporal layer
    bits.read(1)?;
    let profile = bits.read(8)?;
    bits.read(32)?; // compatibility flags
    let flags = bits.read(4)?;
    bits.read(32)?;
    bits.read(12)?;
    bits.read(8)?; // level
    if profile & 0xdf != 2 || flags & 0b1100 != 0b1000 {
        return Err(unsupported());
    }
    bits.ue()?; // SPS identifier
    if bits.ue()? != 1 {
        return Err(unsupported());
    } // 4:2:0
    let width = bits.ue()?;
    let height = bits.ue()?;
    if width > 3840 || height > 2176 {
        return Err(unsupported());
    }
    if bits.read(1)? != 0 {
        for _ in 0..4 {
            bits.ue()?;
        } // decoder applies the conformance window
    }
    if bits.ue()? != 2 || bits.ue()? != 2 {
        return Err(unsupported());
    }
    bits.ue()?; // POC LSB length
    bits.read(1)?;
    if bits.ue()? > 7 {
        return Err(unsupported());
    } // DPB minus one
    bits.ue()?; // reorder count
    bits.ue()?; // output latency
    for _ in 0..6 {
        bits.ue()?;
    } // coding and transform hierarchy
    if bits.read(1)? != 0 && bits.read(1)? != 0 {
        return Err(unsupported());
    } // custom scaling lists
    bits.read(2)?; // AMP, SAO
    if bits.read(1)? != 0 {
        bits.read(8)?; // PCM precision
        bits.ue()?;
        bits.ue()?;
        bits.read(1)?;
    }
    if bits.ue()? != 0 || bits.read(1)? != 0 {
        return Err(unsupported());
    } // SPS reference lists
    bits.read(2)?; // temporal MVP and intra smoothing
    if bits.read(1)? == 0 {
        return Err(unsupported());
    } // no VUI
    if bits.read(1)? != 0 && bits.read(8)? != 1 {
        return Err(unsupported());
    } // square pixels
    if bits.read(1)? != 0 {
        bits.read(1)?;
    } // overscan
    if bits.read(1)? == 0 {
        return Err(unsupported());
    }
    bits.read(3)?; // video format
    if bits.read(1)? != 0 || bits.read(1)? == 0 || bits.read(24)? != 0x091009 {
        return Err(unsupported());
    }
    if bits.read(1)? == 0 || bits.ue()? != 1 || bits.ue()? != 1 {
        return Err(unsupported());
    }
    bits.read(1)?; // neutral chroma indication
    if bits.read(1)? != 0 {
        return Err(unsupported());
    } // field sequence
    Ok(())
}

struct Bits<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl Bits<'_> {
    fn read(&mut self, n: u32) -> io::Result<u32> {
        let mut value = 0;
        for _ in 0..n {
            let byte = self.bytes.get(self.offset / 8).ok_or_else(incomplete)?;
            value = (value << 1) | u32::from((byte >> (7 - self.offset % 8)) & 1);
            self.offset += 1;
        }
        Ok(value)
    }

    fn ue(&mut self) -> io::Result<u32> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            if zeros == 32 {
                return Err(invalid());
            }
        }
        Ok((1 << zeros) - 1 + self.read(zeros)?)
    }
}

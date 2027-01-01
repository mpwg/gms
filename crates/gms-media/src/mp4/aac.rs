// SPDX-License-Identifier: AGPL-3.0-or-later

//! MPEG-4 AudioSpecificConfig, ISO/IEC 14496-3:2019 subparts 1 and 4.
//! The MP4 audio sample entry can contain placeholder channel counts.

use super::invalid;
use crate::{Audio, Track};
use std::io;

struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Bits<'_> {
    fn remaining(&self) -> usize {
        self.bytes.len() * 8 - self.position
    }

    fn read(&mut self, width: usize) -> io::Result<u32> {
        if self.remaining() < width {
            return Err(invalid("Truncated MPEG-4 audio configuration"));
        }
        let mut value = 0;
        for _ in 0..width {
            let byte = self.bytes[self.position / 8];
            value = (value << 1) | u32::from((byte >> (7 - self.position % 8)) & 1);
            self.position += 1;
        }
        Ok(value)
    }

    fn frequency(&mut self) -> io::Result<Option<u32>> {
        const RATES: [u32; 13] = [
            96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
            8_000, 7_350,
        ];
        let index = self.read(4)?;
        if index == 15 {
            let hz = self.read(24)?;
            return Ok((hz != 0).then_some(hz));
        }
        Ok(RATES.get(index as usize).copied())
    }
}

pub(super) fn describe(bytes: &[u8], track: &mut Track) -> io::Result<()> {
    let mut bits = Bits { bytes, position: 0 };
    let object = bits.read(5)?;
    let mut profile = match object {
        1 => "AAC Main",
        2 => "AAC LC",
        5 => "HE-AAC",
        29 => "HE-AAC v2",
        _ => return Ok(()),
    };
    let mut sample_rate = bits.frequency()?;
    let mut channels = match bits.read(4)? {
        count @ 1..=6 => Some(count),
        7 => Some(8),
        // Configuration zero needs a separate program configuration element.
        _ => None,
    };

    if matches!(object, 5 | 29) {
        // Hierarchical SBR signals the output frequency after the core one.
        sample_rate = bits.frequency()?;
        if bits.read(5)? != 2 {
            return Ok(());
        }
        if object == 29 && channels == Some(1) {
            channels = Some(2);
        }
    } else if channels.is_some() {
        // Only look for a sync extension at the end of GASpecificConfig.
        bits.read(1)?; // frameLengthFlag
        if bits.read(1)? != 0 {
            bits.read(14)?; // coreCoderDelay
        }
        if bits.read(1)? == 0
            && bits.remaining() >= 16
            && bits.read(11)? == 0x2b7
            && bits.read(5)? == 5
            && bits.read(1)? == 1
        {
            sample_rate = bits.frequency()?;
            profile = "HE-AAC";
            if bits.remaining() >= 12 && bits.read(11)? == 0x548 && bits.read(1)? == 1 {
                profile = "HE-AAC v2";
                if channels == Some(1) {
                    channels = Some(2);
                }
            }
        }
    }
    track.profile = Some(profile.to_owned());
    track.audio = Some(Audio {
        channels,
        sample_rate,
    });
    Ok(())
}

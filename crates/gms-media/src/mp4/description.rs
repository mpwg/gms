// SPDX-License-Identifier: AGPL-3.0-or-later

//! ISO/IEC 14496-15 sample entry extensions and MPEG-4 Systems descriptors.

use super::{Kind, Source, Span, Track, invalid};
use crate::Video;
use std::io::{self, Read, Seek};

impl<R: Read + Seek> Source<'_, R> {
    pub(super) fn describe(&mut self, mut table: Span, track: &mut Track) -> io::Result<u32> {
        table.take(4)?;
        let count = self.word(&mut table)?;
        for _ in 0..count {
            let (tag, mut body) = self
                .next(&mut table)?
                .ok_or_else(|| invalid("Missing MP4 sample entry"))?;
            // A single Track cannot describe sample-by-sample format changes.
            if count != 1 {
                continue;
            }
            track.codec = std::str::from_utf8(&tag).ok().map(str::to_owned);
            match (&tag, track.kind) {
                (_, Kind::Video) => self.visual_entry(body, track)?,
                (b"mp4a", Kind::Audio) => {
                    body.take(8)?;
                    let version = u16::from_be_bytes(self.read(&mut body)?);
                    if version == 0 {
                        body.take(18)?;
                        while let Some((kind, data)) = self.next(&mut body)? {
                            if &kind == b"esds"
                                && let Some(mut config) = self.audio_config(data)?
                            {
                                // Even explicit rates, core delay and both sync
                                // extensions fit within this fixed prefix.
                                let prefix = config.take(config.len().min(16))?;
                                super::aac::describe(&self.bytes(prefix, 16)?, track)?;
                            }
                        }
                    }
                }
                (b"tx3g", _) => {
                    body.take(8)?;
                    track.forced = Some(self.word(&mut body)? & 0x8000_0000 != 0);
                }
                _ => {}
            }
        }
        if table.len() != 0 {
            return Err(invalid("Trailing data in MP4 sample description table"));
        }
        Ok(count)
    }

    fn visual_entry(&mut self, mut body: Span, track: &mut Track) -> io::Result<()> {
        let mut video = Video::default();
        body.take(24)?;
        let width = u16::from_be_bytes(self.read(&mut body)?);
        let height = u16::from_be_bytes(self.read(&mut body)?);
        video.width = (width > 0).then_some(u32::from(width));
        video.height = (height > 0).then_some(u32::from(height));
        body.take(50)?;
        let mut av1_config = false;
        while let Some((kind, mut data)) = self.next(&mut body)? {
            match &kind {
                b"av1C" if track.codec.as_deref() == Some("av01") => {
                    if av1_config {
                        return Err(invalid("Duplicate AV1 configuration"));
                    }
                    av1_config = true;
                    // AV1-ISOBMFF §2.3.4. Only report Main 4:2:0 when
                    // both subsampling flags and the reserved bits agree.
                    let [version, profile_level, color, delay] = self.read::<4>(&mut data)?;
                    if version == 0x81
                        && profile_level >> 5 == 0
                        && color & 0x3c == 0x0c
                        && color & 3 != 3
                        && (profile_level > 7 || color & 0x80 == 0)
                        && (delay == 0 || (0x10..=0x1f).contains(&delay))
                    {
                        track.profile = Some("Main".to_owned());
                        video.bit_depth = Some(if color & 0x40 == 0 { 8 } else { 10 });
                    }
                }
                b"avcC" if track.codec.as_deref() != Some("av01") => {
                    let [version, profile, ..] = self.read::<7>(&mut data)?;
                    track.profile = match (version, profile) {
                        (1, 66) => Some("Baseline"),
                        (1, 77) => Some("Main"),
                        (1, 100) => Some("High"),
                        (1, 110) => Some("High 10"),
                        _ => None,
                    }
                    .map(str::to_owned);
                }
                b"hvcC" if track.codec.as_deref() != Some("av01") => {
                    let config = self.read::<23>(&mut data)?;
                    if config[0] == 1 {
                        video.bit_depth = Some(8 + (config[17] & 7));
                        track.profile = match config[1] & !0x20 {
                            1 => Some("Main"),
                            2 => Some("Main 10"),
                            3 => Some("Main Still Picture"),
                            _ => None,
                        }
                        .map(str::to_owned);
                    }
                }
                b"colr" => {
                    let format = self.read(&mut data)?;
                    if matches!(&format, b"nclx" | b"nclc") {
                        video.primaries = Some(u16::from_be_bytes(self.read(&mut data)?));
                        video.transfer = Some(u16::from_be_bytes(self.read(&mut data)?));
                        video.matrix = Some(u16::from_be_bytes(self.read(&mut data)?));
                        if &format == b"nclx" {
                            let [range] = self.read(&mut data)?;
                            video.full_range = Some(range & 128 != 0);
                        }
                    }
                }
                b"clli" => {
                    video.max_cll = Some(u16::from_be_bytes(self.read(&mut data)?));
                    video.max_fall = Some(u16::from_be_bytes(self.read(&mut data)?));
                }
                b"mdcv" => {
                    data.take(24)?;
                    video.mastering_display = true;
                }
                b"dvcC" | b"dvvC" | b"dvwC" => {
                    let [_, _, bits, _] = self.read(&mut data)?;
                    video.dolby_vision_profile = Some(bits >> 1);
                }
                _ => {}
            }
        }
        track.video = Some(video);
        Ok(())
    }

    fn descriptor(&mut self, mut data: Span, kind: u8) -> io::Result<Option<Span>> {
        if data.len() == 0 || self.read::<1>(&mut data)? != [kind] {
            return Ok(None);
        }
        let mut size = 0;
        for _ in 0..4 {
            let [byte] = self.read(&mut data)?;
            size = size * 128 + u64::from(byte & 127);
            if byte & 128 == 0 {
                return Ok(Some(data.take(size)?));
            }
        }
        Err(invalid("Invalid MPEG-4 descriptor size"))
    }

    fn audio_config(&mut self, mut esds: Span) -> io::Result<Option<Span>> {
        esds.take(4)?;
        let Some(mut stream) = self.descriptor(esds, 3)? else {
            return Ok(None);
        };
        stream.take(2)?;
        let [flags] = self.read(&mut stream)?;
        if flags & 128 != 0 {
            stream.take(2)?;
        }
        if flags & 64 != 0 {
            let [size] = self.read(&mut stream)?;
            stream.take(u64::from(size))?;
        }
        if flags & 32 != 0 {
            stream.take(2)?;
        }
        let Some(mut decoder) = self.descriptor(stream, 4)? else {
            return Ok(None);
        };
        let [object, stream_type] = self.read(&mut decoder)?;
        if object != 0x40 || stream_type >> 2 != 5 {
            return Ok(None);
        }
        decoder.take(11)?;
        self.descriptor(decoder, 5)
    }
}

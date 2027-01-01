// SPDX-License-Identifier: AGPL-3.0-or-later

//! Closed, single-slice AVC groups as defined in contracts/media/decode-avc.md.

use crate::video::hdr::{Frame8, SdrColor};
use rust_h264::{
    decoder::{ChromaFormat, Decoder, Frame},
    error::DecodeError,
    nal::{NalUnit, NalUnitType, parse_annex_b},
};
use std::io;

mod sequence;

pub use crate::video::Sample;

/// Replay from the group's IDR without reusing any earlier decoder state.
pub fn seek(samples: &[Sample<'_>], expected: usize, at: i64) -> io::Result<Option<Frame8>> {
    Ok(decode(samples, expected)?
        .into_iter()
        .find(|frame| frame.pts >= at))
}

/// Decode one complete IDR group. Supply the original sample count separately.
/// A seek must replay this group from its IDR, even for an earlier position.
pub fn decode(samples: &[Sample<'_>], expected: usize) -> io::Result<Vec<Frame8>> {
    if !(1..=8).contains(&expected) || samples.len() > expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid AVC group length",
        ));
    }
    if samples.len() != expected {
        return Err(incomplete());
    }
    for (i, sample) in samples.iter().enumerate() {
        let bytes = sample.checked_bytes()?;
        if bytes.is_empty() {
            return Err(incomplete());
        }
        if i > 0 && sample.pts <= samples[i - 1].pts {
            return Err(invalid());
        }
        if bytes.len() > 4 * 1024 * 1024 {
            return Err(unsupported());
        }
    }
    let first = access_unit(samples[0].annex_b)?;
    let [sps, pps, idr] = &first;
    let sequence = sequence::Sequence::parse(sps, pps)?;
    sequence.check_slice(idr, 0)?;
    let mut decoder = Decoder::new();
    let mut pictures = Vec::with_capacity(expected);
    for unit in &first {
        if decoder.decode_nal(unit).map_err(codec_error)?.is_some() {
            return Err(invalid());
        }
    }
    // A new picture releases the previous one. P pictures follow the IDR
    // in display order, so no presentation-time sorting is needed.
    for (i, sample) in samples.iter().enumerate().skip(1) {
        let [unit] = access_unit(sample.annex_b)?;
        sequence.check_slice(&unit, i)?;
        pictures.push(
            decoder
                .decode_nal(&unit)
                .map_err(codec_error)?
                .ok_or_else(incomplete)?,
        );
    }
    pictures.push(decoder.flush().ok_or_else(incomplete)?);
    pictures
        .into_iter()
        .zip(samples)
        .enumerate()
        .map(|(i, (frame, sample))| {
            if frame.pic_order_cnt != 2 * i as i32 {
                return Err(invalid());
            }
            convert(frame, sample.pts, sequence.dimensions())
        })
        .collect()
}

fn access_unit<const N: usize>(data: &[u8]) -> io::Result<[NalUnit<'_>; N]> {
    if !data.starts_with(&[0, 0, 1]) && !data.starts_with(&[0, 0, 0, 1]) {
        return Err(invalid());
    }
    // Bound NAL list allocation and check forbidden_zero_bit before parsing.
    let mut count = 0;
    for (i, _) in data.windows(3).enumerate().filter(|(_, w)| *w == [0, 0, 1]) {
        count += 1;
        if count > N {
            return Err(unsupported());
        }
        if data.get(i + 3).ok_or_else(incomplete)? & 0x80 != 0 {
            return Err(invalid());
        }
    }
    if count != N {
        return Err(incomplete());
    }
    let units: [NalUnit<'_>; N] = parse_annex_b(data).try_into().map_err(|_| incomplete())?;
    if units.iter().any(|unit| unit.rbsp.is_empty()) {
        return Err(incomplete());
    }
    if units.iter().any(|unit| unit.nal_ref_idc == 0) {
        return Err(unsupported());
    }
    Ok(units)
}

fn convert(frame: Frame, pts: i64, (width, height): (usize, usize)) -> io::Result<Frame8> {
    if (frame.width as usize, frame.height as usize) != (width, height)
        || frame.chroma_format != ChromaFormat::Yuv420
        || frame.bit_depth != 8
        || frame.y.len() != width * height
        || frame.u.len() != width * height / 4
        || frame.v.len() != width * height / 4
    {
        return Err(invalid());
    }
    Ok(Frame8 {
        width,
        height,
        pts,
        color: SdrColor::Bt709Limited,
        y: frame.y,
        cb: frame.u,
        cr: frame.v,
    })
}

fn codec_error(error: DecodeError) -> io::Error {
    let kind = match error {
        DecodeError::UnexpectedEof => io::ErrorKind::UnexpectedEof,
        DecodeError::InvalidSyntax(_) => io::ErrorKind::InvalidData,
        DecodeError::Unsupported(_) => io::ErrorKind::Unsupported,
    };
    io::Error::new(kind, error)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "inconsistent AVC picture, sample size or timestamp",
    )
}
fn incomplete() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete AVC group")
}
fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "unsupported AVC sequence")
}

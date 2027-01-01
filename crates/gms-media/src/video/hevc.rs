// SPDX-License-Identifier: AGPL-3.0-or-later

//! A closed group of up to eight Main 10 pictures. See contracts/media/hevc-vectors.md.

use super::{Color, Frame10};
use rust_h265::{
    Decoder,
    decoder::{DecodeLimits, Frame},
    nal::NalUnitType,
    parse_annex_b,
};
use std::io;

mod sequence;

pub use super::Sample;

/// Start at the group's IDR and return its first picture at or after the
/// requested presentation time. Do not retain references across seeks.
pub fn seek(samples: &[Sample<'_>], expected: usize, at: i64) -> io::Result<Option<Frame10>> {
    Ok(decode(samples, expected)?
        .into_iter()
        .find(|frame| frame.pts >= at))
}

/// Decode a complete group starting at an IDR. The caller supplies the
/// independent sample count from the container, including the final picture.
pub fn decode(samples: &[Sample<'_>], expected: usize) -> io::Result<Vec<Frame10>> {
    if !(1..=8).contains(&expected) || samples.len() > expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid HEVC group length",
        ));
    }
    if samples.len() != expected {
        return Err(incomplete());
    }
    let mut decoder = Decoder::with_limits(DecodeLimits {
        max_picture_pixels: 3840 * 2176,
        max_picture_memory_bytes: 128 * 1024 * 1024,
    });
    let mut pictures = Vec::with_capacity(expected);
    for (index, sample) in samples.iter().enumerate() {
        let units = access_unit(sample.checked_bytes()?, index == 0)?;
        for unit in units {
            if let Some(frame) = decoder.decode_nal(&unit).map_err(|_| invalid())? {
                pictures.push(frame);
            }
        }
    }
    while let Some(frame) = decoder.flush() {
        pictures.push(frame);
    }
    if decoder.next_error().is_some() || pictures.len() != expected {
        return Err(incomplete());
    }

    // Decoder output is in decoding order. Attach timestamps *before*
    // reordering and require a contiguous, zero-based closed group.
    let mut pairs: Vec<_> = pictures.into_iter().zip(samples).collect();
    pairs.sort_unstable_by_key(|(picture, _)| picture.pic_order_cnt);
    let mut previous = None;
    let mut output = Vec::with_capacity(expected);
    for (index, (picture, sample)) in pairs.into_iter().enumerate() {
        if picture.pic_order_cnt != index as i32 || previous.is_some_and(|t| t >= sample.pts) {
            return Err(invalid());
        }
        previous = Some(sample.pts);
        output.push(convert(picture, sample.pts)?);
    }
    Ok(output)
}

fn access_unit(data: &[u8], start: bool) -> io::Result<Vec<rust_h265::nal::NalUnit<'_>>> {
    use NalUnitType::*;
    if data.len() > 4 * 1024 * 1024 {
        return Err(unsupported());
    }
    if !data.starts_with(&[0, 0, 1]) && !data.starts_with(&[0, 0, 0, 1]) {
        return Err(invalid());
    }
    // Reject start-code floods before constructing the decoder's NAL list.
    if data.windows(3).filter(|w| *w == [0, 0, 1]).take(5).count() > 4 {
        return Err(unsupported());
    }
    let units = parse_annex_b(data);
    if units
        .iter()
        .any(|u| u.nuh_layer_id != 0 || u.temporal_id != 0)
    {
        return Err(unsupported());
    }
    let slice = match (start, units.as_slice()) {
        (true, [vps, sps, pps, slice])
            if vps.nal_unit_type == Vps
                && sps.nal_unit_type == Sps
                && pps.nal_unit_type == Pps
                && slice.nal_unit_type.is_idr() =>
        {
            sequence::validate(&sps.rbsp)?;
            slice
        }
        (false, [slice]) if matches!(slice.nal_unit_type, TrailN | TrailR) => slice,
        _ if !units.iter().any(|unit| unit.nal_unit_type.is_vcl()) => return Err(incomplete()),
        _ => return Err(unsupported()),
    };
    if slice.rbsp.first().is_none_or(|b| b & 0x80 == 0) {
        return Err(incomplete());
    }
    Ok(units)
}

fn convert(picture: Frame, pts: i64) -> io::Result<Frame10> {
    if !matches!((picture.width, picture.height), (3840, 2160) | (1920, 1080))
        || (picture.bit_depth, picture.chroma_format_idc) != (10, 1)
    {
        return Err(unsupported());
    }
    let frame = Frame10 {
        width: picture.width as usize,
        height: picture.height as usize,
        pts,
        color: Color::Hdr10,
        y: picture.y.as_u16().ok_or_else(invalid)?.to_vec(),
        cb: picture.u.as_u16().ok_or_else(invalid)?.to_vec(),
        cr: picture.v.as_u16().ok_or_else(invalid)?.to_vec(),
    };
    frame.validate()?;
    Ok(frame)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "damaged HEVC picture or inconsistent timestamps",
    )
}
fn incomplete() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete HEVC group")
}
fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "unsupported Main 10 sequence")
}

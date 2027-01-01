// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bounded Matroska AV1 to AVC adaptation with original Opus packets and WebVTT.

use super::ebml::invalid;
use crate::{
    remux::Sample,
    subtitle::Format,
    video::{
        av1, avc,
        hdr::{Frame8, SdrColor},
        scale::plane8,
    },
};
use std::io::{self, Read, Seek};

#[derive(Debug)]
pub struct Output {
    pub video: avc::Encoded,
    pub opus: Vec<OpusPacket>,
    pub webvtt: Vec<u8>,
}

#[derive(Debug)]
pub struct OpusPacket {
    pub pts: i64,
    pub data: Vec<u8>,
}

/// Return at most eight downscaled video pictures and their matching audio.
/// This profile starts at zero and carries the selected text separately.
pub fn lower<R: Read + Seek>(
    source: &mut R,
    video: u64,
    audio: u64,
    text: u64,
    target: avc::Target,
) -> io::Result<Output> {
    let (pictures, sound) = super::av1_opus(source, video, audio)?;
    if !(1..=8).contains(&pictures.len()) || sound.len() != pictures.len() * 2 {
        return Err(invalid(
            "expected a short 25 fps group with 20 ms audio packets",
        ));
    }
    let webvtt = super::subtitles::extract(source, text, Format::WebVtt)?;
    let mut opus = Vec::with_capacity(sound.len());
    for (index, sample) in sound.iter().enumerate() {
        let pts = timestamp(sample, index, 20_000_000)?;
        let data = packet(source, sample, 1276)?;
        opus.push(OpusPacket { pts, data });
    }
    let mut frames = Vec::with_capacity(pictures.len());
    for (index, sample) in pictures.iter().enumerate() {
        let pts = timestamp(sample, index, 40_000_000)?;
        let data = packet(source, sample, 4 * 1024 * 1024)?;
        let frame = av1::decode(&data, pts)?;
        frames.push(downscale(frame)?);
    }
    let video = avc::encode(&frames, target)?;
    Ok(Output {
        video,
        opus,
        webvtt,
    })
}

fn timestamp(sample: &Sample, index: usize, step_ns: u64) -> io::Result<i64> {
    if sample.time_ns != index as u64 * step_ns || sample.duration_ns != step_ns {
        return Err(invalid("inconsistent Matroska stream clock"));
    }
    Ok((sample.time_ns / 100) as i64)
}

fn packet(source: &mut (impl Read + Seek), sample: &Sample, max: u32) -> io::Result<Vec<u8>> {
    if !(1..=max).contains(&sample.size) {
        return Err(invalid("invalid packet length"));
    }
    source.seek(io::SeekFrom::Start(sample.offset))?;
    let mut bytes = vec![0; sample.size as usize];
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn downscale(frame: av1::Picture) -> io::Result<Frame8> {
    // Indexing already established both Matroska siting axes as centered.
    // AV1 indicates vertical or colocated samples explicitly, never centered.
    if frame.chroma_position != av1::ChromaPosition::Unknown
        || (frame.width, frame.height) != (3840, 2160)
        || frame.y.len() != 3840 * 2160
        || frame.cb.len() != 1920 * 1080
        || frame.cr.len() != 1920 * 1080
    {
        return Err(invalid("AV1 picture does not match the centered UHD track"));
    }
    Ok(Frame8 {
        width: 1920,
        height: 1080,
        pts: frame.pts,
        color: SdrColor::Bt709Limited,
        y: plane8(&frame.y, 3840),
        cb: plane8(&frame.cb, 1920),
        cr: plane8(&frame.cr, 1920),
    })
}

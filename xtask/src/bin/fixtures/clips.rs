// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared by the library fixture command and direct-play integration tests.
//! No input files or external encoders are needed.

#[path = "h264.rs"]
mod h264;
#[path = "mkv.rs"]
mod mkv;
#[path = "mp4.rs"]
mod mp4;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const FRAMES: u32 = 16;
const INTERVAL_MS: u32 = 125;

pub fn amber_mp4() -> Vec<u8> {
    mp4::wrap(h264::frames(134, 70, 148))
}

pub fn blue_mkv() -> Vec<u8> {
    mkv::wrap(h264::frames(84, 169, 100))
}

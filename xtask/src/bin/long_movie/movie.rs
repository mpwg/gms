// SPDX-License-Identifier: AGPL-3.0-or-later

//! Original 64:20 time reference for the cross-device resume test in #6.
//! One picture per second, with a bright green stop marker at 32:10.

#[path = "../fixtures/h264.rs"]
mod h264;
#[path = "mp4.rs"]
mod mp4;

pub const WIDTH: u32 = 64;
pub const HEIGHT: u32 = 32;
pub const INTERVAL_MS: u32 = 1000;
pub const FRAMES: u32 = 2; // The two alternating IDR IDs for each swatch.
pub const SECONDS: u32 = 64 * 60 + 20;
pub const STOP: u32 = SECONDS / 2;
pub const KEY_INTERVAL: u32 = 10;
pub const AUDIO_RATE: u32 = 32_000;

fn keyframe(second: u32) -> Vec<u8> {
    let minute = second / 60;
    // The chroma pair repeats after 72 minutes. Step the brightness within
    // each minute and reserve a unique color for the ten-second stop marker.
    let (y, cb, cr) = if second == STOP {
        (135, 68, 65)
    } else {
        (
            96 + 8 * ((second % 60) / KEY_INTERVAL) as u8,
            84 + 11 * ((minute * 4) % 9) as u8,
            84 + 12 * ((minute * 3) % 8) as u8,
        )
    };
    h264::frames(y, cb, cr)
        .nth((second / KEY_INTERVAL % 2) as usize)
        .expect("two IDR variants")
}

// ITU-T H.264 (08/2024), §§7.3.3, 7.3.4 and 8.4. One P slice predicts the
// eight macroblocks from the preceding picture, with no residual data.
fn hold(frame_num: u8) -> [u8; 8] {
    [
        0,
        0,
        0,
        4,                            // length of the AVC NAL unit
        0x41,                         // reference picture, non-IDR
        0b1110_0000 | frame_num << 1, // first MB 0, P slice, PPS 0, frame_num, no override
        0b0010_1000,                  // no list edits or adaptive marking, QP delta 0, filter off
        0b0100_1100,                  // mb_skip_run = ue(8) spans the last two bytes, then stop bit
    ]
}

// ISO/IEC 14496-3:2019 subpart 4, raw_data_block with a single channel.
// SCE ID and instance tag are zero. The eight-bit global_gain starts after
// those seven bits. The long window has max_sfb=0, hence no coded bands.
// Disable prediction, pulse data, TNS and gain control, then signal ID_END.
fn silence() -> [u8; 4] {
    let global_gain = 100_u32;
    (global_gain << 17 | 0b111).to_be_bytes()
}

pub fn build() -> Vec<u8> {
    mp4::build()
}

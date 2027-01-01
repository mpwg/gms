// SPDX-License-Identifier: AGPL-3.0-or-later

//! The same 72 original swatches at two resolutions. The short edition
//! removes 02:00 through 05:59, preserving all other scenes in order.

#[path = "h264.rs"]
mod h264;
#[path = "mp4.rs"]
mod mp4;

const SCENE_SECONDS: u32 = 10;

#[derive(Clone, Copy)]
pub enum Clip {
    Same1080,
    Same2160,
    Other2160,
}

impl Clip {
    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Same1080 => (1920, 1080),
            Self::Same2160 | Self::Other2160 => (3840, 2160),
        }
    }

    pub fn seconds(self) -> u32 {
        match self {
            Self::Same1080 | Self::Same2160 => 720,
            Self::Other2160 => 480,
        }
    }

    fn swatch(self, second: u32) -> [u8; 3] {
        let time = match self {
            Self::Other2160 if second >= 120 => second + 240,
            _ => second,
        };
        let minute = (time / 60) as u8;
        let step = (time % 60 / SCENE_SECONDS) as u8;
        match time {
            180 => [173, 47, 166], // amber
            360 => [151, 69, 48],  // green
            _ => [
                100 + 8 * step,
                84 + 24 * (minute % 4),
                86 + 34 * (minute / 4),
            ],
        }
    }

    pub fn build(self) -> Vec<u8> {
        let (width, height) = self.dimensions();
        let config = h264::configuration(width, height);
        mp4::wrap(self, &config, |second| {
            h264::sample(width, height, second, self.swatch(second))
        })
    }
}

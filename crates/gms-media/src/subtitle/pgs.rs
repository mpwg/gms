// SPDX-License-Identifier: AGPL-3.0-or-later

//! Timed PGS pictures for the restricted SUP profile in contracts/media/pgs.md.

use crate::video::hdr::Frame8;
use std::io;

mod sup;
pub use sup::parse;

#[derive(Debug)]
pub struct Track {
    width: usize,
    height: usize,
    events: Vec<Event>,
}

#[derive(Debug)]
struct Event {
    start: i64,
    picture: Option<Picture>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Color {
    y: u8,
    cb: u8,
    cr: u8,
    alpha: u8,
}

/// One composition object in absolute, zero-based canvas coordinates.
#[derive(Debug)]
pub struct Picture {
    pub forced: bool,
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    palette: Box<[Color; 256]>,
    indices: Vec<u8>,
}

impl Track {
    /// Return the active object at a presentation time in 100 ns ticks.
    pub fn picture_at(&self, pts: i64) -> Option<&Picture> {
        let next = self.events.partition_point(|event| event.start <= pts);
        self.events.get(next.checked_sub(1)?)?.picture.as_ref()
    }

    /// Composite onto a copy of the input. The forced filter is per object,
    /// independent of the language or flags used to select the whole track.
    pub fn burn(&self, source: &Frame8, forced_only: bool) -> io::Result<Frame8> {
        let pixels = self.width * self.height;
        if source.width != self.width
            || source.height != self.height
            || source.y.len() != pixels
            || source.cb.len() != pixels / 4
            || source.cr.len() != pixels / 4
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "frame does not match SUP canvas",
            ));
        }
        let mut output = source.clone();
        if let Some(picture) = self.picture_at(source.pts)
            && (!forced_only || picture.forced)
        {
            picture.paint(&mut output);
        }
        Ok(output)
    }
}

impl Picture {
    fn paint(&self, output: &mut Frame8) {
        let right = self.x + self.width;
        let bottom = self.y + self.height;
        for cy in self.y / 2..bottom.div_ceil(2) {
            for cx in self.x / 2..right.div_ceil(2) {
                // One chroma sample covers four luma sites. Uncovered sites
                // contribute only the background, including along odd edges.
                let mut background = 4 * 255;
                let (mut cb, mut cr) = (0, 0);
                for y in self.y.max(2 * cy)..bottom.min(2 * cy + 2) {
                    for x in self.x.max(2 * cx)..right.min(2 * cx + 2) {
                        let index = self.indices[(y - self.y) * self.width + (x - self.x)];
                        let color = self.palette[usize::from(index)];
                        let a = u32::from(color.alpha);
                        let luma = &mut output.y[y * output.width + x];
                        *luma = ((u32::from(*luma) * (255 - a) + u32::from(color.y) * a + 127)
                            / 255) as u8;
                        cb += u32::from(color.cb) * a;
                        cr += u32::from(color.cr) * a;
                        background -= a;
                    }
                }
                let i = cy * (output.width / 2) + cx;
                output.cb[i] = ((u32::from(output.cb[i]) * background + cb + 510) / 1020) as u8;
                output.cr[i] = ((u32::from(output.cr[i]) * background + cr + 510) / 1020) as u8;
            }
        }
    }
}

#[cfg(test)]
mod example;
#[cfg(test)]
mod tests;

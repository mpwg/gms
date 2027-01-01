// SPDX-License-Identifier: AGPL-3.0-or-later

//! Positioned, opaque ASS v4+ text. See contracts/media/ass.md for the profile.

use crate::video::hdr::{Frame8, SdrColor};
use std::io;
use std::ops::Range;

mod script;
pub use script::parse;

pub struct Track {
    width: usize,
    height: usize,
    cues: Vec<Cue>,
}

#[derive(Clone, Copy)]
struct Style {
    scale: usize,
    color: [u8; 3],
}

struct Cue {
    time: Range<i64>,
    layer: usize,
    x: usize,
    y: usize,
    style: Style,
    glyphs: Vec<[u8; 8]>,
}

impl Track {
    /// Render onto an unmodified source picture at its current presentation time.
    pub fn burn(&self, source: &Frame8) -> io::Result<Frame8> {
        // Parsing checked both script dimensions before constructing the track.
        let pixels = self.width * self.height;
        if source.width != self.width
            || source.height != self.height
            || source.color != SdrColor::Bt709Limited
            || source.y.len() != pixels
            || source.cb.len() != pixels / 4
            || source.cr.len() != pixels / 4
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected matching 4:2:0 picture",
            ));
        }

        let active: Vec<_> = self
            .cues
            .iter()
            .filter(|cue| cue.time.contains(&source.pts))
            .take(33)
            .collect();
        if active.len() > 32 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "too many visible ASS lines",
            ));
        }
        let mut output = source.clone();
        if active.is_empty() {
            return Ok(output);
        }

        // Hold one pair of rows at full chroma resolution. Resolve overlapping
        // glyphs in paint order before downsampling each cell exactly once.
        let mut cells = vec![[None; 4]; self.width / 2];
        for top in (0..self.height).step_by(2) {
            let mut painted = false;
            for cue in &active {
                for y in top..top + 2 {
                    if (cue.y..cue.y + 8 * cue.style.scale).contains(&y) {
                        cue.paint(y, &mut output.y[y * self.width..][..self.width], &mut cells);
                        painted = true;
                    }
                }
            }
            if !painted {
                continue;
            }
            let start = top / 2 * (self.width / 2);
            for (x, cell) in cells.iter_mut().enumerate() {
                let i = start + x;
                let background = [source.cb[i], source.cr[i]];
                let mut cb = 2u16;
                let mut cr = 2u16;
                for dot in cell {
                    let [u, v] = dot.take().unwrap_or(background);
                    cb += u16::from(u);
                    cr += u16::from(v);
                }
                output.cb[i] = (cb / 4) as u8;
                output.cr[i] = (cr / 4) as u8;
            }
        }
        Ok(output)
    }
}

impl Cue {
    fn paint(&self, y: usize, row: &mut [u8], cells: &mut [[Option<[u8; 2]>; 4]]) {
        let Style {
            scale,
            color: [luma, cb, cr],
        } = self.style;
        let line = (y - self.y) / scale;
        for (i, glyph) in self.glyphs.iter().enumerate() {
            for bit in 0..8 {
                if glyph[line] & (1 << bit) != 0 {
                    let left = self.x + (8 * i + bit) * scale;
                    row[left..left + scale].fill(luma);
                    for x in left..left + scale {
                        cells[x / 2][2 * (y % 2) + x % 2] = Some([cb, cr]);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod example;
#[cfg(test)]
mod tests;

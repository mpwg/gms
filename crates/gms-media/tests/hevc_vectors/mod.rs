// SPDX-License-Identifier: AGPL-3.0-or-later

//! Original HEVC Main and Main 10 pictures. See hevc-vectors.md and hevc-sdr.md.

mod cabac;

use cabac::{Cabac, Context};

type Panels = [[u16; 3]; 4];

#[derive(Clone, Copy)]
struct Grid {
    columns: u32,
    rows: u32,
    crop_bottom: u32, // 4:2:0 conformance window in pairs of luma rows
    depth: u32,
    primaries: u8,
    chroma_location: u32,
}

const UHD: Grid = Grid {
    columns: 120,
    rows: 68,
    crop_bottom: 8,
    depth: 10,
    primaries: 9,
    chroma_location: 1,
};
const HD: Grid = Grid {
    columns: 60,
    rows: 34,
    crop_bottom: 4,
    ..UHD
};

pub struct Picture {
    pub annex_b: Vec<u8>,
    pub poc: i32,
    /// Simulated container timestamp, supplied alongside the access unit.
    pub pts_ns: u64,
    /// Visible samples expected in each quarter of the picture, left to right.
    pub panels: Panels,
}

/// A 3840 × 2160 IDR with four vertical Y/Cb/Cr panels. For each
/// component, only the least significant two bits differ between panels.
pub fn main10() -> Picture {
    main10_with_transfer(16)
}

/// Override the VUI transfer characteristic without changing the samples.
pub fn main10_with_transfer(transfer: u8) -> Picture {
    idr(UHD, transfer)
}

pub enum Sdr {
    MainHd,
    MainUhd,
    Main10Hd,
    Main10Uhd,
}

pub fn sdr(profile: Sdr) -> [Picture; 3] {
    let (geometry, depth) = match profile {
        Sdr::MainHd => (HD, 8),
        Sdr::MainUhd => (UHD, 8),
        Sdr::Main10Hd => (HD, 10),
        Sdr::Main10Uhd => (UHD, 10),
    };
    let grid = Grid {
        depth,
        primaries: 1,
        ..geometry
    };
    [idr(grid, 1), future_reference(grid), bidirectional(grid)]
}

pub fn left_sited() -> Picture {
    idr(
        Grid {
            depth: 8,
            primaries: 1,
            chroma_location: 0,
            ..HD
        },
        1,
    )
}

fn panels([y, cb, cr]: [u16; 3]) -> Panels {
    std::array::from_fn(|i| {
        let k = i as u16;
        [y + k, cb + k, cr - k]
    })
}

fn idr(grid: Grid, transfer: u8) -> Picture {
    let left = if grid.depth == 8 {
        [64, 96, 159]
    } else {
        [400, 480, 523]
    };
    pattern(grid, transfer, panels(left))
}

fn pattern(grid: Grid, transfer: u8, panels: Panels) -> Picture {
    let mut annex_b = Vec::new();
    parameter_sets(&mut annex_b, grid, transfer);

    let mut slice = Bits::default();
    slice.fixed(2, 0b10); // first segment, do not discard prior pictures
    slice.codes(&[0, 2, 0]); // PPS 0, I, slice_qp_delta 0
    slice.stop();
    intra(&mut slice, grid, panels);
    slice.append_nal(20, &mut annex_b);
    Picture {
        annex_b,
        poc: 0,
        pts_ns: 120_000_000,
        panels,
    }
}

/// A neutral UHD Main 10 PQ IDR at time zero with no supplemental messages.
pub fn gray() -> Picture {
    let mut picture = pattern(UHD, 16, [[509, 512, 512]; 4]);
    picture.pts_ns = 0;
    picture
}

/// Two flat, neutral PQ fields. MaxRGB is 99.913 and 401.455 cd/m².
/// Entries 5 and 10 percent in the table are reserved in version 1.
pub fn scenes() -> [Picture; 2] {
    let mut bright = pattern(UHD, 16, [[636, 512, 512]; 4]);
    bright.pts_ns = 40_000_000;
    [(gray(), 999), (bright, 4015)].map(|(mut picture, max)| {
        let mut bits = Bits::default();
        for byte in [4, 49, 0xb5, 0, 0x3c, 0, 1, 4, 1] {
            bits.fixed(8, byte);
        }
        bits.fixed(2, 1);
        bits.fixed(28, 0);
        for _ in 0..4 {
            bits.fixed(17, max);
        }
        bits.fixed(4, 9);
        for percent in [1, 5, 10, 25, 50, 75, 90, 95, 99] {
            bits.fixed(7, percent);
            bits.fixed(
                17,
                match percent {
                    5 => 0,
                    10 => 255,
                    _ => max,
                },
            );
        }
        bits.fixed(13, 0);
        bits.align();
        bits.stop();
        let mut sei = Vec::new();
        bits.append_nal(39, &mut sei);
        let start = picture
            .annex_b
            .windows(6)
            .position(|w| w == [0, 0, 0, 1, 40, 1])
            .unwrap();
        picture.annex_b.splice(start..start, sei);
        picture
    })
}

/// Decode order is IDR, future reference, then the intervening B picture.
pub fn reordered() -> [Picture; 3] {
    [main10(), future_reference(UHD), bidirectional(UHD)]
}

/// The same panels, POCs and presentation times coded directly at 1920 × 1080.
pub fn reordered_hd() -> [Picture; 3] {
    [idr(HD, 16), future_reference(HD), bidirectional(HD)]
}

fn future_reference(grid: Grid) -> Picture {
    let panels = panels(if grid.depth == 8 {
        [192, 160, 95]
    } else {
        [720, 560, 427]
    });
    let mut slice = Bits::default();
    slice.fixed(1, 1);
    slice.codes(&[0, 2]); // PPS 0, I
    slice.fixed(4, 2); // POC 2
    slice.fixed(1, 0); // inline short-term reference picture set
    slice.codes(&[1, 0, 1]); // one negative reference, delta -2
    slice.fixed(1, 0); // keep POC 0 without using it in this picture
    slice.codes(&[0]); // QP delta
    slice.stop();
    intra(&mut slice, grid, panels);
    let mut annex_b = Vec::new();
    slice.append_nal(1, &mut annex_b); // TRAIL_R
    Picture {
        annex_b,
        poc: 2,
        pts_ns: 200_000_000,
        panels,
    }
}

fn bidirectional(grid: Grid) -> Picture {
    let mut slice = Bits::default();
    slice.fixed(1, 1);
    slice.codes(&[0, 0]); // PPS 0, B
    slice.fixed(4, 1); // POC 1
    slice.fixed(1, 0);
    slice.codes(&[1, 1]); // one negative and one positive reference
    for _ in 0..2 {
        slice.codes(&[0]);
        slice.fixed(1, 1); // use POC -1 and POC +1 relative to this picture
    }
    slice.fixed(2, 0); // default list sizes, mvd_l1_zero_flag
    slice.codes(&[4, 0]); // only one merge candidate, QP delta
    slice.stop();

    // The top-left skip block merges the zero-motion candidate. Every
    // subsequent block inherits that same prediction from a neighbor.
    let mut bins = Cabac::new();
    let mut skip = [Context::new(197), Context::new(185), Context::new(201)];
    let units = grid.columns * grid.rows;
    for i in 0..units {
        let neighbors = usize::from(i >= grid.columns) + usize::from(i % grid.columns != 0);
        bins.flag(&mut skip[neighbors], true);
        if i + 1 < units {
            bins.more();
        }
    }
    bins.finish(&mut slice);
    let mut annex_b = Vec::new();
    slice.append_nal(0, &mut annex_b); // TRAIL_N
    Picture {
        annex_b,
        poc: 1,
        pts_ns: 160_000_000,
        panels: panels(if grid.depth == 8 {
            [128, 128, 127]
        } else {
            [560, 520, 475]
        }),
    }
}

// H.265 §§7.3.2 and 7.3.3. VPS and SPS signal one temporal layer.
fn profile(bits: &mut Bits, depth: u32) {
    if depth == 8 {
        bits.fixed(8, 0x21); // High tier, Main
        bits.fixed(32, 0x6000_0000); // Main and Main 10 compatibility
    } else {
        bits.fixed(8, 0x22); // High tier, Main 10
        bits.fixed(32, 1 << 29); // general_profile_compatibility_flag[2]
    }
    bits.fixed(4, 0b1011); // progressive, unpacked, frames only
    bits.fixed(44, 0);
    bits.fixed(8, 153); // Level 5.1
}

fn ordering(bits: &mut Bits) {
    bits.fixed(1, 0);
    bits.codes(&[2, 1, 0]); // three DPB slots, one reordered picture
}

fn parameter_sets(out: &mut Vec<u8>, grid: Grid, transfer: u8) {
    let mut vps = Bits::default();
    vps.fixed(16, 0x0c01); // VPS 0, single base layer, temporal nesting
    vps.fixed(16, 0xffff);
    profile(&mut vps, grid.depth);
    ordering(&mut vps);
    vps.fixed(6, 0); // max_layer_id
    vps.codes(&[0]);
    vps.fixed(2, 0); // no VPS timing or extension
    vps.stop();
    vps.append_nal(32, out);

    let mut sps = Bits::default();
    sps.fixed(8, 1);
    profile(&mut sps, grid.depth);
    sps.codes(&[0, 1, 32 * grid.columns, 32 * grid.rows]); // SPS 0, 4:2:0
    sps.fixed(1, 1);
    sps.codes(&[0, 0, 0, grid.crop_bottom]);
    sps.codes(&[grid.depth - 8, grid.depth - 8, 0]); // four POC bits
    ordering(&mut sps);
    sps.codes(&[2, 0, 0, 3, 0, 0]); // CU 32, TU 4..32, no recursion
    sps.fixed(4, 1); // disable scaling, AMP, SAO and enable PCM
    sps.fixed(8, u64::from(grid.depth - 1) * 0x11); // PCM luma and chroma
    sps.codes(&[2, 0]); // 32×32 PCM blocks
    sps.fixed(1, 1); // disable PCM loop filter
    sps.codes(&[0]); // short-term sets carried in the slice headers
    sps.fixed(4, 1); // no long-term refs, TMVP or smoothing, VUI present
    sps.fixed(8, 0b00110101); // video signal, unspecified format, limited range
    sps.fixed(8, u64::from(grid.primaries));
    sps.fixed(8, u64::from(transfer));
    sps.fixed(8, u64::from(grid.primaries)); // matching NCL matrix
    sps.fixed(1, 1); // chroma_loc_info_present_flag
    sps.codes(&[grid.chroma_location; 2]); // both fields (table E.6)
    sps.fixed(5, 1); // timing present
    sps.fixed(32, 1);
    sps.fixed(32, 25);
    sps.fixed(4, 0); // POC proportional, HRD, restrictions, extensions absent
    sps.stop();
    sps.append_nal(33, out);

    let mut pps = Bits::default();
    pps.codes(&[0, 0]); // PPS and SPS identifiers
    pps.fixed(7, 0);
    pps.codes(&[0, 0, 0]); // one active reference per list, QP 26
    pps.fixed(3, 0);
    pps.codes(&[0, 0]); // chroma offsets
    pps.fixed(7, 0); // no weighting, bypass, tiles, WPP or cross-slice filters
    pps.fixed(3, 0b101); // explicitly disable deblocking
    pps.fixed(2, 0);
    pps.codes(&[0]);
    pps.fixed(2, 0);
    pps.stop();
    pps.append_nal(34, out);
}

fn intra(slice: &mut Bits, grid: Grid, panels: Panels) {
    // H.265 tables 9-11 to 9-13 and 9-21 to 9-22, I-slice, root TU.
    let mut part = Context::new(184);
    let mut prev = Context::new(184);
    let mut chroma = Context::new(63);
    let mut cbf_chroma = Context::new(94);
    let mut cbf_luma = Context::new(141);
    let mut bins = Cabac::new();
    for color in panels {
        for _ in 0..grid.columns / 4 {
            bins.flag(&mut part, true); // PART_2Nx2N
            bins.finish(slice); // pcm_flag = 1
            for (value, count) in color.into_iter().zip([1024, 256, 256]) {
                for _ in 0..count {
                    slice.fixed(grid.depth, u64::from(value));
                }
            }
            bins.more(); // end_of_slice_segment_flag = 0
        }
    }
    let units = grid.columns * grid.rows;
    for i in grid.columns..units {
        bins.flag(&mut part, true);
        bins.more(); // pcm_flag = 0
        bins.flag(&mut prev, true);
        // Vertical prediction is MPM 2 at the left edge, then MPM 0.
        let left_edge = i % grid.columns == 0;
        bins.bypass(left_edge);
        if left_edge {
            bins.bypass(true);
        }
        bins.flag(&mut chroma, false); // same direction as luma
        bins.flag(&mut cbf_chroma, false);
        bins.flag(&mut cbf_chroma, false);
        bins.flag(&mut cbf_luma, false);
        if i + 1 < units {
            bins.more();
        }
    }
    bins.finish(slice);
}

#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn fixed(&mut self, width: u32, value: u64) {
        self.0
            .extend((0..width).rev().map(|pos| value & (1 << pos) != 0));
    }

    fn codes(&mut self, values: &[u32]) {
        for &value in values {
            let code = value + 1;
            self.fixed(1 + 2 * code.ilog2(), u64::from(code));
        }
    }

    fn align(&mut self) {
        self.0.resize(self.0.len().next_multiple_of(8), false);
    }

    fn stop(&mut self) {
        self.0.push(true);
        self.align();
    }

    fn append_nal(self, kind: u8, out: &mut Vec<u8>) {
        let (bytes, remainder) = self.0.as_chunks::<8>();
        assert!(remainder.is_empty());
        out.extend([0, 0, 0, 1, kind << 1, 1]);
        let mut zeros = 0;
        for bits in bytes {
            let byte = bits.iter().fold(0, |acc, &bit| (acc << 1) | u8::from(bit));
            if zeros == 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            out.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
    }
}

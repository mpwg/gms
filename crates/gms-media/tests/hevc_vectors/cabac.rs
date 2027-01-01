// SPDX-License-Identifier: AGPL-3.0-or-later

//! Invert the integer arithmetic decoder in ITU-T H.265 (01/2026) §9.3.4.3.
//! Each bin selects an interval and consumes up to seven more bits. Recording
//! those two facts lets us pick the final offset and work back to the start.

use super::Bits;

pub(super) struct Context {
    state: usize,
    mps: bool,
}

impl Context {
    // Equations 9-4 to 9-6 with fixed SliceQpY = 26.
    pub(super) fn new(init: i32) -> Self {
        let slope = (init >> 4) * 5 - 45;
        let intercept = (init & 15) * 8 - 16;
        let p = (((26 * slope) >> 4) + intercept).clamp(1, 126);
        Self {
            state: if p >= 64 { p - 64 } else { 63 - p } as usize,
            mps: p >= 64,
        }
    }
}

pub(super) struct Cabac {
    range: u16,
    steps: Vec<(u16, u32)>,
}

impl Cabac {
    pub(super) fn new() -> Self {
        Self {
            range: 510,
            steps: Vec::new(),
        }
    }

    pub(super) fn flag(&mut self, context: &mut Context, value: bool) {
        let lps = RANGE[context.state][usize::from((self.range >> 6) & 3)];
        self.range -= u16::from(lps);
        if value == context.mps {
            context.state = (context.state + 1).min(62);
            self.record(0);
        } else {
            if context.state == 0 {
                context.mps = !context.mps;
            }
            context.state = LPS_NEXT[context.state];
            let base = self.range;
            self.range = u16::from(lps);
            self.record(base);
        }
    }

    fn record(&mut self, base: u16) {
        let shift = self.range.leading_zeros() - 7;
        self.steps.push((base << shift, shift));
        self.range <<= shift;
    }

    pub(super) fn bypass(&mut self, value: bool) {
        self.steps.push((if value { self.range } else { 0 }, 1));
    }

    // A zero pcm_flag or end_of_slice_segment_flag.
    pub(super) fn more(&mut self) {
        self.range -= 2;
        self.record(0);
    }

    // A one terminates the arithmetic engine. Pick the odd offset of the
    // final two, so the last consumed bit doubles as rbsp_stop_one_bit.
    pub(super) fn finish(&mut self, out: &mut Bits) {
        let mut offset = (self.range - 2) | 1;
        let start = out.0.len();
        for (base, shift) in self.steps.drain(..).rev() {
            offset += base;
            for _ in 0..shift {
                out.0.push(offset & 1 != 0);
                offset >>= 1;
            }
        }
        assert!(offset < 510);
        for _ in 0..9 {
            out.0.push(offset & 1 != 0);
            offset >>= 1;
        }
        out.0[start..].reverse();
        out.align();
        self.range = 510;
    }
}

// H.265 tables 9-52 and 9-53, adaptive probability states 0 through 62.
#[rustfmt::skip]
const RANGE: [[u8; 4]; 63] = [
    [128,176,208,240], [128,167,197,227], [128,158,187,216], [123,150,178,205],
    [116,142,169,195], [111,135,160,185], [105,128,152,175], [100,122,144,166],
    [95,116,137,158], [90,110,130,150], [85,104,123,142], [81,99,117,135],
    [77,94,111,128], [73,89,105,122], [69,85,100,116], [66,80,95,110],
    [62,76,90,104], [59,72,86,99], [56,69,81,94], [53,65,77,89],
    [51,62,73,85], [48,59,69,80], [46,56,66,76], [43,53,63,72],
    [41,50,59,69], [39,48,56,65], [37,45,54,62], [35,43,51,59],
    [33,41,48,56], [32,39,46,53], [30,37,43,50], [29,35,41,48],
    [27,33,39,45], [26,31,37,43], [24,30,35,41], [23,28,33,39],
    [22,27,32,37], [21,26,30,35], [20,24,29,33], [19,23,27,31],
    [18,22,26,30], [17,21,25,28], [16,20,23,27], [15,19,22,25],
    [14,18,21,24], [14,17,20,23], [13,16,19,22], [12,15,18,21],
    [12,14,17,20], [11,14,16,19], [11,13,15,18], [10,12,15,17],
    [10,12,14,16], [9,11,13,15], [9,11,12,14], [8,10,12,14],
    [8,9,11,13], [7,9,11,12], [7,9,10,12], [7,8,10,11],
    [6,8,9,11], [6,7,9,10], [6,7,8,9],
];

#[rustfmt::skip]
const LPS_NEXT: [usize; 63] = [
     0, 0, 1, 2, 2, 4, 4, 5, 6, 7, 8, 9, 9,11,11,12,
    13,13,15,15,16,16,18,18,19,19,21,21,22,22,23,24,
    24,25,26,26,27,27,28,29,29,30,30,30,31,32,32,33,
    33,33,34,34,35,35,35,36,36,36,37,37,37,38,38,
];

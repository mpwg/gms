// SPDX-License-Identifier: AGPL-3.0-or-later

//! ITU-T H.264 (08/2024), §§7.3, 8.3, 8.4 and 9.2. Constrained Baseline
//! with one reference picture, no reordering and 8-bit 4:2:0 samples.

use super::SCENE_SECONDS;

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    used: u32,
}

impl Bits {
    fn put(&mut self, value: u32, width: u32) {
        for shift in (0..width).rev() {
            if self.used == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= (((value >> shift) & 1) << (7 - self.used)) as u8;
            self.used = (self.used + 1) % 8;
        }
    }

    fn ue(&mut self, value: u32) {
        let code = value + 1;
        self.put(code, 2 * code.ilog2() + 1);
    }

    fn nal(mut self, header: u8) -> Vec<u8> {
        self.put(1, 1); // rbsp_stop_one_bit and implicit zero padding
        let mut data = vec![header];
        for byte in self.bytes {
            if byte <= 3 && data.ends_with(&[0, 0]) {
                data.push(3);
            }
            data.push(byte);
        }
        data
    }
}

pub(super) fn configuration(width: u32, height: u32) -> Vec<u8> {
    let level = if width == 1920 { 40 } else { 51 };
    let mut s = Bits::default();
    s.put(0x42c0, 16); // Constrained Baseline
    s.put(level, 8);
    s.ue(0); // SPS id
    s.ue(0); // 4-bit frame_num
    s.ue(2); // picture order follows decode order
    s.ue(1); // one reference
    s.put(0, 1); // no gaps
    s.ue(width / 16 - 1);
    s.ue(height.div_ceil(16) - 1);
    s.put(0b11, 2); // progressive and direct 8x8 inference
    let padding = height.next_multiple_of(16) - height;
    s.put(u32::from(padding != 0), 1);
    if padding != 0 {
        s.ue(0);
        s.ue(0);
        s.ue(0);
        s.ue(padding / 2); // bottom crop in pairs of luma rows
    }
    s.put(0b1001, 4); // VUI with video signal
    s.put(0b10101, 5); // unspecified format, limited range, color description
    s.put(0x010101, 24); // BT.709
    s.put(0b01, 2); // timing
    s.put(1, 32);
    s.put(2, 32); // two clock ticks per frame
    s.put(0b10000, 5); // fixed frame rate, no HRD
    let sps = s.nal(0x67);

    let mut p = Bits::default();
    p.ue(0); // PPS id
    p.ue(0); // SPS id
    p.put(0, 2); // CAVLC, no bottom field order
    p.ue(0); // no slice groups
    p.ue(0); // one default reference in each list
    p.ue(0);
    p.put(0, 3); // no weighted prediction
    p.put(0b111, 3); // zero deltas for QP, QS and chroma
    p.put(0b100, 3); // deblocking control present
    let pps = p.nal(0x68);

    let mut config = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    config.extend((sps.len() as u16).to_be_bytes());
    config.extend(sps);
    config.push(1);
    config.extend((pps.len() as u16).to_be_bytes());
    config.extend(pps);
    config
}

fn intra(bits: &mut Bits, cols: u32, rows: u32, [y, cb, cr]: [u8; 3]) {
    bits.ue(25); // I_PCM for the upper-left macroblock
    bits.used = 0; // pcm_alignment_zero_bit
    bits.bytes.extend([y; 256]);
    bits.bytes.extend([cb; 64]);
    bits.bytes.extend([cr; 64]);
    // Table 7-11. Predict the first row horizontally and all remaining
    // rows vertically. No luma AC or chroma residual blocks are coded.
    for address in 1..cols * rows {
        if address < cols {
            bits.ue(2); // I_16x16_1_0_0
            bits.ue(1); // horizontal chroma
        } else {
            bits.ue(1); // I_16x16_0_0_0
            bits.ue(2); // vertical chroma
        }
        bits.ue(0); // signed mb_qp_delta
        // Table 9-5, zero luma DC coefficients. The neighbours immediately
        // right of and below the PCM block have nC = 16. Others have nC = 0.
        if address == 1 || address == cols {
            bits.put(0b000011, 6);
        } else {
            bits.put(1, 1);
        }
    }
}

pub(super) fn sample(width: u32, height: u32, second: u32, color: [u8; 3]) -> Vec<u8> {
    let (cols, rows) = (width / 16, height.div_ceil(16));
    let number = second % SCENE_SECONDS;
    let idr = number == 0;
    let mut bits = Bits::default();
    bits.ue(0); // first macroblock
    bits.ue(if idr { 2 } else { 0 }); // I or P
    bits.ue(0); // PPS id
    bits.put(number, 4);
    if idr {
        bits.ue((second / SCENE_SECONDS) % 2); // alternating IDR ids
        bits.put(0, 2); // no output suppression or long-term reference
    } else {
        bits.put(0, 3); // default reference count, list and marking
    }
    bits.ue(0); // signed slice_qp_delta
    bits.ue(1); // disable deblocking
    if idr {
        intra(&mut bits, cols, rows, color);
    } else {
        bits.ue(cols * rows); // one P-skip run repeats the preceding picture
    }
    let nal = bits.nal(if idr { 0x65 } else { 0x41 });
    let mut sample = (nal.len() as u32).to_be_bytes().to_vec();
    sample.extend(nal);
    sample
}

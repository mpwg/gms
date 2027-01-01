// SPDX-License-Identifier: AGPL-3.0-or-later

//! ITU-T H.264 (08/2024), §§7.3, 7.4 and 8.3.5. Fixed-format intra-only
//! swatches with literal PCM macroblocks. No reference pictures are needed.

use super::{FRAMES, HEIGHT, INTERVAL_MS, WIDTH};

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
            let byte = self.bytes.last_mut().expect("allocated an output byte");
            *byte |= (((value >> shift) & 1) << (7 - self.used)) as u8;
            self.used = (self.used + 1) % 8;
        }
    }

    fn ue(&mut self, value: u32) {
        let code = value + 1;
        let width = code.ilog2() + 1;
        self.put(0, width - 1);
        self.put(code, width);
    }

    fn nal(mut self, header: u8) -> Vec<u8> {
        self.put(1, 1); // rbsp_stop_one_bit. Unwritten bits are already zero.
        let mut nal = vec![header];
        for byte in self.bytes {
            if byte <= 3 && nal.ends_with(&[0, 0]) {
                nal.push(3);
            }
            nal.push(byte);
        }
        nal
    }
}

fn sequence() -> Vec<u8> {
    let mut s = Bits::default();
    s.put(66, 8); // Baseline
    s.put(0xc0, 8); // constraint_set0 and constraint_set1
    s.put(13, 8); // level 1.3
    s.ue(0); // SPS id
    s.ue(0); // four-bit frame_num
    s.ue(2); // picture order follows decode order
    s.ue(1); // max_num_ref_frames
    s.put(0, 1); // no frame_num gaps
    s.ue(WIDTH / 16 - 1);
    s.ue(HEIGHT / 16 - 1);
    s.put(0b1101, 4); // frame-only, direct 8x8, no cropping, VUI present
    // Annex E. No aspect ratio or overscan metadata. Limited-range BT.709.
    s.put(0b001, 3);
    s.put(5, 3); // unspecified video format
    s.put(0b01, 2);
    s.put(0x010101, 24);
    s.put(0b01, 2); // no chroma location, timing present
    s.put(1, 32);
    s.put(2000 / INTERVAL_MS, 32); // two clock ticks per frame
    s.put(0b10000, 5); // fixed frame rate, no HRD or additional VUI fields
    s.nal(0x67)
}

fn picture() -> Vec<u8> {
    let mut p = Bits::default();
    p.ue(0); // PPS id
    p.ue(0); // SPS id
    p.put(0, 2); // CAVLC, no bottom field order
    p.ue(0); // no slice groups
    p.ue(0); // one default reference in each list
    p.ue(0);
    p.put(0, 3); // no weighted prediction
    p.put(0b111, 3); // signed Exp-Golomb zeros for QP, QS and chroma offsets
    p.put(0b100, 3); // enable slice-level control of deblocking
    p.nal(0x68)
}

// ISO/IEC 14496-15:2024. The same length-prefixed NAL format and decoder
// configuration record apply to avc1 samples and Matroska V_MPEG4/ISO/AVC.
pub(super) fn configuration() -> Vec<u8> {
    let sps = sequence();
    let pps = picture();
    let mut data = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    data.extend((sps.len() as u16).to_be_bytes());
    data.extend(sps);
    data.push(1);
    data.extend((pps.len() as u16).to_be_bytes());
    data.extend(pps);
    data
}

fn frame(frame: u32, base: u8, cb: u8, cr: u8) -> Vec<u8> {
    let mut bits = Bits::default();
    bits.ue(0); // first macroblock
    bits.ue(2); // I slice
    bits.ue(0); // PPS id
    bits.put(0, 4); // frame_num resets on IDR
    bits.ue(frame % 2); // consecutive IDRs must have different ids
    bits.put(0, 2); // neither prior picture suppression nor long-term reference
    bits.ue(0); // signed slice_qp_delta of zero
    bits.ue(1); // preserve exact swatches by disabling deblocking
    for block in 0..(WIDTH / 16) * (HEIGHT / 16) {
        bits.ue(25); // I_PCM
        bits.used = 0; // pcm_alignment_zero_bit to byte boundary
        let luma = base + 4 * ((block + frame) % 16) as u8;
        bits.bytes.extend([luma; 256]);
        bits.bytes.extend([cb; 64]);
        bits.bytes.extend([cr; 64]);
    }
    let nal = bits.nal(0x65);
    let mut sample = (nal.len() as u32).to_be_bytes().to_vec();
    sample.extend(nal);
    sample
}

pub(super) fn frames(base: u8, cb: u8, cr: u8) -> impl Iterator<Item = Vec<u8>> {
    (0..FRAMES).map(move |i| frame(i, base, cb, cr))
}

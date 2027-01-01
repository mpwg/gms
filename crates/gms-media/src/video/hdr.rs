// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fixed HDR10 to BT.709 conversion, as specified in contracts/media/hdr.md.

use super::{Color, Frame10};
use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SdrColor {
    Bt709Limited,
}

/// 8-bit 4:2:0 picture with the same chroma siting as the input.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame8 {
    pub width: usize,
    pub height: usize,
    pub pts: i64,
    pub color: SdrColor,
    pub y: Vec<u8>,
    pub cb: Vec<u8>,
    pub cr: Vec<u8>,
}

/// Apply the fixed 100 cd/m² reference curve. No dynamic metadata is used.
pub fn to_sdr(frame: &Frame10) -> io::Result<Frame8> {
    if frame.color != Color::Hdr10 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "expected PQ transfer for HDR10",
        ));
    }
    frame.validate()?;
    let mut output = Frame8 {
        width: frame.width,
        height: frame.height,
        pts: frame.pts,
        color: SdrColor::Bt709Limited,
        y: vec![0; frame.y.len()],
        cb: Vec::with_capacity(frame.cb.len()),
        cr: Vec::with_capacity(frame.cr.len()),
    };
    for (i, (&cb, &cr)) in frame.cb.iter().zip(&frame.cr).enumerate() {
        let cb = (f64::from(cb) - 512.0) / 896.0;
        let cr = (f64::from(cr) - 512.0) / 896.0;
        let top = (i / (frame.width / 2)) * 2 * frame.width + (i % (frame.width / 2)) * 2;
        let bottom = top + frame.width;
        let mut blue_diff = 0.;
        let mut red_diff = 0.;
        for index in [top, top + 1, bottom, bottom + 1] {
            let [r, g, b] = convert((f64::from(frame.y[index]) - 64.0) / 876.0, cb, cr);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            output.y[index] = (16.0 + 219.0 * y).round() as u8;
            blue_diff += b - y;
            red_diff += r - y;
        }
        output
            .cb
            .push((128.0 + 224.0 * blue_diff / (4.0 * 1.8556)).round() as u8);
        output
            .cr
            .push((128.0 + 224.0 * red_diff / (4.0 * 1.5748)).round() as u8);
    }
    Ok(output)
}

fn convert(y: f64, cb: f64, cr: f64) -> [f64; 3] {
    let r = y + 1.4746 * cr;
    let b = y + 1.8814 * cb;
    let g = (y - 0.2627 * r - 0.0593 * b) / 0.6780;
    let [r, g, b] = [r, g, b].map(pq_luminance);
    // Product of the BT.2020 RGB-to-XYZ and XYZ-to-BT.709 matrices, D65.
    [
        1.660491002108 * r - 0.587641138789 * g - 0.072849863320 * b,
        -0.124550474522 * r + 1.132899897126 * g - 0.008349422604 * b,
        -0.018150763355 * r - 0.100578898008 * g + 1.118729661363 * b,
    ]
    .map(compress)
}

// BT.2100-3 Table 4. Output is absolute light in cd/m².
fn pq_luminance(component: f64) -> f64 {
    let p = component.clamp(0.0, 1.0).powf(1.0 / 78.84375);
    10000.0 * ((p - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * p)).powf(16384.0 / 2610.0)
}

fn compress(light: f64) -> f64 {
    let x = light.max(0.0);
    let t = x / (100.0 + x);
    if t < 0.018 {
        4.5 * t
    } else {
        1.099 * t.powf(0.45) - 0.099
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fields(cells: &[[u16; 3]]) -> Frame10 {
        let mut y = Vec::new();
        for row in cells.as_chunks::<2>().0 {
            for _ in 0..2 {
                for cell in row {
                    y.extend([cell[0]; 2]);
                }
            }
        }
        Frame10 {
            width: 4,
            height: cells.len(),
            pts: 333_567,
            color: Color::Hdr10,
            y,
            cb: cells.iter().map(|p| p[1]).collect(),
            cr: cells.iter().map(|p| p[2]).collect(),
        }
    }

    fn check_field(out: &Frame8, i: usize, expected: [u8; 3]) {
        let start = 8 * (i / 2) + 2 * (i % 2);
        for at in [start, start + 1, start + 4, start + 5] {
            let actual = [out.y[at], out.cb[i], out.cr[i]];
            assert!(
                actual
                    .into_iter()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= 1),
                "field {i}, expected {expected:?}, got {actual:?}"
            );
        }
    }

    #[test]
    fn pq_steps_preserve_neutral_chroma_from_black_to_highlights() {
        let input = fields(&[64, 119, 195, 327, 509, 723, 940, 64].map(|y| [y, 512, 512]));
        let output = to_sdr(&input).unwrap();
        for (i, y) in [16, 17, 26, 76, 170, 225, 234, 16].into_iter().enumerate() {
            check_field(&output, i, [y, 128, 128]);
        }
        assert_eq!(output.cb, [128; 8]);
        assert_eq!(output.cr, [128; 8]);
    }

    #[test]
    fn reference_colors_are_limited_bt709_with_the_original_timestamp() {
        let input = fields(&[
            [450, 460, 600],
            [450, 460, 460],
            [450, 600, 500],
            [550, 480, 545],
        ]);
        let output = to_sdr(&input).unwrap();
        assert_eq!(
            (output.width, output.height, output.pts, output.color),
            (4, 4, 333_567, SdrColor::Bt709Limited)
        );
        for (i, color) in [
            [99, 115, 199],
            [126, 97, 57],
            [133, 170, 105],
            [183, 114, 145],
        ]
        .into_iter()
        .enumerate()
        {
            check_field(&output, i, color);
        }
    }

    #[test]
    fn unknown_transfer_and_malformed_planes_fail() {
        let mut input = fields(&[[509, 512, 512]; 2]);
        input.color = Color::UnknownTransfer;
        assert_eq!(
            to_sdr(&input).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        input.color = Color::Hdr10;
        input.cb.clear();
        assert_eq!(
            to_sdr(&input).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

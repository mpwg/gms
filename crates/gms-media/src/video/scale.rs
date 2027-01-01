// SPDX-License-Identifier: AGPL-3.0-or-later

use super::Frame10;
use std::io;

/// Halve both axes of a centered 4:2:0 frame with a 2×2 box filter.
///
/// The target dimensions must both be even. Averages are computed on the
/// original code values and rounded to the nearest integer with ties up.
pub fn half_size(input: &Frame10, width: usize, height: usize) -> io::Result<Frame10> {
    input.validate()?;
    if width != input.width / 2
        || height != input.height / 2
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected even dimensions at half the source size",
        ));
    }

    Ok(Frame10 {
        width,
        height,
        pts: input.pts,
        color: input.color,
        y: plane(&input.y, input.width, std::convert::identity),
        cb: plane(&input.cb, input.width / 2, std::convert::identity),
        cr: plane(&input.cr, input.width / 2, std::convert::identity),
    })
}

pub(crate) fn plane8(samples: &[u8], stride: usize) -> Vec<u8> {
    plane(samples, stride, |average| average as u8)
}

fn plane<T: Copy + Into<u16>>(samples: &[T], stride: usize, pack: impl Fn(u16) -> T) -> Vec<T> {
    let mut output = Vec::with_capacity(samples.len() / 4);
    for rows in samples.chunks_exact(2 * stride) {
        let (top, bottom) = rows.split_at(stride);
        let (upper, _) = top.as_chunks::<2>();
        let (lower, _) = bottom.as_chunks::<2>();
        for (&[a, b], &[c, d]) in upper.iter().zip(lower) {
            // Four validated 10-bit samples and the rounding term sum to at most 4094.
            output.push(pack((a.into() + b.into() + c.into() + d.into() + 2) / 4));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Color;

    fn black(width: usize, height: usize) -> Frame10 {
        Frame10 {
            width,
            height,
            pts: 0,
            color: Color::Hdr10,
            y: vec![64; width * height],
            cb: vec![512; width * height / 4],
            cr: vec![512; width * height / 4],
        }
    }

    #[test]
    fn uhd_disc_and_colored_corners_keep_their_geometry() {
        let mut frame = black(3840, 2160);
        // Distances in half pixels put the origin between the four central samples.
        for y in 480..1680usize {
            for x in 1320..2520usize {
                let dx = (2 * x + 1).abs_diff(3840);
                let dy = (2 * y + 1).abs_diff(2160);
                if dx * dx + dy * dy <= 1200 * 1200 {
                    frame.y[y * 3840 + x] = 940;
                }
            }
        }
        let corners = [
            (0, 0, 129, 65, 901),
            (3836, 0, 321, 277, 733),
            (0, 2156, 577, 733, 277),
            (3836, 2156, 837, 901, 65),
        ];
        for (x, y, luma, cb, cr) in corners {
            for row in y..y + 4 {
                let i = row * 3840 + x;
                frame.y[i..i + 4].fill(luma);
            }
            for row in y / 2..y / 2 + 2 {
                let i = row * 1920 + x / 2;
                frame.cb[i..i + 2].fill(cb);
                frame.cr[i..i + 2].fill(cr);
            }
        }

        let out = half_size(&frame, 1920, 1080).unwrap();
        assert_eq!(
            (out.width, out.height, out.color),
            (1920, 1080, Color::Hdr10)
        );
        out.validate().unwrap();
        for (x, y, luma, cb, cr) in corners {
            for row in y / 2..y / 2 + 2 {
                let i = row * 1920 + x / 2;
                assert_eq!(&out.y[i..i + 2], &[luma; 2]);
            }
            let i = (y / 4) * 960 + x / 4;
            assert_eq!((out.cb[i], out.cr[i]), (cb, cr));
        }
        for plane in [&out.cb, &out.cr] {
            assert_eq!(plane.iter().filter(|&&c| c != 512).count(), 4);
        }
        let (rows, _) = out.y.as_chunks::<1920>();
        let horizontal = rows[540].iter().filter(|&&y| y >= 502).count();
        let vertical = rows.iter().filter(|row| row[960] >= 502).count();
        assert!(horizontal.abs_diff(600) <= 1);
        assert!(vertical.abs_diff(600) <= 1);
        assert!(horizontal.abs_diff(vertical) <= 1);
    }

    #[test]
    fn each_plane_rounds_nearest_with_ties_up_in_ten_bits() {
        let frame = Frame10 {
            color: Color::UnknownTransfer,
            y: vec![
                64, 64, 100, 101, 64, 65, 102, 103, 700, 701, 1023, 1023, 701, 701, 1023, 1023,
            ],
            cb: vec![64, 128, 512, 930],
            cr: vec![700, 701, 702, 702],
            ..black(4, 4)
        };
        let out = half_size(&frame, 2, 2).unwrap();
        assert_eq!(out.y, [64, 102, 701, 1023]);
        assert_eq!(out.cb, [409]);
        assert_eq!(out.cr, [701]);
        assert_eq!(out.color, Color::UnknownTransfer);
    }

    #[test]
    fn distinct_picture_marks_remain_paired_with_their_timestamps() {
        let pictures = [(-100, 0), (333_567, 2), (1_000_003, 10)].map(|(pts, marker)| {
            let mut frame = black(4, 4);
            frame.pts = pts;
            frame.y[marker] = 940;
            let out = half_size(&frame, 2, 2).unwrap();
            (out.pts, out.y)
        });
        assert_eq!(
            pictures,
            [
                (-100, vec![283, 64, 64, 64]),
                (333_567, vec![64, 283, 64, 64]),
                (1_000_003, vec![64, 64, 64, 283]),
            ]
        );
    }

    #[test]
    fn target_must_be_an_exact_even_half_in_both_dimensions() {
        let frame = black(8, 4);
        for (width, height) in [(0, 2), (4, 0), (2, 2), (4, 4), (usize::MAX, 2)] {
            assert_eq!(
                half_size(&frame, width, height).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert!(half_size(&black(6, 4), 3, 2).is_err());
        assert!(half_size(&black(4, 6), 2, 3).is_err());
    }

    #[test]
    fn malformed_planes_fail_before_filtering() {
        let mut short = black(4, 4);
        short.cb.pop();
        let mut invalid = black(4, 4);
        invalid.cr[3] = u16::MAX;
        for frame in [short, invalid] {
            assert_eq!(
                half_size(&frame, 2, 2).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}

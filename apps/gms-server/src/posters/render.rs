// SPDX-License-Identifier: AGPL-3.0-or-later

use std::io::Cursor;

use axum::http::StatusCode;
use image::{
    DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits,
    codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
    imageops::FilterType,
};

const MAX_AXIS: u32 = 8192;
const MAX_PIXELS: u64 = 12_000_000;
const DECODE_BUDGET: u64 = 128 * 1024 * 1024;

fn decode_error(error: ImageError) -> StatusCode {
    match error {
        ImageError::Limits(_) => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::BAD_REQUEST,
    }
}

fn decode(bytes: &[u8], source: ImageFormat, size: (u32, u32)) -> Result<DynamicImage, StatusCode> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_AXIS);
    limits.max_image_height = Some(MAX_AXIS);
    limits.max_alloc = Some(DECODE_BUDGET);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), source);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if !(1..=width).contains(&size.0) || !(1..=height).contains(&size.1) {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Reserve the entire pixel buffer before allocation. Codec scratch space
    // is subject to image's best-effort allocation limit.
    limits
        .reserve(decoder.total_bytes())
        .map_err(decode_error)?;
    decoder.set_limits(limits).map_err(decode_error)?;
    let image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    if size == (width, height) {
        Ok(image)
    } else {
        Ok(image.resize_exact(size.0, size.1, FilterType::CatmullRom))
    }
}

pub(super) fn encode(
    bytes: &[u8],
    source: ImageFormat,
    target: ImageFormat,
    size: (u32, u32),
    quality: Option<u8>,
) -> Result<Vec<u8>, StatusCode> {
    if !matches!(source, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let quality = quality.unwrap_or(90);
    if target == ImageFormat::Jpeg && !(1..=100).contains(&quality) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let image = decode(bytes, source, size)?;
    let mut output = Vec::new();
    match target {
        ImageFormat::Jpeg => {
            image.write_with_encoder(JpegEncoder::new_with_quality(&mut output, quality))
        }
        ImageFormat::Png => image.write_with_encoder(PngEncoder::new(&mut output)),
        ImageFormat::WebP => image.write_with_encoder(WebPEncoder::new_lossless(&mut output)),
        _ => return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE),
    }
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{
        DynamicImage,
        ImageFormat::{Gif, Jpeg, Png, WebP},
        Rgba, RgbaImage, load_from_memory_with_format,
    };

    use super::*;

    fn poster(format: ImageFormat) -> Vec<u8> {
        let pixels = RgbaImage::from_fn(32, 16, |x, _| {
            if x < 16 {
                Rgba([224, 48, 16, 128])
            } else {
                Rgba([32, 96, 208, 255])
            }
        });
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(pixels)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn png_and_lossless_webp_keep_both_colours_and_alpha_after_resizing() {
        let input = poster(Png);
        for target in [Png, WebP] {
            let bytes = encode(&input, Png, target, (16, 8), None).unwrap();
            let pixels = load_from_memory_with_format(&bytes, target)
                .unwrap()
                .into_rgba8();
            assert_eq!(pixels.dimensions(), (16, 8), "{target:?}");
            assert_eq!(pixels[(2, 4)], Rgba([224, 48, 16, 128]), "{target:?}");
            assert_eq!(pixels[(13, 4)], Rgba([32, 96, 208, 255]), "{target:?}");
        }
    }

    #[test]
    fn jpeg_uses_requested_quality_and_retains_colour_when_read_back() {
        let input = poster(Png);
        let high = encode(&input, Png, Jpeg, (32, 16), Some(98)).unwrap();
        let low = encode(&input, Png, Jpeg, (32, 16), Some(10)).unwrap();
        assert_ne!(high, low);
        let bytes = encode(&high, Jpeg, Png, (16, 8), None).unwrap();
        let pixels = load_from_memory_with_format(&bytes, Png)
            .unwrap()
            .into_rgb8();
        assert_eq!(pixels.dimensions(), (16, 8));
        for (x, expected) in [(2, [224, 48, 16]), (13, [32, 96, 208])] {
            let actual = pixels[(x, 4)].0;
            for (a, b) in actual.into_iter().zip(expected) {
                assert!(a.abs_diff(b) <= 5, "{actual:?} at x={x}");
            }
        }
    }

    #[test]
    fn rejects_oversized_axes_or_area_before_decoding_pixels() {
        let mut jpeg = poster(Jpeg);
        let frame = jpeg.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
        // Keep the tiny scan data but declare a large baseline frame in SOF0.
        for (width, height) in [(8193_u16, 1_u16), (1, 8193), (4000, 3001)] {
            jpeg[frame + 5..frame + 7].copy_from_slice(&height.to_be_bytes());
            jpeg[frame + 7..frame + 9].copy_from_slice(&width.to_be_bytes());
            assert_eq!(
                encode(&jpeg, Jpeg, Png, (1, 1), None).unwrap_err(),
                StatusCode::PAYLOAD_TOO_LARGE,
                "{width}x{height}"
            );
        }
    }

    #[test]
    fn rejects_corruption_and_mismatched_source_format() {
        let input = poster(Png);
        for (bytes, source) in [
            (&input[..input.len() / 2], Png),
            (&input[..], Jpeg),
            (&[0xff, 0xd8, 0xff, 0xd9][..], Jpeg),
        ] {
            assert_eq!(
                encode(bytes, source, Png, (1, 1), None).unwrap_err(),
                StatusCode::BAD_REQUEST
            );
        }
    }

    #[test]
    fn rejects_unapproved_formats() {
        for (source, target) in [(WebP, Png), (Png, Gif)] {
            assert_eq!(
                encode(&poster(source), source, target, (1, 1), None).unwrap_err(),
                StatusCode::UNSUPPORTED_MEDIA_TYPE
            );
        }
    }

    #[test]
    fn rejects_enlargement_empty_output_and_invalid_jpeg_quality() {
        let input = poster(Png);
        for (size, quality) in [
            ((33, 1), None),
            ((1, 17), None),
            ((0, 1), None),
            ((1, 0), None),
            ((1, 1), Some(0)),
            ((1, 1), Some(101)),
        ] {
            assert_eq!(
                encode(&input, Png, Jpeg, size, quality).unwrap_err(),
                StatusCode::BAD_REQUEST,
                "{size:?} quality {quality:?}"
            );
        }
    }
}

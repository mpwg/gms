// SPDX-License-Identifier: AGPL-3.0-or-later

//! GMS #90. Synthetic framing only, with placeholder pixel data and checksums.

use gms_store::posters::{Format, SaveError, dimensions, validate};

// PNG (3rd edition) §§5, 11.2. IHDR stores width before height.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x02\x80\0\0\x03\xc0\x08\0\0\0\0\0\0\0\0\
                     \0\0\0\x01IDAT\0\0\0\0\0\0\0\0\0IEND\0\0\0\0";

// ITU-T T.81, Annex B. SOF stores height before width after a comment.
const JPEG: &[u8] = b"\xff\xd8\xff\xfe\0\x04hi\
                      \xff\xc0\0\x0b\x08\x04\x38\x07\x80\x01\x01\x11\0\
                      \xff\xda\0\x08\x01\x01\0\0\x3f\0\x3f\xff\xd9";

#[test]
fn png_dimensions_are_width_then_height() {
    assert!(matches!(validate(PNG), Ok(Format::Png)));
    assert_eq!(dimensions(PNG).unwrap(), (640, 960));
}

#[test]
fn jpeg_dimensions_are_width_then_height() {
    assert!(matches!(validate(JPEG), Ok(Format::Jpeg)));
    assert_eq!(dimensions(JPEG).unwrap(), (1920, 1080));
}

#[test]
fn dimensions_reject_incomplete_framing_after_valid_headers() {
    let mut empty_scan = JPEG.to_vec();
    empty_scan.remove(JPEG.len() - 3); // Keep the two-byte EOI marker.
    for (name, image) in [
        ("missing IEND", &PNG[..PNG.len() - 12]),
        ("missing EOI", &JPEG[..JPEG.len() - 2]),
        ("empty scan", empty_scan.as_slice()),
    ] {
        assert!(matches!(validate(image), Err(SaveError::Invalid)), "{name}");
        assert!(
            matches!(dimensions(image), Err(SaveError::Invalid)),
            "{name}"
        );
    }
}

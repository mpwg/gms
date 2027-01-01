// SPDX-License-Identifier: AGPL-3.0-or-later

pub fn png() -> Vec<u8> {
    gray(128)
}

// Original 1x1 grayscale PNG. DEFLATE scanline [0, pixel] followed by
// Adler-32. PNG (3rd ed.) §§5, 11, RFCs 1950 and 1951.
pub fn gray(pixel: u8) -> Vec<u8> {
    let mut image = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut scan = b"IDAT\x78\x01\x01\x02\0\xfd\xff\0".to_vec();
    scan.push(pixel);
    scan.extend((u16::from(pixel) + 2).to_be_bytes());
    scan.extend((u16::from(pixel) + 1).to_be_bytes());
    for chunk in [
        b"IHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0".as_slice(),
        &scan,
        b"IEND",
    ] {
        let mut crc = !0_u32;
        for &byte in chunk {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ if crc & 1 == 1 { 0xedb88320 } else { 0 };
            }
        }
        image.extend(((chunk.len() - 4) as u32).to_be_bytes());
        image.extend(chunk);
        image.extend((!crc).to_be_bytes());
    }
    image
}

// Original grayscale baseline JPEG, 1x1 with all coefficients zero.
// ITU-T T.81 Annexes B, C, F. One-bit codes for DC category 0 and EOB.
pub fn jpeg() -> Vec<u8> {
    let mut image = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
    image.extend([1; 64]);
    image.extend([0xff, 0xc0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
    image.extend([0xff, 0xc4, 0, 38]);
    for table in [0, 0x10] {
        image.extend([table, 1]);
        image.extend([0; 16]);
    }
    image.extend([0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 0x3f, 0xff, 0xd9]);
    image
}

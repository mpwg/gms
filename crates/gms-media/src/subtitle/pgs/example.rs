// SPDX-License-Identifier: AGPL-3.0-or-later

//! Synthetic SUP display set for media and direct delivery tests.

/// A forced 4×2 symbol at (2, 2) on a 64×48 canvas from 0.5 s until 1.5 s.
pub fn example() -> Vec<u8> {
    let mut pcs = FIRST;
    pcs[..4].copy_from_slice(&[0, 64, 0, 48]);
    [
        visible(45_000, &pcs, &WINDOW, &PALETTE, &OBJECT),
        clear(135_000, 1, &pcs),
    ]
    .concat()
}

pub(super) const FIRST: [u8; 19] = [
    5, 0, 2, 208, 0x10, 0, 0, 0x80, 0, 2, 1, // epoch, palette 2, one object
    0, 7, 0, 0x40, 0, 2, 0, 2, // forced, at (2, 2)
];
pub(super) const WINDOW: [u8; 10] = [1, 0, 0, 0, 0, 0, 0, 32, 0, 16];
pub(super) const PALETTE: [u8; 17] = [
    2, 0, 0, 16, 128, 128, 0, 1, 80, 176, 96, 255, 2, 204, 112, 160, 128,
];
pub(super) const OBJECT: [u8; 26] = [
    0, 7, 0, 0xc0, 0, 0, 19, 0, 4, 0, 2, 0, 0x82, 1, 2, 0, 1, 0, 0, // 1120
    1, 1, 0, 1, 2, 0, 0, // 1102
];

pub(super) fn segment(pts: u32, kind: u8, body: &[u8]) -> Vec<u8> {
    let mut result = b"PG".to_vec();
    result.extend(pts.to_be_bytes());
    result.extend([0; 4]);
    result.push(kind);
    result.extend(u16::try_from(body.len()).unwrap().to_be_bytes());
    result.extend_from_slice(body);
    result
}

pub(super) fn visible(
    pts: u32,
    pcs: &[u8],
    window: &[u8],
    palette: &[u8],
    object: &[u8],
) -> Vec<u8> {
    let mut result = segment(pts, 0x16, pcs);
    if !window.is_empty() {
        result.extend(segment(pts - 1, 0x17, window));
    }
    result.extend(segment(pts - 1, 0x14, palette));
    result.extend(segment(pts - 1, 0x15, object));
    result.extend(segment(pts, 0x80, &[]));
    result
}

pub(super) fn clear(pts: u32, number: u8, pcs: &[u8; 19]) -> Vec<u8> {
    let mut empty = *pcs;
    empty[6] = number;
    empty[7] = 0;
    empty[10] = 0;
    [
        segment(pts, 0x16, &empty[..11]),
        segment(pts, 0x17, &WINDOW),
        segment(pts, 0x80, &[]),
    ]
    .concat()
}

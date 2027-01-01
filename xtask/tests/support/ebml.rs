// SPDX-License-Identifier: AGPL-3.0-or-later

//! Minimal, independent reader for the finite test fixture elements.

pub(super) fn uint(bytes: &[u8]) -> usize {
    bytes.iter().fold(0, |n, b| (n << 8) | usize::from(*b))
}

pub(super) fn children(mut bytes: &[u8], id: usize) -> Vec<&[u8]> {
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let width = bytes[0].leading_zeros() as usize + 1;
        let tag = uint(bytes.split_off(..width).unwrap());
        let width = bytes[0].leading_zeros() as usize + 1;
        let size = uint(bytes.split_off(..width).unwrap()) & ((1 << (7 * width)) - 1);
        let value = bytes.split_off(..size).expect("element overran parent");
        if tag == id {
            found.push(value);
        }
    }
    found
}

pub(super) fn child(bytes: &[u8], id: usize) -> &[u8] {
    let matches = children(bytes, id);
    assert_eq!(matches.len(), 1, "expected one {id:x} element");
    matches[0]
}

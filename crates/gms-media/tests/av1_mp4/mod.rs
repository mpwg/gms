// SPDX-License-Identifier: AGPL-3.0-or-later

//! AV1-ISOBMFF §2.3.4 and §2.4. One sequence header per sync sample,
//! no temporal delimiters in the MP4 and no duplicate configuration OBUs.

use super::single_track::{self, Track, atom};

pub const RECORD: &[u8; 4] = include_bytes!("../../../../contracts/media/av1-hdr/header.av1c");

pub fn samples() -> [&'static [u8]; 3] {
    [
        include_bytes!("../../../../contracts/media/av1-hdr/0.obu").as_slice(),
        include_bytes!("../../../../contracts/media/av1-hdr/1.obu").as_slice(),
        include_bytes!("../../../../contracts/media/av1-hdr/2.obu").as_slice(),
    ]
    .map(|temporal| temporal.strip_prefix(&[0x12, 0]).unwrap())
}

pub fn movie(record: &[u8]) -> Vec<u8> {
    let extensions = [
        atom(b"av1C", record),
        atom(b"colr", b"nclx\0\x09\0\x10\0\x09\0"),
    ]
    .concat();
    let track = Track {
        width: 3840,
        height: 2160,
        interval_ms: 40,
        file_type: b"iso6\0\0\0\x01isomiso6av01",
        codec: b"av01",
        extensions: &extensions,
    };
    single_track::wrap(track, samples().into_iter().map(Vec::from))
}

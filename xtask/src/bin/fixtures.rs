// SPDX-License-Identifier: AGPL-3.0-or-later

//! Generate original, silent library assets for local GMS compatibility checks.

#[path = "fixtures/clips.rs"]
mod clips;

use serde_json::json;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;

const MOVIE: &str = "Movies/Amber (2025)/Amber (2025).mp4";
const EPISODE: &str = "Shows/Blue (2025)/Season 01/Blue (2025) - S01E01.mkv";

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let (Some(directory), None) = (args.next(), args.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: fixtures <new-directory>",
        ));
    };
    let root = PathBuf::from(directory);
    fs::create_dir(&root)?;
    let amber = clips::amber_mp4();
    let blue = clips::blue_mkv();
    for (name, data) in [(MOVIE, &amber), (EPISODE, &blue)] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().expect("fixed fixture path has a parent"))?;
        File::create_new(path)?.write_all(data)?;
    }
    let report = json!({
        "version": 1,
        "source": "GMS original synthetic swatches",
        "rights": "AGPL-3.0-or-later",
        "generator": "xtask/fixtures",
        "video": {
            "profile": "H.264 Constrained Baseline Level 1.3",
            "format": "8-bit 4:2:0 BT.709 limited range",
            "track": 1, "width": 64, "height": 48,
            "frames": 16, "duration_ms": 2000, "interval_ms": 125,
            "first_pts_ms": 0, "last_pts_ms": 1875, "all_keyframes": true
        },
        "audio_tracks": 0,
        "clips": [
            {"path":MOVIE, "container":"mp4", "codec":"avc1", "bytes":amber.len(), "first_ycbcr":[134,70,148]},
            {"path":EPISODE, "container":"mkv", "codec":"V_MPEG4/ISO/AVC", "bytes":blue.len(), "first_ycbcr":[84,169,100]}
        ]
    });
    writeln!(io::stdout().lock(), "{report}")
}

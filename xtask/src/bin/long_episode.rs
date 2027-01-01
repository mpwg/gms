// SPDX-License-Identifier: AGPL-3.0-or-later

//! Generate the original 32-minute Matroska episode for #6 T2.

#[path = "long_episode/episode.rs"]
mod episode;

use serde_json::json;
use std::fs::File;
use std::io::{self, Write};

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let (Some(path), None) = (args.next(), args.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: long_episode <new-file.mkv>",
        ));
    };
    let mut output = File::create_new(path)?;
    let bytes = episode::build();
    output.write_all(&bytes)?;
    let report = json!({
        "version": 1, "generator": "xtask/long_episode",
        "source": "GMS original synthetic swatches and digital silence",
        "rights": "AGPL-3.0-or-later", "bytes": bytes.len(),
        "duration_seconds": episode::SECONDS, "stop_seconds": episode::STOP,
        "video": {
            "track": 1, "codec": "H.264 Constrained Baseline Level 1.3",
            "width": episode::WIDTH, "height": episode::HEIGHT, "fps": 1,
            "keyframe_seconds": episode::GOP, "marker": "magenta from 16:00 until 16:04"
        },
        "audio": {
            "track": 2, "codec": "AAC LC", "channels": 1, "rate": episode::AUDIO_RATE, "silent": true
        }
    });
    writeln!(io::stdout().lock(), "{report}")
}

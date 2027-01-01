// SPDX-License-Identifier: AGPL-3.0-or-later

//! Original 64:20 time reference for the cross-device resume test in #6.
//! One picture per second, with a bright green stop marker at 32:10.

#[path = "long_movie/movie.rs"]
mod movie;

use movie::{AUDIO_RATE, HEIGHT, KEY_INTERVAL, SECONDS, STOP, WIDTH};

use serde_json::json;
use std::fs::File;
use std::io::{self, Write};

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let (Some(path), None) = (args.next(), args.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: long_movie <new-file.mp4>",
        ));
    };
    let mut output = File::create_new(path)?;
    let bytes = movie::build();
    output.write_all(&bytes)?;
    let report = json!({
        "version": 1, "generator": "xtask/long_movie",
        "source": "GMS original synthetic swatches and digital silence",
        "rights": "AGPL-3.0-or-later", "bytes": bytes.len(),
        "duration_seconds": SECONDS, "stop_seconds": STOP,
        "video": {
            "codec": "H.264 Constrained Baseline Level 1.3",
            "width": WIDTH, "height": HEIGHT, "fps": 1,
            "keyframe_seconds": KEY_INTERVAL, "marker": "green from 32:10 until 32:20"
        },
        "audio": {"codec": "AAC LC", "channels": 1, "rate": AUDIO_RATE, "silent": true}
    });
    writeln!(io::stdout().lock(), "{report}")
}

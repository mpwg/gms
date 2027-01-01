// SPDX-License-Identifier: AGPL-3.0-or-later

//! Generate a matched pair of resolutions and a second cut for #8 T2.

#[path = "editions/sequence.rs"]
mod sequence;

use sequence::Clip;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::PathBuf,
};

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let (Some(dir), None) = (args.next(), args.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: editions <new-directory>",
        ));
    };
    let dir = PathBuf::from(dir);
    fs::create_dir(&dir)?;
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "Original GMS swatches and digital silence, AGPL-3.0-or-later. H.264 at 1 fps, AAC LC mono at 32 kHz."
    )?;
    for (name, clip) in [
        ("same-1080p.mp4", Clip::Same1080),
        ("same-2160p.mp4", Clip::Same2160),
        ("other-2160p.mp4", Clip::Other2160),
    ] {
        let data = clip.build();
        File::create_new(dir.join(name))?.write_all(&data)?;
        let (width, height) = clip.dimensions();
        writeln!(
            out,
            "{name}  {width}x{height}  {} seconds  {} bytes",
            clip.seconds(),
            data.len()
        )?;
    }
    Ok(())
}

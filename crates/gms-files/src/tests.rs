// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;
use tempfile::tempdir;

// ISO/IEC 14496-12:2026. A movie header with 2,500 ticks at 1,000 Hz.
fn mp4() -> Vec<u8> {
    let mut file = b"\0\0\0\x14ftypisom\0\0\0\0isom\0\0\0\x74moov\0\0\0\x6cmvhd".to_vec();
    file.extend([0; 12]);
    file.extend(1_000_u32.to_be_bytes());
    file.extend(2_500_u32.to_be_bytes());
    file.extend([0; 80]);
    file
}

// Matroska v4, RFC 9559. One two-channel Opus track.
const MKV: &[u8] = b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska\
                     \x18\x53\x80\x67\x9e\x16\x54\xae\x6b\x99\xae\x97\
                     \xd7\x81\x01\x73\xc5\x81\x01\x83\x81\x02\x86\x86A_OPUS\
                     \xe1\x83\x9f\x81\x02";

#[test]
fn scans_supported_containers_recursively_and_repeatably() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir(root.join("series"))?;
    fs::write(root.join("series/pilot.MkV"), MKV)?;
    fs::write(root.join("feature.MP4"), mp4())?;
    fs::write(root.join("legacy.avi"), b"legacy")?;
    fs::write(root.join("partial.mp4.tmp"), b"incomplete")?;

    let sources = scan(&root)?;
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].relative, Path::new("feature.MP4"));
    assert_eq!(
        sources[0].inspection.duration,
        Some(Duration::from_millis(2500))
    );
    let pilot = &sources[1];
    assert_eq!(pilot.relative, Path::new("series/pilot.MkV"));
    assert_eq!(pilot.inspection.tracks[0].codec.as_deref(), Some("A_OPUS"));
    let metadata = fs::metadata(root.join("series/pilot.MkV"))?;
    assert_eq!(pilot.device, metadata.dev());
    assert_eq!(pilot.inode, metadata.ino());
    assert_eq!(pilot.bytes, 51);
    assert_eq!(pilot.modified, metadata.modified()?);
    assert_eq!(scan(&root)?, sources);
    Ok(())
}

#[test]
fn ignores_links_and_pipes_and_keeps_regular_files() -> io::Result<()> {
    use rustix::fs::{CWD, Mode, mkfifoat};
    use std::os::unix::fs::symlink;

    let dir = tempdir()?;
    let base = dir.path().canonicalize()?;
    let root = base.join("library");
    fs::create_dir(&root)?;
    fs::write(root.join("local.mp4"), mp4())?;
    fs::create_dir(base.join("outside"))?;
    fs::write(base.join("outside/secret.mkv"), MKV)?;
    symlink("../outside/secret.mkv", root.join("alias.mkv"))?;
    symlink("../outside", root.join("redirect"))?;
    symlink(".", root.join("cycle"))?;
    mkfifoat(CWD, root.join("pipe.mp4"), Mode::RUSR | Mode::WUSR)?;

    let sources = scan(&root)?;
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].relative, Path::new("local.mp4"));
    assert!(open(&root, Path::new("pipe.mp4")).is_err());
    let report = scan_report(&root)?;
    assert_eq!(report.sources, sources);
    assert_eq!(
        report.rejected,
        ["alias.mkv", "cycle", "redirect"].map(|name| Rejected {
            relative: name.into(),
            reason: Rejection::SymbolicLink,
        })
    );
    Ok(())
}

#[test]
fn each_open_rechecks_the_file_and_parent_directories() -> io::Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::fs::symlink;

    let dir = tempdir()?;
    let base = dir.path().canonicalize()?;
    let root = base.join("library");
    let relative = Path::new("season/episode.mkv");
    fs::create_dir_all(root.join("season"))?;
    fs::write(root.join(relative), MKV)?;
    fs::create_dir(base.join("outside"))?;
    fs::write(base.join("outside/episode.mkv"), b"outside")?;

    let mut file = open(&root, relative)?;
    assert!(file.write_all(b"changed").is_err());
    fs::remove_file(root.join(relative))?;
    symlink("../../outside/episode.mkv", root.join(relative))?;
    assert!(open(&root, relative).is_err());
    fs::remove_dir_all(root.join("season"))?;
    symlink("../outside", root.join("season"))?;
    assert!(open(&root, relative).is_err());
    assert!(open(&root, Path::new("../outside/episode.mkv")).is_err());
    assert!(open(&root, &base.join("outside/episode.mkv")).is_err());
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    assert_eq!(bytes, MKV);
    Ok(())
}

#[test]
fn an_unavailable_or_redirected_root_is_never_an_empty_library() -> io::Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempdir()?;
    let base = dir.path().canonicalize()?;
    let root = base.join("library");
    assert_eq!(scan(&root).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert_eq!(
        scan_report(&root).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    fs::create_dir_all(root.join("nested"))?;
    fs::write(root.join("nested/movie.mp4"), mp4())?;
    let alias = base.join("alias");
    symlink(&root, &alias)?;
    assert!(scan(&alias).is_err());
    assert!(scan(&alias.join("nested")).is_err());
    assert!(scan_report(&alias).is_err());
    assert!(scan_report(&alias.join("nested")).is_err());
    assert!(open(&alias.join("nested"), Path::new("movie.mp4")).is_err());
    Ok(())
}

#[test]
fn one_damaged_container_invalidates_the_entire_scan() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    fs::write(root.join("intact.mkv"), MKV)?;
    fs::write(root.join("truncated.mp4"), b"\0\0\0\x74moov")?;
    assert_eq!(scan(&root).unwrap_err().kind(), io::ErrorKind::InvalidData);
    Ok(())
}

#[test]
fn report_keeps_valid_files_and_identifies_bad_lengths_and_truncation() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir(root.join("series"))?;
    fs::write(root.join("series/truncated.mkv"), &MKV[..MKV.len() - 1])?;
    fs::write(root.join("series/pilot.mkv"), MKV)?;
    fs::write(root.join("bad-length.mp4"), b"\0\0\0\x04moov")?;
    fs::write(root.join("feature.mp4"), mp4())?;

    let report = scan_report(&root)?;
    assert_eq!(report.sources.len(), 2);
    assert_eq!(report.sources[0].relative, Path::new("feature.mp4"));
    assert_eq!(report.sources[1].relative, Path::new("series/pilot.mkv"));
    assert_eq!(
        report.rejected,
        ["bad-length.mp4", "series/truncated.mkv"].map(|name| Rejected {
            relative: name.into(),
            reason: Rejection::InvalidContainer,
        })
    );
    assert_eq!(scan_report(&root)?, report);
    Ok(())
}

#[test]
fn per_file_parser_limits_do_not_abort_the_report() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    // The movie header is valid, but the padding boxes alone exhaust the
    // 65,536-box inspection budget of gms_media::mp4::inspect.
    let mut padded = mp4();
    padded.extend(b"\0\0\0\x08free".repeat(65_536));
    fs::write(root.join("padded.mp4"), padded)?;
    fs::write(root.join("feature.mp4"), mp4())?;
    let report = scan_report(&root)?;
    assert_eq!(report.sources.len(), 1);
    assert_eq!(report.sources[0].relative, Path::new("feature.mp4"));
    assert_eq!(
        report.rejected,
        [Rejected {
            relative: "padded.mp4".into(),
            reason: Rejection::InvalidContainer,
        }]
    );
    Ok(())
}

#[test]
fn rejected_entries_consume_the_shared_scan_budgets() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    std::os::unix::fs::symlink("missing", root.join("alias"))?;
    fs::write(root.join("bad.mkv"), [])?;
    for (entries, bytes) in [(1, 4096), (2, 0)] {
        let error = Scan::run(&root, ScanMode::Report, entries, bytes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
    let report = Scan::run(&root, ScanMode::Report, 2, 4096)?;
    assert!(report.sources.is_empty());
    assert_eq!(report.rejected.len(), 2);
    Ok(())
}

#[test]
fn excessive_directory_depth_aborts_the_scan() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir_all(root.join("d/".repeat(65)))?;
    assert_eq!(scan(&root).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        scan_report(&root).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}

#[test]
fn entry_budget_covers_nested_and_ignored_entries() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir(root.join("season"))?;
    fs::write(root.join("season/ignored.txt"), [])?;
    assert!(scan_with_limits(&root, 2, 0)?.is_empty());
    assert_eq!(
        scan_with_limits(&root, 1, 0).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}

#[test]
fn retained_metadata_budget_is_shared_across_files() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path().canonicalize()?;
    fs::write(root.join("first.mkv"), MKV)?;
    assert_eq!(scan_with_limits(&root, 32, 4096)?.len(), 1);
    for i in 1..32 {
        fs::write(root.join(format!("{i}.mkv")), MKV)?;
    }
    assert_eq!(
        scan_with_limits(&root, 32, 4096).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}

// SPDX-License-Identifier: AGPL-3.0-or-later

//! Container observations. Metadata alone does not establish decoder support.

use std::time::Duration;

pub mod audio;
pub mod mkv;
pub mod mp4;
pub mod remux;
pub mod subtitle;
pub mod video;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Inspection {
    pub duration: Option<Duration>,
    pub tracks: Vec<Track>,
    pub chapters: Vec<Chapter>,
    pub seek_points: Vec<SeekPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Subtitle,
    Other,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Track {
    pub number: u64,
    pub kind: Kind,
    /// Codec identifier from the container.
    pub codec: Option<String>,
    pub profile: Option<String>,
    pub language: Option<String>,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub original: Option<bool>,
    pub default: Option<bool>,
    pub forced: Option<bool>,
    pub duration: Option<Duration>,
    pub video: Option<Video>,
    pub audio: Option<Audio>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Audio {
    pub channels: Option<u32>,
    pub sample_rate: Option<u32>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Video {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bit_depth: Option<u8>,
    /// CICP code points carried in the file.
    pub primaries: Option<u16>,
    pub transfer: Option<u16>,
    pub matrix: Option<u16>,
    pub full_range: Option<bool>,
    pub max_cll: Option<u16>,
    pub max_fall: Option<u16>,
    pub mastering_display: bool,
    pub dolby_vision_profile: Option<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Chapter {
    pub start: Duration,
    pub title: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SeekPoint {
    pub track: u64,
    pub time: Duration,
    /// Absolute byte offset from the beginning of the file.
    pub offset: u64,
}

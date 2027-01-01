// SPDX-License-Identifier: AGPL-3.0-or-later

//! Interface types shared by the server and transcoder.

pub mod bitrate;
pub mod jobs;
pub mod playback;

/// Independently built media server programs.
pub enum Component {
    Server,
    Transcoder,
}

impl Component {
    /// Name of the binary target in the Cargo workspace.
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Server => "gms-server",
            Self::Transcoder => "gms-transcoder",
        }
    }
}

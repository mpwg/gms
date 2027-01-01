// SPDX-License-Identifier: AGPL-3.0-or-later

//! Gemeinsame Schnittstellentypen für Server und Transcoder.

/// Die separat baubaren Programme des Media Servers.
pub enum Component {
    Server,
    Transcoder,
}

impl Component {
    /// Name des Binärziels im Cargo-Workspace.
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Server => "gms-server",
            Self::Transcoder => "gms-transcoder",
        }
    }
}

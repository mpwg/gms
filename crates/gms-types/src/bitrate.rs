// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-stream limits in bits per second. An absent limit is unrestricted.

use std::num::NonZeroU64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Home,
    Remote,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub app: Option<NonZeroU64>,
    pub account_remote: Option<NonZeroU64>,
}

impl Limits {
    pub fn for_stream(self, access: Access) -> Option<NonZeroU64> {
        match access {
            Access::Home => self.app,
            Access::Remote => self.app.into_iter().chain(self.account_remote).min(),
        }
    }
}

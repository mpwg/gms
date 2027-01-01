// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_types::Component;

pub const COMPONENT: Component = Component::Transcoder;

fn main() {}

#[test]
fn transcoder_uses_shared_binary_name() {
    assert_eq!(COMPONENT.binary_name(), env!("CARGO_BIN_NAME"));
}

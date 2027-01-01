// SPDX-License-Identifier: AGPL-3.0-or-later

use gms_types::bitrate::{Access, Limits};
use std::num::NonZeroU64;

#[test]
fn each_remote_stream_gets_the_full_account_limit() {
    let limits = Limits {
        app: None,
        account_remote: NonZeroU64::new(20_000_000),
    };
    let rates = [Access::Remote, Access::Remote]
        .map(|access| limits.for_stream(access).map(NonZeroU64::get));
    assert_eq!(rates, [Some(20_000_000), Some(20_000_000)]);
}

#[test]
fn the_lower_app_limit_applies_on_both_routes() {
    let limits = Limits {
        app: NonZeroU64::new(8_000_000),
        account_remote: NonZeroU64::new(20_000_000),
    };
    for access in [Access::Home, Access::Remote] {
        assert_eq!(limits.for_stream(access), NonZeroU64::new(8_000_000));
    }
}

#[test]
fn original_quality_is_unlimited_at_home_even_with_a_remote_cap() {
    let limits = Limits {
        app: None,
        account_remote: NonZeroU64::new(20_000_000),
    };
    assert_eq!(limits.for_stream(Access::Home), None);
    assert_eq!(
        limits.for_stream(Access::Remote),
        NonZeroU64::new(20_000_000)
    );
}

#[test]
fn missing_and_extreme_limits_preserve_the_full_integer_range() {
    let mut limits = Limits::default();
    assert_eq!(limits.for_stream(Access::Remote), None);
    limits.app = Some(NonZeroU64::MAX);
    assert_eq!(limits.for_stream(Access::Remote), Some(NonZeroU64::MAX));
    limits.account_remote = Some(NonZeroU64::MIN);
    assert_eq!(limits.for_stream(Access::Remote), Some(NonZeroU64::MIN));
    assert_eq!(limits.for_stream(Access::Home), Some(NonZeroU64::MAX));
}

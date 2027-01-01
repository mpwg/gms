// SPDX-License-Identifier: AGPL-3.0-or-later

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // The libc bindings request iconv on Apple platforms. The worker
        // imports no iconv symbols. Keep its release linkage to libSystem.
        println!("cargo::rustc-link-arg-bin=gms-transcoder=-Wl,-dead_strip_dylibs");
    }
}

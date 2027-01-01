<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Géhri Media Server

Der Workspace enthält zwei getrennt baubare Rust-Programme. Beide Einstiegspunkte
sind noch leer. Es laufen weder ein Netzwerkdienst noch eine Medienverarbeitung.

| Paket | Zuständigkeit |
| --- | --- |
| [gms-server](apps/gms-server) | Einstiegspunkt des Servers |
| [gms-transcoder](apps/gms-transcoder) | Einstiegspunkt des eigenständigen Transcoders |
| [gms-types](crates/gms-types) | Gemeinsame Schnittstellentypen, derzeit `Component` mit dem Namen des Binärziels |
| [xtask](xtask) | Rust-Integrationstests für Einzelbuilds und gesperrte Auflösung |

## Bauen

Im Projektstamm wählt [rustup](https://rustup.rs/) die in
`rust-toolchain.toml` festgelegte Version samt rustfmt und Clippy aus.
Für beide Programme gilt dieselbe versionierte `Cargo.lock`.

```sh
cargo build --locked -p gms-server --bin gms-server
cargo build --locked -p gms-transcoder --bin gms-transcoder
```

Die Programme liegen standardmässig in `target/debug/`. Beide verwenden
`gms-types` als lokale Pfadabhängigkeit. Sie lassen sich unabhängig voneinander
bauen und benötigen keine externen Crates.

## Prüfen

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
cargo doc --workspace --locked --no-deps
cargo tree --workspace --locked --edges all --target all
```

`cargo test --locked -p xtask` startet die beiden Buildprüfungen separat.
Sie verwenden temporäre Verzeichnisse. Nur das isolierte Testprojekt erzeugt
für den Versionswechsel eine eigene Lockdatei.

## Nachweis für [#29](https://github.com/mpwg/gms/issues/29)

Geprüft mit Rust und Cargo 1.101.0 auf `x86_64-unknown-linux-gnu`.
Im Commit `d61e254` liess sich der erste Test bereits mit
`CARGO="$(command -v cargo)" rustc --edition 2024 --test xtask/tests/workspace.rs -o t1`
übersetzen. Beim Aufruf von `./t1` brach der Server-Build wegen des fehlenden
`Cargo.toml` mit Status 101 ab. Derselbe Test bestand nach Einrichtung des Workspace.

| Fall | Eingabe | Beobachtetes Ergebnis |
| --- | --- | --- |
| T1 | Je ein leeres Zielverzeichnis und die beiden Einzelbuilds mit `--locked` | Beide Builds endeten erfolgreich. In jedem Verzeichnis lag die erwartete Binärdatei. |
| T2 | `cargo test --workspace --locked` nach beiden Builds | Alle vier Tests bestanden. Beide Programme prüften den Namen aus `gms_types::Component` gegen Cargos `CARGO_BIN_NAME`. |
| T3 | Lokale Abhängigkeit 1.0.0 gesperrt, danach 2.0.0 bereitgestellt und exakt verlangt | Cargo verweigerte mit `--locked` das Update mit Status 101. `Cargo.lock` blieb bytegleich. Ohne Sperre gelang der Build mit 2.0.0. |

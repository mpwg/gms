# SPDX-License-Identifier: AGPL-3.0-or-later

FROM rust:1.101.0-alpine@sha256:8d4d01b8a90fa378730b35ca7a07c6dae02c95a3b4ca5e4905807206f26ae997 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock LICENSE ./
COPY apps apps
COPY crates crates
COPY xtask/Cargo.toml xtask/Cargo.toml
COPY deploy/health.rs deploy/health.rs
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --release -p gms-server -p gms-transcoder && \
    mkdir /out && cp target/release/gms-server target/release/gms-transcoder /out/ && \
    rustc --edition 2024 -D warnings -O -C strip=symbols deploy/health.rs -o /out/gms-health && \
    mkdir -m 0700 /socket && chown 10001:10001 /socket

FROM scratch AS runtime
COPY --from=build /src/LICENSE /LICENSE
COPY --from=build /out/gms-health /gms-health
COPY --from=build --chown=10001:10001 --chmod=0700 /socket /run/gms/
USER 10001:10001

FROM runtime AS server
COPY --from=build /out/gms-server /gms-server
ENTRYPOINT ["/gms-server"]

FROM runtime AS transcoder
COPY --from=build /out/gms-transcoder /gms-transcoder
ENTRYPOINT ["/gms-transcoder"]

<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Run a private test stack

Use Docker Compose with BuildKit, Git and the pinned Rust toolchain.
Begin with a new project name, an unused loopback port and synthetic media.
The [Compose model](../deploy/compose.yaml) builds both programs from the
same checkout. Use a clean checkout and keep its revision with your backups.

## First start

From the repository root, set `GMS_MEDIA` to an existing absolute directory
readable by UID 10001. Choose a new path outside the checkout for secrets.
Use a trusted, physical parent directory without symlinks. Keep this
directory separate from media, shares and build contexts.

```sh
export GMS_TAG="$(git rev-parse --short=12 HEAD)"
export GMS_PORT=18096
export GMS_MEDIA=/absolute/path/to/test-media
export GMS_SECRETS="$HOME/gms-test-secrets"

cargo run --locked -p xtask --bin deployment_secrets -- "$GMS_SECRETS"
docker compose -p gms-test -f deploy/compose.yaml config --quiet
docker compose -p gms-test -f deploy/compose.yaml build
docker compose -p gms-test -f deploy/compose.yaml up -d --wait
docker compose -p gms-test -f deploy/compose.yaml ps
```

Generate secrets once. The helper creates a private directory (0700).
Individual files are readable by the different container UIDs (0444).
Never loosen the parent permissions or copy these files into a shared
directory. Compose mounts only the named files for each service. Back
up the directory privately with the corresponding database. Regenerating
the files cannot rotate the credentials of an initialized database.

Open [server information](http://127.0.0.1:18096/System/Info/Public).
Complete [local setup](development.md#run-the-server) on that port before
granting access. The [admin console](http://127.0.0.1:18096/admin) uses
the same origin. On a headless host, forward the loopback port privately.
If using a private HTTPS proxy, set `GMS_ORIGIN` to its canonical origin
and follow the [browser requirements](development.md#browser-administration).
Library roots must use paths inside `/media`. Mounting files alone does
not populate the catalog. See [library administration](development.md#library-administration).

## Isolation and persistence

| Service | Access | Defaults |
| --- | --- | --- |
| Server | Loopback port, internal database network, read-only media and socket directory, application URL and master key | 2 CPUs, 1 GiB, 128 processes |
| Transcoder | No network or credentials, read-only media, writable private Unix socket directory | 4 CPUs, 2 GiB, 128 processes |
| PostgreSQL | Internal network, separate bootstrap and application passwords, persistent database volume | 2 CPUs, 1 GiB, 256 processes |

Both GMS images run as UID and GID 10001 with read-only root filesystems.
The shared socket directory has mode 0700. No GPU is required for Direct
Play or remuxing. The example grants no GPU access. Keep any future device
mapping on the transcoder alone. Video encoding is unavailable.

On a new PostgreSQL volume, [initialization](../deploy/initialize.sql)
creates a separate login that owns only the application database. The
database volume at `/var/lib/postgresql` holds server identity, settings,
accounts, catalog, watch history and images. HLS fragments are produced
on demand. Session end invalidates their URLs. The socket volume contains
no playback history or original files.

## Health and restart

PostgreSQL must accept TCP connections before the server starts. GMS
runs its migrations before opening the listener. The server check reads
the database-backed public identity. The independent worker check verifies
the private protocol without starting a media job. The server has no
startup dependency on the worker. If the worker is down, check the
server and database separately. An all-service `--wait` also checks the
worker.

```sh
docker compose -p gms-test -f deploy/compose.yaml exec -T server /gms-health server
docker compose -p gms-test -f deploy/compose.yaml exec -T transcoder /gms-health worker
docker compose -p gms-test -f deploy/compose.yaml stop
docker compose -p gms-test -f deploy/compose.yaml up -d --wait
```

Keep the same project name, volumes, configuration and secrets on restart.
Compare the server ID before and after restart. Removing the database
volume destroys the stored library and identity. Changing the project
name selects different volumes.

Run `cargo test --locked -p xtask --test deployment -- --ignored` with
Docker Compose installed to inspect the resolved model without starting
services. `cargo test --locked -p xtask --test deployment_health` checks
the probes with synthetic HTTP responses.

<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# HTTP scenario coverage

Use `coverage` to find which operations a single [scenario comparison](scenarios/README.md)
exercised. The command reads the JSON outputs of `inventory` and `compare` offline.
It writes one row for every supplied combination of contract version, HTTP
method and path template, including the operation ID, owning issue and
deprecation flag.

## Generate a report

Follow [Verify the baseline](README.md#verify-the-baseline) to generate
`target/inventory.json` for Jellyfin OpenAPI 12.4.0. Run the following from
the repository root to exercise the tool with the synthetic example.

```sh
cargo run --locked -p xtask --bin compare -- contracts/scenarios/reference.json contracts/scenarios/observed.json > target/comparison.json
cargo run --locked -p xtask --bin coverage -- target/inventory.json target/comparison.json > target/coverage.json
```

For server evidence, substitute sanitized recordings from the unmodified
Jellyfin release and GMS, in that order. Verify their provenance separately.
The tool trusts the declared sources and versions. A comparison that exits
with 1 still produces a report that `coverage` can read.

## Interpret the result

Only a `jellyfin` reference and a `gms` observation qualify as
`partial-scenarios`. Every Jellyfin input must match the inventory version.
The GMS version is independent. All other source pairs, including synthetic
and Jellyfin self-comparisons, produce `tool-only` evidence. Their operations
retain the `untested` status.

| Operation status | Meaning |
| --- | --- |
| `untested` | No qualifying step for this method and template. |
| `partial` | At least one qualifying step matched and none differed. Check the owning issue for missing scenarios. |
| `failed` | A qualifying step differed, including a missing observation. A matching repeat cannot hide a difference. |

`matchedSteps` and `failedSteps` count comparisons even in tool-only runs.
The summary counts distinct operations by status. Its `failedSteps` also
includes supplementary calls. The separate `supplementary` totals cover
WebSocket, streaming and HLS steps, plus redacted or out-of-scope HTTP
steps under `unmappedHttp`. These counts include unexpected calls.

The public [operation mapping](jellyfin.tsv) limits which templates and
operation IDs can be printed. A focused inventory may contain a subset of
that mapping. Use the complete inventory to measure all gaps. Update the
mapping and rebuild the tool when moving to another contract. The report
omits file names, comparison difference text and inventory change details.

Exit code 0 means the supplied steps matched, 1 indicates differences and
2 indicates invalid arguments, inconsistent input or an I/O error. Invalid
input produces a short diagnostic on stderr.

## Reproduce the checks

```sh
cargo test --locked -p xtask --test coverage
cargo test --locked -p xtask --test coverage -- --ignored
```

The [CLI tests](../xtask/tests/coverage.rs) cover
[#2 T2](https://github.com/mpwg/gms/issues/2) with two methods on
`/Items/{itemId}/PlaybackInfo`. A simulated matching GET produced one
`partial` row and left POST `untested`. Adding a mismatched GET changed
only GET to `failed`. With the full 12.4.0 inventory and the synthetic
1.0.0 example, five distinct operations had matching steps and all 364
remained `untested`. Both checks ran locally with Rust 1.101.0.

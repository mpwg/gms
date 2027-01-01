<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Comparing recorded scenarios

Run the offline comparison from the workspace root.

```sh
cargo run -p xtask --locked --bin compare -- contracts/scenarios/reference.json contracts/scenarios/observed.json
cargo test -p xtask --locked --test compare
```

[reference.json](reference.json) and [observed.json](observed.json) are two
hand-written, **synthetic** traces, version 1.0.0. They exercise the comparison
tool. Neither file records a live service or establishes server compatibility.
The HTTP templates come from [the Jellyfin 12.4.0 inventory](../jellyfin.tsv).
The stream and playlist paths under `/fixture/` are examples.

## Reproducing the example

Start each run with one movie (`Amber`), one series (`Blue`) and two accounts.
Give `All` access to both libraries and `Movies` access to the movie library.
Both accounts start with no favorites. Set the movie position for `All` to
20,000,000 ticks. Use this sequence for the two projections.

1. Log in as `All`, read the current profile, then list both titles in name order.
2. Read the movie detail. Mark the movie as a favorite. Read the movie again
   and put the returned ID and favorite flag in step 5's `state`.
3. Log in as `Movies`. The list contains only the movie, still unmarked for
   this account. The synthetic direct series request returns 403.
4. Record a WebSocket handshake with one message, a four-byte range response
   and an HLS playlist in separate steps. These cases compare the supplied
   projections only. The tool opens no sockets and decodes no media.

The example deliberately reuses `a` and `b` in the `user` and `item`
namespaces. Their mappings must remain independent. Only the creation time
varies in addition to the identifiers and header capitalization.

## Trace format

Each UTF-8 JSON object has `source` (`synthetic`, `jellyfin` or `gms`),
`version` (two to four dot-separated numeric components, at most five digits
each) and a nonempty `steps` array. Use the actual release version when
recording a server. Source and version identify the inputs and can differ.
The tool rejects duplicate object keys and unknown trace or step fields.

| Step field | Meaning |
| --- | --- |
| `name` | Unique, nonempty action label. Both runs must use the same labels in order. |
| `transport` | `http`, `websocket`, `streaming` or `hls`. Use `http` for operations in the contract and the others for supplementary calls. |
| `method`, `path` | Uppercase HTTP method and path template, including for a WebSocket handshake. Omit hosts, actual IDs, query strings and credentials. |
| `status` | Response or handshake status, 100 through 599. |
| `headers` | Object of selected response headers with string values. Names are case insensitive. Values and membership must match exactly. Use `{}` when none apply. |
| `body` | Sanitized JSON projection of the response, or `null` for an empty response. Preserve array order. Distinguish missing fields from JSON nulls. |
| `state` | Result of an independent follow-up read, or `{}` when there is no state to check. |
| `ids` | Optional map from JSON Pointer to ID namespace, e.g. `{"/body/Items/0/Id":"item"}`. Each nonempty string maps to exactly one ID in the other run and vice versa, across all steps. |
| `times` | Optional array of JSON Pointers to variable UTC timestamps, e.g. `["/body/DateCreated"]`. Both values must be valid `YYYY-MM-DDTHH:MM:SS` strings with optional fractional seconds and a `Z` or `+00:00` suffix. |

Declare comparison rules on the reference. The observed trace can omit them
or repeat them unchanged. Pointers select individual strings under `/body/`
or `/state/`, with zero-based array indices and `~0` and `~1` for literal
tilde and slash. A field cannot use both rules. All other fields, including
playback positions, are compared without normalization.

## Reporting and privacy

Sanitize before writing either trace. Remove tokens, passwords, private
metadata, signed URLs and local paths. Keep only the relevant headers and
response fields. Record the release, inputs and follow-up read alongside any
real observation. A missing check in both projections cannot be detected.

The JSON report on stdout identifies steps by one-based index. It includes the
method, transport, both status codes, `passed` or `failed` and the differing
fields. Only known HTTP templates and fixed example paths appear verbatim.
Other paths are `null`, unrecognized keys are `*` and step names, raw values
and file names are omitted. No attachments are generated. Summary counts
refer to the reference, counting repeated HTTP steps individually and
distinct method/template pairs once under `operations`.

The command exits with 0 for a match, 1 for differences or 2 for invalid
inputs and I/O errors. Input errors produce a short diagnostic on stderr
without copying parser messages.

## Local evidence

The [CLI tests](../../xtask/tests/compare.rs) ran with Rust and Cargo 1.101.0
on `aarch64-apple-darwin`. With an empty binary entry point, the first two
checks returned 0 for the swapped title and changed status instead of 1.
After implementation, both example files compared successfully across 11
steps, with eight HTTP steps covering five distinct operations.

| Case and source | Synthetic input and expected behavior | Observed tool result |
| --- | --- | --- |
| [#33 T1](https://github.com/mpwg/gms/issues/33) | Two new IDs must pass until the detail uses the series ID for the movie. | Consistent run exited 0. Swapped detail exited 1. An alias in the list also failed. |
| [#33 T2](https://github.com/mpwg/gms/issues/33) | Keep the successful write and change only the subsequent favorite flag. | Exit 1, step 5 reported `/state/UserData/IsFavorite`. |
| [#33 T3](https://github.com/mpwg/gms/issues/33) | Vary creation time, then reset playback position to zero. | Time alone passed. The second run reported `/body/UserData/PlaybackPositionTicks`. |
| [#2 T1](https://github.com/mpwg/gms/issues/2) | Vary login and profile IDs consistently, then deny the profile request. | New IDs passed. Step 2 identified `GET /Users/Me`, expected 200, observed 401. |
| [#2 T3](https://github.com/mpwg/gms/issues/2) | Include marker strings in credentials, labels, keys, paths and parser errors. | Status mismatch remained visible. Neither output stream included a marker. |
| [#32 T3](https://github.com/mpwg/gms/issues/32) | GET and POST share one template, with one additional call per other transport. | Two HTTP operations, one HTTP path, one WebSocket, one streaming call and one HLS playlist. Each transport detected a changed body. |

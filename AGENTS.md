<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Géhri Media Server

## Repository conventions

- **Write in English** in code, comments, diagnostics, documentation, tests, configuration, commit messages and new GitHub issues. Preserve translations, protocol literals and test inputs where the language matters. Reply to the user in their language.
- **Keep README.md short and current.** Update it with changes to actual capabilities, prerequisites or commands. Describe what runs today. Link to focused documentation for setup, troubleshooting and design. Keep progress reports, test transcripts, implementation history and issue checklists out of the README.
- Work on `main` until the user changes this instruction. Commit each verified step with its GitHub issue number. Push regularly to `origin/main` and verify the remote revision. Preserve other contributors' changes, integrate upstream work without rewriting history, and rerun checks after resolving conflicts.
- **Include Codex as a co-author in every commit it creates.** Add a blank line followed by the trailer `Co-authored-by: Codex <noreply@openai.com>`. Preserve the configured author and any other co-authors. Check the trailer before pushing.
- Publishing code does not authorize a production cutover. Use isolated test instances for migration, recovery and release rehearsals.

## Scope and compatibility

- Build a cleanroom media server for movies and TV series. Use public specifications and observations from unmodified applications with controlled test data. Do not copy implementation code. Record the source, version and expected behaviour of each compatibility test.
- Target the latest stable Jellyfin API. Add older calls only for demonstrated client needs. Test unmodified Infuse, Plezy, Sonarr, Radarr, Seerr and Bazarr.
- Run the server, transcoder and PostgreSQL in separate Docker containers. The web interface is for administration only. Treat media and Plex import sources as read-only.
- This is a public repository. Use synthetic examples. Exclude private infrastructure, personal data, secrets, database copies and raw logs from commits, issues and test fixtures.

## Implementation

- Keep `apps/gms-server` and `apps/gms-transcoder` independently buildable. Neither depends on the other or on test tools. Put shared interface types in `crates/gms-types` and project checks in `xtask`. Use the shared `Cargo.lock` and build both programs with `--locked`.
- Use Rust for the server, media pipeline, tools, automation, application logic and tests. Render the administration interface in Rust with HTML forms and CSS. Enforce permissions in Rust. Use declarative formats such as SQL, TOML and YAML where appropriate.
- No handwritten JavaScript, including inline code, configuration, scripts and tests. Restrict TypeScript to necessary browser interactions and justify each use in the issue or review. Use Bun and the latest stable TypeScript. Type-check separately from bundling and treat generated browser code as build output.
- Implement media processing in Rust, including inspection, thumbnails, remux, transcoding, segmentation and fixture generation. Never invoke FFmpeg or ffprobe or use libav, wrappers or hidden fallbacks.
- The unmodified Jellyfin reference container may use its own bundled tools internally. Keep this isolated service out of GMS builds, deployments, test media generation and Rust processing. Allow only synthetic read-only media and keep raw observations and credentials private.
- Prefer pure Rust throughout the dependency tree. Review active features, transitive packages, build scripts, native links, actual code paths and shipped images. A Rust wrapper around a native codec does not qualify.
- Evaluate Rust libraries or implement missing features from public specifications. Preserve the original file for Direct Play. Verify detection, passthrough, decoding and encoding independently for each profile.
- Isolate infrastructure and OS or GPU driver interfaces. Explain each unavoidable native dependency and record the capabilities actually verified. Report unsupported profiles explicitly.

## Licensing

- Use `AGPL-3.0-or-later` in project manifests. Start every maintained, commentable file with `SPDX-License-Identifier: AGPL-3.0-or-later` in the appropriate comment syntax. This includes tests, migrations, docs and configuration. Keep a required shebang or Dockerfile parser directive first.
- Use `//` for Rust and TypeScript, `--` for SQL and an HTML comment for Markdown. Do not create `.license` sidecars. Keep exceptions for formats without comments, binaries, generated files, lockfiles and unmodified licence texts in the licence checker. Preserve third-party notices.
- Check licences of shipped dependencies, media modules and drivers before release. Make the corresponding source and build instructions accessible to network users of the deployed version.

## Workflow

Use the relevant installed skills before each task. Follow these rules even if a skill is unavailable.

- Use `rust-skills-map` to select the relevant Rust skill, including `type-driven-design` for identities and states, `rust-serde` for wire formats, `async-rust` for async flows, `rust-testing` for test design and `rust-code-review` before integration.
- Follow `test-driven-development` for features, behaviour changes and bug fixes. Read its `writing-good-tests.md` before test changes when available. Identify the regression first. Run a small observable test and confirm it fails for the missing behaviour before writing minimal production code. A broken harness is not evidence.
- Run the focused test and the full suite. Refactor only on green, then rerun the checks. Protect existing behaviour before refactoring. Use reproducible data and independent expected results. Distinguish local tests from live service, device and hardware tests. Name versions, failures, skipped checks and remaining limitations.
- Apply `delegate-work-efficiently` to planning, research, analysis and documentation. Verify independent findings against original sources. Apply `delegate-coding-efficiently` to implementation, technical tests and debugging.
- Delegate only when useful. Only the lead agent assigns work. Start subagents with `fork_turns="none"` and handle work locally if isolation is unavailable. Agree on interfaces first, split ownership by behaviour and files, and serialize changes to shared files, migrations and lockfiles.
- Include the goal, acceptance criteria, ownership, boundaries, inputs and checks in each delegation. Include the exact delegation notice from the active skill. Each agent reports to the lead and may propose further work with a rationale. Only the lead may assign it. The lead verifies evidence, uncertainty and integration and coordinates publication. Delegation never expands permissions.
- Use the latest stable dependencies. Check relevant ecosystems including Rust, Bun, TypeScript, build and test tools, runtime components and base images before changes. Include major releases, adapt APIs and migrations, update lockfiles and report any older version with its target and concrete blocker.
- Run the relevant builds, formatting, lint, type, licence and full test checks after upgrades and before completion. Use the commands in [the development guide](docs/development.md). Report missing prerequisites.

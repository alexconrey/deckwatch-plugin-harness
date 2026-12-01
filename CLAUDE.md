# Claude assistant instructions: deckwatch-plugin-harness

This crate is deckwatch's plugin runtime as a library: the code deckwatch (alexconrey/deckwatch) uses to load and call plugins, extracted so plugins' tests can run them exactly as deckwatch does, and so deckwatch can run them with this same code. Its value is fidelity. A behaviour that differs from deckwatch's makes plugin tests pass for plugins that fail in deckwatch, or the reverse. Treat changes like changes to deckwatch itself.

Related repositories: alexconrey/deckwatch (the host; read it from a local clone with `git show <tag>:<path>`, never edit that checkout), alexconrey/deckwatch-plugin-sdk (the wire types the harness parses with), alexconrey/deckwatch-plugin-example (the reference plugin CI tests).

## What's here

| Path | What | Ported from (deckwatch v0.7.0) |
|---|---|---|
| `src/runtime.rs` | Manifest, `now` host function, invoke, failure classification, output parsing, `call_export`, `run_*`, `version_gte`, `load`. `Host` and `Environment` replace what deckwatch read from its process | `src/plugins.rs` |
| `src/events.rs` | Event normalization: sanitizing, `SecretScrubber`, codes, legacy copies, order and cap, `Health`, `trace_id_of` | `src/plugin_events.rs` |
| `src/text.rs` | URL redaction, control-byte stripping, percent-encoding | `src/redact.rs`, `src/log_sanitize.rs`, `src/plugin_events.rs` |
| `src/fixture.rs` | WebAssembly-text fixture plugins | `src/plugin_fixture.rs` |
| `src/testing.rs` | `build_plugin`, `Harness`, `TestPlugin`, `TestEnvironment`: the plugin-author API | (harness only) |
| `tests/funnel.rs` | deckwatch's call-path tests on the WAT fixtures | `src/plugins_funnel_tests.rs` |
| `tests/plugin.rs` | A real plugin, `fixture/`, built with `build_plugin` | (harness only) |
| `tests/example_plugin.rs` | alexconrey/deckwatch-plugin-example, from a checkout (`DECKWATCH_PLUGIN_EXAMPLE_DIR`); ignored unless asked for | (harness only) |
| `fixture/` | The Rust fixture plugin: its own workspace and `Cargo.lock`, wasm32 only | |

Dependencies: the SDK, `extism`, `serde`, `serde_json`, `serde_path_to_error`. No dev-dependencies. Both `Cargo.lock` files are committed and CI uses `--locked`.

## Rules

1. **Behaviour follows a deckwatch release.** `runtime::DECKWATCH_VERSION` names it (now 0.7.0). Change behaviour only to follow deckwatch: cite the deckwatch release or commit, port its tests to `tests/funnel.rs`, update `DECKWATCH_VERSION` and the README's "What deckwatch does with a plugin", and keep the module docs' "Extracted from" notes true. Don't fix a deckwatch quirk here, such as `version_gte` reading `0.7.0-rc.1` as `0.7.1`: document it, and file a deckwatch issue.
2. **Dependencies in lockstep with deckwatch.** Every package in `Cargo.lock` except the harness and the SDK has the version deckwatch's `Cargo.lock` has (at v0.7.0: extism 1.41.0, wasmtime 49.0.7, cranelift 0.136.7, ureq 3.5.2, serde_path_to_error 0.1.20). After any dependency change, compare with `git show <tag>:Cargo.lock` in deckwatch, and pin each difference with `cargo update -p <crate>@<version> --precise <deckwatch's version>`: a fresh resolution in 2026-12 picked newer patch releases of 11 shared crates, `regalloc2` (cranelift's register allocator) among them. `extism` is `~1.41` in `Cargo.toml`. Dependabot opens only security updates for `/`; a security update may move a crate ahead of deckwatch, which then gets the same alert. `rust-toolchain.toml` matches deckwatch's Rust version.
3. **The SDK tag is one whose types match deckwatch's copies,** serde attributes included (the SDK's CLAUDE.md rule 15). In 2026-11, SDK v0.10.0 required `KubernetesObjectRef`'s fields and `McpTuningField.description`, which deckwatch defaults; `tests/funnel.rs` caught it before the harness's first release, and v0.1.0 shipped on SDK v0.10.1, which fixes it. v0.10.2 adds fields deckwatch v0.7.0 doesn't have (`PluginMetadata.skills`, `ResourceProvisionResult.wants_service_accounts`). deckwatch ignores them, and the harness only keeps them in the parsed values. deckwatch `main` uses the SDK's types itself since deckwatch#434.
4. **This is a public repository.** No company names, cluster or environment names, local paths, account ids or other internal data in anything committed or posted: code, docs, commit messages, issues, PRs, comments. Commit with the GitHub noreply address (`git config user.email`).
5. **Documentation is pedantic, and changes in the same PR as the code.** The README is the plugin author's reference: its API tables mirror `src/testing.rs` and `CallOutcome`, and its behaviour section quotes the exact messages. Its Rust examples are compiled as doctests (`ReadmeDoctests` in `src/lib.rs`), so keep them complete. Check a claim before writing it: the first draft said a no-op `build_plugin` takes about a second (it takes 0.07 s) and quoted a serde error with a line and column (errors from a `Value` have none).
6. **Never merge with red or missing CI**, and never with a test newly ignored without a reason in its `#[ignore = "…"]`.

## Commands

| Command | What |
|---|---|
| `cargo test` | Unit tests, README doctests, `tests/funnel.rs`, `tests/plugin.rs` (builds `fixture/` for wasm32) |
| `DECKWATCH_PLUGIN_EXAMPLE_DIR=<checkout> cargo test --test example_plugin -- --include-ignored` | The example plugin |
| `cargo clippy --all-targets -- -D warnings` | Lint |
| `cargo clippy --manifest-path fixture/Cargo.toml --target wasm32-unknown-unknown -- -D warnings` | Lint the fixture |
| `cargo fmt --check`, `cargo fmt --check --manifest-path fixture/Cargo.toml` | Formatting |
| `RUSTDOCFLAGS=-D warnings cargo doc --no-deps` | Docs |
| `cargo deny check`, `cargo deny --manifest-path fixture/Cargo.toml check` | Advisories, bans, licenses, sources (`deny.toml`) |

Pipe checks through `set -o pipefail` when you filter their output, or a failure looks like a pass.

## CI

`.github/workflows/ci.yml`, on pull requests, pushes to `main`, weekly, and from the release workflow: **Check** (fmt, clippy for the harness and the wasm32 fixture, test, doc), **Example plugin** (deckwatch-plugin-example at `EXAMPLE_REF`, bumped by hand), **cargo-deny**, **MSRV** (`cargo check` on `rust-version`, 1.96, wasmtime's), and **Semver** (`cargo semver-checks` against the newest `v*` tag; a notice until the first). Actions are pinned by commit SHA. Dependabot (`.github/dependabot.yml`) opens security updates for `/` (rule 2), routine updates for `/fixture` (not the SDK; rule 3), and action updates.

## Releasing

As in the SDK. `.github/workflows/release.yml` runs when a `v*` tag is pushed: `.github/scripts/release-notes.sh` checks that the tag is `v<version>`, matches `Cargo.toml`, and has a dated `## [<version>] - YYYY-MM-DD` CHANGELOG section with content; then the whole CI runs on the tagged commit; then it creates the GitHub Release from that section.

1. **Release PR:** set `Cargo.toml` (and `Cargo.lock`) to the version, and date the CHANGELOG heading.
2. After merge, **the maintainer tags `vX.Y.Z`** on `main` and pushes the tag.
3. Tell plugins that use the harness to move to the new tag.

Semver within 0.x: a minor bump for anything breaking (a removed or changed public item, a raised MSRV, behaviour that follows a new deckwatch release in a way that changes results); a patch bump for fixes and additions.

## Git workflow and safety

- Never push or commit directly to `main`. Feature branch, PR; the maintainer merges.
- No `Co-Authored-By` or AI attribution in commits or PRs.
- No force-pushes, tags or releases without the maintainer's explicit instruction.
- Work in a `git worktree` under `/tmp`. Never `git stash`: the stash is shared across sessions.
- Problems in deckwatch itself become deckwatch issues (generic wording, rule 4), not changes here.

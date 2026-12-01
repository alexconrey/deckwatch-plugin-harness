# Changelog

All notable changes to this crate. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate follows semantic versioning within 0.x: a minor bump (0.1 → 0.2) may break callers, and a patch bump doesn't. Each section corresponds to a git tag; pin the crate by tag.

"Behaviour" means what the harness does with a plugin, which follows a deckwatch release; each section names the release.

## [0.1.0] - Unreleased

The first release: deckwatch v0.7.0's plugin runtime as a library, and a harness for testing plugins with it. Built on extism 1.41.0 (wasmtime 49.0.7), as deckwatch v0.7.0 is, and deckwatch-plugin-sdk v0.10.0.

### Added

- `runtime`: deckwatch v0.7.0's call path from `src/plugins.rs`. `build_manifest` (static config, `CURRENT_TIMESTAMP`, inherited variables and files, deckwatch's refused secrets, `allowed_hosts`, the call time limit), the `now` host function, `invoke`, `classify_call_error`, `parse_output`, `call_export`, `run_metadata`, `run_apply` (deckwatch's `run_plugin`), `run_provision`, `run_deprovision`, `version_gte` and `load`. What deckwatch reads from its process comes from a `Host`: its version, an `Environment` (variables, files, clock), the call timeout, a decryption function for stored secrets, and the traceparent.
- `events`: deckwatch v0.7.0's `src/plugin_events.rs` normalization: sanitizing, secret masking (`SecretScrubber`), code namespacing, dropping the SDK helpers' legacy copies, ordering, the cap of 20, `Health`, and `trace_id_of`.
- `text`: deckwatch v0.7.0's URL redaction (`src/redact.rs`) and control-byte stripping (`src/log_sanitize.rs`).
- `fixture`: deckwatch v0.7.0's WebAssembly-text fixture plugins (`src/plugin_fixture.rs`), with `FixturePlugin::spec` in place of `loaded`.
- `testing`: `build_plugin` (the release wasm32 build plugins ship), `Harness` (a plugin's settings and its host), `TestPlugin` (calls, which panic for a plugin deckwatch refused), and `TestEnvironment` (variables, files and a clock, changeable between calls).
- A re-export of deckwatch-plugin-sdk v0.10.0, for plugins on another SDK tag to build test inputs with.

### Known differences from deckwatch v0.7.0

- SDK v0.10.0 requires `KubernetesObjectRef`'s three fields and `McpTuningField.description`, which deckwatch defaults. So the harness ignores an event whose `object` leaves one out, as malformed, and can't read metadata with a tuning field without `description`. deckwatch-plugin-sdk v0.10.1 fixes both; `tests/funnel.rs` has an ignored test for each until the harness moves to it.

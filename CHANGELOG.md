# Changelog

All notable changes to this crate. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate follows semantic versioning within 0.x: a minor bump (0.1 → 0.2) may break callers, and a patch bump doesn't. Each section corresponds to a git tag; pin the crate by tag.

"Behaviour" means what the harness does with a plugin, which follows a deckwatch release; each section names the release.

## [0.1.1] - 2026-12-01

Moves to deckwatch-plugin-sdk v0.10.2. Behaviour is still deckwatch v0.7.0's.

### Changed

- deckwatch-plugin-sdk v0.10.2, re-exported. A loaded plugin's metadata keeps its `skills` (Agent Skills), and provision results keep `wants_service_accounts`, so tests can check them, for skills with `validate_skills()`. deckwatch v0.7.0 ignores both fields: it serves no skills, and it creates no ServiceAccounts from `provision()`.

### Tests

- The fixture plugin returns a skill, a WebAssembly-text fixture returns skills JSON, and CI checks deckwatch-plugin-example v0.2.0's skill.

## [0.1.0] - 2026-12-01

The first release: deckwatch v0.7.0's plugin runtime as a library, and a harness for testing plugins with it. Built on extism 1.41.0 (wasmtime 49.0.7), as deckwatch v0.7.0 is, and deckwatch-plugin-sdk v0.10.1, the first SDK release whose types read plugin output exactly as deckwatch's own copies do.

### Added

- `runtime`: deckwatch v0.7.0's call path from `src/plugins.rs`. `build_manifest` (static config, `CURRENT_TIMESTAMP`, inherited variables and files, deckwatch's refused secrets, `allowed_hosts`, the call time limit), the `now` host function, `invoke`, `classify_call_error`, `parse_output`, `call_export`, `run_metadata`, `run_apply` (deckwatch's `run_plugin`), `run_provision`, `run_deprovision`, `version_gte` and `load`. What deckwatch reads from its process comes from a `Host`: its version, an `Environment` (variables, files, clock), the call timeout, a decryption function for stored secrets, and the traceparent.
- `events`: deckwatch v0.7.0's `src/plugin_events.rs` normalization: sanitizing, secret masking (`SecretScrubber`), code namespacing, dropping the SDK helpers' legacy copies, ordering, the cap of 20, `Health`, and `trace_id_of`.
- `text`: deckwatch v0.7.0's URL redaction (`src/redact.rs`) and control-byte stripping (`src/log_sanitize.rs`).
- `fixture`: deckwatch v0.7.0's WebAssembly-text fixture plugins (`src/plugin_fixture.rs`), with `FixturePlugin::spec` in place of `loaded`.
- `testing`: `build_plugin` (the release wasm32 build plugins ship), `Harness` (a plugin's settings and its host), `TestPlugin` (calls, which panic for a plugin deckwatch refused), and `TestEnvironment` (variables, files and a clock, changeable between calls).
- A re-export of deckwatch-plugin-sdk v0.10.1, for plugins on another SDK tag to build test inputs with.

[0.1.1]: https://github.com/alexconrey/deckwatch-plugin-harness/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/alexconrey/deckwatch-plugin-harness/releases/tag/v0.1.0

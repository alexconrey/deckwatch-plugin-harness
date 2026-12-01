# deckwatch-plugin-harness

deckwatch's plugin runtime as a library. deckwatch runs plugins: WebAssembly modules built against [deckwatch-plugin-sdk](https://github.com/alexconrey/deckwatch-plugin-sdk) and called through [extism](https://extism.org). This crate is the code that runs them, extracted from deckwatch v0.7.0, so that:

- **a plugin's tests** run the plugin the way deckwatch will: the same extism and wasmtime versions, the same config and environment handling, the same sandbox, the same failure codes, and the same events, sanitized, masked, de-duplicated and capped as deckwatch reports them;
- **deckwatch** can run plugins with this same code instead of its own copy.

It doesn't mock deckwatch: [`src/runtime.rs`](src/runtime.rs), [`src/events.rs`](src/events.rs), [`src/text.rs`](src/text.rs) and [`src/fixture.rs`](src/fixture.rs) are deckwatch v0.7.0's `src/plugins.rs` call path, `src/plugin_events.rs`, `src/redact.rs` and `src/log_sanitize.rs`, and `src/plugin_fixture.rs`, with what deckwatch read from its process (environment, files, clock, version, encryption key, tracing span) passed in instead. [What it leaves out](#what-the-harness-leaves-out) is the rest of deckwatch: fetching, Kubernetes, status and telemetry.

**Status:** 0.1.0, unreleased. Pin it by tag once released; it isn't on crates.io.

## Contents

- [Testing a plugin](#testing-a-plugin)
- [API](#api)
- [What deckwatch does with a plugin](#what-deckwatch-does-with-a-plugin)
- [What the harness leaves out](#what-the-harness-leaves-out)
- [Known differences from deckwatch v0.7.0](#known-differences-from-deckwatch-v070)
- [Using it from a host](#using-it-from-a-host)
- [Development](#development)
- [License](#license)

## Testing a plugin

### Add the dependency

```toml
[dev-dependencies]
deckwatch-plugin-harness = { git = "https://github.com/alexconrey/deckwatch-plugin-harness", tag = "v0.1.0" }
```

- **Only as a dev-dependency.** The harness embeds wasmtime, so it adds about 300 crates to your `Cargo.lock` and to test build times. None of it reaches your plugin's `.wasm`.
- **Tests run on the host**, not in wasm32. If your `.cargo/config.toml` makes `wasm32-unknown-unknown` the default target, as plugins usually do, run `cargo test --target <your host triple>`; `cargo test` alone fails to build the harness.
- **Rust 1.96 or newer**, the harness's `rust-version` (wasmtime's).
- **The SDK:** the harness reads plugin output with deckwatch-plugin-sdk v0.10.0 and re-exports it as `deckwatch_plugin_harness::deckwatch_plugin_sdk`. If your plugin pins the same tag, its `deckwatch_plugin_sdk` is the same crate. If it pins another, build test inputs from the re-export: your own copy is a different crate to Rust, and passing its `PluginContext` to the harness doesn't compile.

### Write a test

This builds the plugin the way it ships, loads it as deckwatch would, and calls `apply()`:

```rust,no_run
use std::path::PathBuf;
use std::sync::OnceLock;

use deckwatch_plugin_harness::events::Health;
use deckwatch_plugin_harness::testing::{build_plugin, Harness};
use deckwatch_plugin_sdk::PluginContext;

/// The plugin's .wasm, built once per test binary.
fn wasm() -> &'static PathBuf {
    static WASM: OnceLock<PathBuf> = OnceLock::new();
    WASM.get_or_init(|| build_plugin(env!("CARGO_MANIFEST_DIR")).unwrap_or_else(|e| panic!("{e}")))
}

#[test]
fn apply_injects_the_greeting() {
    let plugin = Harness::from_file("example", wasm())
        .unwrap()
        .config("GREETING", "Hi")
        .load();
    assert!(!plugin.load_outcome().refused);

    let ctx = PluginContext {
        namespace: "shop".into(),
        deployment_name: "web".into(),
        ..Default::default()
    };
    let outcome = plugin.apply(&ctx);
    let result = outcome
        .result
        .as_ref()
        .unwrap_or_else(|| panic!("{}", outcome.failure_summary()));
    assert!(result.env_vars.iter().any(|e| e.name == "EXAMPLE_GREETING" && e.value == "Hi"));
    assert_eq!(outcome.health(), Health::Healthy);
}
```

[deckwatch-plugin-example](https://github.com/alexconrey/deckwatch-plugin-example) is tested this way in this repository's CI ([`tests/example_plugin.rs`](tests/example_plugin.rs)), including its webhook: a local HTTP server, an `allowed_hosts` entry, a secret token, a traceparent and a stopped clock.

### Building the plugin

`build_plugin(manifest_dir)` runs `cargo build --locked --release --target wasm32-unknown-unknown --message-format=json-render-diagnostics --manifest-path <manifest_dir>/Cargo.toml`, the release build plugins ship, and returns the path of the `.wasm` it produced. Details:

- **It runs in `manifest_dir`**, so the plugin's `rust-toolchain.toml` and `.cargo/config.toml` apply, and it uses the cargo that runs the tests (`$CARGO`, or `cargo` if unset).
- **It inherits the test's environment**, `RUSTFLAGS` and `CARGO_TARGET_DIR` included.
- **The target directory is the plugin's usual one**, so the result is the file `cargo build --release --target wasm32-unknown-unknown` writes, and a build you already ran is reused. A plugin's own tests can build the plugin this way, in the same target directory, while `cargo test` runs.
- **`--locked`:** a stale `Cargo.lock` fails the build, as it fails a release build. `cargo test` without `--locked` updates the lock file first, so this only bites when you pass `--locked` to `cargo test` too.
- **Which file:** the `.wasm` of the `cdylib` target of the package at `manifest_dir`. If that package has none, a single `cdylib` elsewhere in the build is used; otherwise it's an error. A crate without `crate-type = ["cdylib"]` produces no `.wasm`.
- **Errors** are `std::io::Error`s. A failed build's error holds cargo's output (warnings and errors); a successful build is silent.
- **Build once per test binary** (the `OnceLock` above): each call runs cargo again, and concurrent tests would queue on cargo's build lock.

A `.wasm` you built some other way works too: `Harness::from_file(name, path)`, or `Harness::new(name, bytes)`.

## API

Rustdoc has the full API (`cargo doc --open`). The parts a plugin's tests use:

### `Harness`: configure and load

A plugin as an operator would configure it in deckwatch, and the host it runs on. The configuration methods take and return the `Harness`.

| Method | deckwatch equivalent | Default |
|---|---|---|
| `Harness::new(name, wasm)` | A plugin entry called `name`; `wasm` is a `.wasm` binary or WebAssembly text | No settings |
| `Harness::from_file(name, path)` | The same, reading `path` | |
| `.config(key, value)` | A value in the plugin's `config`, as saved through the settings form | None |
| `.allowed_host(host)` | An `allowed_hosts` entry | None: no HTTP |
| `.inherit_env(key)` | An `inherit_env_keys` entry; set the variable with `.env_var` | None |
| `.inherit_env_file(config_key, env_var)` | An `inherit_env_file_keys` entry; set the variable with `.env_var` and the file with `.file` | None |
| `.env_var(key, value)` | A variable in deckwatch's environment | Empty environment |
| `.file(path, contents)` | A file on deckwatch's file system | No files |
| `.clock(unix_secs)` | deckwatch's clock, stopped | The system clock |
| `.call_timeout(duration)` | A time limit for each call | None, as in deckwatch v0.7.0 |
| `.deckwatch_version(version)` | The deckwatch release, for `min_deckwatch_version` | `0.7.0` |
| `.traceparent(traceparent)` | deckwatch exporting traces: sent as each request's `trace_context` if valid | None: trace export off |
| `.decrypt(fn)` | deckwatch's `DECKWATCH_ENCRYPTION_KEY`, to mask decrypted secrets too | None |
| `.environment()` | The `TestEnvironment` the calls read | |
| `.load()` | Loading the plugin; returns a `TestPlugin` | |

The environment is never the test process's: a variable or file the plugin inherits exists only if the test set it.

### `TestPlugin`: call

| Method | Returns |
|---|---|
| `.load_outcome()` | `&LoadOutcome`: what loading reported |
| `.metadata()` | The `PluginMetadata` the plugin runs with |
| `.apply(&PluginContext)` | `CallOutcome<PluginResult>` |
| `.provision(&ResourceProvisionRequest)` | `CallOutcome<ResourceProvisionResult>` |
| `.deprovision(&ResourceDeprovisionRequest)` | `CallOutcome<ResourceDeprovisionResult>`; succeeds with an empty result if the plugin has no `deprovision` export |
| `.call_raw::<T>(export, input)` | `CallOutcome<T>` for an export called with `input` as the request JSON, exactly as given; for requests the SDK types can't express |
| `.environment()` | The `TestEnvironment`; changes apply to the next call |
| `.spec()`, `.host()` | The plugin's configuration, and the host settings |

Every call is a fresh instance of the module, as in deckwatch. **Calling an export of a plugin deckwatch refused to load panics** (`deckwatch refused to load `<name>`, so it would never call it: …`): check `load_outcome().refused` to test a refusal.

### `CallOutcome<T>`

| Field or method | Meaning |
|---|---|
| `result` | `Option<T>`: `None` when the call failed, and `events` then says why. The result's own `events` field is always empty: they move to `events` |
| `events` | `Vec<PluginEvent>`: what deckwatch reports for the call ([output and events](#output-and-events)) |
| `dropped` | How many events the cap of 20 dropped |
| `trace_id` | The trace id of the traceparent, if one was valid |
| `plugin`, `export` | The configured name, and which export ran |
| `scrubber` | The call's secret masking, for text you add yourself |
| `health()` | `Failing` if the call failed or reported an error, `Degraded` if it reported a warning, else `Healthy`: the plugin's status in deckwatch |
| `failure_summary()` | `"<code>: <message>"` of the first error event, or of the first event, or `<export>() failed` when there are none: what deckwatch puts in an error reply |
| `event(code)` | The first event with that code |
| `codes()` | The events' codes, in order |

### `LoadOutcome`

| Field or method | Meaning |
|---|---|
| `metadata` | The metadata the plugin runs with ([loading](#loading)) |
| `events` | The `metadata()` call's events, then a refusal, if any |
| `refused` | deckwatch doesn't load the plugin: it needs a newer deckwatch |
| `health()` | `Failing` if refused, otherwise the worst event's |

### `TestEnvironment`

Environment variables, files and a clock, shared by every clone: change them between calls through `Harness::environment()` or `TestPlugin::environment()`. It starts empty, with the system clock.

| Method | Effect |
|---|---|
| `set_var(key, value)`, `remove_var(key)` | Set or unset a variable |
| `set_file(path, contents)`, `remove_file(path)` | Create, replace or delete a file. Reading a missing file fails, as an unreadable file does in deckwatch |
| `set_clock(unix_secs)` | Stop the clock there |
| `advance_clock(secs)` | Move it forward, stopping the system clock first |
| `use_system_clock()` | Go back to the system clock |

## What deckwatch does with a plugin

This is deckwatch v0.7.0's behaviour, which the harness reproduces. The SDK's README covers the rest of the host: what deckwatch does with each result field.

### Loading

1. deckwatch calls `metadata()` with an empty input and the static `config` only: no `CURRENT_TIMESTAMP`, no inherited variables or files.
2. A plugin without a `metadata` export gets the default metadata. One whose `metadata()` fails, or returns output deckwatch can't read, also gets the defaults, and the failure is reported; the plugin still loads.
3. An empty `name` is replaced by the configured name. Events always use the configured name.
4. From then on, the values of the `config_schema` fields marked `secret` are masked in the plugin's events.
5. If `min_deckwatch_version` is newer than deckwatch, the plugin is refused, with a `plugin.load_failed` error: `the plugin requires deckwatch <min> or newer; this is <version>`. Each version is split on `.`, parts that aren't plain numbers are dropped, and the first three that remain are compared, missing ones counting as 0. So `v0.7.0` reads as `7.0.0`, and `0.7.0-rc.1` as `0.7.1`.

`name` is the one field `PluginMetadata` requires: metadata without it can't be read, so the plugin loads with the defaults and its `min_deckwatch_version` is never checked.

### Each call

- **A fresh instance** of the module for every call: memory and extism `var`s don't carry over. The module is compiled on every call.
- **No WASI.** The plugin gets extism's host functions (config, vars, HTTP, logging) and deckwatch's `now` (`extism:host/user`, `deckwatch_plugin_sdk::now()`): Unix seconds from deckwatch's clock.
- **Config:** the static `config`. Except for `metadata()`, three things are added, each overriding what came before:
  1. `CURRENT_TIMESTAMP`: Unix seconds from deckwatch's clock;
  2. each `inherit_env_keys` variable that is set, under its own name; an unset one isn't passed;
  3. for each `inherit_env_file_keys` entry, the trimmed contents of the file whose path is in the variable, under the config key. If the variable is unset, nothing is passed; if the file can't be read, nothing is passed either, and deckwatch logs a warning but reports no event.
- **deckwatch's own secrets are never passed**: `DECKWATCH_ENCRYPTION_KEY`, `DECKWATCH_DATABASE_URL`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, and any variable that starts with `OTEL_EXPORTER_OTLP_` and ends with `HEADERS`. Naming one in `inherit_env_keys`, or as the variable of an `inherit_env_file_keys` entry, adds a `plugin.policy_rejected` warning, `deckwatch did not pass <key> to the plugin: it is one of deckwatch's own secrets`; the call still runs.
- **HTTP** only through extism's HTTP host function, and only to `allowed_hosts`; with none, no host is allowed. A request extism refuses or can't make traps the call (`plugin.trap`, e.g. `provision() trapped: HTTP request to http://127.0.0.1:8080/data is not allowed`): the plugin can't catch it.
- **No time limit** in deckwatch v0.7.0. With one, a call that runs past it is stopped (`plugin.timeout`).
- **The input** is the request as JSON (empty for `metadata()`). Its `trace_context` is replaced: by the traceparent while deckwatch exports traces, if it's a valid W3C version-00 one, and otherwise removed.

### Failed calls

A failed call has no result (`CallOutcome.result` is `None`) and one error event:

| What happened | Code | Message |
|---|---|---|
| The module doesn't compile or instantiate | `plugin.load_failed` | `the WASM module failed to load: <error>` |
| `apply` or `provision` isn't exported | `plugin.load_failed` | ``the plugin has no `<export>` export`` |
| A trap: a panic, `unreachable`, a refused HTTP request | `plugin.trap` | `<export>() trapped: <reason>`, e.g. ``apply() trapped: wasm trap: wasm `unreachable` instruction executed`` |
| The call ran out of memory | `plugin.trap` | `<export>() ran out of memory` |
| The call ran past its time limit | `plugin.timeout` | `<export>() was stopped after running past its time limit` |
| The call ran out of fuel | `plugin.timeout` | `<export>() ran out of fuel` |
| The export returned an error (a `#[plugin_fn]` returning `Err`) | `plugin.unspecified` | `<export>() returned an error: <its text>` |
| The output isn't JSON | `plugin.output_invalid` | `<export>() returned output deckwatch can't read: not valid JSON (<error>)` |
| The output doesn't fit the result type | `plugin.output_invalid` | `<export>() returned output deckwatch can't read: <path>: <error>`, e.g. ``env_vars[1].name: invalid type: integer `7`, expected a string`` |
| The input couldn't be encoded | `plugin.load_failed` | `deckwatch could not encode the <export>() input: <error>` |

A missing `metadata` or `deprovision` export isn't a failure: the call succeeds with the default result and no events.

### Output and events

- **Events are read one by one**, at most 100 of them. A malformed one costs only itself: a `plugin.output_invalid` warning, `ignored a malformed event: events[<i>].<path>: <error>`. More than 100 adds `events: <n> events; only the first 100 are read`; an `events` that isn't an array, `events: expected an array`.
- **Legacy strings:** each `errors` and `warnings` entry (and a deprovision result's `message`) becomes a `plugin.unspecified` event, of severity error, warning and info respectively. The copies the SDK's event helpers make for older hosts are dropped: an entry equal to an event's `PluginEvent::legacy_text()`, and those copies at the end of a deprovision `message`. So each problem is reported once.
- **Sanitized:** in every message, hint, resource id and object field,
  - secret values are replaced by `********`: the values of `secret` config fields and of file-sourced keys, as passed, decrypted (with `.decrypt`), JSON-escaped and percent-encoded;
  - in URLs, the userinfo, query values and fragment are replaced by `***`;
  - terminal escape sequences and DEL are removed, other control characters become `?`, and whitespace collapses to single spaces on one line;
  - text is cut to 2048 bytes (messages), 512 (hints) or 253 (resource ids and object fields), ending in ` ...[truncated]` within that length;
  - an event whose message is empty after this gets `(no message)`, and an empty legacy string is dropped.
- **Codes:** lowercased, with characters outside `[a-z0-9._-]` replaced by `_`. An empty code becomes `plugin.unspecified`. A code without a namespace, or in the host's reserved `plugin.` namespace, moves under the plugin's own: `<slug>.<code>`, where the slug is the configured name lowercased with characters outside `[a-z0-9_-]` replaced by `-` (`plugin_` for a plugin named `plugin`, `unnamed` for an empty name). Codes are cut to 128 bytes.
- **Severity:** an unknown severity (from a newer SDK) counts as a warning.
- **Order and cap:** deckwatch's own events first, in order; then the plugin's, most severe first; exact duplicates removed; at most 20 (`CallOutcome.dropped` counts the rest).

## What the harness leaves out

The rest of deckwatch: fetching plugins (URLs, git, uploads) and checking their `sha256`; ordering plugins by `provides` and `depends_on`; applying results to Deployments, CronJobs and Kubernetes objects; deleting `delete_kubernetes_resources`; status rows, Kubernetes Events and notifications; logs, spans and metrics, and the rate limit on logged events. The SDK's README describes what deckwatch does with each result field.

Plugin log lines (`extism_pdk::info!` and the like) become `tracing` events with target `extism::pdk` in the test process, as they do in deckwatch. The harness installs no subscriber; to see them, install one in your test (for example `tracing-subscriber`).

## Known differences from deckwatch v0.7.0

Until the harness moves to deckwatch-plugin-sdk v0.10.1, two outputs that deckwatch accepts are rejected, because SDK v0.10.0 requires keys deckwatch defaults:

- an event whose `object` leaves out `api_version`, `kind` or `name` is ignored as malformed;
- metadata with an MCP tuning field without `description` can't be read, so the plugin loads with the default metadata.

`tests/funnel.rs` has a test for each, ignored until then.

## Using it from a host

[`runtime`](src/runtime.rs) is the call path without the testing conveniences. A `PluginSpec` is a plugin's binary and settings; a `Host` is what deckwatch takes from its process (version, environment, clock, call timeout, decryption, traceparent), and `Host::default()` is deckwatch v0.7.0 in production with trace export off. `load(&mut spec, &host)` loads a plugin, and `run_apply`, `run_provision`, `run_deprovision` and `run_metadata` call it. [`events`](src/events.rs) and [`text`](src/text.rs) are the sanitizing and masking on their own. [`fixture`](src/fixture.rs) builds small plugins from WebAssembly text (each export returns fixed JSON, logs, returns an error, traps or spins), for testing a host without a wasm toolchain.

## Development

| Command | What |
|---|---|
| `cargo test` | Unit tests, the README's examples, and the integration tests; `tests/plugin.rs` builds `fixture/` for wasm32 |
| `DECKWATCH_PLUGIN_EXAMPLE_DIR=<checkout> cargo test --test example_plugin -- --include-ignored` | The example plugin's tests, against a checkout of alexconrey/deckwatch-plugin-example |
| `cargo clippy --all-targets -- -D warnings` | Lint |
| `cargo clippy --manifest-path fixture/Cargo.toml --target wasm32-unknown-unknown -- -D warnings` | Lint the fixture plugin |
| `cargo fmt --check` and `cargo fmt --check --manifest-path fixture/Cargo.toml` | Formatting |
| `cargo deny check` and `cargo deny --manifest-path fixture/Cargo.toml check` | Advisories, licenses, bans and sources |

- [`tests/funnel.rs`](tests/funnel.rs): deckwatch's own call-path tests, on the WebAssembly-text fixtures.
- [`tests/plugin.rs`](tests/plugin.rs): a real plugin, [`fixture/`](fixture), built with `build_plugin`: what it receives, and how its results are reported.
- [`tests/example_plugin.rs`](tests/example_plugin.rs): the reference plugin. CI checks it out at the commit in `.github/workflows/ci.yml`.

CI runs all of it on every pull request and push to `main`, cargo-deny weekly as well, plus an MSRV build and, once there's a release tag, `cargo semver-checks`.

## License

[Apache-2.0](LICENSE).

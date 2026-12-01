//! Testing a plugin against deckwatch's runtime: build it the way plugins
//! ship, load it, call its exports and assert on what deckwatch would
//! report.
//!
//! ```no_run
//! use deckwatch_plugin_harness::testing::{build_plugin, Harness};
//! use deckwatch_plugin_sdk::PluginContext;
//!
//! let wasm = build_plugin(env!("CARGO_MANIFEST_DIR")).unwrap();
//! let plugin = Harness::from_file("example", &wasm)
//!     .unwrap()
//!     .config("GREETING", "Hi")
//!     .clock(1_700_000_000)
//!     .load();
//! assert!(plugin.load_outcome().events.is_empty());
//!
//! let outcome = plugin.apply(&PluginContext::default());
//! let result = outcome.result.as_ref().expect(&outcome.failure_summary());
//! ```
//!
//! Every call goes through [`crate::runtime`], so a plugin is instantiated,
//! given its config, timed, sandboxed and judged exactly as deckwatch
//! v0.7.0 does it. The environment is a [`TestEnvironment`], not the test
//! process's: a variable or file the plugin inherits exists only if the test
//! set it.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use deckwatch_plugin_sdk::{
    PluginContext, PluginMetadata, PluginResult, ResourceDeprovisionRequest,
    ResourceDeprovisionResult, ResourceProvisionRequest, ResourceProvisionResult,
};

use crate::runtime::{
    self, CallOutcome, Environment, Export, Host, LoadOutcome, PluginOutput, PluginSpec,
    SystemEnvironment,
};

/// The target plugins are built for.
pub const WASM_TARGET: &str = "wasm32-unknown-unknown";

/// Environment variables, files and a clock for a test, shared by every
/// clone: change them between calls through any handle.
///
/// Starts empty, with the system clock.
#[derive(Debug, Clone, Default)]
pub struct TestEnvironment {
    state: Arc<Mutex<EnvState>>,
}

#[derive(Debug, Default)]
struct EnvState {
    vars: BTreeMap<String, String>,
    files: BTreeMap<String, String>,
    clock: Option<u64>,
}

impl TestEnvironment {
    /// An empty environment with the system clock.
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, EnvState> {
        // A panic while holding the lock can't leave the maps half-written.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Set the environment variable `key`.
    pub fn set_var(&self, key: impl Into<String>, value: impl Into<String>) {
        self.state().vars.insert(key.into(), value.into());
    }

    /// Unset the environment variable `key`.
    pub fn remove_var(&self, key: &str) {
        self.state().vars.remove(key);
    }

    /// Create or replace the file at `path`.
    pub fn set_file(&self, path: impl Into<String>, contents: impl Into<String>) {
        self.state().files.insert(path.into(), contents.into());
    }

    /// Delete the file at `path`; reading it then fails, as an unreadable
    /// file does in deckwatch.
    pub fn remove_file(&self, path: &str) {
        self.state().files.remove(path);
    }

    /// Stop the clock at `unix_secs`.
    pub fn set_clock(&self, unix_secs: u64) {
        self.state().clock = Some(unix_secs);
    }

    /// Move the clock forward by `secs`, stopping it first if it's the
    /// system clock.
    pub fn advance_clock(&self, secs: u64) {
        let mut state = self.state();
        let now = state.clock.unwrap_or_else(|| SystemEnvironment.now_unix());
        state.clock = Some(now + secs);
    }

    /// Go back to the system clock.
    pub fn use_system_clock(&self) {
        self.state().clock = None;
    }
}

impl Environment for TestEnvironment {
    fn env_var(&self, key: &str) -> Option<String> {
        self.state().vars.get(key).cloned()
    }

    fn read_file(&self, path: &str) -> io::Result<String> {
        self.state().files.get(path).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("no test file at {path}"))
        })
    }

    fn now_unix(&self) -> u64 {
        self.state()
            .clock
            .unwrap_or_else(|| SystemEnvironment.now_unix())
    }
}

/// A plugin as an operator would configure it in deckwatch, and the host it
/// runs on. [`Harness::load`] loads it.
#[derive(Debug, Clone)]
pub struct Harness {
    spec: PluginSpec,
    host: Host,
    env: TestEnvironment,
}

impl Harness {
    /// The plugin `wasm` (a `.wasm` binary or WebAssembly text), configured
    /// as `name` with no settings, on deckwatch [`runtime::DECKWATCH_VERSION`]
    /// with an empty [`TestEnvironment`].
    pub fn new(name: impl Into<String>, wasm: impl Into<Vec<u8>>) -> Self {
        let env = TestEnvironment::new();
        Self {
            spec: PluginSpec::new(name, wasm),
            host: Host {
                env: Arc::new(env.clone()),
                ..Default::default()
            },
            env,
        }
    }

    /// [`Harness::new`] with the module read from `path`.
    pub fn from_file(name: impl Into<String>, path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self::new(name, std::fs::read(path)?))
    }

    /// Set a static config value, as saved in the plugin's settings.
    pub fn config(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.spec.config.insert(key.into(), value.into());
        self
    }

    /// Let the plugin reach `host` over HTTP (an `allowed_hosts` entry).
    pub fn allowed_host(mut self, host: impl Into<String>) -> Self {
        self.spec.allowed_hosts.push(host.into());
        self
    }

    /// Pass the environment variable `key` to the plugin (an
    /// `inherit_env_keys` entry). Set its value with [`Harness::env_var`].
    pub fn inherit_env(mut self, key: impl Into<String>) -> Self {
        self.spec.inherit_env_keys.push(key.into());
        self
    }

    /// Pass the trimmed contents of the file whose path is in the
    /// environment variable `env_var` as `config_key` (an
    /// `inherit_env_file_keys` entry). Set the variable with
    /// [`Harness::env_var`] and the file with [`Harness::file`].
    pub fn inherit_env_file(
        mut self,
        config_key: impl Into<String>,
        env_var: impl Into<String>,
    ) -> Self {
        self.spec
            .inherit_env_file_keys
            .insert(config_key.into(), env_var.into());
        self
    }

    /// Set an environment variable in the [`TestEnvironment`].
    pub fn env_var(self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.set_var(key, value);
        self
    }

    /// Create a file in the [`TestEnvironment`].
    pub fn file(self, path: impl Into<String>, contents: impl Into<String>) -> Self {
        self.env.set_file(path, contents);
        self
    }

    /// Stop the clock at `unix_secs`, for `CURRENT_TIMESTAMP` and
    /// `deckwatch_plugin_sdk::now()`.
    pub fn clock(self, unix_secs: u64) -> Self {
        self.env.set_clock(unix_secs);
        self
    }

    /// Limit each call to `timeout`. deckwatch v0.7.0 sets no limit.
    pub fn call_timeout(mut self, timeout: Duration) -> Self {
        self.host.call_timeout = Some(timeout);
        self
    }

    /// Run on deckwatch `version`, for `min_deckwatch_version`.
    pub fn deckwatch_version(mut self, version: impl Into<String>) -> Self {
        self.host.version = version.into();
        self
    }

    /// Send `traceparent` as each request's `trace_context`, as deckwatch
    /// does while it exports traces. An invalid one isn't sent.
    pub fn traceparent(mut self, traceparent: impl Into<String>) -> Self {
        self.host.traceparent = Some(traceparent.into());
        self
    }

    /// Decrypt stored secret values with `decrypt`, so their plaintext is
    /// masked too (see [`Host::decrypt`]).
    pub fn decrypt(
        mut self,
        decrypt: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.host.decrypt = Some(Arc::new(decrypt));
        self
    }

    /// The environment the plugin's calls read.
    pub fn environment(&self) -> &TestEnvironment {
        &self.env
    }

    /// Load the plugin as deckwatch does: call `metadata()` and check
    /// `min_deckwatch_version` ([`runtime::load`]).
    pub fn load(mut self) -> TestPlugin {
        let load = runtime::load(&mut self.spec, &self.host);
        TestPlugin {
            spec: self.spec,
            host: self.host,
            env: self.env,
            load,
        }
    }
}

/// A loaded plugin. Each call is a fresh instance, as in deckwatch.
///
/// Calling an export of a plugin deckwatch refused to load panics: deckwatch
/// would never call it. Check [`LoadOutcome::refused`] instead.
#[derive(Debug, Clone)]
pub struct TestPlugin {
    spec: PluginSpec,
    host: Host,
    env: TestEnvironment,
    load: LoadOutcome,
}

impl TestPlugin {
    /// What loading reported: the metadata, its events, and whether
    /// deckwatch refused the plugin.
    pub fn load_outcome(&self) -> &LoadOutcome {
        &self.load
    }

    /// The metadata the plugin runs with.
    pub fn metadata(&self) -> &PluginMetadata {
        &self.spec.metadata
    }

    /// The plugin's configuration.
    pub fn spec(&self) -> &PluginSpec {
        &self.spec
    }

    /// The host it runs on.
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// The environment the plugin's calls read; changes apply to the next
    /// call.
    pub fn environment(&self) -> &TestEnvironment {
        &self.env
    }

    fn loaded(&self) -> &PluginSpec {
        if self.load.refused {
            let reason = self
                .load
                .events
                .last()
                .map(|e| e.message.as_str())
                .unwrap_or_default();
            panic!(
                "deckwatch refused to load `{}`, so it would never call it: {reason}",
                self.spec.name
            );
        }
        &self.spec
    }

    /// Call `apply()`.
    pub fn apply(&self, ctx: &PluginContext) -> CallOutcome<PluginResult> {
        runtime::run_apply(self.loaded(), ctx, &self.host)
    }

    /// Call `provision()`.
    pub fn provision(
        &self,
        req: &ResourceProvisionRequest,
    ) -> CallOutcome<ResourceProvisionResult> {
        runtime::run_provision(self.loaded(), req, &self.host)
    }

    /// Call `deprovision()`; succeeds with an empty result if the plugin has
    /// no such export.
    pub fn deprovision(
        &self,
        req: &ResourceDeprovisionRequest,
    ) -> CallOutcome<ResourceDeprovisionResult> {
        runtime::run_deprovision(self.loaded(), req, &self.host)
    }

    /// Call `export` with `input` as the request JSON, exactly as given (no
    /// `trace_context` is added). For requests the SDK types can't express,
    /// such as fields from a newer deckwatch.
    pub fn call_raw<T: PluginOutput>(&self, export: Export, input: &str) -> CallOutcome<T> {
        let optional = matches!(export, Export::Metadata | Export::Deprovision);
        runtime::call_export(self.loaded(), export, input, optional, &self.host)
    }
}

/// Build the plugin crate at `manifest_dir` the way plugins ship:
/// `cargo build --locked --release --target wasm32-unknown-unknown`, run in
/// that directory, so its `rust-toolchain.toml` and `.cargo/config.toml`
/// apply. Returns the path of the `.wasm` it produced.
///
/// It uses the cargo running the tests (`$CARGO`) and inherits the test's
/// environment, `RUSTFLAGS` included. Cargo's output is shown only if the
/// build fails. Build once per test binary, for example in a
/// `std::sync::OnceLock`.
pub fn build_plugin(manifest_dir: impl AsRef<Path>) -> io::Result<PathBuf> {
    let dir = manifest_dir.as_ref();
    let manifest = dir.join("Cargo.toml");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .current_dir(dir)
        .args(["build", "--locked", "--release", "--target", WASM_TARGET])
        .arg("--message-format=json-render-diagnostics")
        .arg("--manifest-path")
        .arg(&manifest)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "building {} for {WASM_TARGET} failed ({}):\n{}",
            dir.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }

    // One compiler-artifact message per built unit; ours is the cdylib.
    let manifest = manifest.canonicalize()?;
    let mut ours = Vec::new();
    let mut others = Vec::new();
    for line in output.stdout.split(|b| *b == b'\n') {
        let Ok(msg) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        let is_cdylib = msg["target"]["kind"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|k| k == "cdylib"));
        if msg["reason"] != "compiler-artifact" || !is_cdylib {
            continue;
        }
        let from_here = msg["manifest_path"]
            .as_str()
            .and_then(|p| Path::new(p).canonicalize().ok())
            .is_some_and(|p| p == manifest);
        let wasm = msg["filenames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str())
            .filter(|f| f.ends_with(".wasm"))
            .map(PathBuf::from);
        if from_here {
            ours.extend(wasm);
        } else {
            others.extend(wasm);
        }
    }
    match (ours.pop(), others.as_slice()) {
        (Some(path), _) => Ok(path),
        (None, [only]) => Ok(only.clone()),
        (None, []) => Err(io::Error::other(format!(
            "building {} produced no .wasm; a plugin needs `crate-type = [\"cdylib\"]`",
            dir.display()
        ))),
        (None, many) => Err(io::Error::other(format!(
            "building {} produced several .wasm files and none is from its own package: {many:?}",
            dir.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_environment_is_shared_by_its_clones() {
        let env = TestEnvironment::new();
        let handle = env.clone();
        handle.set_var("ROLE", "r");
        handle.set_file("/token", "t");
        handle.set_clock(100);
        assert_eq!(env.env_var("ROLE").as_deref(), Some("r"));
        assert_eq!(env.read_file("/token").unwrap(), "t");
        assert_eq!(env.now_unix(), 100);

        handle.advance_clock(5);
        assert_eq!(env.now_unix(), 105);
        handle.remove_var("ROLE");
        handle.remove_file("/token");
        assert_eq!(env.env_var("ROLE"), None);
        assert_eq!(
            env.read_file("/token").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        handle.use_system_clock();
        assert!(env.now_unix() > 1_700_000_000);
    }
}

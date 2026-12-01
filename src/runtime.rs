//! Calling a plugin: building the extism manifest, registering the host
//! functions, invoking an export, classifying failures, parsing the output
//! and loading a plugin.
//!
//! Extracted from deckwatch v0.7.0 (`src/plugins.rs`: `build_manifest`,
//! `host_now_fn`, `invoke`, `classify_call_error`, `parse_output`,
//! `call_export`, `run_plugin`, `run_provision`, `run_deprovision`,
//! `run_metadata`, `version_gte` and the load step of `load_plugin`).
//! Behaviour is unchanged. What deckwatch read from its process (the
//! environment, files, the clock, its version, its encryption key, the
//! tracing span) comes from a [`Host`] instead, and host concerns stay with
//! the host: tracing spans, metrics, status rows and where the events go.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deckwatch_plugin_sdk::telemetry::code;
use deckwatch_plugin_sdk::{
    ConfigFieldType, EventSeverity, PluginContext, PluginEvent, PluginMetadata, PluginResult,
    ResourceDeprovisionRequest, ResourceDeprovisionResult, ResourceProvisionRequest,
    ResourceProvisionResult,
};
use extism::{Function, Manifest, Plugin, UserData, Val, ValType, Wasm};
use serde::de::DeserializeOwned;

use crate::events::{self, host_event, Health, LegacyNotices, SecretScrubber};

/// The deckwatch release whose plugin runtime this crate reproduces, and the
/// default [`Host::version`].
pub const DECKWATCH_VERSION: &str = "0.7.0";

/// Most structured events read from one output; the rest are ignored.
pub const MAX_RAW_EVENTS: usize = 100;

/// Environment variables a plugin may never inherit, whatever its
/// `inherit_env_keys` or `inherit_env_file_keys` say:
///
/// - the encryption key decrypts every stored credential, and the database
///   URL can carry a password;
/// - static AWS credentials in deckwatch's environment are deckwatch's own
///   (the registry's S3 storage reads them), not a plugin's.
///
/// [`is_non_inheritable`] also refuses the OTLP exporter headers.
pub const NON_INHERITABLE_ENV: &[&str] = &[
    "DECKWATCH_ENCRYPTION_KEY",
    "DECKWATCH_DATABASE_URL",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
];

/// Whether `key` names one of deckwatch's own secrets: one of
/// [`NON_INHERITABLE_ENV`], or an OTLP exporter header variable
/// (`OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, …),
/// which holds the telemetry backend's credentials.
pub fn is_non_inheritable(key: &str) -> bool {
    NON_INHERITABLE_ENV.contains(&key)
        || (key.starts_with("OTEL_EXPORTER_OTLP_") && key.ends_with("HEADERS"))
}

/// One of the four plugin exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Export {
    Metadata,
    Apply,
    Provision,
    Deprovision,
}

impl Export {
    /// The export's name in the module.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::Apply => "apply",
            Self::Provision => "provision",
            Self::Deprovision => "deprovision",
        }
    }
}

/// Where a call gets its environment variables, files and clock.
pub trait Environment: Send + Sync {
    /// The host's environment variable `key`, for `inherit_env_keys` and the
    /// path variables of `inherit_env_file_keys`.
    fn env_var(&self, key: &str) -> Option<String>;
    /// The contents of the file at `path`, for `inherit_env_file_keys`.
    fn read_file(&self, path: &str) -> std::io::Result<String>;
    /// Unix seconds, for `CURRENT_TIMESTAMP` and the `now` host function.
    fn now_unix(&self) -> u64;
}

/// The process environment, the file system and the system clock: what
/// deckwatch uses.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEnvironment;

impl Environment for SystemEnvironment {
    fn env_var(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }

    fn read_file(&self, path: &str) -> std::io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn now_unix(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

/// Decrypts a stored secret value; `None` when it isn't one.
pub type DecryptFn = dyn Fn(&str) -> Option<String> + Send + Sync;

/// The host side of a call: what deckwatch takes from its process and
/// settings. [`Host::default`] is deckwatch v0.7.0 as it runs in production
/// without trace export.
#[derive(Clone)]
pub struct Host {
    /// The version a plugin's `min_deckwatch_version` is checked against.
    /// Defaults to [`DECKWATCH_VERSION`].
    pub version: String,
    /// Environment variables, files and the clock. Defaults to
    /// [`SystemEnvironment`].
    pub env: Arc<dyn Environment>,
    /// The time limit for one call, or none. deckwatch v0.7.0 sets none.
    pub call_timeout: Option<Duration>,
    /// Decrypts stored secret values, so their plaintext is masked as well
    /// as the form the plugin was given. deckwatch decrypts with its
    /// `DECKWATCH_ENCRYPTION_KEY`; it passes form-saved secrets to plugins
    /// still encrypted (alexconrey/deckwatch#251).
    pub decrypt: Option<Arc<DecryptFn>>,
    /// The W3C `traceparent` of the call's span. deckwatch sends one as the
    /// request's `trace_context` only while it exports traces, and only if
    /// it's valid ([`events::trace_id_of`]); `None` is trace export off.
    pub traceparent: Option<String>,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            version: DECKWATCH_VERSION.to_string(),
            env: Arc::new(SystemEnvironment),
            call_timeout: None,
            decrypt: None,
            traceparent: None,
        }
    }
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("version", &self.version)
            .field("call_timeout", &self.call_timeout)
            .field("decrypt", &self.decrypt.is_some())
            .field("traceparent", &self.traceparent)
            .finish_non_exhaustive()
    }
}

impl Host {
    /// The `trace_context` deckwatch puts on a request: the traceparent, if
    /// it's valid.
    pub fn trace_context(&self) -> Option<String> {
        self.traceparent
            .clone()
            .filter(|tp| events::trace_id_of(tp).is_some())
    }
}

/// A configured plugin: its binary, its entry in deckwatch's plugin
/// settings, and the metadata it returned when loaded. The secret fields of
/// `metadata.config_schema` decide what is masked in its events.
#[derive(Debug, Clone, Default)]
pub struct PluginSpec {
    /// The configured name. Events and codes use it, never the plugin's
    /// self-reported one.
    pub name: String,
    /// The module: a `.wasm` binary, or WebAssembly text.
    pub wasm: Arc<Vec<u8>>,
    /// Hosts the plugin may reach through extism's HTTP host function.
    /// Empty allows none.
    pub allowed_hosts: Vec<String>,
    /// Static config, including values saved through the settings form.
    pub config: BTreeMap<String, String>,
    /// Host environment variables passed under the same name.
    pub inherit_env_keys: Vec<String>,
    /// Config key → host environment variable holding a file path; the
    /// file's trimmed contents are passed under the config key.
    pub inherit_env_file_keys: BTreeMap<String, String>,
    pub metadata: PluginMetadata,
}

impl PluginSpec {
    /// A plugin called `name` running `wasm`, with no settings.
    pub fn new(name: impl Into<String>, wasm: impl Into<Vec<u8>>) -> Self {
        let name = name.into();
        Self {
            metadata: PluginMetadata {
                name: name.clone(),
                ..Default::default()
            },
            name,
            wasm: Arc::new(wasm.into()),
            ..Default::default()
        }
    }
}

/// The manifest for one call, and what the plugin was given.
pub struct BuiltManifest {
    pub manifest: Manifest,
    /// The config the plugin receives, after inherited env and files.
    pub config: BTreeMap<String, String>,
    /// Config keys filled from files (`inherit_env_file_keys`).
    pub file_keys: Vec<String>,
    /// `inherit_env*` keys refused because they name deckwatch's own secrets.
    pub refused: Vec<String>,
}

/// Build the extism manifest for a call. `runtime_config` adds
/// `CURRENT_TIMESTAMP` and the inherited env vars and files; `metadata()`
/// runs with the static config only.
pub fn build_manifest(spec: &PluginSpec, runtime_config: bool, host: &Host) -> BuiltManifest {
    let mut manifest = Manifest::new([Wasm::data(spec.wasm.as_slice())]);
    // An empty list leaves extism's default, which allows no hosts.
    if !spec.allowed_hosts.is_empty() {
        manifest.allowed_hosts = Some(spec.allowed_hosts.clone());
    }
    if let Some(timeout) = host.call_timeout {
        manifest = manifest.with_timeout(timeout);
    }
    manifest.config.extend(spec.config.clone());

    let mut file_keys = Vec::new();
    let mut refused = Vec::new();
    if runtime_config {
        // Fresh timestamp for request signing.
        manifest.config.insert(
            "CURRENT_TIMESTAMP".to_string(),
            host.env.now_unix().to_string(),
        );

        // Inherited env vars override static config so live values win.
        for key in &spec.inherit_env_keys {
            if is_non_inheritable(key) {
                refused.push(key.clone());
                continue;
            }
            if let Some(val) = host.env.env_var(key) {
                manifest.config.insert(key.clone(), val);
            }
        }

        // File contents from paths stored in env vars take final precedence.
        // An unreadable file is skipped (deckwatch logs it).
        for (config_key, env_var) in &spec.inherit_env_file_keys {
            if is_non_inheritable(env_var) {
                refused.push(env_var.clone());
                continue;
            }
            if let Some(path) = host.env.env_var(env_var) {
                if let Ok(content) = host.env.read_file(&path) {
                    manifest
                        .config
                        .insert(config_key.clone(), content.trim().to_string());
                    file_keys.push(config_key.clone());
                }
            }
        }
    }

    let config = manifest.config.clone();
    BuiltManifest {
        manifest,
        config,
        file_keys,
        refused,
    }
}

/// The scrubber for a call: every value passed for a `secret` field of the
/// plugin's config schema, plus file-sourced values.
pub fn secret_scrubber(spec: &PluginSpec, built: &BuiltManifest, host: &Host) -> SecretScrubber {
    let secret_keys = spec
        .metadata
        .config_schema
        .iter()
        .filter(|f| f.field_type == ConfigFieldType::Secret)
        .map(|f| f.key.as_str());
    let values = secret_keys
        .chain(built.file_keys.iter().map(String::as_str))
        .filter_map(|k| built.config.get(k));
    let decrypt = host.decrypt.as_deref().map(|d| d as events::Decrypt<'_>);
    SecretScrubber::new(values, decrypt)
}

/// The `now` host function every plugin can import from `extism:host/user`
/// (`deckwatch_plugin_sdk::now()`): Unix seconds from the host's clock.
/// `std::time::SystemTime::now()` panics in `wasm32-unknown-unknown`.
pub fn now_host_function(env: Arc<dyn Environment>) -> Function {
    Function::new(
        "now",
        [],
        [ValType::I64],
        UserData::<()>::default(),
        move |_plugin, _inputs, outputs, _user_data| {
            outputs[0] = Val::I64(env.now_unix() as i64);
            Ok(())
        },
    )
    .with_namespace("extism:host/user")
}

/// What extism did with a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Output(String),
    MissingExport,
    Failed { code: &'static str, message: String },
}

/// Instantiate the plugin and call one export. Every call gets a fresh
/// instance, so nothing carries over between calls. WASI is disabled; the
/// plugin reaches the network only through extism's HTTP host function,
/// scoped to `allowed_hosts`.
pub fn invoke(manifest: &Manifest, export: &str, input: &str, host: &Host) -> Invocation {
    let mut plugin = match Plugin::new(manifest, [now_host_function(host.env.clone())], false) {
        Ok(p) => p,
        Err(e) => {
            return Invocation::Failed {
                code: code::LOAD_FAILED,
                message: format!("the WASM module failed to load: {e:#}"),
            }
        }
    };
    match plugin.call::<&str, &str>(export, input) {
        Ok(output) => Invocation::Output(output.to_string()),
        Err(e) => classify_call_error(&e, export),
    }
}

/// Map an extism call error to a host code. extism reports a timeout as the
/// bare message `timeout`, a missing export as `Function not found: X`, and a
/// trap with a `wasm trap: ...` cause; anything else is text the plugin set
/// itself through `error_set` (a `#[plugin_fn]` returning `Err`).
pub fn classify_call_error(e: &extism::Error, export: &str) -> Invocation {
    let root = e.root_cause().to_string();
    let full = format!("{e:#}");
    if root == "timeout" {
        return Invocation::Failed {
            code: code::TIMEOUT,
            message: format!("{export}() was stopped after running past its time limit"),
        };
    }
    if full.starts_with("Function not found:") {
        return Invocation::MissingExport;
    }
    if root.contains("ran out of fuel") {
        return Invocation::Failed {
            code: code::TIMEOUT,
            message: format!("{export}() ran out of fuel"),
        };
    }
    if root == "oom" {
        return Invocation::Failed {
            code: code::TRAP,
            message: format!("{export}() ran out of memory"),
        };
    }
    if full.contains("wasm trap") || full.contains("wasm backtrace") {
        let reason = e
            .chain()
            .map(|c| c.to_string())
            .find(|m| m.starts_with("wasm trap"))
            .unwrap_or(root);
        return Invocation::Failed {
            code: code::TRAP,
            message: format!("{export}() trapped: {reason}"),
        };
    }
    Invocation::Failed {
        code: code::UNSPECIFIED,
        message: format!("{export}() returned an error: {full}"),
    }
}

/// A plugin's output, split into the result and its structured events.
#[derive(Debug)]
pub struct ParsedOutput<T> {
    pub result: T,
    pub events: Vec<PluginEvent>,
    /// One message per event that didn't parse, with its path.
    pub bad_events: Vec<String>,
}

/// Parse a plugin's JSON output. `events` are read one by one, so a single
/// malformed event costs only itself; any other problem fails the whole
/// output with the serde path of the offending field.
pub fn parse_output<T: DeserializeOwned>(raw: &str) -> Result<ParsedOutput<T>, String> {
    let mut value: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("not valid JSON ({e})"))?;
    let mut events = Vec::new();
    let mut bad_events = Vec::new();
    if let Some(obj) = value.as_object_mut() {
        match obj.remove("events") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Array(items)) => {
                let total = items.len();
                for (i, item) in items.into_iter().enumerate().take(MAX_RAW_EVENTS) {
                    match serde_path_to_error::deserialize::<_, PluginEvent>(item) {
                        Ok(e) => events.push(e),
                        Err(e) => {
                            let path = e.path().to_string();
                            let at = if path == "." {
                                format!("events[{i}]")
                            } else {
                                format!("events[{i}].{path}")
                            };
                            bad_events.push(format!("{at}: {}", e.inner()));
                        }
                    }
                }
                if total > MAX_RAW_EVENTS {
                    bad_events.push(format!(
                        "events: {total} events; only the first {MAX_RAW_EVENTS} are read"
                    ));
                }
            }
            Some(_) => bad_events.push("events: expected an array".to_string()),
        }
    }
    let result = serde_path_to_error::deserialize::<_, T>(value).map_err(|e| {
        let path = e.path().to_string();
        if path == "." {
            e.inner().to_string()
        } else {
            format!("{path}: {}", e.inner())
        }
    })?;
    Ok(ParsedOutput {
        result,
        events,
        bad_events,
    })
}

/// A result type an export returns, and its legacy plain-string fields.
pub trait PluginOutput: DeserializeOwned + Default {
    fn legacy(&self) -> LegacyNotices<'_> {
        LegacyNotices::default()
    }
}

impl PluginOutput for PluginResult {
    fn legacy(&self) -> LegacyNotices<'_> {
        LegacyNotices {
            errors: &self.errors,
            warnings: &self.warnings,
            info: None,
        }
    }
}

impl PluginOutput for ResourceProvisionResult {
    fn legacy(&self) -> LegacyNotices<'_> {
        LegacyNotices {
            errors: &self.errors,
            warnings: &self.warnings,
            info: None,
        }
    }
}

impl PluginOutput for ResourceDeprovisionResult {
    fn legacy(&self) -> LegacyNotices<'_> {
        LegacyNotices {
            errors: &self.errors,
            warnings: &[],
            info: Some(self.message.as_str()).filter(|m| !m.trim().is_empty()),
        }
    }
}

impl PluginOutput for PluginMetadata {}

/// What one call produced: the result, if the call succeeded, and the events
/// deckwatch reports for it.
#[derive(Debug, Clone)]
pub struct CallOutcome<T> {
    /// The configured plugin name (never the plugin's self-reported one).
    pub plugin: String,
    pub export: Export,
    /// `None` when the call failed; `events` then says why.
    pub result: Option<T>,
    /// Host events first, then the plugin's, most severe first, all
    /// sanitized; at most [`events::MAX_EVENTS_PER_CALL`]. The result's own
    /// `events` field is always empty: they move here.
    pub events: Vec<PluginEvent>,
    /// Events dropped by the per-call cap.
    pub dropped: usize,
    /// The trace id of [`Host::traceparent`], when it's valid.
    pub trace_id: Option<String>,
    /// Masks this call's secret config values; for events the caller adds
    /// later.
    pub scrubber: SecretScrubber,
}

impl<T> CallOutcome<T> {
    /// `Failing` if the call failed, otherwise the worst event's health.
    pub fn health(&self) -> Health {
        if self.result.is_none() {
            Health::Failing
        } else {
            Health::from_events(&self.events)
        }
    }

    /// `code: message` of the first error event, or of the first event; what
    /// deckwatch puts in an error reply.
    pub fn failure_summary(&self) -> String {
        self.events
            .iter()
            .find(|e| events::effective_severity(e.severity) == EventSeverity::Error)
            .or_else(|| self.events.first())
            .map(|e| format!("{}: {}", e.code, e.message))
            .unwrap_or_else(|| format!("{}() failed", self.export.as_str()))
    }

    /// The first event with code `event_code`.
    pub fn event(&self, event_code: &str) -> Option<&PluginEvent> {
        self.events.iter().find(|e| e.code == event_code)
    }

    /// The events' codes, in order.
    pub fn codes(&self) -> Vec<&str> {
        self.events.iter().map(|e| e.code.as_str()).collect()
    }
}

/// Call one export of `spec` with `input` as the request JSON, passed as
/// is. `optional` exports (`metadata`, `deprovision`) that the plugin lacks
/// succeed with `T::default()`.
pub fn call_export<T: PluginOutput>(
    spec: &PluginSpec,
    export: Export,
    input: &str,
    optional: bool,
    host: &Host,
) -> CallOutcome<T> {
    call(spec, export, Ok(input.to_string()), optional, host)
}

fn call<T: PluginOutput>(
    spec: &PluginSpec,
    export: Export,
    input: serde_json::Result<String>,
    optional: bool,
    host: &Host,
) -> CallOutcome<T> {
    let trace_id = host
        .trace_context()
        .as_deref()
        .and_then(events::trace_id_of)
        .map(str::to_string);
    let built = build_manifest(spec, export != Export::Metadata, host);
    let scrubber = secret_scrubber(spec, &built, host);

    let mut host_events: Vec<PluginEvent> = built
        .refused
        .iter()
        .map(|key| {
            host_event(
                EventSeverity::Warning,
                code::POLICY_REJECTED,
                format!(
                    "deckwatch did not pass {key} to the plugin: it is one of deckwatch's own secrets"
                ),
                &scrubber,
            )
        })
        .collect();

    let fail = |event_code: &str, message: String, out: &mut Vec<PluginEvent>| {
        out.push(host_event(
            EventSeverity::Error,
            event_code,
            message,
            &scrubber,
        ));
    };

    let (result, structured): (Option<T>, Vec<PluginEvent>) = match input {
        Err(e) => {
            fail(
                code::LOAD_FAILED,
                format!(
                    "deckwatch could not encode the {}() input: {e}",
                    export.as_str()
                ),
                &mut host_events,
            );
            (None, Vec::new())
        }
        Ok(input) => match invoke(&built.manifest, export.as_str(), &input, host) {
            Invocation::Output(raw) => match parse_output::<T>(&raw) {
                Ok(parsed) => {
                    for bad in parsed.bad_events {
                        host_events.push(host_event(
                            EventSeverity::Warning,
                            code::OUTPUT_INVALID,
                            format!("ignored a malformed event: {bad}"),
                            &scrubber,
                        ));
                    }
                    (Some(parsed.result), parsed.events)
                }
                Err(err) => {
                    fail(
                        code::OUTPUT_INVALID,
                        format!(
                            "{}() returned output deckwatch can't read: {err}",
                            export.as_str()
                        ),
                        &mut host_events,
                    );
                    (None, Vec::new())
                }
            },
            Invocation::MissingExport if optional => (Some(T::default()), Vec::new()),
            Invocation::MissingExport => {
                fail(
                    code::LOAD_FAILED,
                    format!("the plugin has no `{}` export", export.as_str()),
                    &mut host_events,
                );
                (None, Vec::new())
            }
            Invocation::Failed { code, message } => {
                fail(code, message, &mut host_events);
                (None, Vec::new())
            }
        },
    };

    let legacy = result.as_ref().map(T::legacy).unwrap_or_default();
    let (events, dropped) =
        events::normalize(&spec.name, host_events, &structured, legacy, &scrubber);
    CallOutcome {
        plugin: spec.name.clone(),
        export,
        result,
        events,
        dropped,
        trace_id,
        scrubber,
    }
}

/// Call `metadata()`, with the static config only and an empty input. A
/// plugin without the export gets the default metadata.
pub fn run_metadata(spec: &PluginSpec, host: &Host) -> CallOutcome<PluginMetadata> {
    call(spec, Export::Metadata, Ok(String::new()), true, host)
}

/// Call `apply()` (deckwatch's `run_plugin`). `ctx.trace_context` is
/// replaced with [`Host::trace_context`].
pub fn run_apply(spec: &PluginSpec, ctx: &PluginContext, host: &Host) -> CallOutcome<PluginResult> {
    let mut ctx = ctx.clone();
    ctx.trace_context = host.trace_context();
    call(
        spec,
        Export::Apply,
        serde_json::to_string(&ctx),
        false,
        host,
    )
}

/// Call `provision()`. `req.trace_context` is replaced with
/// [`Host::trace_context`].
pub fn run_provision(
    spec: &PluginSpec,
    req: &ResourceProvisionRequest,
    host: &Host,
) -> CallOutcome<ResourceProvisionResult> {
    let mut req = req.clone();
    req.trace_context = host.trace_context();
    call(
        spec,
        Export::Provision,
        serde_json::to_string(&req),
        false,
        host,
    )
}

/// Call `deprovision()`. A plugin without the export succeeds with an empty
/// result. `req.trace_context` is replaced with [`Host::trace_context`].
pub fn run_deprovision(
    spec: &PluginSpec,
    req: &ResourceDeprovisionRequest,
    host: &Host,
) -> CallOutcome<ResourceDeprovisionResult> {
    let mut req = req.clone();
    req.trace_context = host.trace_context();
    call(
        spec,
        Export::Deprovision,
        serde_json::to_string(&req),
        true,
        host,
    )
}

/// Compare two versions of the form `MAJOR.MINOR.PATCH`: `true` when
/// `a >= b`. The version is split on `.`, parts that aren't plain numbers
/// are dropped, and the first three that remain are compared; missing ones
/// count as 0. So a pre-release or `v` prefix shifts the parts: `v0.7.0`
/// reads as `7.0.0`, and `0.7.0-rc.1` as `0.7.1`.
pub fn version_gte(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32) {
        let mut parts = s.split('.').filter_map(|p| p.parse::<u32>().ok());
        (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        )
    };
    parse(a) >= parse(b)
}

/// What loading a plugin produced.
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    /// The metadata the plugin runs with: what `metadata()` returned, with an
    /// empty `name` replaced by the configured one, or the defaults (with
    /// the configured name) when the export is missing or failed.
    pub metadata: PluginMetadata,
    /// The `metadata()` call's events, then a `plugin.load_failed` error if
    /// the plugin needs a newer deckwatch.
    pub events: Vec<PluginEvent>,
    /// The plugin needs a newer deckwatch than [`Host::version`], so
    /// deckwatch doesn't load it: it is never called.
    pub refused: bool,
}

impl LoadOutcome {
    /// `Failing` if the plugin was refused, otherwise the worst event's
    /// health.
    pub fn health(&self) -> Health {
        if self.refused {
            Health::Failing
        } else {
            Health::from_events(&self.events)
        }
    }
}

/// Load a plugin the way deckwatch does once it has the binary: reset
/// `spec.metadata` to the defaults, call `metadata()`, store the result on
/// `spec` (from then on its secret fields are masked), then refuse the
/// plugin if its `min_deckwatch_version` is newer than [`Host::version`].
/// A missing or failing `metadata()` doesn't stop the load.
pub fn load(spec: &mut PluginSpec, host: &Host) -> LoadOutcome {
    spec.metadata = PluginMetadata {
        name: spec.name.clone(),
        ..Default::default()
    };
    let meta = run_metadata(spec, host);
    let mut events = meta.events;
    if let Some(mut metadata) = meta.result {
        if metadata.name.is_empty() {
            metadata.name = spec.name.clone();
        }
        spec.metadata = metadata;
    }

    let mut refused = false;
    if let Some(min) = &spec.metadata.min_deckwatch_version {
        if !version_gte(&host.version, min) {
            events.push(host_event(
                EventSeverity::Error,
                code::LOAD_FAILED,
                format!(
                    "the plugin requires deckwatch {min} or newer; this is {}",
                    host.version
                ),
                &meta.scrubber,
            ));
            refused = true;
        }
    }
    LoadOutcome {
        metadata: spec.metadata.clone(),
        events,
        refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedEnv;

    impl Environment for FixedEnv {
        fn env_var(&self, key: &str) -> Option<String> {
            Some(format!("value-of-{key}"))
        }
        fn read_file(&self, _path: &str) -> std::io::Result<String> {
            Ok(" token \n".into())
        }
        fn now_unix(&self) -> u64 {
            42
        }
    }

    #[test]
    fn version_gte_compares_numeric_parts() {
        assert!(version_gte("0.7.0", "0.7.0"));
        assert!(version_gte("0.10.0", "0.9.9"));
        assert!(!version_gte("0.6.7", "0.7.0"));
        assert!(version_gte("1", "0.9"));
        // Parts that aren't numbers are dropped and the rest shift left.
        assert!(!version_gte("0.7.0", "v0.7.0"));
        assert!(!version_gte("0.7.0", "0.7.0-rc.1"));
        assert!(version_gte("0.7.1", "0.7.0-rc.1"));
    }

    #[test]
    fn refused_keys_never_reach_the_plugin() {
        let spec = PluginSpec {
            name: "p".into(),
            config: [("STATIC".to_string(), "s".to_string())].into(),
            inherit_env_keys: vec!["ROLE".into(), "AWS_SECRET_ACCESS_KEY".into()],
            inherit_env_file_keys: [("TOKEN".to_string(), "TOKEN_FILE".to_string())].into(),
            ..Default::default()
        };
        let host = Host {
            env: Arc::new(FixedEnv),
            ..Default::default()
        };
        let built = build_manifest(&spec, true, &host);
        assert_eq!(built.config["CURRENT_TIMESTAMP"], "42");
        assert_eq!(built.config["ROLE"], "value-of-ROLE");
        assert_eq!(built.config["TOKEN"], "token");
        assert!(!built.config.contains_key("AWS_SECRET_ACCESS_KEY"));
        assert_eq!(built.refused, ["AWS_SECRET_ACCESS_KEY"]);
        assert_eq!(built.file_keys, ["TOKEN"]);

        let static_only = build_manifest(&spec, false, &host);
        assert_eq!(static_only.config.keys().collect::<Vec<_>>(), ["STATIC"]);
        assert!(is_non_inheritable("OTEL_EXPORTER_OTLP_TRACES_HEADERS"));
    }

    #[test]
    fn output_parsing_skips_bad_events_and_reports_paths() {
        let parsed = parse_output::<PluginResult>(
            r#"{"env_vars":[],"events":[{"severity":"warning","code":"p.w","message":"m"},{"severity":7}]}"#,
        )
        .unwrap();
        assert_eq!(parsed.events.len(), 1);
        assert_eq!(parsed.bad_events.len(), 1);
        assert!(parsed.bad_events[0].starts_with("events[1]"));

        let err = parse_output::<PluginResult>(r#"{"env_vars":[{"value":"x"}]}"#).unwrap_err();
        assert!(err.starts_with("env_vars[0]"), "{err}");
        assert!(parse_output::<PluginResult>("nope")
            .unwrap_err()
            .starts_with("not valid JSON"));
    }

    #[test]
    fn only_a_valid_traceparent_becomes_the_trace_context() {
        let mut host = Host::default();
        assert_eq!(host.trace_context(), None);
        host.traceparent = Some("not-a-traceparent".into());
        assert_eq!(host.trace_context(), None);
        let tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        host.traceparent = Some(tp.into());
        assert_eq!(host.trace_context().as_deref(), Some(tp));
    }
}

//! A real plugin, built from `fixture/` with `build_plugin` and called
//! through `Harness`: what it receives (config, inherited env and files, the
//! clock, the trace context, HTTP) and how deckwatch reports what it does.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use common::HttpServer;
use deckwatch_plugin_harness::events::{Health, SECRET_MASK};
use deckwatch_plugin_harness::runtime::{CallOutcome, DECKWATCH_VERSION};
use deckwatch_plugin_harness::testing::{build_plugin, Harness};
use deckwatch_plugin_sdk::telemetry::code;
use deckwatch_plugin_sdk::{
    ConfigFieldType, EventSeverity, PluginContext, PluginResult, ResourceDeprovisionRequest,
    ResourceProvisionRequest,
};

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn fixture_wasm() -> &'static PathBuf {
    static WASM: OnceLock<PathBuf> = OnceLock::new();
    WASM.get_or_init(|| {
        build_plugin(concat!(env!("CARGO_MANIFEST_DIR"), "/fixture"))
            .unwrap_or_else(|e| panic!("{e}"))
    })
}

fn fixture() -> Harness {
    Harness::from_file("fixture", fixture_wasm()).unwrap()
}

fn ctx() -> PluginContext {
    PluginContext {
        namespace: "shop".into(),
        deployment_name: "web".into(),
        ..Default::default()
    }
}

fn provision_req() -> ResourceProvisionRequest {
    ResourceProvisionRequest {
        resource_id: "cache".into(),
        namespace: "shop".into(),
        application_name: "shop".into(),
        ..Default::default()
    }
}

/// The env vars `apply()` returned, by name.
fn env_of(outcome: &CallOutcome<PluginResult>) -> BTreeMap<String, String> {
    let result = outcome
        .result
        .as_ref()
        .unwrap_or_else(|| panic!("{}", outcome.failure_summary()));
    result
        .env_vars
        .iter()
        .map(|e| (e.name.clone(), e.value.clone()))
        .collect()
}

#[test]
fn build_plugin_returns_the_release_wasm() {
    let path = fixture_wasm();
    assert!(
        path.ends_with("wasm32-unknown-unknown/release/harness_fixture.wasm"),
        "{}",
        path.display()
    );
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..4], b"\0asm");
}

#[test]
fn loading_reads_metadata_and_names_the_plugin_after_its_configuration() {
    let plugin = fixture().load();
    let load = plugin.load_outcome();
    assert!(!load.refused);
    assert!(load.events.is_empty(), "{:?}", load.events);
    assert_eq!(load.health(), Health::Healthy);
    // The fixture returns an empty name, so the configured one is used.
    assert_eq!(plugin.metadata().name, "fixture");
    assert_eq!(plugin.metadata().version, "1.0.0");
    assert_eq!(plugin.metadata().config_schema[0].key, "API_TOKEN");
    assert_eq!(
        plugin.metadata().config_schema[0].field_type,
        ConfigFieldType::Secret
    );
    // Skills come through as the plugin returned them. deckwatch v0.7.0
    // ignores them.
    let skills: Vec<&str> = plugin
        .metadata()
        .skills
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(skills, ["fixture-check"]);
    assert_eq!(plugin.metadata().validate_skills(), Ok(()));
}

#[test]
fn metadata_gets_the_static_config_only() {
    let from_env = fixture()
        .inherit_env("SELF_NAME")
        .env_var("SELF_NAME", "from-env")
        .load();
    assert_eq!(from_env.metadata().name, "fixture");

    let from_config = fixture().config("SELF_NAME", "self-named").load();
    assert_eq!(from_config.metadata().name, "self-named");
}

#[test]
fn the_plugin_gets_its_config_inherited_env_files_and_the_clock() {
    let plugin = fixture()
        .config("STATIC", "static value")
        .config("ROLE", "overridden")
        .inherit_env("ROLE")
        .env_var("ROLE", "role-from-env")
        .inherit_env_file("TOKEN", "TOKEN_FILE")
        .env_var("TOKEN_FILE", "/var/run/secrets/token")
        .file("/var/run/secrets/token", "  token-from-file\n")
        .clock(1_700_000_000)
        .load();
    let env = env_of(&plugin.apply(&ctx()));
    assert_eq!(env["STATIC"], "static value");
    assert_eq!(env["ROLE"], "role-from-env", "inherited env beats config");
    assert_eq!(env["TOKEN"], "token-from-file", "file contents are trimmed");
    assert_eq!(env["CURRENT_TIMESTAMP"], "1700000000");
    assert_eq!(env["NOW"], "1700000000");
    assert_eq!(env["NAMESPACE"], "shop");
    assert!(!env.contains_key("TRACE_CONTEXT"));
}

#[test]
fn unset_variables_and_missing_files_are_not_passed() {
    let plugin = fixture()
        .inherit_env("ROLE")
        .inherit_env_file("TOKEN", "TOKEN_FILE")
        .env_var("TOKEN_FILE", "/nowhere")
        .load();
    let outcome = plugin.apply(&ctx());
    let env = env_of(&outcome);
    assert!(!env.contains_key("ROLE"));
    assert!(!env.contains_key("TOKEN"));
    assert!(outcome.events.is_empty(), "{:?}", outcome.events);
}

#[test]
fn the_environment_can_change_between_calls() {
    let plugin = fixture()
        .inherit_env("ROLE")
        .env_var("ROLE", "first")
        .clock(1_000)
        .load();
    assert_eq!(env_of(&plugin.apply(&ctx()))["NOW"], "1000");

    plugin.environment().advance_clock(60);
    plugin.environment().set_var("ROLE", "rotated");
    let env = env_of(&plugin.apply(&ctx()));
    assert_eq!(env["NOW"], "1060");
    assert_eq!(env["CURRENT_TIMESTAMP"], "1060");
    assert_eq!(env["ROLE"], "rotated");
}

#[test]
fn deckwatchs_own_secrets_are_refused() {
    let plugin = fixture()
        .inherit_env("AWS_SECRET_ACCESS_KEY")
        .env_var("AWS_SECRET_ACCESS_KEY", "host-secret")
        .load();
    let outcome = plugin.apply(&ctx());
    assert!(outcome.result.is_some());
    assert_eq!(outcome.codes(), [code::POLICY_REJECTED]);
    assert_eq!(outcome.events[0].severity, EventSeverity::Warning);
    assert_eq!(outcome.health(), Health::Degraded);
}

#[test]
fn only_a_valid_traceparent_reaches_the_plugin() {
    let traced = fixture().traceparent(TRACEPARENT).load();
    let outcome = traced.apply(&ctx());
    assert_eq!(env_of(&outcome)["TRACE_CONTEXT"], TRACEPARENT);
    assert_eq!(
        outcome.trace_id.as_deref(),
        Some("4bf92f3577b34da6a3ce929d0e0e4736")
    );

    let invalid = fixture().traceparent("not-a-traceparent").load();
    let outcome = invalid.apply(&ctx());
    assert!(!env_of(&outcome).contains_key("TRACE_CONTEXT"));
    assert_eq!(outcome.trace_id, None);

    // Whatever the caller put in the request is replaced, as in deckwatch.
    let untraced = fixture().load();
    let mut request = ctx();
    request.trace_context = Some(TRACEPARENT.into());
    assert!(!env_of(&untraced.apply(&request)).contains_key("TRACE_CONTEXT"));
}

#[test]
fn an_sdk_event_is_reported_once() {
    let plugin = fixture().config("WARN", "disk almost full").load();
    let outcome = plugin.apply(&ctx());
    assert_eq!(outcome.codes(), ["fixture.warned"]);
    assert_eq!(outcome.events[0].message, "disk almost full");
    assert_eq!(outcome.health(), Health::Degraded);
    // The SDK's copy for older hosts is still in the result.
    let result = outcome.result.as_ref().unwrap();
    assert_eq!(result.warnings, ["fixture.warned: disk almost full"]);
}

#[test]
fn secret_fields_are_masked_in_events() {
    let plugin = fixture()
        .config("API_TOKEN", "tok-123")
        .config("LEAK", "yes")
        .load();
    let outcome = plugin.apply(&ctx());
    assert_eq!(outcome.codes(), ["fixture.leak"]);
    assert_eq!(
        outcome.events[0].message,
        format!("the token is {SECRET_MASK}")
    );
    // Masking is for what deckwatch reports; the env var goes to the pod.
    assert_eq!(env_of(&outcome)["API_TOKEN"], "tok-123");
}

#[test]
fn a_panic_is_a_trap() {
    let plugin = fixture().config("MODE", "panic").load();
    let outcome = plugin.provision(&provision_req());
    assert!(outcome.result.is_none());
    assert_eq!(outcome.codes(), [code::TRAP]);
    assert_eq!(
        outcome.events[0].message,
        "provision() trapped: wasm trap: wasm `unreachable` instruction executed"
    );
}

#[test]
fn an_err_is_the_plugins_own_error() {
    let plugin = fixture().config("MODE", "error").load();
    let outcome = plugin.provision(&provision_req());
    assert!(outcome.result.is_none());
    assert_eq!(outcome.codes(), [code::UNSPECIFIED]);
    assert_eq!(
        outcome.events[0].message,
        "provision() returned an error: the fixture was asked to fail"
    );
}

#[test]
fn http_reaches_allowed_hosts() {
    let server = HttpServer::start(200, "hello from the test");
    let plugin = fixture()
        .config("HTTP_URL", format!("{}/data", server.url))
        .allowed_host("127.0.0.1")
        .load();
    let outcome = plugin.provision(&provision_req());
    let result = outcome
        .result
        .as_ref()
        .unwrap_or_else(|| panic!("{}", outcome.failure_summary()));
    assert_eq!(result.state["RESOURCE_ID"], "cache");
    assert_eq!(result.state["HTTP_STATUS"], "200");
    assert_eq!(result.state["HTTP_BODY"], "hello from the test");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "GET /data HTTP/1.1");
}

#[test]
fn http_to_a_host_not_allowed_fails_the_call() {
    let server = HttpServer::start(200, "never sent");
    let plugin = fixture()
        .config("HTTP_URL", format!("{}/data", server.url))
        .load();
    let outcome = plugin.provision(&provision_req());
    // extism refuses the request in its host function, which traps the
    // call: the plugin never sees an error it could handle.
    assert!(outcome.result.is_none());
    assert_eq!(outcome.codes(), [code::TRAP]);
    assert_eq!(
        outcome.events[0].message,
        format!(
            "provision() trapped: HTTP request to {}/data is not allowed",
            server.url
        )
    );
    assert!(server.requests().is_empty());
}

#[test]
fn a_missing_deprovision_export_succeeds() {
    let plugin = fixture().load();
    let outcome = plugin.deprovision(&ResourceDeprovisionRequest::default());
    assert!(outcome.result.is_some());
    assert!(outcome.events.is_empty());
}

#[test]
fn min_deckwatch_version_is_enforced() {
    let refused = fixture().config("MIN_DECKWATCH_VERSION", "0.8.0").load();
    let load = refused.load_outcome();
    assert!(load.refused);
    assert_eq!(load.health(), Health::Failing);
    assert_eq!(
        load.events.last().unwrap().message,
        format!("the plugin requires deckwatch 0.8.0 or newer; this is {DECKWATCH_VERSION}")
    );

    let newer = fixture()
        .config("MIN_DECKWATCH_VERSION", "0.8.0")
        .deckwatch_version("0.8.0")
        .load();
    assert!(!newer.load_outcome().refused);
    assert!(newer.apply(&ctx()).result.is_some());
}

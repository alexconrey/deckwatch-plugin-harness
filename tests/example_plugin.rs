//! The reference plugin, alexconrey/deckwatch-plugin-example, built from a
//! checkout and called the way deckwatch calls it. The tests are ignored
//! unless asked for, and need the checkout:
//!
//! ```text
//! DECKWATCH_PLUGIN_EXAMPLE_DIR=/path/to/deckwatch-plugin-example \
//!     cargo test --test example_plugin -- --include-ignored
//! ```
//!
//! CI checks out the commit pinned in `.github/workflows/ci.yml`.

mod common;

use std::path::PathBuf;
use std::sync::OnceLock;

use common::HttpServer;
use deckwatch_plugin_harness::events::Health;
use deckwatch_plugin_harness::testing::{build_plugin, Harness};
use deckwatch_plugin_sdk::{PluginContext, ProvisioningStatus, ResourceProvisionRequest};

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
/// The annotation a Deployment opts in with.
const OPT_IN: &str = "example.deckwatch.io/enabled";

fn example_wasm() -> &'static PathBuf {
    static WASM: OnceLock<PathBuf> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = std::env::var("DECKWATCH_PLUGIN_EXAMPLE_DIR").expect(
            "set DECKWATCH_PLUGIN_EXAMPLE_DIR to a checkout of alexconrey/deckwatch-plugin-example",
        );
        build_plugin(dir).unwrap_or_else(|e| panic!("{e}"))
    })
}

fn example() -> Harness {
    Harness::from_file("example", example_wasm()).unwrap()
}

fn deployment(opted_in: bool) -> PluginContext {
    let mut ctx = PluginContext {
        namespace: "shop".into(),
        deployment_name: "web".into(),
        ..Default::default()
    };
    if opted_in {
        ctx.annotations.insert(OPT_IN.into(), "true".into());
    }
    ctx
}

fn cache_request() -> ResourceProvisionRequest {
    ResourceProvisionRequest {
        resource_id: "cache".into(),
        namespace: "shop".into(),
        application_name: "shop".into(),
        ..Default::default()
    }
}

#[test]
#[ignore = "needs DECKWATCH_PLUGIN_EXAMPLE_DIR"]
fn it_loads_on_deckwatch_0_7_0_and_is_refused_by_0_6_7() {
    let plugin = example().load();
    let load = plugin.load_outcome();
    assert!(!load.refused, "{:?}", load.events);
    assert!(load.events.is_empty(), "{:?}", load.events);
    assert_eq!(plugin.metadata().name, "example");
    assert_eq!(
        plugin.metadata().min_deckwatch_version.as_deref(),
        Some("0.7.0")
    );

    let old = example().deckwatch_version("0.6.7").load();
    let load = old.load_outcome();
    assert!(load.refused);
    assert_eq!(
        load.events.last().unwrap().message,
        "the plugin requires deckwatch 0.7.0 or newer; this is 0.6.7"
    );
}

#[test]
#[ignore = "needs DECKWATCH_PLUGIN_EXAMPLE_DIR"]
fn its_skill_comes_through_and_is_valid() {
    let plugin = example().load();
    let skills: Vec<&str> = plugin
        .metadata()
        .skills
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(skills, ["example-opt-in"]);
    assert_eq!(plugin.metadata().validate_skills(), Ok(()));
}

#[test]
#[ignore = "needs DECKWATCH_PLUGIN_EXAMPLE_DIR"]
fn apply_leaves_deployments_that_did_not_opt_in_alone() {
    let outcome = example().load().apply(&deployment(false));
    let result = outcome.result.as_ref().unwrap();
    assert!(result.env_vars.is_empty());
    assert!(result.sidecars.is_empty());
    assert!(outcome.events.is_empty(), "{:?}", outcome.events);
    assert_eq!(outcome.health(), Health::Healthy);
}

#[test]
#[ignore = "needs DECKWATCH_PLUGIN_EXAMPLE_DIR"]
fn apply_injects_the_greeting_and_reports_a_bad_setting_once() {
    let plugin = example()
        .config("GREETING", "Hi")
        .config("SIDECAR_SIZE", "huge")
        .load();
    let outcome = plugin.apply(&deployment(true));
    let result = outcome
        .result
        .as_ref()
        .unwrap_or_else(|| panic!("{}", outcome.failure_summary()));
    let greeting = result
        .env_vars
        .iter()
        .find(|e| e.name == "EXAMPLE_GREETING")
        .expect("EXAMPLE_GREETING injected");
    assert_eq!(greeting.value, "Hi");

    // One event, though the SDK also copied it into `warnings`.
    assert_eq!(outcome.codes(), ["example.config_invalid"]);
    assert_eq!(
        outcome.events[0].message,
        r#"SIDECAR_SIZE: "huge" is not one of small, medium, large; using small"#
    );
    assert_eq!(
        outcome.events[0].hint.as_deref(),
        Some("Fix SIDECAR_SIZE in the plugin's settings")
    );
    assert_eq!(outcome.health(), Health::Degraded);
}

#[test]
#[ignore = "needs DECKWATCH_PLUGIN_EXAMPLE_DIR"]
fn provision_calls_the_webhook_with_the_token_trace_and_clock() {
    let server = HttpServer::start(204, "");
    let plugin = example()
        .config("WEBHOOK_URL", format!("{}/hook", server.url))
        .config("API_TOKEN", "tok-123")
        .allowed_host("127.0.0.1")
        .traceparent(TRACEPARENT)
        .clock(1_700_000_000)
        .load();
    let outcome = plugin.provision(&cache_request());
    let result = outcome
        .result
        .as_ref()
        .unwrap_or_else(|| panic!("{}", outcome.failure_summary()));
    assert!(matches!(result.status, ProvisioningStatus::Available));
    assert_eq!(result.state["EXAMPLE_CACHE_STATUS"], "available");
    assert_eq!(outcome.codes(), ["example.cache_ready"]);
    assert_eq!(outcome.health(), Health::Healthy);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let hook = &requests[0];
    assert_eq!(hook.line, "POST /hook HTTP/1.1");
    assert_eq!(hook.header("authorization"), Some("Bearer tok-123"));
    assert_eq!(hook.header("traceparent"), Some(TRACEPARENT));
    let body: serde_json::Value = serde_json::from_str(&hook.body).unwrap();
    assert_eq!(body["event"], "cache.provisioned");
    assert_eq!(body["resource_id"], "cache");
    assert_eq!(body["sent_at"], 1_700_000_000, "the clock is the host's");
}

#[test]
#[ignore = "needs DECKWATCH_PLUGIN_EXAMPLE_DIR"]
fn a_failing_webhook_is_a_retryable_warning() {
    let server = HttpServer::start(503, "down");
    let plugin = example()
        .config("WEBHOOK_URL", format!("{}/hook", server.url))
        .allowed_host("127.0.0.1")
        .load();
    let outcome = plugin.provision(&cache_request());
    assert!(outcome.result.is_some(), "{}", outcome.failure_summary());
    let warning = outcome
        .event("example.webhook_failed")
        .expect("webhook failure reported");
    assert_eq!(warning.message, "the webhook answered HTTP 503");
    assert!(warning.retryable);
    assert_eq!(outcome.health(), Health::Degraded);
}

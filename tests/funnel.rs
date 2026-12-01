//! The call path against real extism calls, with the WebAssembly-text
//! fixtures. Ported from deckwatch v0.7.0's `src/plugins_funnel_tests.rs`;
//! the tests of deckwatch's spans, logs, metrics and Kubernetes handling
//! stay there.

use std::sync::Arc;
use std::time::Duration;

use deckwatch_plugin_harness::events::{Health, SECRET_MASK};
use deckwatch_plugin_harness::fixture::{Behavior, FixturePlugin};
use deckwatch_plugin_harness::runtime::{
    self, CallOutcome, Export, Host, PluginSpec, DECKWATCH_VERSION,
};
use deckwatch_plugin_harness::testing::Harness;
use deckwatch_plugin_sdk::telemetry::code;
use deckwatch_plugin_sdk::{
    ConfigField, ConfigFieldType, EventSeverity, PluginContext, PluginEvent, PluginResult,
    ResourceDeprovisionRequest,
};

fn ctx() -> PluginContext {
    PluginContext {
        namespace: "shop".into(),
        deployment_name: "web".into(),
        ..Default::default()
    }
}

fn apply_with(spec: &PluginSpec, host: &Host) -> CallOutcome<PluginResult> {
    runtime::run_apply(spec, &ctx(), host)
}

fn apply(behavior: Behavior) -> CallOutcome<PluginResult> {
    let spec = FixturePlugin::new()
        .export("apply", behavior)
        .spec("fixture");
    apply_with(&spec, &Host::default())
}

fn only_event<T>(outcome: &CallOutcome<T>) -> &PluginEvent {
    assert_eq!(outcome.events.len(), 1, "{:?}", outcome.events);
    &outcome.events[0]
}

// ── Results and events ───────────────────────────────────────────────────────

#[test]
fn apply_returns_the_result_and_its_events() {
    let outcome = apply(Behavior::output(
        r#"{"env_vars":[{"name":"DB_HOST","value":"db"}],
            "warnings":["tag missing"],
            "events":[{"severity":"info","code":"fixture.ready","message":"configured"}]}"#,
    ));
    let result = outcome.result.as_ref().expect("call succeeded");
    assert_eq!(result.env_vars[0].name, "DB_HOST");
    assert!(result.events.is_empty(), "events live on the outcome");
    assert_eq!(outcome.codes(), vec![code::UNSPECIFIED, "fixture.ready"]);
    assert_eq!(outcome.health(), Health::Degraded);
    assert_eq!(outcome.plugin, "fixture");
    assert_eq!(outcome.export, Export::Apply);
}

#[test]
fn a_quiet_successful_call_is_healthy() {
    let outcome = apply(Behavior::output("{}"));
    assert!(outcome.result.is_some());
    assert!(outcome.events.is_empty());
    assert_eq!(outcome.health(), Health::Healthy);
}

/// SDK 0.10.0 helpers copy each event into `errors`/`warnings`; it must be
/// reported once.
#[test]
fn sdk_legacy_copies_are_reported_once() {
    let outcome = apply(Behavior::output(
        r#"{"errors":["fixture.denied: AccessDenied"],
            "events":[{"severity":"error","code":"fixture.denied","message":"AccessDenied","retryable":true}]}"#,
    ));
    let e = only_event(&outcome);
    assert_eq!(e.code, "fixture.denied");
    assert!(e.retryable);
    assert_eq!(
        outcome.health(),
        Health::Failing,
        "an error event means failing"
    );
    assert!(outcome.result.is_some(), "but the result is still usable");
}

#[test]
fn deprovision_messages_lose_the_sdk_copies_of_their_events() {
    let spec = FixturePlugin::new()
        .export(
            "deprovision",
            Behavior::output(
                r#"{"message":"kept the bucket; fixture.kept: data retained",
                    "events":[{"severity":"info","code":"fixture.kept","message":"data retained"}]}"#,
            ),
        )
        .spec("fixture");
    let outcome = runtime::run_deprovision(
        &spec,
        &ResourceDeprovisionRequest::default(),
        &Host::default(),
    );
    let messages: Vec<&str> = outcome.events.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(messages, ["data retained", "kept the bucket"]);
}

// ── Host-detected failures ───────────────────────────────────────────────────

#[test]
fn a_trap_is_plugin_trap() {
    let outcome = apply(Behavior::Trap);
    assert!(outcome.result.is_none());
    let e = only_event(&outcome);
    assert_eq!(e.code, code::TRAP);
    assert_eq!(e.severity, EventSeverity::Error);
    assert!(e.message.contains("unreachable"), "{}", e.message);
    assert!(!e.message.contains("backtrace"), "{}", e.message);
    assert_eq!(outcome.health(), Health::Failing);
    assert_eq!(
        outcome.failure_summary(),
        format!("{}: {}", e.code, e.message)
    );
}

#[test]
fn running_past_the_time_limit_is_plugin_timeout() {
    let spec = FixturePlugin::new()
        .export("apply", Behavior::Spin)
        .spec("spinner");
    let host = Host {
        call_timeout: Some(Duration::from_millis(200)),
        ..Default::default()
    };
    let outcome = apply_with(&spec, &host);
    assert!(outcome.result.is_none());
    let e = only_event(&outcome);
    assert_eq!(e.code, code::TIMEOUT);
    assert_eq!(
        e.message,
        "apply() was stopped after running past its time limit"
    );
}

#[test]
fn error_set_text_is_the_plugins_own_error() {
    let outcome = apply(Behavior::Fail("could not reach the AWS API".into()));
    assert!(outcome.result.is_none());
    let e = only_event(&outcome);
    assert_eq!(e.code, code::UNSPECIFIED);
    assert_eq!(e.severity, EventSeverity::Error);
    assert_eq!(
        e.message,
        "apply() returned an error: could not reach the AWS API"
    );
}

#[test]
fn a_missing_required_export_is_load_failed() {
    let spec = FixturePlugin::new()
        .export("metadata", Behavior::output("{}"))
        .spec("no-apply");
    let outcome = apply_with(&spec, &Host::default());
    assert!(outcome.result.is_none());
    let e = only_event(&outcome);
    assert_eq!(e.code, code::LOAD_FAILED);
    assert_eq!(e.message, "the plugin has no `apply` export");
}

#[test]
fn a_missing_deprovision_export_is_success() {
    let spec = FixturePlugin::new()
        .export("apply", Behavior::output("{}"))
        .spec("no-deprovision");
    let outcome = runtime::run_deprovision(
        &spec,
        &ResourceDeprovisionRequest::default(),
        &Host::default(),
    );
    assert!(outcome.result.is_some());
    assert!(outcome.events.is_empty());
}

#[test]
fn a_module_that_does_not_compile_is_load_failed() {
    let mut spec = FixturePlugin::new().spec("broken");
    spec.wasm = Arc::new(b"(module (func".to_vec());
    let outcome = apply_with(&spec, &Host::default());
    let e = only_event(&outcome);
    assert_eq!(e.code, code::LOAD_FAILED);
    assert!(
        e.message.starts_with("the WASM module failed to load: "),
        "{}",
        e.message
    );
    assert!(outcome.result.is_none());
}

#[test]
fn unreadable_output_is_output_invalid_with_the_serde_path() {
    let outcome = apply(Behavior::output(
        r#"{"env_vars":[{"name":"A"},{"name":7}]}"#,
    ));
    assert!(outcome.result.is_none());
    let e = only_event(&outcome);
    assert_eq!(e.code, code::OUTPUT_INVALID);
    assert!(
        e.message
            .starts_with("apply() returned output deckwatch can't read: env_vars[1].name: "),
        "{}",
        e.message
    );
}

#[test]
fn output_that_is_not_json_is_output_invalid() {
    let outcome = apply(Behavior::output("this is not json"));
    assert!(outcome.result.is_none());
    let e = only_event(&outcome);
    assert_eq!(e.code, code::OUTPUT_INVALID);
    assert!(e.message.contains("not valid JSON"), "{}", e.message);
}

/// One malformed event costs only itself: the result and the other events
/// survive, and the bad one is reported with its path.
#[test]
fn a_malformed_event_costs_only_itself() {
    let outcome = apply(Behavior::output(
        r#"{"env_vars":[{"name":"A","value":"1"}],
            "events":[{"severity":"warning","code":"fixture.ok","message":"fine"},
                      {"severity":"warning","code":"fixture.bad","message":42}]}"#,
    ));
    let result = outcome.result.as_ref().expect("result kept");
    assert_eq!(result.env_vars.len(), 1);
    assert_eq!(outcome.codes(), vec![code::OUTPUT_INVALID, "fixture.ok"]);
    assert!(
        outcome.events[0]
            .message
            .starts_with("ignored a malformed event: events[1].message: "),
        "{}",
        outcome.events[0].message
    );
}

#[test]
fn plugin_events_using_reserved_codes_are_moved_to_the_plugins_namespace() {
    let outcome = apply(Behavior::output(
        r#"{"events":[{"severity":"error","code":"plugin.k8s_apply_failed","message":"spoofed"}]}"#,
    ));
    assert_eq!(only_event(&outcome).code, "fixture.k8s_apply_failed");
}

#[test]
fn only_the_first_events_are_kept() {
    let events: Vec<String> = (0..25)
        .map(|i| format!(r#"{{"severity":"info","code":"fixture.n","message":"n{i}"}}"#))
        .collect();
    let outcome = apply(Behavior::output(format!(
        r#"{{"events":[{}]}}"#,
        events.join(",")
    )));
    assert_eq!(outcome.events.len(), 20);
    assert_eq!(outcome.dropped, 5);
}

// ── Secrets ──────────────────────────────────────────────────────────────────

fn secret_plugin(behavior: Behavior, stored: &str) -> PluginSpec {
    let mut spec = FixturePlugin::new().export("apply", behavior).spec("aws");
    spec.metadata.config_schema = vec![ConfigField {
        key: "AWS_SECRET_ACCESS_KEY".into(),
        label: "Secret key".into(),
        field_type: ConfigFieldType::Secret,
        ..Default::default()
    }];
    spec.config
        .insert("AWS_SECRET_ACCESS_KEY".into(), stored.into());
    spec.config.insert("AWS_REGION".into(), "us-west-2".into());
    spec
}

/// Whatever form the host passed the secret in (plaintext, or ciphertext
/// while deckwatch#251 is open) is masked in every event field. The
/// "cipher" here is a stand-in for deckwatch's AES-GCM.
#[test]
fn secret_config_values_are_masked_wherever_the_plugin_echoes_them() {
    let ciphertext = format!("enc:{}", "wJalrXUtnFEMI".chars().rev().collect::<String>());
    let host = Host {
        decrypt: Some(Arc::new(|stored: &str| {
            stored
                .strip_prefix("enc:")
                .map(|c| c.chars().rev().collect())
        })),
        ..Default::default()
    };
    for stored in ["wJalrXUtnFEMI", ciphertext.as_str()] {
        let output = format!(
            r#"{{"errors":["signature mismatch for wJalrXUtnFEMI"],
                "warnings":["config was {stored}"],
                "events":[{{"severity":"error","code":"aws.denied","message":"key wJalrXUtnFEMI",
                            "hint":"rotate {stored}","resource_id":"wJalrXUtnFEMI"}}]}}"#
        );
        let spec = secret_plugin(Behavior::output(output), stored);
        let outcome = apply_with(&spec, &host);
        let all = format!("{:?}", outcome.events);
        assert!(!all.contains("wJalrXUtnFEMI"), "{all}");
        assert!(!all.contains(&ciphertext), "{all}");
        assert!(all.contains(SECRET_MASK), "{all}");
    }
}

#[test]
fn secrets_are_masked_in_the_plugins_own_error_text() {
    let spec = secret_plugin(
        Behavior::Fail("bad key s3cr3t-value".into()),
        "s3cr3t-value",
    );
    let outcome = apply_with(&spec, &Host::default());
    let e = only_event(&outcome);
    assert_eq!(
        e.message,
        format!("apply() returned an error: bad key {SECRET_MASK}")
    );
}

#[test]
fn refusing_to_pass_deckwatchs_own_secrets_is_a_policy_rejection() {
    let mut spec = FixturePlugin::new()
        .export("apply", Behavior::output("{}"))
        .spec("greedy");
    spec.inherit_env_keys = vec!["DECKWATCH_ENCRYPTION_KEY".into()];
    let outcome = apply_with(&spec, &Host::default());
    let e = only_event(&outcome);
    assert_eq!(e.code, code::POLICY_REJECTED);
    assert_eq!(e.severity, EventSeverity::Warning);
    assert_eq!(
        e.message,
        "deckwatch did not pass DECKWATCH_ENCRYPTION_KEY to the plugin: it is one of deckwatch's own secrets"
    );
    assert_eq!(outcome.health(), Health::Degraded);
}

// ── Loading ──────────────────────────────────────────────────────────────────

#[test]
fn a_plugin_without_metadata_loads_with_defaults() {
    let wasm = FixturePlugin::new()
        .export("apply", Behavior::output("{}"))
        .wasm();
    let plugin = Harness::new("bare", wasm).load();
    let load = plugin.load_outcome();
    assert!(!load.refused);
    assert!(load.events.is_empty());
    assert_eq!(load.metadata.name, "bare");
    assert!(plugin.apply(&ctx()).result.is_some());
}

#[test]
fn a_failing_metadata_still_loads_and_is_reported() {
    let wasm = FixturePlugin::new()
        .export("metadata", Behavior::Trap)
        .export("apply", Behavior::output("{}"))
        .wasm();
    let plugin = Harness::new("shaky", wasm).load();
    let load = plugin.load_outcome();
    assert!(!load.refused);
    assert_eq!(load.metadata.name, "shaky");
    assert_eq!(load.events[0].code, code::TRAP);
    assert_eq!(load.health(), Health::Failing);
    assert!(plugin.apply(&ctx()).result.is_some());
}

#[test]
fn a_plugin_needing_a_newer_deckwatch_is_refused() {
    let wasm = FixturePlugin::new()
        .export(
            "metadata",
            Behavior::output(
                r#"{"name":"future","version":"2.0.0","min_deckwatch_version":"0.9.0"}"#,
            ),
        )
        .wasm();
    let load = Harness::new("future", wasm.clone()).load();
    let outcome = load.load_outcome();
    assert!(outcome.refused);
    assert_eq!(outcome.events.len(), 1);
    assert_eq!(outcome.events[0].code, code::LOAD_FAILED);
    assert_eq!(
        outcome.events[0].message,
        format!("the plugin requires deckwatch 0.9.0 or newer; this is {DECKWATCH_VERSION}")
    );

    let newer = Harness::new("future", wasm)
        .deckwatch_version("0.9.0")
        .load();
    assert!(!newer.load_outcome().refused);
    assert_eq!(newer.metadata().version, "2.0.0");
}

/// `skills` (SDK 0.10.2) come through `load` as the plugin returned them.
/// deckwatch v0.7.0's own types drop the field, and it serves no skills.
#[test]
fn metadata_skills_come_through() {
    let wasm = FixturePlugin::new()
        .export(
            "metadata",
            Behavior::output(
                r#"{"name":"vault","skills":[{"name":"vault-opt-in","files":[{"path":"SKILL.md","content":"---\nname: vault-opt-in\ndescription: d\n---\n"}]}]}"#,
            ),
        )
        .wasm();
    let plugin = Harness::new("vault", wasm).load();
    assert!(plugin.load_outcome().events.is_empty());
    assert_eq!(plugin.metadata().skills[0].name, "vault-opt-in");
    assert_eq!(plugin.metadata().validate_skills(), Ok(()));
}

#[test]
#[should_panic(expected = "deckwatch refused to load `future`")]
fn calling_a_refused_plugin_panics() {
    let wasm = FixturePlugin::new()
        .export(
            "metadata",
            Behavior::output(r#"{"name":"future","min_deckwatch_version":"99.0.0"}"#),
        )
        .export("apply", Behavior::output("{}"))
        .wasm();
    Harness::new("future", wasm).load().apply(&ctx());
}

/// `name` is the one field `PluginMetadata` requires. Without it the output
/// can't be read, so the plugin loads with defaults and its
/// `min_deckwatch_version` is never seen.
#[test]
fn metadata_without_a_name_loads_with_defaults_and_skips_the_version_check() {
    let wasm = FixturePlugin::new()
        .export(
            "metadata",
            Behavior::output(r#"{"min_deckwatch_version":"99.0.0"}"#),
        )
        .export("apply", Behavior::output("{}"))
        .wasm();
    let plugin = Harness::new("nameless", wasm).load();
    let load = plugin.load_outcome();
    assert!(!load.refused);
    assert_eq!(load.metadata.name, "nameless");
    assert_eq!(load.metadata.min_deckwatch_version, None);
    assert_eq!(load.events.len(), 1);
    assert_eq!(load.events[0].code, code::OUTPUT_INVALID);
    assert_eq!(
        load.events[0].message,
        "metadata() returned output deckwatch can't read: missing field `name`"
    );
    assert!(plugin.apply(&ctx()).result.is_some());
}

// ── Parsing leniency ─────────────────────────────────────────────────────────

/// deckwatch v0.7.0 defaults each field of an event's `object`.
#[test]
fn an_event_object_may_leave_out_fields() {
    let outcome = apply(Behavior::output(
        r#"{"events":[{"severity":"info","code":"fixture.job","message":"started",
                       "object":{"kind":"Job","name":"warmup"}}]}"#,
    ));
    let e = only_event(&outcome);
    assert_eq!(e.code, "fixture.job");
    let object = e.object.as_ref().expect("object kept");
    assert_eq!(
        (
            object.api_version.as_str(),
            object.kind.as_str(),
            object.name.as_str()
        ),
        ("", "Job", "warmup")
    );
}

/// deckwatch v0.7.0 defaults an MCP tuning field's `description`.
#[test]
fn a_tuning_field_may_leave_out_its_description() {
    let wasm = FixturePlugin::new()
        .export(
            "metadata",
            Behavior::output(
                r#"{"name":"tuned","mcp_tuning_fields":[{"key":"STYLE","label":"Style","placeholder":"terse"}]}"#,
            ),
        )
        .wasm();
    let plugin = Harness::new("tuned", wasm).load();
    let load = plugin.load_outcome();
    assert!(load.events.is_empty(), "{:?}", load.events);
    assert_eq!(load.metadata.mcp_tuning_fields[0].description, "");
}

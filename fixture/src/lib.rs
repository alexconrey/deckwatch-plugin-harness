//! The plugin the harness's tests build and call (`tests/plugin.rs`).
//!
//! Each export reports what it was given, so a test can check what the
//! harness passed: `apply()` returns config values, the clock and parts of
//! its context as env vars, and `provision()` returns what it fetched as
//! state. Config keys switch on the cases a test needs (a warning, a leaked
//! secret, a panic, an error, an HTTP call). There is no `deprovision`
//! export, so calling it tests the optional-export path.

use deckwatch_plugin_sdk::{
    include_skill, now, ConfigField, ConfigFieldType, EnvVarSpec, PluginContext, PluginMetadata,
    PluginResult, ResourceProvisionRequest, ResourceProvisionResult,
};
use extism_pdk::{config, http, plugin_fn, Error, FnResult, HttpRequest, Json};

/// Config keys `apply()` returns as env vars of the same name, when set.
const ECHOED: [&str; 5] = ["STATIC", "ROLE", "TOKEN", "API_TOKEN", "CURRENT_TIMESTAMP"];

fn get(key: &str) -> Option<String> {
    config::get(key).ok().flatten()
}

/// `name` is `SELF_NAME`, or empty so the host uses the configured name.
/// `min_deckwatch_version` is `MIN_DECKWATCH_VERSION`. `API_TOKEN` is a
/// secret field. `skills` holds one skill, `fixture-check`.
#[plugin_fn]
pub fn metadata() -> FnResult<Json<PluginMetadata>> {
    Ok(Json(PluginMetadata {
        name: get("SELF_NAME").unwrap_or_default(),
        version: env!("CARGO_PKG_VERSION").into(),
        config_schema: vec![ConfigField {
            key: "API_TOKEN".into(),
            label: "API token".into(),
            field_type: ConfigFieldType::Secret,
            ..Default::default()
        }],
        min_deckwatch_version: get("MIN_DECKWATCH_VERSION"),
        skills: vec![include_skill!("skills/fixture-check")],
        ..Default::default()
    }))
}

/// Env vars: each [`ECHOED`] key that is set, `NOW` (the `now()` host
/// function), `NAMESPACE`, and `TRACE_CONTEXT` when the request has one.
/// `WARN` reports a warning with that message; `LEAK` reports an error that
/// quotes `API_TOKEN`.
#[plugin_fn]
pub fn apply(Json(ctx): Json<PluginContext>) -> FnResult<Json<PluginResult>> {
    let mut result = PluginResult::default();
    for key in ECHOED {
        if let Some(value) = get(key) {
            result.env_vars.push(EnvVarSpec::value(key, value));
        }
    }
    result
        .env_vars
        .push(EnvVarSpec::value("NOW", now().to_string()));
    result
        .env_vars
        .push(EnvVarSpec::value("NAMESPACE", ctx.namespace.clone()));
    if let Some(trace_context) = &ctx.trace_context {
        result
            .env_vars
            .push(EnvVarSpec::value("TRACE_CONTEXT", trace_context.clone()));
    }
    if let Some(message) = get("WARN") {
        result.warn("fixture.warned", message);
    }
    if let (Some(token), Some(_)) = (get("API_TOKEN"), get("LEAK")) {
        result.error("fixture.leak", format!("the token is {token}"));
    }
    Ok(Json(result))
}

/// `MODE=panic` panics and `MODE=error` returns an error. Otherwise the state
/// holds `RESOURCE_ID`, and, when `HTTP_URL` is set, the `HTTP_STATUS` and
/// `HTTP_BODY` of a GET to it.
#[plugin_fn]
pub fn provision(
    Json(req): Json<ResourceProvisionRequest>,
) -> FnResult<Json<ResourceProvisionResult>> {
    match get("MODE").as_deref() {
        Some("panic") => panic!("the fixture was asked to panic"),
        Some("error") => return Err(Error::msg("the fixture was asked to fail").into()),
        _ => {}
    }
    let mut result = ResourceProvisionResult::default();
    result
        .state
        .insert("RESOURCE_ID".into(), req.resource_id.clone());
    if let Some(url) = get("HTTP_URL") {
        let response = http::request::<()>(&HttpRequest::new(&url), None)?;
        result
            .state
            .insert("HTTP_STATUS".into(), response.status_code().to_string());
        result.state.insert(
            "HTTP_BODY".into(),
            String::from_utf8_lossy(&response.body()).into_owned(),
        );
    }
    Ok(Json(result))
}

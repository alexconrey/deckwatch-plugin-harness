//! deckwatch's plugin runtime as a library.
//!
//! deckwatch runs plugins: WebAssembly modules built against
//! [`deckwatch_plugin_sdk`] and called through [extism](https://extism.org).
//! This crate is the code that does it, extracted from deckwatch, so a
//! plugin's tests can run the plugin exactly the way deckwatch will, and
//! deckwatch can run plugins with this same code.
//!
//! - [`runtime`]: building the extism manifest (config, inherited env and
//!   files, `allowed_hosts`, the time limit), the `now` host function,
//!   calling an export, classifying failures (`plugin.trap`,
//!   `plugin.timeout`, `plugin.output_invalid`, …), parsing the output, and
//!   loading a plugin (`metadata()` and `min_deckwatch_version`).
//! - [`events`]: turning what a call produced into the events deckwatch
//!   reports: sanitized, secrets masked, codes namespaced, the SDK's legacy
//!   copies de-duplicated, ordered and capped.
//! - [`text`]: URL credential redaction and control-byte stripping.
//! - [`testing`]: building a plugin crate for `wasm32-unknown-unknown`,
//!   loading it with a test environment, and calling it.
//! - [`fixture`]: small plugins written in WebAssembly text, for testing a
//!   host.
//!
//! The behaviour is deckwatch v0.7.0's ([`runtime::DECKWATCH_VERSION`]).

pub mod events;
pub mod fixture;
pub mod runtime;
pub mod testing;
pub mod text;

/// The SDK release the harness reads plugin output with, and whose request
/// types it takes. A plugin on another SDK tag builds its test inputs with
/// these types (`deckwatch_plugin_harness::deckwatch_plugin_sdk::PluginContext`),
/// since its own copy of the SDK is a different crate to Rust.
pub use deckwatch_plugin_sdk;

/// The README's Rust examples, compiled as doctests so they can't go stale.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

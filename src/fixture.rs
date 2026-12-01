//! Fixture plugins written in WebAssembly text, for testing the host side.
//!
//! These are real extism plugins: each export either returns a fixed JSON
//! document, logs through the PDK first, reports an error the way
//! `extism_pdk` does, traps, or spins forever. wasmtime (built with its
//! default `wat` feature) compiles the text directly, so no toolchain or
//! checked-in binaries are needed.
//!
//! Extracted from deckwatch v0.7.0 (`src/plugin_fixture.rs`); the modules
//! are unchanged. To test a plugin you wrote, build it instead
//! ([`crate::testing::build_plugin`]).
//!
//! ```no_run
//! use deckwatch_plugin_harness::fixture::{Behavior, FixturePlugin};
//!
//! let wasm = FixturePlugin::new()
//!     .export("apply", Behavior::output(r#"{"errors":["boom"]}"#))
//!     .export("provision", Behavior::Trap)
//!     .wasm();
//! ```

use std::fmt::Write as _;
use std::sync::Arc;

use deckwatch_plugin_sdk::PluginMetadata;

use crate::runtime::PluginSpec;

/// What one export of a fixture plugin does when called.
#[derive(Debug, Clone)]
pub enum Behavior {
    /// Log each `(level, line)` through the PDK, then return `output`.
    Output {
        logs: Vec<(LogLevel, String)>,
        output: String,
    },
    /// Log the call's input at info level through the PDK, then return
    /// `output`. Lets a test see exactly what the host sent.
    LogInputThenOutput(String),
    /// Report `message` through `error_set` and return 1, which is what
    /// `extism_pdk` does when a `#[plugin_fn]` returns `Err`.
    Fail(String),
    /// Execute `unreachable` (what a Rust panic compiles to).
    Trap,
    /// Loop forever, for timeout tests.
    Spin,
}

impl Behavior {
    /// Return `json` as the export's output.
    pub fn output(json: impl Into<String>) -> Self {
        Self::Output {
            logs: Vec::new(),
            output: json.into(),
        }
    }

    /// Log each `(level, line)`, then return `json`.
    pub fn logs_then_output(logs: &[(LogLevel, &str)], json: impl Into<String>) -> Self {
        Self::Output {
            logs: logs.iter().map(|(l, s)| (*l, s.to_string())).collect(),
            output: json.into(),
        }
    }
}

/// The PDK log function a fixture calls.
#[derive(Debug, Clone, Copy)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    fn import(self) -> &'static str {
        match self {
            Self::Info => "$log_info",
            Self::Warn => "$log_warn",
            Self::Error => "$log_error",
        }
    }
}

/// Builder for a fixture plugin module.
#[derive(Debug, Clone, Default)]
pub struct FixturePlugin {
    exports: Vec<(String, Behavior)>,
}

impl FixturePlugin {
    /// A module with no exports.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an export called `name` that does `behavior`.
    pub fn export(mut self, name: &str, behavior: Behavior) -> Self {
        self.exports.push((name.to_string(), behavior));
        self
    }

    /// The module as WebAssembly text. extism accepts it as-is.
    pub fn wat(&self) -> String {
        // Every string the module needs lives in its own memory as a data
        // segment; `$put` copies one into extism memory and returns the
        // handle that the PDK functions take.
        let mut data = String::new();
        let mut funcs = String::new();
        let mut offset = 0usize;
        let mut place = |s: &str, data: &mut String| -> (usize, usize) {
            let at = offset;
            let _ = writeln!(data, "  (data (i32.const {at}) \"{}\")", wat_escape(s));
            offset += s.len().max(1);
            (at, s.len())
        };

        for (name, behavior) in &self.exports {
            let mut body = String::new();
            match behavior {
                Behavior::Output { logs, output } => {
                    for (level, line) in logs {
                        let (at, len) = place(line, &mut data);
                        let _ = writeln!(
                            body,
                            "    (call {} (call $put (i32.const {at}) (i32.const {len})))",
                            level.import()
                        );
                    }
                    let (at, len) = place(output, &mut data);
                    let _ = writeln!(
                        body,
                        "    (call $output_set (call $put (i32.const {at}) (i32.const {len})) (i64.const {len}))\n    (i32.const 0)"
                    );
                }
                Behavior::LogInputThenOutput(output) => {
                    let (at, len) = place(output, &mut data);
                    let _ = writeln!(
                        body,
                        "    (call $log_info (call $put_input))\n    (call $output_set (call $put (i32.const {at}) (i32.const {len})) (i64.const {len}))\n    (i32.const 0)"
                    );
                }
                Behavior::Fail(message) => {
                    let (at, len) = place(message, &mut data);
                    let _ = writeln!(
                        body,
                        "    (call $error_set (call $put (i32.const {at}) (i32.const {len})))\n    (i32.const 1)"
                    );
                }
                Behavior::Trap => body.push_str("    unreachable\n"),
                Behavior::Spin => body.push_str("    (loop $l (br $l))\n    (i32.const 0)\n"),
            }
            let _ = writeln!(
                funcs,
                "  (func (export \"{}\") (result i32)\n{body}  )",
                wat_escape(name)
            );
        }

        format!(
            r#"(module
  (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
  (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
  (import "extism:host/env" "output_set" (func $output_set (param i64 i64)))
  (import "extism:host/env" "error_set" (func $error_set (param i64)))
  (import "extism:host/env" "log_info" (func $log_info (param i64)))
  (import "extism:host/env" "log_warn" (func $log_warn (param i64)))
  (import "extism:host/env" "log_error" (func $log_error (param i64)))
  (import "extism:host/env" "input_length" (func $input_length (result i64)))
  (import "extism:host/env" "input_load_u8" (func $input_load_u8 (param i64) (result i32)))
  (memory 1)
{data}
  ;; Copy `len` bytes at `src` in this module's memory into a fresh extism
  ;; allocation and return its handle.
  (func $put (param $src i32) (param $len i32) (result i64)
    (local $h i64) (local $i i32)
    (local.set $h (call $alloc (i64.extend_i32_u (local.get $len))))
    (block $done
      (loop $copy
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (call $store_u8
          (i64.add (local.get $h) (i64.extend_i32_u (local.get $i)))
          (i32.load8_u (i32.add (local.get $src) (local.get $i))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $copy)))
    (local.get $h))
  ;; Copy the call's input into a fresh extism allocation.
  (func $put_input (result i64)
    (local $h i64) (local $n i64) (local $i i64)
    (local.set $n (call $input_length))
    (local.set $h (call $alloc (local.get $n)))
    (block $done
      (loop $copy
        (br_if $done (i64.ge_u (local.get $i) (local.get $n)))
        (call $store_u8
          (i64.add (local.get $h) (local.get $i))
          (call $input_load_u8 (local.get $i)))
        (local.set $i (i64.add (local.get $i) (i64.const 1)))
        (br $copy)))
    (local.get $h))
{funcs})"#
        )
    }

    /// The module's bytes: the WebAssembly text, which extism compiles.
    pub fn wasm(&self) -> Vec<u8> {
        self.wat().into_bytes()
    }

    /// A [`PluginSpec`] running this module, registered as `name`, with no
    /// settings and the metadata deckwatch starts a plugin with (its name and
    /// version `0.0.1-fixture`).
    pub fn spec(&self, name: &str) -> PluginSpec {
        PluginSpec {
            name: name.to_string(),
            wasm: Arc::new(self.wasm()),
            metadata: PluginMetadata {
                name: name.to_string(),
                version: "0.0.1-fixture".to_string(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

/// Escape a string for a WAT string literal: printable ASCII except `"` and
/// `\` passes through, everything else becomes `\hh` byte escapes.
fn wat_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\' {
            out.push(b as char);
        } else {
            let _ = write!(out, "\\{b:02x}");
        }
    }
    out
}

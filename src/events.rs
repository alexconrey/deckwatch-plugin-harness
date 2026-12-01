//! How a plugin call's problems become the events deckwatch reports:
//! sanitizing, secret masking, code namespacing, de-duplicating the SDK's
//! legacy copies, ordering and capping.
//!
//! Extracted from deckwatch v0.7.0 (`src/plugin_events.rs`); behaviour is
//! unchanged. Two signatures differ: [`SecretScrubber::new`] takes a
//! [`Decrypt`] function where deckwatch takes its encryption key, and
//! [`Health`] has no serde derives.

use std::borrow::Cow;

use deckwatch_plugin_sdk::telemetry::code;
use deckwatch_plugin_sdk::{EventSeverity, KubernetesObjectRef, PluginEvent};

use crate::text::{percent_encode, redact_urls_in_text, strip_control_bytes};

/// Longest message kept, in bytes. Longer text is cut at a character
/// boundary and ends with [`TRUNCATION_MARKER`].
pub const MAX_MESSAGE_BYTES: usize = 2048;
/// Longest hint kept, in bytes.
pub const MAX_HINT_BYTES: usize = 512;
/// Longest event code kept, in bytes.
pub const MAX_CODE_BYTES: usize = 128;
/// Longest resource id or object reference field kept (a Kubernetes name is
/// at most 253 bytes).
pub const MAX_NAME_BYTES: usize = 253;
/// Most events kept from one plugin call. Host events are kept first, then
/// the plugin's own, most severe first.
pub const MAX_EVENTS_PER_CALL: usize = 20;
/// Replaces every occurrence of a secret config value.
pub const SECRET_MASK: &str = "********";
/// Appended to text that was cut short.
pub const TRUNCATION_MARKER: &str = " ...[truncated]";

/// `Unknown` (a severity from a newer SDK) counts as `Warning`.
pub fn effective_severity(s: EventSeverity) -> EventSeverity {
    match s {
        EventSeverity::Info | EventSeverity::Warning | EventSeverity::Error => s,
        _ => EventSeverity::Warning,
    }
}

pub(crate) fn severity_rank(s: EventSeverity) -> u8 {
    match effective_severity(s) {
        EventSeverity::Error => 2,
        EventSeverity::Info => 0,
        _ => 1,
    }
}

/// The severity as deckwatch writes it: `error`, `warning` or `info`.
pub fn severity_str(s: EventSeverity) -> &'static str {
    match effective_severity(s) {
        EventSeverity::Error => "error",
        EventSeverity::Info => "info",
        _ => "warning",
    }
}

/// The state one call (or a set of calls) leaves a plugin in; deckwatch
/// shows it on the plugin's status row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Health {
    /// No warnings or errors.
    #[default]
    Healthy,
    /// The call worked but reported warnings.
    Degraded,
    /// The call failed, or reported an error.
    Failing,
}

impl Health {
    /// The health as deckwatch writes it: `healthy`, `degraded` or
    /// `failing`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Failing => "failing",
        }
    }

    /// The health implied by a list of events: the worst of them, where an
    /// error event means failing, a warning (or unknown severity) degraded
    /// and an info event healthy.
    pub fn from_events(events: &[PluginEvent]) -> Self {
        events
            .iter()
            .map(|e| match effective_severity(e.severity) {
                EventSeverity::Error => Self::Failing,
                EventSeverity::Info => Self::Healthy,
                _ => Self::Degraded,
            })
            .max()
            .unwrap_or(Self::Healthy)
    }
}

/// A decryption function for stored secret values, so the scrubber can mask
/// a secret's plaintext as well as the form the host passed. deckwatch uses
/// its AES-GCM settings key here; tests usually pass none.
pub type Decrypt<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Masks the secret values the host passed to one plugin call.
///
/// Built from the config the call actually received: the value of every
/// field the plugin's `config_schema` marks `secret`, plus values read from
/// files (`inherit_env_file_keys`). Each value is also matched decrypted
/// (when a [`Decrypt`] is given and succeeds), JSON-escaped and
/// percent-encoded, which is how it shows up when a plugin echoes a request
/// body or URL.
#[derive(Debug, Clone, Default)]
pub struct SecretScrubber {
    /// Longest first, so a secret that contains another is masked whole.
    needles: Vec<String>,
}

impl SecretScrubber {
    /// A scrubber for `values`.
    pub fn new<I, S>(values: I, decrypt: Option<Decrypt<'_>>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut needles: Vec<String> = Vec::new();
        for value in values {
            let value = value.as_ref();
            if value.trim().is_empty() {
                continue;
            }
            let mut forms = vec![value.to_string()];
            if let Some(plain) = decrypt.and_then(|d| d(value)) {
                if !plain.trim().is_empty() {
                    forms.push(plain);
                }
            }
            for form in forms {
                let json = serde_json::to_string(&form).unwrap_or_default();
                let json = json
                    .strip_prefix('"')
                    .and_then(|j| j.strip_suffix('"'))
                    .unwrap_or_default()
                    .to_string();
                let pct = percent_encode(&form);
                needles.push(form);
                needles.push(json);
                needles.push(pct);
            }
        }
        needles.retain(|n| !n.is_empty());
        needles.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        needles.dedup();
        Self { needles }
    }

    /// `text` with every secret replaced by [`SECRET_MASK`].
    pub fn scrub<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let mut out = Cow::Borrowed(text);
        for needle in &self.needles {
            if out.contains(needle.as_str()) {
                out = Cow::Owned(out.replace(needle.as_str(), SECRET_MASK));
            }
        }
        out
    }
}

/// Make plugin text safe to store and show: mask secrets and URL
/// credentials (userinfo, query values and fragments), strip control
/// characters (ANSI escapes included), collapse whitespace onto one line,
/// and cap the length at `max_bytes`.
///
/// One line matters: nothing a plugin writes can start a new line in a log,
/// a Kubernetes Event or the fenced block an LLM sees, so it can't fake a
/// fence marker or a log record.
pub fn sanitize_text(text: &str, max_bytes: usize, scrubber: &SecretScrubber) -> String {
    let scrubbed = scrubber.scrub(text);
    let redacted = redact_urls_in_text(&scrubbed);
    let stripped = strip_control_bytes(&redacted);
    let one_line = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate(&one_line, max_bytes)
}

/// Cut `s` to at most `max_bytes` bytes (marker included) at a character
/// boundary.
pub fn truncate(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let budget = max_bytes.saturating_sub(TRUNCATION_MARKER.len());
    let mut cut = budget;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{TRUNCATION_MARKER}", &s[..cut])
}

/// The registered plugin name as a code namespace: lowercase, with anything
/// outside `[a-z0-9_-]` replaced by `-`.
pub fn plugin_slug(plugin: &str) -> String {
    let slug: String = plugin
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    match slug.as_str() {
        "" => "unnamed".to_string(),
        // `plugin.<code>` would land in the reserved namespace.
        "plugin" => "plugin_".to_string(),
        _ => slug,
    }
}

/// Validate a plugin-supplied code. Empty becomes `plugin.unspecified`; a
/// code in the reserved `plugin.*` namespace, or without any namespace, is
/// moved under the plugin's own (`<plugin>.<code>`). Characters outside
/// `[a-z0-9._-]` become `_`.
pub fn sanitize_plugin_code(event_code: &str, plugin: &str) -> String {
    let cleaned: String = event_code
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.');
    if cleaned.is_empty() || cleaned == "plugin" {
        return code::UNSPECIFIED.to_string();
    }
    let namespaced = if let Some(rest) = cleaned.strip_prefix(code::RESERVED_PREFIX) {
        format!("{}.{rest}", plugin_slug(plugin))
    } else if cleaned.contains('.') {
        cleaned.to_string()
    } else {
        format!("{}.{cleaned}", plugin_slug(plugin))
    };
    // Codes are ASCII, so any char boundary is a byte boundary.
    namespaced.chars().take(MAX_CODE_BYTES).collect()
}

fn sanitize_opt(text: &Option<String>, max: usize, scrubber: &SecretScrubber) -> Option<String> {
    text.as_deref()
        .map(|t| sanitize_text(t, max, scrubber))
        .filter(|t| !t.is_empty())
}

/// Sanitize a Kubernetes object reference taken from plugin output.
pub fn sanitize_object_ref(
    object: &KubernetesObjectRef,
    scrubber: &SecretScrubber,
) -> KubernetesObjectRef {
    KubernetesObjectRef {
        api_version: sanitize_text(&object.api_version, MAX_NAME_BYTES, scrubber),
        kind: sanitize_text(&object.kind, MAX_NAME_BYTES, scrubber),
        name: sanitize_text(&object.name, MAX_NAME_BYTES, scrubber),
    }
}

/// Sanitize an event a plugin returned.
pub fn sanitize_plugin_event(
    plugin: &str,
    event: &PluginEvent,
    scrubber: &SecretScrubber,
) -> PluginEvent {
    let mut message = sanitize_text(&event.message, MAX_MESSAGE_BYTES, scrubber);
    if message.is_empty() {
        message = "(no message)".to_string();
    }
    PluginEvent {
        severity: effective_severity(event.severity),
        code: sanitize_plugin_code(&event.code, plugin),
        message,
        resource_id: sanitize_opt(&event.resource_id, MAX_NAME_BYTES, scrubber),
        object: event
            .object
            .as_ref()
            .map(|o| sanitize_object_ref(o, scrubber)),
        retryable: event.retryable,
        hint: sanitize_opt(&event.hint, MAX_HINT_BYTES, scrubber),
    }
}

/// An event the host raises. `event_code` should be one of the SDK's
/// [`code`] constants. The message is sanitized like plugin text, because
/// host messages quote plugin output (serde errors, `error_set` text, URLs).
pub fn host_event(
    severity: EventSeverity,
    event_code: &str,
    message: impl AsRef<str>,
    scrubber: &SecretScrubber,
) -> PluginEvent {
    PluginEvent {
        severity: effective_severity(severity),
        code: event_code.to_string(),
        message: sanitize_text(message.as_ref(), MAX_MESSAGE_BYTES, scrubber),
        ..Default::default()
    }
}

/// The legacy plain-string fields of a plugin result.
#[derive(Debug, Default, Clone, Copy)]
pub struct LegacyNotices<'a> {
    pub errors: &'a [String],
    pub warnings: &'a [String],
    /// `ResourceDeprovisionResult.message`: what was and wasn't cleaned up.
    pub info: Option<&'a str>,
}

/// The legacy strings that aren't SDK copies of structured events.
///
/// The SDK's result helpers copy every event into the legacy fields for
/// older hosts, as `PluginEvent::legacy_text()`: error events into
/// `errors`, warning and unknown events into `warnings` (info events get no
/// copy), and on a deprovision result every non-error event onto the end of
/// `message`, joined with `"; "`. Comparing raw text, this drops each
/// `errors`/`warnings` entry equal to an event's `legacy_text()`, and strips
/// those copies from the end of `message`. What's left is a plugin's own
/// legacy reporting.
fn legacy_without_copies<'a>(
    structured: &[PluginEvent],
    legacy: LegacyNotices<'a>,
) -> (Vec<&'a str>, Vec<&'a str>, Option<&'a str>) {
    let copies: Vec<String> = structured.iter().map(PluginEvent::legacy_text).collect();
    let keep = |entries: &'a [String]| -> Vec<&'a str> {
        entries
            .iter()
            .map(String::as_str)
            .filter(|e| !copies.iter().any(|c| c == e))
            .collect()
    };
    let info = legacy.info.and_then(|message| {
        let appended: Vec<String> = structured
            .iter()
            .filter(|e| severity_rank(e.severity) < 2)
            .map(PluginEvent::legacy_text)
            .collect();
        if appended.is_empty() {
            return Some(message);
        }
        let suffix = appended.join("; ");
        if message == suffix {
            None
        } else if let Some(own) = message.strip_suffix(suffix.as_str()) {
            match own.strip_suffix("; ") {
                Some(own) => Some(own),
                // The suffix matched mid-text; it isn't the SDK's copy.
                None => Some(message),
            }
        } else {
            Some(message)
        }
    });
    (keep(legacy.errors), keep(legacy.warnings), info)
}

/// Merge host events, a plugin's structured events and its legacy strings
/// into one sanitized list, and return it with the number of events dropped
/// by the per-call cap.
///
/// - Host events (already built with [`host_event`]) come first.
/// - The SDK's legacy copies of structured events are dropped; the remaining
///   legacy strings become `plugin.unspecified` events.
/// - Exact duplicates are removed.
/// - Plugin events are ordered most severe first (stable), then the list is
///   capped at [`MAX_EVENTS_PER_CALL`].
pub fn normalize(
    plugin: &str,
    host: Vec<PluginEvent>,
    structured: &[PluginEvent],
    legacy: LegacyNotices<'_>,
    scrubber: &SecretScrubber,
) -> (Vec<PluginEvent>, usize) {
    let (errors, warnings, info) = legacy_without_copies(structured, legacy);
    let mut plugin_events: Vec<PluginEvent> = structured
        .iter()
        .map(|e| sanitize_plugin_event(plugin, e, scrubber))
        .collect();

    let legacy_events = errors
        .into_iter()
        .map(|t| (EventSeverity::Error, t))
        .chain(warnings.into_iter().map(|t| (EventSeverity::Warning, t)))
        .chain(info.map(|t| (EventSeverity::Info, t)));
    for (severity, text) in legacy_events {
        let message = sanitize_text(text, MAX_MESSAGE_BYTES, scrubber);
        if !message.is_empty() {
            plugin_events.push(PluginEvent {
                severity,
                code: code::UNSPECIFIED.to_string(),
                message,
                ..Default::default()
            });
        }
    }

    plugin_events.sort_by_key(|e| std::cmp::Reverse(severity_rank(e.severity)));

    let mut out: Vec<PluginEvent> = Vec::with_capacity(host.len() + plugin_events.len());
    for event in host.into_iter().chain(plugin_events) {
        if !out.contains(&event) {
            out.push(event);
        }
    }
    let dropped = out.len().saturating_sub(MAX_EVENTS_PER_CALL);
    out.truncate(MAX_EVENTS_PER_CALL);
    (out, dropped)
}

/// The trace id of a W3C `traceparent`, if it's a valid version-00 one:
/// `00-<32 lowercase hex>-<16 lowercase hex>-<2 lowercase hex>`, neither id
/// all zeros. The same check as the SDK's `trace_headers()`, so deckwatch
/// only ever sends a `trace_context` a plugin will forward.
pub fn trace_id_of(traceparent: &str) -> Option<&str> {
    let b = traceparent.as_bytes();
    let lower_hex = |s: &[u8]| s.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    let not_all_zeros = |s: &[u8]| s.iter().any(|&c| c != b'0');
    let valid = b.len() == 55
        && b.starts_with(b"00-")
        && b[35] == b'-'
        && b[52] == b'-'
        && lower_hex(&b[3..35])
        && not_all_zeros(&b[3..35])
        && lower_hex(&b[36..52])
        && not_all_zeros(&b[36..52])
        && lower_hex(&b[53..55]);
    valid.then(|| &traceparent[3..35])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(severity: EventSeverity, event_code: &str, message: &str) -> PluginEvent {
        PluginEvent {
            severity,
            code: event_code.into(),
            message: message.into(),
            ..Default::default()
        }
    }

    #[test]
    fn codes_are_namespaced_and_the_reserved_prefix_is_rewritten() {
        assert_eq!(sanitize_plugin_code("Plugin.Trap", "AWS"), "aws.trap");
        assert_eq!(sanitize_plugin_code("bare", "aws"), "aws.bare");
        assert_eq!(sanitize_plugin_code("other.code", "aws"), "other.code");
        assert_eq!(sanitize_plugin_code("", "aws"), code::UNSPECIFIED);
        assert_eq!(sanitize_plugin_code("x", "plugin"), "plugin_.x");
    }

    #[test]
    fn secrets_are_masked_in_every_form() {
        let s = SecretScrubber::new(["p@ss word"], None);
        assert_eq!(
            s.scrub("raw p@ss word, pct p%40ss%20word"),
            "raw ********, pct ********"
        );
    }

    #[test]
    fn text_goes_on_one_line_and_is_capped() {
        let s = SecretScrubber::default();
        assert_eq!(sanitize_text("a\n  b\tc", 100, &s), "a b c");
        let long = "x".repeat(100);
        let cut = sanitize_text(&long, 20, &s);
        assert!(cut.len() <= 20 && cut.ends_with(TRUNCATION_MARKER));
    }

    #[test]
    fn legacy_copies_are_dropped_and_own_strings_kept() {
        let warn = event(EventSeverity::Warning, "p.w", "careful");
        let errors = vec!["boom".to_string()];
        let warnings = vec![warn.legacy_text()];
        let (out, dropped) = normalize(
            "p",
            Vec::new(),
            std::slice::from_ref(&warn),
            LegacyNotices {
                errors: &errors,
                warnings: &warnings,
                info: None,
            },
            &SecretScrubber::default(),
        );
        assert_eq!(dropped, 0);
        let got: Vec<(&str, &str)> = out
            .iter()
            .map(|e| (e.code.as_str(), e.message.as_str()))
            .collect();
        // Most severe first: the legacy error, then the structured warning.
        assert_eq!(got, [(code::UNSPECIFIED, "boom"), ("p.w", "careful")]);
    }

    #[test]
    fn deprovision_message_copies_are_stripped() {
        let info = event(EventSeverity::Info, "p.i", "done");
        let message = format!("own text; {}", info.legacy_text());
        let (out, _) = normalize(
            "p",
            Vec::new(),
            std::slice::from_ref(&info),
            LegacyNotices {
                errors: &[],
                warnings: &[],
                info: Some(&message),
            },
            &SecretScrubber::default(),
        );
        let messages: Vec<&str> = out.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(messages, ["done", "own text"]);
    }

    #[test]
    fn health_is_the_worst_event() {
        assert_eq!(Health::from_events(&[]), Health::Healthy);
        let info = event(EventSeverity::Info, "p.i", "i");
        let warn = event(EventSeverity::Warning, "p.w", "w");
        let error = event(EventSeverity::Error, "p.e", "e");
        assert_eq!(
            Health::from_events(std::slice::from_ref(&info)),
            Health::Healthy
        );
        assert_eq!(Health::from_events(&[warn.clone(), info]), Health::Degraded);
        assert_eq!(Health::from_events(&[warn, error]), Health::Failing);
    }

    #[test]
    fn only_valid_traceparents_have_a_trace_id() {
        let tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        assert_eq!(trace_id_of(tp), Some("4bf92f3577b34da6a3ce929d0e0e4736"));
        assert_eq!(trace_id_of(&tp.to_uppercase()), None);
        assert_eq!(
            trace_id_of("00-00000000000000000000000000000000-00f067aa0ba902b7-01"),
            None
        );
        assert_eq!(trace_id_of("not-a-traceparent"), None);
    }

    #[test]
    fn host_events_come_first_and_the_list_is_capped() {
        let host = vec![host_event(
            EventSeverity::Warning,
            code::POLICY_REJECTED,
            "refused",
            &SecretScrubber::default(),
        )];
        let structured: Vec<PluginEvent> = (0..30)
            .map(|i| event(EventSeverity::Info, "p.n", &format!("n{i}")))
            .collect();
        let (out, dropped) = normalize(
            "p",
            host,
            &structured,
            LegacyNotices::default(),
            &SecretScrubber::default(),
        );
        assert_eq!(out.len(), MAX_EVENTS_PER_CALL);
        assert_eq!(dropped, 31 - MAX_EVENTS_PER_CALL);
        assert_eq!(out[0].code, code::POLICY_REJECTED);
    }
}

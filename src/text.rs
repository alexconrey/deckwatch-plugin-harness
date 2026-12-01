//! Text clean-up for anything a plugin writes: URL credential redaction,
//! control-byte stripping and percent-encoding.
//!
//! Extracted from deckwatch v0.7.0 (`src/redact.rs`, `src/log_sanitize.rs`
//! and `src/plugin_events.rs`); behaviour is unchanged.

use std::borrow::Cow;

/// What replaces a redacted part of a URL.
pub const URL_MASK: &str = "***";

/// `raw` with its userinfo, the value of every query parameter and its
/// fragment replaced by [`URL_MASK`]; the scheme, host, port, path and
/// parameter names are kept. `postgres://app:pw@db:5432/x?sslmode=require`
/// becomes `postgres://***@db:5432/x?sslmode=***`.
///
/// It doesn't need a valid URL: without a `scheme://`, the text up to the
/// first `/`, `?` or `#` is taken as the authority, so `user:pw@host:5432`
/// is redacted too.
pub fn redact_url(raw: &str) -> String {
    let (scheme, rest) = match raw.find("://") {
        Some(i) => raw.split_at(i + 3),
        None => ("", raw),
    };
    let mut out = String::with_capacity(raw.len());
    out.push_str(scheme);
    redact_after_scheme(rest, &mut out);
    out
}

/// `text` with every `scheme://` URL in it redacted as by [`redact_url`]. A
/// URL ends at whitespace, a quote or a bracket that can't be part of it,
/// and punctuation that ends a sentence (`.`, `,`, `)`, …) stays outside it.
/// Borrows `text` when there is nothing to redact.
pub fn redact_urls_in_text(text: &str) -> Cow<'_, str> {
    if !text.contains("://") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        // Everything up to the scheme and "://" is kept as it is.
        out.push_str(&rest[..i + 3]);

        let after = &rest[i + 3..];
        let end = after
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\'' | '<' | '>' | '`' | '\\' | '{' | '}' | '|' | '^'
                    )
            })
            .unwrap_or(after.len());
        let token = &after[..end];
        let url = token.trim_end_matches(['.', ',', ';', ':', '!', ')', ']']);
        redact_after_scheme(url, &mut out);
        out.push_str(&token[url.len()..]);
        rest = &after[end..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Append `rest`, the part of a URL after `scheme://`, to `out` with the
/// userinfo, query values and fragment masked.
fn redact_after_scheme(rest: &str, out: &mut String) {
    // The authority ends at the first '/', '?' or '#'; the userinfo is
    // everything before its last '@' (an unescaped '@' in a password
    // included).
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(authority_end);
    match authority.rfind('@') {
        Some(at) => {
            out.push_str(URL_MASK);
            out.push_str(&authority[at..]);
        }
        None => out.push_str(authority),
    }

    let path_end = rest.find(['?', '#']).unwrap_or(rest.len());
    let (path, rest) = rest.split_at(path_end);
    out.push_str(path);

    let (query, fragment) = match rest.strip_prefix('?') {
        Some(query) => match query.split_once('#') {
            Some((query, fragment)) => (Some(query), Some(fragment)),
            None => (Some(query), None),
        },
        None => (None, rest.strip_prefix('#')),
    };
    if let Some(query) = query {
        out.push('?');
        for (n, pair) in query.split('&').enumerate() {
            if n > 0 {
                out.push('&');
            }
            match pair.split_once('=') {
                Some((name, "")) => {
                    out.push_str(name);
                    out.push('=');
                }
                Some((name, _)) => {
                    out.push_str(name);
                    out.push('=');
                    out.push_str(URL_MASK);
                }
                None if pair.is_empty() => {}
                // A bare parameter can be a token by itself.
                None => out.push_str(URL_MASK),
            }
        }
    }
    if let Some(fragment) = fragment {
        out.push('#');
        if !fragment.is_empty() {
            out.push_str(URL_MASK);
        }
    }
}

/// Remove terminal control sequences from text, and keep only printable
/// characters plus tab, LF and CR:
///
/// - CSI sequences (`ESC [ … final`), OSC sequences (`ESC ] … BEL` or
///   `ESC ] … ESC \`) and two-byte escapes are dropped;
/// - other C0 controls are replaced with `?`, so the substitution stays
///   visible;
/// - DEL is dropped.
pub fn strip_control_bytes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                // ESC — start of an escape sequence. Consume until the
                // sequence's terminator, then continue.
                match chars.next() {
                    Some('[') => {
                        // CSI: params (0x30..=0x3F), intermediates (0x20..=0x2F),
                        // final byte (0x40..=0x7E).
                        for nc in chars.by_ref() {
                            let cb = nc as u32;
                            if (0x40..=0x7E).contains(&cb) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        // OSC: terminated by BEL (0x07) or ST (ESC \).
                        while let Some(nc) = chars.next() {
                            if nc == '\x07' {
                                break;
                            }
                            if nc == '\x1b' {
                                // Optional ST — consume the trailing '\\'.
                                if matches!(chars.peek(), Some('\\')) {
                                    chars.next();
                                }
                                break;
                            }
                        }
                    }
                    Some(_) => {
                        // Two-byte escape (ESC + Fs/Fp/Fe); already consumed.
                    }
                    None => {
                        // Trailing bare ESC. Drop it silently.
                    }
                }
            }
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 => {
                // Other C0 control — replace with '?'. Keeping a placeholder
                // (vs. dropping) makes the substitution visible in review.
                out.push('?');
            }
            '\x7f' => {
                // DEL — drop.
            }
            _ => out.push(c),
        }
    }
    out
}

/// RFC 3986 percent-encoding of everything but unreserved characters.
pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_userinfo_query_values_and_fragment() {
        assert_eq!(
            redact_url("postgres://app:pw@db:5432/x?sslmode=require#frag"),
            "postgres://***@db:5432/x?sslmode=***#***"
        );
        assert_eq!(
            redact_url("https://example.com/a?flag"),
            "https://example.com/a?***"
        );
        assert_eq!(
            redact_url("https://example.com/a?x="),
            "https://example.com/a?x="
        );
    }

    #[test]
    fn redacts_every_url_in_text_and_keeps_punctuation() {
        assert_eq!(
            redact_urls_in_text("fetch https://u:p@h/x?t=1. Then https://h2/y."),
            "fetch https://***@h/x?t=***. Then https://h2/y."
        );
        assert!(matches!(redact_urls_in_text("no urls"), Cow::Borrowed(_)));
    }

    #[test]
    fn strips_escape_sequences_and_controls() {
        assert_eq!(strip_control_bytes("a\x1b[31mred\x1b[0m b"), "ared b");
        assert_eq!(strip_control_bytes("x\x1b]0;title\x07y"), "xy");
        assert_eq!(strip_control_bytes("tab\tnl\n\x01\x7f"), "tab\tnl\n?");
    }

    #[test]
    fn percent_encodes_reserved_bytes() {
        assert_eq!(percent_encode("a b/c~"), "a%20b%2Fc~");
    }
}

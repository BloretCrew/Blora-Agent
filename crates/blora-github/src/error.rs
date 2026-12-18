// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::fmt;

/// Structured classification for a GitHub failure. The variant is stable for
/// callers that need to decide whether an operation is safe to retry or needs
/// a different credential or user action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubErrorKind {
    Authentication,
    Permission,
    NotFound,
    Validation,
    Conflict,
    RateLimited,
    SecondaryRateLimited,
    Server,
    Network,
    Parse,
    Other,
}

/// Recoverable failure while handling a GitHub event.
#[derive(Debug, Clone)]
pub struct GithubError {
    pub message: String,
    pub kind: GithubErrorKind,
    pub status: Option<u16>,
    pub request_id: Option<String>,
}

impl GithubError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: GithubErrorKind::Other,
            status: None,
            request_id: None,
        }
    }

    #[must_use]
    pub fn with_kind(mut self, kind: GithubErrorKind) -> Self {
        self.kind = kind;
        self
    }

    #[must_use]
    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self.kind = classify_status(status, &self.message);
        self
    }

    #[must_use]
    pub fn with_request_id(mut self, request_id: Option<String>) -> Self {
        self.request_id = request_id.filter(|value| !value.trim().is_empty());
        self
    }

    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.kind,
            GithubErrorKind::RateLimited
                | GithubErrorKind::SecondaryRateLimited
                | GithubErrorKind::Server
                | GithubErrorKind::Network
        )
    }

    #[must_use]
    pub fn redacted(&self, secret: &str) -> Self {
        let mut clone = self.clone();
        clone.message = redact(&clone.message, secret);
        clone.request_id = clone.request_id.map(|id| redact(&id, secret));
        clone
    }
}

#[must_use]
pub fn classify_status(status: u16, detail: &str) -> GithubErrorKind {
    let lower = detail.to_ascii_lowercase();
    match status {
        401 => GithubErrorKind::Authentication,
        403 if lower.contains("secondary rate limit")
            || lower.contains("secondary_rate_limit")
            || lower.contains("abuse detection") =>
        {
            GithubErrorKind::SecondaryRateLimited
        }
        403 if lower.contains("rate limit") || lower.contains("ratelimit") => {
            GithubErrorKind::RateLimited
        }
        403 => GithubErrorKind::Permission,
        404 => GithubErrorKind::NotFound,
        409 => GithubErrorKind::Conflict,
        422 => GithubErrorKind::Validation,
        429 => GithubErrorKind::RateLimited,
        500..=599 => GithubErrorKind::Server,
        _ => GithubErrorKind::Other,
    }
}

/// Redact known credential shapes and a caller-provided secret. This is used
/// at every boundary where GitHub data can become a comment, log, artifact or
/// user-visible error.
#[must_use]
pub fn redact(text: &str, secret: &str) -> String {
    let mut out = text.to_string();
    if secret.len() >= 8 {
        out = out.replace(secret, "[REDACTED]");
    }
    out = redact_authorization(&out);
    out = redact_key_value(&out, "token");
    out = redact_key_value(&out, "access_token");
    out = redact_key_value(&out, "authorization");
    out = redact_key_value(&out, "password");
    out = redact_key_value(&out, "secret");
    for prefix in ["ghp_", "gho_", "ghs_", "ghu_", "ghr_", "github_pat_"] {
        out = redact_prefixed(&out, prefix);
    }
    out = redact_jwts(&out);
    out
}

fn redact_authorization(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let bytes = text.as_bytes();
    while let Some(relative) = lower[cursor..].find("authorization") {
        let start = cursor + relative;
        out.push_str(&text[cursor..start]);
        let mut end = start + "authorization".len();
        while end < bytes.len() && !matches!(bytes[end], b'\n' | b'\r') {
            end += 1;
        }
        let line = &text[start..end];
        if let Some((key, _value)) = line.split_once(':') {
            out.push_str(key.trim_end());
            out.push_str(": [REDACTED]");
        } else {
            out.push_str("[REDACTED]");
        }
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn redact_key_value(text: &str, key: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = format!("{key}=");
    let needle_json = format!("\"{key}\"");
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while cursor < text.len() {
        let next_plain = lower[cursor..]
            .find(&needle)
            .map(|offset| (cursor + offset, true));
        let next_json = lower[cursor..]
            .find(&needle_json)
            .map(|offset| (cursor + offset, false));
        let next = match (next_plain, next_json) {
            (Some(a), Some(b)) => {
                if a.0 <= b.0 {
                    Some(a)
                } else {
                    Some(b)
                }
            }
            (a, b) => a.or(b),
        };
        let Some((start, plain)) = next else {
            out.push_str(&text[cursor..]);
            break;
        };
        out.push_str(&text[cursor..start]);
        if plain {
            let value_start = start + needle.len();
            let mut end = value_start;
            while end < text.len()
                && !matches!(
                    text.as_bytes()[end],
                    b' ' | b'\t' | b'\n' | b'\r' | b'&' | b';'
                )
            {
                end += 1;
            }
            out.push_str(&text[start..value_start]);
            out.push_str("[REDACTED]");
            cursor = end;
        } else {
            let after_key = start + needle_json.len();
            let rest = &text[after_key..];
            let Some(colon) = rest.find(':') else {
                out.push_str(&text[start..after_key]);
                cursor = after_key;
                continue;
            };
            let value_start = after_key + colon + 1;
            let mut value_end = value_start;
            let bytes = text.as_bytes();
            while value_end < bytes.len() && matches!(bytes[value_end], b' ' | b'\t') {
                value_end += 1;
            }
            let quoted = value_end < bytes.len() && bytes[value_end] == b'"';
            let mut end = if quoted { value_end + 1 } else { value_end };
            while end < bytes.len() {
                if quoted && bytes[end] == b'"' && bytes[end.saturating_sub(1)] != b'\\' {
                    end += 1;
                    break;
                }
                if !quoted && matches!(bytes[end], b',' | b'}' | b'\n' | b'\r') {
                    break;
                }
                end += 1;
            }
            out.push_str(&text[start..value_start]);
            if quoted {
                out.push_str("\"[REDACTED]\"");
            } else {
                out.push_str("[REDACTED]");
            }
            cursor = end;
        }
    }
    out
}

fn redact_prefixed(text: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(relative) = text[cursor..].find(prefix) {
        let start = cursor + relative;
        out.push_str(&text[cursor..start]);
        out.push_str(prefix);
        let mut end = start + prefix.len();
        while end < text.len()
            && (text.as_bytes()[end].is_ascii_alphanumeric() || text.as_bytes()[end] == b'_')
        {
            end += 1;
        }
        out.push_str("[REDACTED]");
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn redact_jwts(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        if bytes[cursor] == b'e'
            && bytes.get(cursor + 1) == Some(&b'y')
            && bytes.get(cursor + 2) == Some(&b'J')
        {
            let mut end = cursor;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'.' | b'-' | b'_'))
            {
                end += 1;
            }
            if text[cursor..end].matches('.').count() == 2 {
                out.push_str("[REDACTED_JWT]");
                cursor = end;
                continue;
            }
        }
        let ch = text[cursor..].chars().next().expect("valid char boundary");
        out.push(ch);
        cursor += ch.len_utf8();
    }
    out
}

impl fmt::Display for GithubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GithubError {}

pub type Result<T> = std::result::Result<T, GithubError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_http_failures_and_retryability() {
        assert_eq!(classify_status(401, ""), GithubErrorKind::Authentication);
        assert_eq!(
            classify_status(403, "rate limit"),
            GithubErrorKind::RateLimited
        );
        assert_eq!(
            classify_status(403, "secondary rate limit"),
            GithubErrorKind::SecondaryRateLimited
        );
        assert_eq!(
            classify_status(422, "validation failed"),
            GithubErrorKind::Validation
        );
        assert_eq!(classify_status(502, ""), GithubErrorKind::Server);
        let error = GithubError::new("failed").with_status(503);
        assert!(error.is_retryable());
        assert!(!GithubError::new("failed").with_status(404).is_retryable());
    }

    #[test]
    fn redacts_common_credentials_in_errors_and_json() {
        let text = "Authorization: Bearer ghp_abcdef1234567890 token=secret-value-123 eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxIn0.signature";
        let redacted = redact(text, "secret-value-123");
        assert!(!redacted.contains("ghp_abcdef1234567890"));
        assert!(!redacted.contains("secret-value-123"));
        assert!(!redacted.contains("eyJhbGciOiJSUzI1NiJ9"));
        let json = redact(r#"{"access_token":"abc123456789","other":"ok"}"#, "");
        assert!(!json.contains("abc123456789"));
        assert!(json.contains("ok"));
    }

    #[test]
    fn redacts_unicode_and_secret_shapes_without_truncating_surrounding_text() {
        let text = "中文 token=abc123456789 后文 gho_abcdef1234567890 github_pat_abcdef1234567890";
        let redacted = redact(text, "");
        assert!(!redacted.contains("abc123456789"));
        assert!(!redacted.contains("gho_abcdef1234567890"));
        assert!(!redacted.contains("github_pat_abcdef1234567890"));
        assert!(redacted.contains("中文"));
        assert!(redacted.contains("后文"));

        let json = redact(r#"{"token": "abc123456789", "name": "ok"}"#, "");
        assert!(!json.contains("abc123456789"));
        assert!(json.contains("\"name\""));
    }

    #[test]
    fn redacts_authorization_header_lines() {
        let text = "GET /x\nAuthorization: Bearer ghp_secret123456\nOther: keep";
        let redacted = redact(text, "");
        assert!(!redacted.contains("ghp_secret123456"));
        assert!(redacted.contains("Other: keep"));
        assert!(redacted.contains("Authorization: [REDACTED]"));
    }
}

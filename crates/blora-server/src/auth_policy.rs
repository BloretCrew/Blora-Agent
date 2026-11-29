// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use axum::http::HeaderMap;

use crate::AppState;

pub(super) fn host_is_loopback(host: &str) -> bool {
    let host = host.trim();
    let host = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|addr| addr.is_loopback())
}

pub(super) fn constant_time_eq(expected: &str, supplied: &str) -> bool {
    expected.len() == supplied.len()
        && expected
            .bytes()
            .zip(supplied.bytes())
            .fold(0u8, |acc, (left, right)| acc | (left ^ right))
            == 0
}

pub(super) fn daemon_control_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(expected) = state.control_token.as_deref() else {
        return false;
    };
    let supplied = headers
        .get("x-blora-daemon-control")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    constant_time_eq(expected, supplied)
}

#[cfg(test)]
mod tests {
    use super::host_is_loopback;

    #[test]
    fn detects_loopback_host_literals_only() {
        for host in [
            "127.0.0.1",
            "127.0.0.1:8787",
            "127.0.0.2:1",
            "localhost",
            "LOCALHOST:8787",
            "[::1]",
            "[::1]:8787",
        ] {
            assert!(host_is_loopback(host), "{host} should be loopback");
        }
        for host in [
            "",
            "evil.example",
            "evil.example:8787",
            "127.0.0.1.evil.example",
            "0.0.0.0:8787",
            "[::ffff:127.0.0.1]:8787",
        ] {
            assert!(!host_is_loopback(host), "{host} should not be loopback");
        }
    }
}

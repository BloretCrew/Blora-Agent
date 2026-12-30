// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Browser URL and network policy.

use blora_types::{BloraError, Result};
use std::net::IpAddr;

pub fn private_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    if matches!(host, "localhost" | "::1") || host.ends_with(".localhost") {
        return true;
    }
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(ip) => {
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
        }
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unspecified() || ip.is_unique_local(),
    }
}

pub fn is_metadata_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    host == "169.254.169.254"
        || host == "metadata.google.internal"
        || host == "metadata"
        || host.ends_with(".metadata.google.internal")
}

pub fn origin(url: &url::Url) -> String {
    format!(
        "{}://{}:{}",
        url.scheme(),
        url.host_str().unwrap_or_default(),
        url.port_or_known_default().unwrap_or(0)
    )
}

pub fn validate_url_with_policy(
    raw: &str,
    allow_private: bool,
    allowed_private_origins: &[String],
) -> Result<url::Url> {
    let url =
        url::Url::parse(raw).map_err(|err| BloraError::Other(format!("invalid URL: {err}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(BloraError::Policy(
            "browser only opens http(s) URLs".to_owned(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| BloraError::Other("URL has no host".to_owned()))?;
    if is_metadata_host(host) {
        return Err(BloraError::Policy(format!(
            "browser refuses metadata host: {host}"
        )));
    }
    if let Ok(allowlist) = std::env::var("BLORA_BROWSER_ALLOWED_DOMAINS") {
        let allowed = allowlist
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .any(|entry| host == entry || host.ends_with(&format!(".{entry}")));
        if !allowed {
            return Err(BloraError::Policy(format!(
                "browser domain not allowed: {host}"
            )));
        }
    }
    if private_host(host) && !allow_private {
        let env_allowed = std::env::var("BLORA_BROWSER_ALLOW_PRIVATE").is_ok();
        let origin_allowed = allowed_private_origins
            .iter()
            .any(|item| item == &origin(&url));
        if !env_allowed && !origin_allowed {
            return Err(BloraError::Policy(format!(
                "browser refuses private host: {host}"
            )));
        }
    }
    Ok(url)
}

pub fn validate_url(raw: &str) -> Result<url::Url> {
    validate_url_with_policy(raw, false, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_and_non_http_urls() {
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("http://127.0.0.1:8080").is_err());
        assert!(validate_url("http://localhost").is_err());
        assert!(validate_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_url("https://example.com").is_ok());
    }

    #[test]
    fn explicit_private_origin_is_allowed_only_for_that_origin() {
        let allowed = vec!["http://127.0.0.1:5173".to_owned()];
        assert!(validate_url_with_policy("http://127.0.0.1:5173/", false, &allowed).is_ok());
        assert!(validate_url_with_policy("http://127.0.0.1:8080/", false, &allowed).is_err());
    }
}

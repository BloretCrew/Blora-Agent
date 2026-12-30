// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Browser automation facade backed by the shared `blora-browser` service.

use std::path::Path;

use blora_types::Result;
use serde_json::Value;

pub use blora_browser::BrowserOutput;

#[derive(Clone, Debug, Default)]
pub struct BrowserRequest {
    pub action: String,
    pub url: Option<String>,
    pub selector: Option<String>,
    pub reference: Option<String>,
    pub text: Option<String>,
    pub key: Option<String>,
    pub x: Option<i64>,
    pub y: Option<i64>,
    pub full_page: bool,
    pub expression: Option<String>,
    pub timeout_secs: Option<u64>,
    pub accept: Option<bool>,
    pub prompt_text: Option<String>,
    pub method: Option<String>,
    pub params: Option<Value>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub label: Option<String>,
    pub op: Option<Value>,
    pub ids: Option<Vec<String>>,
    pub status: Option<String>,
    pub note: Option<String>,
    pub since: Option<u64>,
    pub limit: Option<u64>,
    pub kinds: Option<Vec<String>>,
}

impl From<&BrowserRequest> for blora_browser::BrowserRequest {
    fn from(request: &BrowserRequest) -> Self {
        Self {
            action: request.action.clone(),
            url: request.url.clone(),
            selector: request.selector.clone(),
            reference: request.reference.clone(),
            text: request.text.clone(),
            key: request.key.as_deref().map(str::to_owned),
            x: request.x,
            y: request.y,
            full_page: request.full_page,
            expression: request.expression.clone(),
            timeout_secs: request.timeout_secs,
            accept: request.accept,
            prompt_text: request.prompt_text.clone(),
            method: request.method.clone(),
            params: request.params.clone(),
            width: request.width,
            height: request.height,
            label: request.label.clone(),
            op: request.op.clone(),
            ids: request.ids.clone(),
            status: request.status.clone(),
            note: request.note.clone(),
            since: request.since,
            limit: request.limit,
            kinds: request.kinds.clone(),
        }
    }
}

/// Run one browser action against the process-wide shared service using the
/// legacy default session key.
pub fn action(workspace: &Path, request: &BrowserRequest) -> Result<BrowserOutput> {
    action_for_session(None, workspace, request)
}

/// Run one browser action in the shared browser session owned by a Blora
/// session. Agent tools pass the session id so the Web panel and the agent
/// operate the same page.
pub fn action_for_session(
    session_id: Option<&str>,
    workspace: &Path,
    request: &BrowserRequest,
) -> Result<BrowserOutput> {
    let session = blora_browser::default_session(session_id, workspace);
    session.tool_action(&request.into())
}

/// Validate a browser URL against scheme, private-network, and allowlist rules.
pub fn validate_url(raw: &str) -> Result<url::Url> {
    blora_browser::validate_url(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_and_non_http_urls() {
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("http://127.0.0.1:8080").is_err());
        assert!(validate_url("http://localhost").is_err());
        assert!(validate_url("https://example.com").is_ok());
    }
}

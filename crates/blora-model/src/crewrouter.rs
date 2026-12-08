// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::io::BufReader;

use blora_crewrouter::Connection;
use blora_types::{BloraError, CancelToken, Result};
use serde_json::Value;

use crate::{Completion, CompletionRequest, Provider, StreamEvent, http, openai};

/// CrewRouter's OpenAI-compatible gateway. The server-side Key queue is authoritative.
pub struct CrewRouterProvider {
    pub connection: Connection,
}

impl Provider for CrewRouterProvider {
    fn name(&self) -> &str {
        "crewrouter"
    }
    fn complete(
        &self,
        request: &CompletionRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
    ) -> Result<Completion> {
        if cancel.is_cancelled() {
            return Err(BloraError::Cancelled);
        }
        let model = if request.model.is_empty() {
            "auto"
        } else {
            request.model.as_str()
        };
        let body = openai::chat_completions_body_with_tools(request, model);
        self.send(body, cancel, on_event)
    }
}

impl CrewRouterProvider {
    fn send(
        &self,
        body: Value,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
    ) -> Result<Completion> {
        let url = chat_completions_url(&self.connection.base_url);
        let response = http::agent()
            .post(&url)
            .set(
                "Authorization",
                &format!("Bearer {}", self.connection.api_key),
            )
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream")
            .set("x-crewrouter-client", "dsh")
            .set("User-Agent", "blora-agent/0.1")
            .send_json(body)
            .map_err(http::map_error)?;
        let _request_id = response
            .header("x-crewrouter-request-id")
            .map(str::to_owned);
        let _signature = response.header("x-crewrouter-signature").map(str::to_owned);
        openai::parse_sse(BufReader::new(response.into_reader()), cancel, on_event)
    }
}

fn chat_completions_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1") || base.contains("/v1/") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

#[cfg(test)]
mod tests {
    use super::chat_completions_url;

    #[test]
    fn instance_root_uses_the_versioned_gateway_path() {
        assert_eq!(
            chat_completions_url("https://router.example.com"),
            "https://router.example.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://router.example.com/"),
            "https://router.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn versioned_base_is_not_duplicated() {
        assert_eq!(
            chat_completions_url("https://router.example.com/v1"),
            "https://router.example.com/v1/chat/completions"
        );
    }
}

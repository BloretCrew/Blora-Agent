// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Provider-independent completion types plus protocol adapters.

mod anthropic;
mod crewrouter;
#[cfg(test)]
mod crewrouter_tests;
mod factory;
mod gemini;
pub mod http;
mod openai;
mod passport;
mod responses;
pub mod retry;

use std::collections::VecDeque;
use std::sync::Mutex;

use blora_content::{ContentPart, ImageData, ModelCapabilities};
use blora_types::{BloraError, CancelToken, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use anthropic::AnthropicProvider;
pub use crewrouter::CrewRouterProvider;
pub use factory::{make_provider, make_providers, resolve_provider_chain, should_auto_mock};
pub use gemini::GeminiProvider;
pub use openai::OpenAiProvider;
pub use passport::{
    PASSPORT_API_BASE_URL, PASSPORT_MODEL_NAME, PASSPORT_PROVIDER_DISPLAY_NAME, PassportProvider,
};
pub use responses::ResponsesProvider;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Rich content (images/files/JSON) sent alongside `content`.
    ///
    /// Empty for plain text, so existing provider request bodies stay
    /// byte-identical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<ContentPart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// Providers with explicit prompt caching may place a cache breakpoint here.
    /// The compiler sets this on byte-stable prefixes and on the latest user turns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_breakpoint: bool,
}

impl ChatMessage {
    #[must_use]
    pub fn text(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_owned(),
            content: Some(content.into()),
            parts: Vec::new(),
            tool_call_id: None,
            tool_calls: None,
            cache_breakpoint: false,
        }
    }

    #[must_use]
    pub fn with_parts(role: &str, parts: Vec<ContentPart>) -> Self {
        let text = parts
            .iter()
            .filter_map(ContentPart::as_text)
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            role: role.to_owned(),
            content: if text.is_empty() { None } else { Some(text) },
            parts,
            tool_call_id: None,
            tool_calls: None,
            cache_breakpoint: false,
        }
    }

    #[must_use]
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".to_owned(),
            content: Some(content.into()),
            parts: Vec::new(),
            tool_call_id: Some(call_id.into()),
            tool_calls: None,
            cache_breakpoint: false,
        }
    }

    #[must_use]
    pub fn tool_result_parts(call_id: impl Into<String>, parts: Vec<ContentPart>) -> Self {
        let text = parts
            .iter()
            .filter_map(ContentPart::as_text)
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            role: "tool".to_owned(),
            content: if text.is_empty() { None } else { Some(text) },
            parts,
            tool_call_id: Some(call_id.into()),
            tool_calls: None,
            cache_breakpoint: false,
        }
    }

    #[must_use]
    pub fn assistant(content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: "assistant".to_owned(),
            content,
            parts: Vec::new(),
            tool_call_id: None,
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            cache_breakpoint: false,
        }
    }

    #[must_use]
    pub fn with_breakpoint(mut self) -> Self {
        self.cache_breakpoint = true;
        self
    }

    #[must_use]
    pub fn has_parts(&self) -> bool {
        !self.parts.is_empty()
    }

    /// Rich parts, falling back to the plain text body.
    #[must_use]
    pub fn effective_parts(&self) -> Vec<ContentPart> {
        if !self.parts.is_empty() {
            return self.parts.clone();
        }
        self.content
            .as_ref()
            .map(|text| vec![ContentPart::text(text.clone())])
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolDeclaration {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Caller-supplied JSON schema for structured output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResponseFormat {
    pub name: String,
    pub schema: Value,
    #[serde(default)]
    pub strict: bool,
}

/// How the provider should choose a tool, when it supports the option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolChoice {
    Auto,
    Required,
    None,
    Tool(String),
}

#[derive(Clone, Debug, Default)]
pub struct CompletionRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolDeclaration>,
    /// Upper bound on generated tokens; adapters fall back to `http::max_output_tokens()`.
    pub max_output_tokens: Option<u32>,
    /// Session-affinity key for providers with server-side prefix caching.
    pub cache_key: Option<String>,
    /// Structured output schema, when the caller requested one.
    pub response_format: Option<ResponseFormat>,
    /// Optional provider-side tool choice override.
    pub tool_choice: Option<ToolChoice>,
    /// Capabilities of the selected model.
    pub capabilities: ModelCapabilities,
}

#[derive(Clone, Debug, Default)]
pub struct Completion {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Prompt tokens served from the provider cache (subset of `input_tokens`).
    pub cached_tokens: u64,
    pub finish_reason: String,
}

#[derive(Clone, Debug)]
pub enum StreamEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ReasoningComplete,
    ToolCall(ToolCall),
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    fn complete(
        &self,
        request: &CompletionRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
    ) -> Result<Completion>;

    /// Best-effort capabilities for `model`.
    fn capabilities(&self, model: &str) -> ModelCapabilities {
        ModelCapabilities::heuristic(model)
    }
}

pub struct MockProvider {
    scripted: Mutex<VecDeque<Completion>>,
}

impl MockProvider {
    #[must_use]
    pub fn new() -> Self {
        Self {
            scripted: Mutex::new(VecDeque::new()),
        }
    }

    pub fn push(&self, completion: Completion) {
        self.scripted.lock().unwrap().push_back(completion);
    }
}

impl Default for MockProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for MockProvider {
    fn name(&self) -> &str {
        "mock"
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
        if let Some(scripted) = self.scripted.lock().unwrap().pop_front() {
            emit_completion(&scripted, on_event)?;
            return Ok(scripted);
        }
        let last_role = request.messages.last().map(|message| message.role.as_str());
        let system = request
            .messages
            .iter()
            .filter(|message| message.role == "system")
            .filter_map(|message| message.content.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .and_then(|message| message.content.clone())
            .unwrap_or_default();
        let completion = if last_user.contains("[compaction request]") {
            let lines = last_user.lines().count();
            Completion {
                text: format!(
                    "## Goal\nContinue the session.\n## Progress\nSummarised {lines} lines of history.\n## Next steps\nResume from the latest user request."
                ),
                finish_reason: "stop".to_owned(),
                ..Completion::default()
            }
        } else if last_role == Some("tool") {
            let listing = request
                .messages
                .iter()
                .rev()
                .find(|message| message.role == "tool")
                .and_then(|message| message.content.clone())
                .unwrap_or_default();
            let text = format!(
                "Mock provider finished after tools.\n\n{}\n\nSet BLORA_API_KEY to use a real model.",
                truncate(&listing, 1500)
            );
            Completion {
                text,
                finish_reason: "stop".to_owned(),
                ..Completion::default()
            }
        } else if last_user.contains("WRITE_FILE") {
            Completion {
                tool_calls: vec![ToolCall {
                    id: "call_mock_write".to_owned(),
                    name: "write_file".to_owned(),
                    arguments: json!({"path": "ok.txt", "contents": "ok"}).to_string(),
                }],
                finish_reason: "tool_calls".to_owned(),
                ..Completion::default()
            }
        } else if last_user.contains("[background-task]")
            || last_user.contains("[subagent:")
            || last_user.contains("Do not spawn another subagent")
        {
            Completion {
                tool_calls: vec![ToolCall {
                    id: "call_mock_list".to_owned(),
                    name: "list_dir".to_owned(),
                    arguments: json!({"path": "."}).to_string(),
                }],
                finish_reason: "tool_calls".to_owned(),
                ..Completion::default()
            }
        } else if (system.contains("# Mode: Agent")
            || last_user.to_ascii_lowercase().contains("delegate")
            || last_user.to_ascii_lowercase().contains("subagent"))
            && !last_user.starts_with("[subagent-result")
        {
            Completion {
                tool_calls: vec![ToolCall {
                    id: "call_mock_delegate".to_owned(),
                    name: "delegate".to_owned(),
                    arguments: json!({
                        "role": "worker",
                        "prompt": last_user
                    })
                    .to_string(),
                }],
                finish_reason: "tool_calls".to_owned(),
                ..Completion::default()
            }
        } else if system.contains("Imagine mode") {
            let prompt = last_user.lines().next().unwrap_or("image").trim();
            Completion {
                tool_calls: vec![ToolCall {
                    id: "call_mock_image".to_owned(),
                    name: "generate_image".to_owned(),
                    arguments: json!({
                        "prompt": prompt,
                        "aspect_ratio": "1:1",
                        "n": 1
                    })
                    .to_string(),
                }],
                finish_reason: "tool_calls".to_owned(),
                ..Completion::default()
            }
        } else if system.contains("# Mode: Work") {
            Completion {
                tool_calls: vec![ToolCall {
                    id: "call_mock_schedule".to_owned(),
                    name: "schedule_task".to_owned(),
                    arguments: json!({
                        "title": "follow-up",
                        "prompt": last_user,
                        "delay_seconds": 0
                    })
                    .to_string(),
                }],
                finish_reason: "tool_calls".to_owned(),
                ..Completion::default()
            }
        } else {
            Completion {
                tool_calls: vec![ToolCall {
                    id: "call_mock_list".to_owned(),
                    name: "list_dir".to_owned(),
                    arguments: json!({"path": "."}).to_string(),
                }],
                finish_reason: "tool_calls".to_owned(),
                ..Completion::default()
            }
        };
        emit_completion(&completion, on_event)?;
        Ok(completion)
    }
}

fn emit_completion(
    completion: &Completion,
    on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
) -> Result<()> {
    if !completion.text.is_empty() {
        on_event(StreamEvent::TextDelta(completion.text.clone()))?;
    }
    for call in &completion.tool_calls {
        on_event(StreamEvent::ToolCall(call.clone()))?;
    }
    Ok(())
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

pub(crate) fn data_url(media_type: &str, data: &ImageData) -> Option<String> {
    match data {
        ImageData::Base64 { data } => Some(format!("data:{media_type};base64,{data}")),
        ImageData::Url { url } => Some(url.clone()),
        ImageData::Path { .. } => None,
    }
}

pub(crate) fn part_fallback_text(part: &ContentPart) -> Option<String> {
    match part {
        ContentPart::Text { text } => Some(text.clone()),
        ContentPart::Image {
            media_type, data, ..
        } => Some(match data {
            ImageData::Base64 { data } => {
                format!("[image {media_type}: {} base64 bytes]", data.len())
            }
            ImageData::Path { path, .. } => format!("[image {media_type}: {path}]"),
            ImageData::Url { url } => format!("[image {media_type}: {url}]"),
        }),
        ContentPart::File {
            media_type, name, ..
        } => Some(format!("[file {name} ({media_type})]")),
        ContentPart::Json { value } => Some(value.to_string()),
    }
}

pub fn system_prompt(workspace: &str, mode: &str) -> String {
    format!(
        "You are Blora Agent, a local {mode} harness.\n\
         Workspace: {workspace}\n\
         Stay inside the workspace. Prefer read_file, list_dir, and search before write_file or shell.\n\
         Return a concise final answer when the task is done."
    )
}

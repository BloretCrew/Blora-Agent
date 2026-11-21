// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

#[cfg(test)]
mod tests {
    use super::super::*;
    use serde_json::Value;

    #[test]
    fn chat_body_preserves_tool_contract_and_is_streaming() {
        let request = CompletionRequest {
            model: "auto".into(),
            messages: vec![ChatMessage::text("user", "hello")],
            tools: vec![ToolDeclaration {
                name: "read_file".into(),
                description: "read".into(),
                parameters: serde_json::json!({"type":"object"}),
            }],
            cache_key: Some("session".into()),
            ..CompletionRequest::default()
        };
        let body = crate::openai::chat_completions_body_with_tools(&request, "auto");
        assert_eq!(body["model"], "auto");
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"][0]["function"]["name"], "read_file");
        assert_eq!(body["prompt_cache_key"], "session");
        let _typed: Value = body;
    }
}

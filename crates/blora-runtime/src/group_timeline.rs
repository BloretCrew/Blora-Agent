// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Runtime-facing wrappers for the persisted group timeline / wake logs and the
//! lightweight wake classifier.

use blora_model::{ChatMessage, CompletionRequest, StreamEvent};
use blora_storage::{GroupMessageRecord, GroupWakeLogRecord};
use blora_types::{BloraError, CancelToken, Result};
use chrono::{DateTime, Utc};

use crate::Runtime;

impl Runtime {
    pub fn insert_group_message(&self, record: &GroupMessageRecord) -> Result<bool> {
        self.store.insert_group_message(record)
    }

    /// Resolve the `(channel_id, group_id)` persisted timeline that belongs to
    /// an IM group session. Scope format written by the dispatcher is
    /// `im:<channel_id>:group:<group_id>`; `im_context` is a fallback for older sessions.
    pub fn group_timeline_scope_for_session(
        &self,
        session_id: &blora_types::SessionId,
    ) -> Result<Option<(String, String)>> {
        if let Some(scope) = self.session_memory_scope(session_id)? {
            let parts: Vec<&str> = scope.splitn(4, ':').collect();
            if parts.len() == 4 && parts[0] == "im" && parts[2] == "group" {
                let channel_id = parts[1].trim();
                let group_id = parts[3].trim();
                if !channel_id.is_empty() && !group_id.is_empty() {
                    return Ok(Some((channel_id.to_owned(), group_id.to_owned())));
                }
            }
        }
        let raw = self.store.get_session_setting(session_id, "im_context")?;
        if let Some(value) = raw
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .filter(|value| {
                value.get("chat_type").and_then(serde_json::Value::as_str) == Some("group")
            })
        {
            let channel_id = value
                .get("channel_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            let group_id = value
                .get("chat_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            if !channel_id.is_empty() && !group_id.is_empty() {
                return Ok(Some((channel_id, group_id)));
            }
        }
        Ok(None)
    }

    pub fn list_group_messages(
        &self,
        channel_id: &str,
        group_id: &str,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        self.store.list_group_messages(channel_id, group_id, limit)
    }

    pub fn find_group_message(
        &self,
        channel_id: &str,
        group_id: &str,
        message_id: &str,
    ) -> Result<Option<GroupMessageRecord>> {
        self.store
            .find_group_message(channel_id, group_id, message_id)
    }

    pub fn mark_group_message_recalled(
        &self,
        channel_id: &str,
        group_id: &str,
        message_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.store
            .mark_group_message_recalled(channel_id, group_id, message_id, now)
    }

    pub fn search_group_messages(
        &self,
        filter: &blora_storage::GroupMessageSearch,
    ) -> Result<Vec<GroupMessageRecord>> {
        self.store.search_group_messages(filter)
    }

    pub fn prune_group_messages_policy(
        &self,
        channel_id: &str,
        group_id: &str,
        retention_days: u32,
        max_messages: usize,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        self.store.prune_group_messages_policy(
            channel_id,
            group_id,
            retention_days,
            max_messages,
            now,
        )
    }

    pub fn list_group_messages_after(
        &self,
        channel_id: &str,
        group_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        self.store
            .list_group_messages_after(channel_id, group_id, after_seq, limit)
    }

    pub fn list_group_messages_before(
        &self,
        channel_id: &str,
        group_id: &str,
        before_seq: i64,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        self.store
            .list_group_messages_before(channel_id, group_id, before_seq, limit)
    }

    pub fn unseen_group_messages(
        &self,
        channel_id: &str,
        group_id: &str,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        self.store
            .unseen_group_messages(channel_id, group_id, limit)
    }

    pub fn mark_group_messages_consumed(
        &self,
        channel_id: &str,
        group_id: &str,
        up_to_seq: i64,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        self.store
            .mark_group_messages_consumed(channel_id, group_id, up_to_seq, now)
    }

    pub fn prune_group_messages(
        &self,
        channel_id: &str,
        group_id: &str,
        cutoff: DateTime<Utc>,
        max_messages: usize,
    ) -> Result<usize> {
        self.store
            .prune_group_messages(channel_id, group_id, cutoff, max_messages)
    }

    pub fn prune_all_group_messages(
        &self,
        retention_days: u32,
        max_messages: u32,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        self.store
            .prune_all_group_messages(retention_days, max_messages, now)
    }

    pub fn clear_group_timeline(&self, channel_id: &str, group_id: &str) -> Result<usize> {
        self.store.clear_group_timeline(channel_id, group_id)
    }

    pub fn insert_group_wake_log(&self, record: &GroupWakeLogRecord) -> Result<()> {
        self.store.insert_group_wake_log(record)
    }

    pub fn list_group_wake_logs(
        &self,
        channel_id: Option<&str>,
        group_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<GroupWakeLogRecord>> {
        self.store.list_group_wake_logs(channel_id, group_id, limit)
    }

    pub fn prune_group_wake_logs(&self, retention_days: u32, now: DateTime<Utc>) -> Result<usize> {
        self.store.prune_group_wake_logs(retention_days, now)
    }

    /// Run a small one-shot completion for the optional wake classifier.
    /// Callers must treat any error as "do not wake" (fail closed).
    pub fn complete_lightweight(
        &self,
        provider: &str,
        model: &str,
        system: &str,
        user: &str,
    ) -> Result<String> {
        let options = crate::RunOptions::default();
        let chain = self.provider_chain(&options, provider.trim())?;
        let mut last_error: Option<BloraError> = None;
        for candidate in chain {
            let model_name = if model.trim().is_empty() {
                candidate.default_model().unwrap_or_default().to_owned()
            } else {
                model.trim().to_owned()
            };
            if model_name.trim().is_empty() {
                last_error = Some(BloraError::provider(
                    "wake classifier model is empty and provider has no default model",
                ));
                continue;
            }
            let request = CompletionRequest {
                model: model_name.clone(),
                messages: vec![
                    ChatMessage::text("system", system),
                    ChatMessage::text("user", user),
                ],
                max_output_tokens: Some(256),
                capabilities: blora_content::ModelCapabilities::heuristic(&model_name),
                ..CompletionRequest::default()
            };
            let cancel = CancelToken::new();
            let mut streamed = String::new();
            match candidate.complete(&request, &cancel, &mut |event| {
                if let StreamEvent::TextDelta(delta) = event {
                    streamed.push_str(&delta);
                }
                Ok(())
            }) {
                Ok(completion) => {
                    let text = if completion.text.trim().is_empty() {
                        streamed
                    } else {
                        completion.text
                    };
                    return Ok(text);
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error
            .unwrap_or_else(|| BloraError::provider("no wake classifier provider available")))
    }
}

#[cfg(test)]
mod tests {
    use blora_storage::CreateSession;
    use blora_types::Mode;

    #[test]
    fn group_timeline_scope_resolves_from_memory_scope_and_im_context() {
        let runtime = crate::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let sid = runtime
            .create_session(CreateSession {
                title: Some("QQ群 · 测试".to_owned()),
                workspace_path: dir.path().to_string_lossy().to_string(),
                mode: Mode::Group,
                parent_session_id: None,
            })
            .unwrap();
        let channel = "snowluma-main";
        let group = "605838959";
        runtime
            .set_session_im_context(
                &sid,
                &format!("im:{channel}:group:{group}"),
                r#"{"platform":"snowluma","chat_type":"group","user_id":"u1"}"#,
            )
            .unwrap();
        assert_eq!(
            runtime.group_timeline_scope_for_session(&sid).unwrap(),
            Some((channel.to_owned(), group.to_owned()))
        );

        // OpenID with ':' still round-trips because channel_id is the first segment after im:.
        runtime
            .set_session_im_context(
                &sid,
                "im:qq-main:group:7DF872500867626F4A734A150DD6E202",
                r#"{"platform":"qq","chat_type":"group","user_id":"u1"}"#,
            )
            .unwrap();
        assert_eq!(
            runtime.group_timeline_scope_for_session(&sid).unwrap(),
            Some((
                "qq-main".to_owned(),
                "7DF872500867626F4A734A150DD6E202".to_owned()
            ))
        );
    }
}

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

    pub fn list_group_messages(
        &self,
        channel_id: &str,
        group_id: &str,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        self.store.list_group_messages(channel_id, group_id, limit)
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

// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Platform adapter contract shared by all IM integrations.

use blora_types::channels::ChannelPermissionInfo;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatType {
    Dm,
    Group,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatTarget {
    pub chat_id: String,
    pub thread_id: Option<String>,
    /// Last inbound message id (or req_id) usable for threaded reply.
    pub reply_anchor_message_id: Option<String>,
}

/// A media item referenced by an inbound platform message. `url` is the
/// remote (or platform-local) source; `local` is filled in after the dispatcher
/// downloads and stores the bytes in the session workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboundAttachment {
    /// `image`, `file`, `audio`, or `video`.
    pub kind: String,
    pub url: Option<String>,
    pub name: Option<String>,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub local: Option<blora_content::AttachmentRef>,
}

#[derive(Clone, Debug)]
pub struct InboundMessage {
    pub channel_id: String,
    pub platform: String,
    pub chat_id: String,
    pub chat_type: ChatType,
    pub thread_id: Option<String>,
    pub user_id: String,
    pub user_name: Option<String>,
    pub message_id: String,
    pub text: String,
    pub reply_to_message_id: Option<String>,
    pub mentioned_bot: bool,
    /// Platform-specific role of the sender inside a group chat (e.g. QQ: member/admin/owner).
    pub sender_role: Option<String>,
    /// Human-readable group/chat name when the platform exposes it (e.g. QQ group_name).
    pub chat_name: Option<String>,
    /// Group member count when the platform exposes it (e.g. QQ group_member_num).
    pub chat_member_count: Option<u32>,
    /// Images/files/audio/video carried by this inbound message.
    pub attachments: Vec<InboundAttachment>,
}

impl InboundMessage {
    pub fn target(&self) -> ChatTarget {
        let anchor = self
            .reply_to_message_id
            .clone()
            .or_else(|| Some(self.message_id.clone()));
        ChatTarget {
            chat_id: self.chat_id.clone(),
            thread_id: self.thread_id.clone(),
            reply_anchor_message_id: anchor,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ChannelEvent {
    Message(InboundMessage),
    /// Non-mentioned group message observed from a platform that supports
    /// full group message delivery (e.g. QQ `GROUP_MESSAGE_CREATE`).
    GroupObserved(InboundMessage),
    /// A platform notice reporting that a group message was recalled.
    MessageRecalled {
        channel_id: String,
        group_id: String,
        message_id: String,
        operator_id: Option<String>,
    },
    ApprovalDecision {
        channel_id: String,
        approval_id: String,
        user_id: String,
        allow: bool,
    },
}

/// Extra context for rich outbound rendering (mentions, media paths, workspace bounds).
#[derive(Clone, Debug, Default)]
pub struct SendOptions {
    /// Whether `<@all>` may be rendered as a platform at-everyone tag.
    pub allow_at_all: bool,
    /// Session workspace used to resolve local media paths in Markdown.
    pub workspace: Option<std::path::PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct SendReceipt {
    pub message_id: Option<String>,
    /// Human-readable notes about fallbacks/degradations applied while sending.
    pub degraded: Vec<String>,
    /// Non-fatal per-segment failures (e.g. media upload failed and degraded to text).
    pub failures: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AdapterError {
    pub message: String,
    pub retryable: bool,
    pub session_expired: bool,
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl AdapterError {
    pub fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
            session_expired: false,
        }
    }

    pub fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            session_expired: false,
        }
    }

    pub fn expired(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            session_expired: true,
        }
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::fatal(message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelState {
    Stopped,
    Starting,
    Online,
    Reconnecting,
    Error,
}

impl ChannelState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Online => "online",
            Self::Reconnecting => "reconnecting",
            Self::Error => "error",
        }
    }
}

pub type PlatformPermissionsCallback = Arc<
    dyn Fn(Vec<ChannelPermissionInfo>, BTreeMap<String, Vec<ChannelPermissionInfo>>) + Send + Sync,
>;

pub struct AdapterRunContext {
    pub channel_id: String,
    pub daemon_base: String,
    pub inbound: mpsc::Sender<ChannelEvent>,
    pub stop: watch::Receiver<bool>,
    pub status: Arc<dyn Fn(ChannelState, Option<String>) + Send + Sync>,
    pub permissions: PlatformPermissionsCallback,
}

impl Clone for AdapterRunContext {
    fn clone(&self) -> Self {
        Self {
            channel_id: self.channel_id.clone(),
            daemon_base: self.daemon_base.clone(),
            inbound: self.inbound.clone(),
            stop: self.stop.clone(),
            status: self.status.clone(),
            permissions: self.permissions.clone(),
        }
    }
}

impl AdapterRunContext {
    pub fn set_status(&self, state: ChannelState, error: Option<String>) {
        (self.status)(state, error);
    }

    pub fn set_permissions(
        &self,
        platform: Vec<ChannelPermissionInfo>,
        groups: BTreeMap<String, Vec<ChannelPermissionInfo>>,
    ) {
        (self.permissions)(platform, groups);
    }
}

pub struct ApprovalPrompt {
    pub approval_id: String,
    pub capability: String,
    pub summary: String,
    /// Optional extra hint appended to the prompt (e.g. group-chat approval restrictions).
    pub note: Option<String>,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Unified platform adapter. Implementations must be `Send + Sync` with interior mutability.
pub trait ChannelAdapter: Send + Sync {
    fn max_message_length(&self) -> usize {
        4000
    }

    fn supports_editing(&self) -> bool {
        false
    }

    fn split_paragraphs(&self) -> bool {
        false
    }

    fn strip_markdown(&self) -> bool {
        false
    }

    fn run<'a>(&'a self, ctx: AdapterRunContext) -> BoxFuture<'a, Result<(), AdapterError>>;

    fn send_text<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>>;

    /// Send text with extra rich-rendering options. Platforms with a rich outbound
    /// pipeline override this; the default forwards to `send_text`.
    fn send_text_with_options<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
        _options: &'a SendOptions,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        self.send_text(target, text, reply_to)
    }

    /// Best-effort lookup of a human-readable sender nickname when the event only
    /// carried an opaque openid. Cached by platform implementations.
    fn fetch_user_name<'a>(
        &'a self,
        _chat_id: &'a str,
        user_id: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let _ = user_id;
            None
        })
    }

    fn edit_text<'a>(
        &'a self,
        _target: &'a ChatTarget,
        _message_id: &'a str,
        _text: &'a str,
        _finalize: bool,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async { Err(AdapterError::unsupported("message editing not supported")) })
    }

    /// Recall/withdraw a message previously sent by the bot. Platforms that do
    /// not expose a recall API keep the default unsupported error.
    fn recall_message<'a>(
        &'a self,
        _target: &'a ChatTarget,
        _message_id: &'a str,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async { Err(AdapterError::unsupported("当前渠道不支持撤回消息")) })
    }

    fn send_typing<'a>(&'a self, _target: &'a ChatTarget, _typing: bool) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn send_approval_prompt<'a>(
        &'a self,
        target: &'a ChatTarget,
        prompt: &'a ApprovalPrompt,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        Box::pin(async move {
            let mut text = format!(
                "🔐 工具调用审批（{id_short}）\n能力：{cap}\n内容：{summary}\n\n回复 /approve 批准，或 /deny 拒绝（多个待审批时可用 /approve {id_full}）。",
                id_short = short_id(&prompt.approval_id),
                id_full = prompt.approval_id,
                cap = prompt.capability,
                summary = truncate(&prompt.summary, 600),
            );
            if let Some(note) = prompt
                .note
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
            {
                text.push_str("\n\n");
                text.push_str(note);
            }
            self.send_text(target, &text, None).await
        })
    }

    /// Best-effort platform notice sent to a group chat (e.g. authorization approved / scope
    /// changed / revoked). Platforms that can route a group id without prior inbound state should
    /// override this (e.g. QQ always targets the group messages endpoint).
    fn send_group_notice<'a>(
        &'a self,
        group_id: &'a str,
        text: &'a str,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        let target = ChatTarget {
            chat_id: group_id.to_owned(),
            thread_id: None,
            reply_anchor_message_id: None,
        };
        let text = text.to_owned();
        Box::pin(async move { self.send_text(&target, &text, None).await })
    }

    /// Stop long-lived resources / unregister webhooks before shutdown.
    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

pub fn short_id(id: &str) -> String {
    if id.len() <= 10 {
        id.to_owned()
    } else {
        id.chars().take(8).collect()
    }
}

pub fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Split text into UTF-8-safe chunks of at most `max_chars` characters, preferring paragraph/newline breaks.
pub fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 {
        return vec![text.to_owned()];
    }
    if text.chars().count() <= max_chars {
        return if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![text.to_owned()]
        };
    }
    let mut out = Vec::new();
    let mut rest = text;
    while rest.chars().count() > max_chars {
        let byte_limit: usize = rest.chars().take(max_chars).map(char::len_utf8).sum();
        let slice = &rest[..byte_limit];
        let cut_at = slice
            .rfind("\n\n")
            .map(|pos| pos + 2)
            .or_else(|| slice.rfind('\n').map(|pos| pos + 1))
            .filter(|pos| *pos > byte_limit / 4)
            .unwrap_or(byte_limit);
        let piece = rest[..cut_at].trim_end();
        if !piece.is_empty() {
            out.push(piece.to_owned());
        }
        rest = rest[cut_at..].trim_start_matches('\n');
    }
    let tail = rest.trim_end();
    if !tail.is_empty() {
        out.push(tail.to_owned());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_text_respects_char_limit_and_paragraphs() {
        let s = format!("{}\n\n{}", "甲".repeat(40), "乙".repeat(40));
        let parts = chunk_text(&s, 50);
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|p| p.chars().count() <= 50));
    }

    struct RecordingAdapter {
        sent: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl ChannelAdapter for RecordingAdapter {
        fn run<'a>(&'a self, _ctx: AdapterRunContext) -> BoxFuture<'a, Result<(), AdapterError>> {
            Box::pin(async { Ok(()) })
        }

        fn send_text<'a>(
            &'a self,
            target: &'a ChatTarget,
            text: &'a str,
            _reply_to: Option<&'a str>,
        ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
            self.sent
                .lock()
                .unwrap()
                .push((target.chat_id.clone(), text.to_owned()));
            Box::pin(async { Ok(SendReceipt::default()) })
        }
    }

    #[tokio::test]
    async fn default_approval_prompt_appends_group_note_and_group_notice_routes_to_chat() {
        let adapter = RecordingAdapter {
            sent: std::sync::Mutex::new(Vec::new()),
        };
        let target = ChatTarget {
            chat_id: "G1".into(),
            thread_id: None,
            reply_anchor_message_id: None,
        };
        let prompt = ApprovalPrompt {
            approval_id: "approval_123456789".into(),
            capability: "shell".into(),
            summary: "rm -rf /tmp/x".into(),
            note: Some("群聊提示：仅私聊已授权成员可审批。".into()),
        };
        adapter
            .send_approval_prompt(&target, &prompt)
            .await
            .unwrap();
        adapter
            .send_group_notice("G1", "✅ 本群已获管理员授权")
            .await
            .unwrap();
        let sent = adapter.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert!(sent[0].1.contains("/approve 批准"));
        assert!(sent[0].1.contains("群聊提示：仅私聊已授权成员可审批。"));
        assert_eq!(sent[1].0, "G1");
        assert!(sent[1].1.contains("本群已获管理员授权"));
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `im_send` host tool: proactive group messages through the active channel adapter.

use super::adapter::{AdapterError, ChatTarget, SendOptions};
use super::manager::ChannelManager;
use blora_content::ToolOutcome;
use blora_model::ToolDeclaration;
use blora_runtime::{KernelTool, KernelToolContext, KernelToolError};
use blora_types::Mode;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

pub(crate) struct ImSendTool {
    manager: Arc<ChannelManager>,
    handle: tokio::runtime::Handle,
}

impl ImSendTool {
    pub fn new(manager: Arc<ChannelManager>, handle: tokio::runtime::Handle) -> Self {
        Self { manager, handle }
    }
}

impl KernelTool for ImSendTool {
    fn declaration(&self) -> ToolDeclaration {
        ToolDeclaration {
            name: "im_send".to_owned(),
            description: "向当前群聊会话绑定的群发送一条主动消息（Markdown 富文本）。content 支持标准 Markdown、<@openid> 提及、<@all>（仅群配置允许时生效）、![说明](工作区路径或URL) 图片与 [文件名](工作区路径) 文件。可选 reply_to_message_id 引用指定消息。每次运行中至少成功调用一次后，本轮最终文本不会自动发送。".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "description": "要发送的 Markdown 内容"
                    },
                    "reply_to_message_id": {
                        "type": "string",
                        "description": "可选：要引用的消息 ID"
                    }
                },
                "required": ["content"],
                "additionalProperties": false
            }),
        }
    }

    fn read_only(&self) -> bool {
        false
    }

    fn requires_approval(&self) -> bool {
        false
    }

    fn offered_in(&self, mode: Mode) -> bool {
        mode == Mode::Group
    }

    fn call(
        &self,
        ctx: &KernelToolContext,
        arguments: Value,
    ) -> std::result::Result<ToolOutcome, KernelToolError> {
        let content = arguments
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| KernelToolError::new("im_send 需要非空的 content 字符串"))?
            .to_owned();
        let reply_to = arguments
            .get("reply_to_message_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let Some(binding) = self.manager.group_bridge.binding_for(&ctx.session_id) else {
            return Err(KernelToolError::new(
                "im_send 仅可在当前群会话绑定有效时使用（未找到当前会话对应的群）",
            ));
        };
        let Some(group) = self
            .manager
            .groups
            .get(&binding.channel_id, &binding.group_id)
        else {
            return Err(KernelToolError::new("当前群授权记录不存在，无法发送"));
        };
        if group.status != "approved" {
            return Err(KernelToolError::new("当前群尚未获得管理员授权，无法发送"));
        }

        let run_id = ctx.run_id.to_string();
        self.manager
            .group_bridge
            .check_im_send_allowed(
                &binding.channel_id,
                &binding.group_id,
                group.proactive_min_interval_secs,
                group.proactive_max_per_hour,
                Some(&run_id),
            )
            .map_err(KernelToolError::new)?;

        let target = ChatTarget {
            chat_id: binding.group_id.clone(),
            thread_id: None,
            reply_anchor_message_id: reply_to.clone(),
        };
        let options = SendOptions {
            allow_at_all: group.allow_at_all,
            workspace: binding.workspace.clone(),
        };
        let manager = self.manager.clone();
        let channel_id = binding.channel_id.clone();
        let content_for_send = content.clone();
        let reply_for_send = reply_to.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.handle.spawn(async move {
            let result = match manager.get_adapter(&channel_id).await {
                Some(adapter) => {
                    adapter
                        .send_text_with_options(
                            &target,
                            &content_for_send,
                            reply_for_send.as_deref(),
                            &options,
                        )
                        .await
                }
                None => Err(AdapterError::fatal("渠道适配器未运行")),
            };
            let _ = tx.send(result);
        });

        let receipt = match rx.recv_timeout(Duration::from_secs(35)) {
            Ok(Ok(receipt)) => receipt,
            Ok(Err(err)) => {
                return Err(KernelToolError {
                    message: format!("im_send 发送失败：{}", err.message),
                    retryable: err.retryable,
                });
            }
            Err(_) => {
                return Err(KernelToolError {
                    message: "im_send 发送超时".to_owned(),
                    retryable: true,
                });
            }
        };

        self.manager.group_bridge.mark_im_send_used(&run_id);
        self.manager.group_bridge.record_bot_send(
            &binding.channel_id,
            &binding.group_id,
            true,
            Some(&run_id),
        );

        if let Some(runtime) = self.manager.runtime() {
            let now = chrono::Utc::now();
            let record = blora_storage::GroupMessageRecord {
                seq: 0,
                id: format!("gm-{}", uuid::Uuid::new_v4().simple()),
                channel_id: binding.channel_id.clone(),
                group_id: binding.group_id.clone(),
                message_id: format!("bot-{}", uuid::Uuid::new_v4().simple()),
                timestamp: now,
                sender_id: "bot".to_owned(),
                sender_name: Some("Blora".to_owned()),
                sender_role: Some("bot".to_owned()),
                content: content.clone(),
                mentions: Vec::new(),
                reply_to_message_id: reply_to.clone(),
                attachments: "[]".to_owned(),
                mentioned_bot: false,
                consumed_at: Some(now),
                created_at: now,
            };
            let _ = runtime.insert_group_message(&record);
        }

        let payload = json!({
            "ok": true,
            "message_id": receipt.message_id,
            "degraded": receipt.degraded,
            "failures": receipt.failures,
        });
        Ok(ToolOutcome::text(payload.to_string()))
    }
}

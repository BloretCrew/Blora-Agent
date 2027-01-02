// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `im_recall` host tool: recall Blora's own earlier group messages.

use super::adapter::{AdapterError, ChatTarget};
use super::manager::ChannelManager;
use blora_content::ToolOutcome;
use blora_model::ToolDeclaration;
use blora_runtime::{KernelTool, KernelToolContext, KernelToolError};
use blora_types::Mode;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const MAX_RECALL_BATCH: usize = 20;

pub(crate) struct ImRecallTool {
    manager: Arc<ChannelManager>,
    handle: tokio::runtime::Handle,
}

impl ImRecallTool {
    pub fn new(manager: Arc<ChannelManager>, handle: tokio::runtime::Handle) -> Self {
        Self { manager, handle }
    }
}

fn push_message_id(ids: &mut Vec<String>, value: &Value) -> Result<(), KernelToolError> {
    let raw = match value {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        _ => return Err(KernelToolError::new("message_id 必须是字符串或数字")),
    };
    if raw.is_empty() {
        return Err(KernelToolError::new("message_id 不能为空"));
    }
    if !ids.contains(&raw) {
        if ids.len() >= MAX_RECALL_BATCH {
            return Err(KernelToolError::new(format!(
                "一次最多撤回 {MAX_RECALL_BATCH} 条消息"
            )));
        }
        ids.push(raw);
    }
    Ok(())
}

fn collect_message_ids(arguments: &Value) -> Result<Vec<String>, KernelToolError> {
    let mut ids = Vec::new();
    if let Some(single) = arguments.get("message_id") {
        push_message_id(&mut ids, single)?;
    }
    if let Some(many) = arguments.get("message_ids") {
        let Some(items) = many.as_array() else {
            return Err(KernelToolError::new("message_ids 必须是数组"));
        };
        for item in items {
            push_message_id(&mut ids, item)?;
        }
    }
    if ids.is_empty() {
        return Err(KernelToolError::new(
            "im_recall 需要 message_id 或 message_ids（从时间线的 [message_id: ...] 或 im_send 返回结果获取）",
        ));
    }
    Ok(ids)
}

impl KernelTool for ImRecallTool {
    fn declaration(&self) -> ToolDeclaration {
        ToolDeclaration {
            name: "im_recall".to_owned(),
            description: "撤回 Blora 在当前群会话中先前发送的消息（只能撤回自己发送的消息，不能撤回群成员消息）。从 <group-timeline> 每行的 [message_id: ...] 或 im_send 返回的 message_id 获取目标；支持单条 message_id 或批量 message_ids（最多 20 条）。平台通常只允许短时间内（如 2 分钟）撤回。".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "message_id": {
                        "type": "string",
                        "description": "要撤回的消息 ID"
                    },
                    "message_ids": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "可选：批量撤回的消息 ID 列表（最多 20 条）"
                    }
                },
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
        let ids = collect_message_ids(&arguments)?;
        let Some(binding) = self.manager.group_bridge.binding_for(&ctx.session_id) else {
            return Err(KernelToolError::new(
                "im_recall 仅可在当前群会话绑定有效时使用（未找到当前会话对应的群）",
            ));
        };
        let Some(group) = self
            .manager
            .groups
            .get(&binding.channel_id, &binding.group_id)
        else {
            return Err(KernelToolError::new("当前群授权记录不存在，无法撤回"));
        };
        if group.status != "approved" {
            return Err(KernelToolError::new("当前群尚未获得管理员授权，无法撤回"));
        }
        let Some(runtime) = self.manager.runtime() else {
            return Err(KernelToolError::new("运行时尚未就绪，无法撤回"));
        };

        let target = ChatTarget {
            chat_id: binding.group_id.clone(),
            thread_id: None,
            reply_anchor_message_id: None,
        };
        let mut recalled: Vec<Value> = Vec::new();
        let mut already_recalled: Vec<String> = Vec::new();
        let mut failed: Vec<Value> = Vec::new();

        for id in &ids {
            let record =
                match runtime.find_group_message(&binding.channel_id, &binding.group_id, id) {
                    Ok(Some(record)) => record,
                    Ok(None) => {
                        failed.push(json!({
                            "message_id": id,
                            "error": "本地群时间线中找不到该消息，可能不是 Blora 发送的或已被清理"
                        }));
                        continue;
                    }
                    Err(err) => {
                        failed.push(json!({
                            "message_id": id,
                            "error": format!("查询本地消息失败: {err}")
                        }));
                        continue;
                    }
                };
            if !super::dispatcher::is_bot_group_record(&record) {
                failed.push(json!({
                    "message_id": id,
                    "error": "只能撤回 Blora 自己发送的消息"
                }));
                continue;
            }
            if record.recalled_at.is_some() {
                already_recalled.push(id.clone());
                continue;
            }
            let platform_id = record
                .message_id
                .split_once('#')
                .map(|(base, _)| base)
                .unwrap_or(record.message_id.as_str())
                .to_owned();
            let target = target.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let manager = self.manager.clone();
            let channel_id = binding.channel_id.clone();
            self.handle.spawn(async move {
                let result = match manager.get_adapter(&channel_id).await {
                    Some(adapter) => adapter.recall_message(&target, &platform_id).await,
                    None => Err(AdapterError::fatal("渠道适配器未运行")),
                };
                let _ = tx.send(result);
            });
            match rx.recv_timeout(Duration::from_secs(35)) {
                Ok(Ok(())) => {
                    let marked = runtime
                        .mark_group_message_recalled(
                            &binding.channel_id,
                            &binding.group_id,
                            &record.message_id,
                            chrono::Utc::now(),
                        )
                        .unwrap_or(false);
                    recalled.push(json!({
                        "message_id": id,
                        "marked": marked,
                        "preview": record.content.chars().take(80).collect::<String>()
                    }));
                }
                Ok(Err(err)) => {
                    failed.push(json!({
                        "message_id": id,
                        "error": err.message
                    }));
                }
                Err(_) => {
                    failed.push(json!({
                        "message_id": id,
                        "error": "撤回请求超时"
                    }));
                }
            }
        }

        let ok = failed.is_empty();
        let payload = json!({
            "ok": ok,
            "recalled": recalled,
            "already_recalled": already_recalled,
            "failed": failed,
        });
        Ok(ToolOutcome::text(payload.to_string()))
    }
}

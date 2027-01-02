// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `im_search_messages` host tool: search the local group message archive by
//! keyword, sender, and time range.

use super::manager::ChannelManager;
use blora_content::ToolOutcome;
use blora_model::ToolDeclaration;
use blora_runtime::{KernelTool, KernelToolContext, KernelToolError};
use blora_storage::{GroupMessageRecord, GroupMessageSearch};
use blora_types::Mode;
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::{Value, json};
use std::sync::Arc;

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;
const MAX_CONTENT_CHARS: usize = 1000;

pub(crate) struct ImSearchMessagesTool {
    manager: Arc<ChannelManager>,
}

impl ImSearchMessagesTool {
    pub fn new(manager: Arc<ChannelManager>) -> Self {
        Self { manager }
    }
}

fn parse_local_bound(raw: &str, is_end: bool) -> Result<DateTime<Utc>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("时间不能为空".to_owned());
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let time = if is_end {
            date.and_hms_nano_opt(23, 59, 59, 999_999_999)
                .ok_or_else(|| format!("无效日期: {raw}"))?
        } else {
            date.and_hms_opt(0, 0, 0)
                .ok_or_else(|| format!("无效日期: {raw}"))?
        };
        return local_naive_to_utc(time, is_end, raw);
    }
    for format in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M", "%Y/%m/%d %H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(raw, format) {
            return local_naive_to_utc(naive, is_end, raw);
        }
    }
    Err(format!(
        "无法解析时间「{raw}」；支持 YYYY-MM-DD、YYYY-MM-DD HH:MM[:SS] 或 RFC3339（无时区按本地时间）"
    ))
}

fn local_naive_to_utc(
    naive: NaiveDateTime,
    is_end: bool,
    raw: &str,
) -> Result<DateTime<Utc>, String> {
    use chrono::LocalResult;
    match chrono::Local.from_local_datetime(&naive) {
        LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, second) => {
            let dt = if is_end { second } else { first };
            Ok(dt.with_timezone(&Utc))
        }
        LocalResult::None => Err(format!("本地时间不存在（夏令时跳变）: {raw}")),
    }
}

fn message_to_json(record: &GroupMessageRecord) -> Value {
    let total_chars = record.content.chars().count();
    let content: String = record.content.chars().take(MAX_CONTENT_CHARS).collect();
    json!({
        "seq": record.seq,
        "message_id": record.message_id,
        "time": record
            .timestamp
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        "timestamp": record.timestamp.to_rfc3339(),
        "sender": record
            .sender_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(record.sender_id.as_str()),
        "sender_id": record.sender_id,
        "sender_role": record.sender_role,
        "content": content,
        "content_truncated": total_chars > MAX_CONTENT_CHARS,
        "has_attachments": record.attachments.trim() != "[]" && !record.attachments.trim().is_empty(),
        "reply_to_message_id": record.reply_to_message_id,
        "recalled": record.recalled_at.is_some(),
        "recalled_at": record.recalled_at.map(|ts| ts.to_rfc3339()),
    })
}

impl KernelTool for ImSearchMessagesTool {
    fn declaration(&self) -> ToolDeclaration {
        ToolDeclaration {
            name: "im_search_messages".to_owned(),
            description: "搜索当前群会话本地持久化的全部消息记录（含非触发消息与已撤回消息）。可按关键词 query、发送人 sender（昵称或 openid）、时间范围 from/to 过滤；时间无时区时按运行环境本地时间解析，支持 YYYY-MM-DD 或 YYYY-MM-DD HH:MM[:SS] 或 RFC3339。返回的 message_id 可直接用于 im_send 引用或 im_recall 撤回。".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "关键词（多个词用空格分隔，需全部匹配；不区分英文大小写）"
                    },
                    "sender": {
                        "type": "string",
                        "description": "发送人：昵称（子串匹配）或 openid（精确匹配）"
                    },
                    "from": {
                        "type": "string",
                        "description": "起始时间（含）：YYYY-MM-DD、YYYY-MM-DD HH:MM[:SS] 或 RFC3339，无时区按本地时间"
                    },
                    "to": {
                        "type": "string",
                        "description": "结束时间（含）：当天仅写日期时包含全天，无时区按本地时间"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LIMIT,
                        "description": "最多返回条数，默认 20"
                    },
                    "order": {
                        "type": "string",
                        "enum": ["newest", "oldest"],
                        "description": "排序：newest 最新优先（默认），oldest 最早优先"
                    },
                    "include_recalled": {
                        "type": "boolean",
                        "description": "是否包含已撤回消息，默认 true"
                    }
                },
                "additionalProperties": false
            }),
        }
    }

    fn read_only(&self) -> bool {
        true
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
        let Some(binding) = self.manager.group_bridge.binding_for(&ctx.session_id) else {
            return Err(KernelToolError::new(
                "im_search_messages 仅可在当前群会话绑定有效时使用（未找到当前会话对应的群）",
            ));
        };
        let Some(runtime) = self.manager.runtime() else {
            return Err(KernelToolError::new("运行时尚未就绪，无法搜索消息"));
        };
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let sender = arguments
            .get("sender")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let from = match arguments
            .get("from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(parse_local_bound(raw, false).map_err(KernelToolError::new)?),
            None => None,
        };
        let to = match arguments
            .get("to")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(parse_local_bound(raw, true).map_err(KernelToolError::new)?),
            None => None,
        };
        if let (Some(from), Some(to)) = (from, to)
            && from > to
        {
            return Err(KernelToolError::new("from 不能晚于 to"));
        }
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_LIMIT)
            .clamp(1, MAX_LIMIT);
        let oldest_first = match arguments.get("order").and_then(Value::as_str) {
            None => false,
            Some(order) if order.eq_ignore_ascii_case("newest") => false,
            Some(order) if order.eq_ignore_ascii_case("oldest") => true,
            Some(other) => {
                return Err(KernelToolError::new(format!(
                    "order 只能是 newest 或 oldest，收到 {other}"
                )));
            }
        };
        let include_recalled = arguments
            .get("include_recalled")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let filter = GroupMessageSearch {
            channel_id: binding.channel_id.clone(),
            group_id: binding.group_id.clone(),
            query,
            sender,
            from,
            to,
            include_recalled,
            oldest_first,
            limit,
        };
        let messages = runtime
            .search_group_messages(&filter)
            .map_err(|err| KernelToolError::new(format!("搜索群消息失败: {err}")))?;
        let payload = json!({
            "ok": true,
            "count": messages.len(),
            "limit": limit,
            "messages": messages.iter().map(message_to_json).collect::<Vec<_>>(),
        });
        Ok(ToolOutcome::text(payload.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_local_date_and_datetime_bounds() {
        let start = parse_local_bound("2027-01-02", false).unwrap();
        let end = parse_local_bound("2027-01-02", true).unwrap();
        assert!(start < end);
        assert_eq!(
            start
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
            "2027-01-02 00:00:00"
        );
        assert_eq!(
            end.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S%.9f")
                .to_string(),
            "2027-01-02 23:59:59.999999999"
        );
        let dt = parse_local_bound("2027-01-02 08:30", true).unwrap();
        assert_eq!(
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string(),
            "2027-01-02 08:30:00"
        );
        let rfc = parse_local_bound("2027-01-02T00:30:00Z", false).unwrap();
        assert_eq!(rfc.to_rfc3339(), "2027-01-02T00:30:00+00:00");
    }

    #[test]
    fn rejects_unparseable_bounds() {
        assert!(parse_local_bound("not-a-time", false).is_err());
        assert!(parse_local_bound("", false).is_err());
    }
}

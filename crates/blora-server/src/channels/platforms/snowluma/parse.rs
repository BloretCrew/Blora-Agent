// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Pure OneBot v11 event parsing for the SnowLuma channel adapter.

use super::super::super::adapter::{ChatType, InboundAttachment, InboundMessage};
use serde_json::{Value, json};

pub(crate) struct ParsedMessage {
    pub message: InboundMessage,
    pub dedup_key: String,
    pub self_id: Option<String>,
    pub temp_group_id: Option<String>,
}

fn nonempty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn value_to_id(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn field_to_id(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(value_to_id)
}

fn unescape_cq(raw: &str) -> String {
    raw.replace("&#91;", "[")
        .replace("&#93;", "]")
        .replace("&#44;", ",")
        .replace("&amp;", "&")
}

/// Parse an OneBot CQ-code string into message segments.
pub(crate) fn parse_cq_string(input: &str) -> Vec<Value> {
    let mut segments = Vec::new();
    let mut rest = input;
    let mut text = String::new();
    while let Some(start) = rest.find("[CQ:") {
        text.push_str(&rest[..start]);
        if !text.is_empty() {
            segments.push(json!({"type": "text", "data": {"text": std::mem::take(&mut text)}}));
        }
        let after = &rest[start + 4..];
        let Some(end) = after.find(']') else {
            text.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let body = &after[..end];
        let mut parts = body.split(',');
        let seg_type = parts.next().unwrap_or("").trim();
        let mut data = serde_json::Map::new();
        for pair in parts {
            if let Some((key, value)) = pair.split_once('=') {
                let key = key.trim();
                if !key.is_empty() {
                    data.insert(key.to_owned(), Value::String(unescape_cq(value)));
                }
            }
        }
        if !seg_type.is_empty() {
            segments.push(json!({"type": seg_type, "data": Value::Object(data)}));
        }
        rest = &after[end + 1..];
    }
    if !rest.is_empty() {
        text.push_str(rest);
    }
    if !text.is_empty() {
        segments.push(json!({"type": "text", "data": {"text": text}}));
    }
    segments
}

fn segments_from_message(message: Option<&Value>) -> Vec<Value> {
    match message {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(s)) => parse_cq_string(s),
        Some(Value::Object(_)) => vec![message.cloned().unwrap_or(Value::Null)],
        _ => Vec::new(),
    }
}

fn push_block(out: &mut String, block: &str) {
    let block = block.trim();
    if block.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(block);
}

fn truncate_chars(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn format_forward_nodes(nodes: &[Value], depth: usize, out: &mut Vec<String>) {
    if depth >= 3 {
        return;
    }
    for node in nodes.iter().take(8) {
        let data = node.get("data").unwrap_or(node);
        let sender = nonempty_str(data, "nickname")
            .or_else(|| nonempty_str(data, "name"))
            .or_else(|| nonempty_str(data, "user_id"))
            .unwrap_or("成员");
        let content = if let Some(content) = data.get("content").or_else(|| data.get("message")) {
            let segs = segments_from_message(Some(content));
            let mut inner = String::new();
            for seg in &segs {
                let ty = seg.get("type").and_then(Value::as_str).unwrap_or("");
                let d = seg.get("data").unwrap_or(&Value::Null);
                match ty {
                    "text" => inner.push_str(d.get("text").and_then(Value::as_str).unwrap_or("")),
                    "at" => {
                        let qq = d.get("qq").and_then(Value::as_str).unwrap_or("");
                        inner.push_str(&format!("@{qq}"));
                    }
                    "image" => {
                        let url = nonempty_str(d, "url")
                            .or_else(|| nonempty_str(d, "file"))
                            .unwrap_or("");
                        inner.push_str(&format!("[图片] {url}"));
                    }
                    _ => {}
                }
            }
            inner
        } else {
            nonempty_str(data, "content")
                .or_else(|| nonempty_str(data, "text"))
                .unwrap_or("")
                .to_owned()
        };
        let content = truncate_chars(content.trim(), 300);
        if !content.is_empty() {
            out.push(format!("{sender}: {content}"));
        }
        if let Some(children) = data.get("content").and_then(Value::as_array)
            && children
                .iter()
                .any(|c| c.get("type").and_then(Value::as_str) == Some("node"))
        {
            format_forward_nodes(children, depth + 1, out);
        }
    }
}

fn push_remote_attachment(
    attachments: &mut Vec<InboundAttachment>,
    kind: &str,
    name: Option<&str>,
    url: Option<&str>,
    fallback_name: Option<&str>,
    size: Option<u64>,
) {
    let Some(url) = url.map(str::trim).filter(|url| {
        url.starts_with("http://") || url.starts_with("https://") || url.starts_with("//")
    }) else {
        return;
    };
    let url = if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        url.to_owned()
    };
    attachments.push(InboundAttachment {
        kind: kind.to_owned(),
        url: Some(url),
        name: name
            .or(fallback_name)
            .map(str::trim)
            .filter(|name| !name.is_empty() && !name.starts_with('['))
            .map(str::to_owned),
        mime: None,
        size,
        local: None,
    });
}

fn render_segment(
    seg: &Value,
    self_id: Option<&str>,
    out: &mut String,
    attachments: &mut Vec<InboundAttachment>,
) -> bool {
    let seg_type = seg
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let data = seg.get("data").unwrap_or(&Value::Null);
    let mut mentioned = false;
    match seg_type.as_str() {
        "text" => {
            if let Some(text) = data.get("text").and_then(Value::as_str) {
                out.push_str(text);
            }
        }
        "markdown" => {
            if let Some(text) = nonempty_str(data, "content").or_else(|| nonempty_str(data, "text"))
            {
                out.push_str(text);
            }
        }
        "at" => {
            let qq = data
                .get("qq")
                .and_then(value_to_id)
                .or_else(|| nonempty_str(data, "qq").map(str::to_owned))
                .unwrap_or_default();
            if qq == "all" {
                out.push_str("@全体成员");
            } else if !qq.is_empty() && Some(qq.as_str()) == self_id {
                mentioned = true;
            } else if !qq.is_empty() {
                let name = nonempty_str(data, "name")
                    .or_else(|| nonempty_str(data, "nickname"))
                    .or_else(|| nonempty_str(data, "card"))
                    .unwrap_or(&qq);
                out.push('@');
                out.push_str(name);
            }
        }
        "reply" => {}
        "image" => {
            let summary = nonempty_str(data, "summary")
                .or_else(|| nonempty_str(data, "alt"))
                .unwrap_or("");
            let src = nonempty_str(data, "url")
                .or_else(|| nonempty_str(data, "file"))
                .or_else(|| nonempty_str(data, "path"))
                .unwrap_or("");
            if !src.is_empty() {
                let label = if summary.is_empty() {
                    "[图片]".to_owned()
                } else {
                    format!("[图片: {}]", truncate_chars(summary, 80))
                };
                push_block(out, &format!("{label} {src}"));
                push_remote_attachment(
                    attachments,
                    "image",
                    None,
                    Some(src),
                    nonempty_str(data, "file"),
                    None,
                );
            }
        }
        "record" => {
            let src = nonempty_str(data, "url")
                .or_else(|| nonempty_str(data, "file"))
                .unwrap_or("");
            if !src.is_empty() {
                push_block(out, &format!("[语音] {src}"));
                push_remote_attachment(
                    attachments,
                    "audio",
                    nonempty_str(data, "filename").or_else(|| nonempty_str(data, "name")),
                    Some(src),
                    None,
                    None,
                );
            }
        }
        "video" => {
            let src = nonempty_str(data, "url")
                .or_else(|| nonempty_str(data, "file"))
                .unwrap_or("");
            if !src.is_empty() {
                push_block(out, &format!("[视频] {src}"));
                push_remote_attachment(
                    attachments,
                    "video",
                    nonempty_str(data, "filename").or_else(|| nonempty_str(data, "name")),
                    Some(src),
                    None,
                    None,
                );
            }
        }
        "file" => {
            let name = nonempty_str(data, "name")
                .or_else(|| nonempty_str(data, "filename"))
                .or_else(|| nonempty_str(data, "file"))
                .unwrap_or("文件");
            let size = data
                .get("file_size")
                .or_else(|| data.get("size"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let src = nonempty_str(data, "url")
                .or_else(|| {
                    nonempty_str(data, "file").filter(|value| {
                        value.starts_with("http://") || value.starts_with("https://")
                    })
                })
                .or_else(|| nonempty_str(data, "file_id"))
                .or_else(|| nonempty_str(data, "id"))
                .unwrap_or("");
            let size_part = if size > 0 {
                format!(" ({size}B)")
            } else {
                String::new()
            };
            let label = format!("[文件 {}{}]", truncate_chars(name, 80), size_part);
            if src.is_empty() {
                push_block(out, &label);
            } else {
                push_block(out, &format!("{label} {src}"));
            }
            let explicit_name =
                nonempty_str(data, "name").or_else(|| nonempty_str(data, "filename"));
            push_remote_attachment(
                attachments,
                "file",
                explicit_name,
                Some(src),
                None,
                (size > 0).then_some(size),
            );
        }
        "json" => {
            let raw = data.get("data");
            let text = match raw {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Object(_)) => raw.map(Value::to_string).unwrap_or_default(),
                _ => String::new(),
            };
            if !text.trim().is_empty() {
                push_block(out, &format!("[卡片 JSON] {}", truncate_chars(&text, 600)));
            }
        }
        "xml" => {
            let text = data.get("data").and_then(Value::as_str).unwrap_or("");
            if !text.trim().is_empty() {
                push_block(out, &format!("[卡片 XML] {}", truncate_chars(text, 600)));
            }
        }
        "face" => {
            let id = data
                .get("id")
                .and_then(value_to_id)
                .or_else(|| nonempty_str(data, "id").map(str::to_owned))
                .unwrap_or_default();
            if !id.is_empty() {
                out.push_str(&format!("[表情 {id}]"));
            }
        }
        "mface" => {
            let label = nonempty_str(data, "summary")
                .or_else(|| nonempty_str(data, "text"))
                .or_else(|| nonempty_str(data, "name"))
                .unwrap_or("表情");
            out.push_str(&format!("[表情 {}]", truncate_chars(label, 80)));
        }
        "forward" => {
            let id = data
                .get("id")
                .and_then(value_to_id)
                .or_else(|| data.get("res_id").and_then(value_to_id))
                .or_else(|| data.get("forward_id").and_then(value_to_id))
                .unwrap_or_default();
            if let Some(nodes) = data.get("content").and_then(Value::as_array)
                && !nodes.is_empty()
            {
                let mut lines = Vec::new();
                format_forward_nodes(nodes, 0, &mut lines);
                if !lines.is_empty() {
                    push_block(out, &format!("[转发消息]\n{}", lines.join("\n")));
                }
            } else if !id.is_empty() {
                push_block(out, &format!("[转发消息 id={id}]"));
            }
        }
        "poke" => push_block(out, "[戳一戳]"),
        "flash_file" => {
            let title = nonempty_str(data, "title")
                .or_else(|| nonempty_str(data, "file_name"))
                .unwrap_or("文件");
            let id = nonempty_str(data, "file_set_id").unwrap_or("");
            if id.is_empty() {
                push_block(out, &format!("[闪传文件 {title}]"));
            } else {
                push_block(out, &format!("[闪传文件 {title}] {id}"));
            }
        }
        "inline_keyboard" => {
            let mut labels = Vec::new();
            if let Some(rows) = data.get("rows").and_then(Value::as_array) {
                for row in rows {
                    if let Some(buttons) = row.get("buttons").and_then(Value::as_array) {
                        for button in buttons {
                            if let Some(label) = nonempty_str(button, "label") {
                                labels.push(label.to_owned());
                            }
                        }
                    }
                }
            }
            if !labels.is_empty() {
                push_block(out, &format!("[按钮: {}]", labels.join(" / ")));
            }
        }
        "" => {}
        other => {
            if let Some(text) = nonempty_str(data, "text")
                .or_else(|| nonempty_str(data, "summary"))
                .or_else(|| nonempty_str(data, "title"))
            {
                push_block(out, &format!("[{other}] {}", truncate_chars(text, 300)));
            }
        }
    }
    mentioned
}

/// Parse an OneBot v11 message event into a unified inbound message.
pub(crate) fn parse_message_event(channel_id: &str, v: &Value) -> Option<ParsedMessage> {
    let post_type = v.get("post_type").and_then(Value::as_str).unwrap_or("");
    if post_type == "message_sent" || post_type != "message" {
        return None;
    }
    let self_id = field_to_id(v, "self_id");
    let user_id = field_to_id(v, "user_id")?;
    if let Some(self_id) = &self_id
        && self_id == &user_id
    {
        return None;
    }
    let message_type = v.get("message_type").and_then(Value::as_str).unwrap_or("");
    let (chat_type, chat_id) = match message_type {
        "group" => {
            let group_id = field_to_id(v, "group_id")?;
            (ChatType::Group, group_id)
        }
        "private" => (ChatType::Dm, user_id.clone()),
        _ => return None,
    };
    let message_id = field_to_id(v, "message_id")
        .unwrap_or_else(|| format!("snowluma-{}", uuid::Uuid::new_v4().simple()));
    let message_seq = v
        .get("message_seq")
        .and_then(value_to_id)
        .unwrap_or_default();

    let sender = v.get("sender").cloned().unwrap_or(Value::Null);
    let user_name = nonempty_str(&sender, "card")
        .or_else(|| nonempty_str(&sender, "nickname"))
        .map(str::to_owned);
    let sender_role = nonempty_str(&sender, "role").map(str::to_owned);
    let sub_type = v.get("sub_type").and_then(Value::as_str).unwrap_or("");
    let temp_group_id = if chat_type == ChatType::Dm && sub_type == "group" {
        field_to_id(&sender, "group_id").or_else(|| field_to_id(v, "group_id"))
    } else {
        None
    };

    let segments = segments_from_message(v.get("message").or_else(|| v.get("raw_message")));
    let mut text = String::new();
    let mut mentioned_bot = false;
    let mut reply_to = None;
    let mut attachments: Vec<InboundAttachment> = Vec::new();
    for seg in &segments {
        if seg.get("type").and_then(Value::as_str) == Some("reply")
            && let Some(id) = seg
                .get("data")
                .and_then(|d| d.get("id"))
                .and_then(value_to_id)
        {
            reply_to = Some(id);
            continue;
        }
        if render_segment(seg, self_id.as_deref(), &mut text, &mut attachments) {
            mentioned_bot = true;
        }
    }
    let mut text = text.trim().to_owned();
    if chat_type == ChatType::Dm {
        mentioned_bot = true;
    }
    if text.is_empty() {
        if chat_type == ChatType::Group && mentioned_bot {
            text = "/group".to_owned();
        } else {
            return None;
        }
    }

    let group_name = nonempty_str(v, "group_name").map(str::to_owned);
    let chat_member_count = v
        .get("group_member_count")
        .or_else(|| v.get("group_member_num"))
        .and_then(Value::as_u64)
        .map(|n| n as u32);

    let dedup_key = if message_seq.is_empty() {
        format!(
            "{}:{}:{}",
            if chat_type == ChatType::Group {
                "group"
            } else {
                "dm"
            },
            chat_id,
            message_id
        )
    } else {
        format!(
            "{}:{}:{}:{}",
            if chat_type == ChatType::Group {
                "group"
            } else {
                "dm"
            },
            chat_id,
            message_id,
            message_seq
        )
    };
    // Group messages that are not @-mentions are observed for the timeline: keep
    // the quoted message id so replies can be resolved to the original message.
    let reply_to_message_id = if chat_type == ChatType::Group && !mentioned_bot {
        reply_to
    } else {
        Some(reply_to.unwrap_or_else(|| message_id.clone()))
    };

    Some(ParsedMessage {
        message: InboundMessage {
            channel_id: channel_id.to_owned(),
            platform: "snowluma".to_owned(),
            chat_id,
            chat_type,
            thread_id: None,
            user_id,
            user_name,
            message_id,
            text,
            reply_to_message_id,
            mentioned_bot,
            sender_role,
            chat_name: group_name,
            chat_member_count,
            attachments,
        },
        dedup_key,
        self_id,
        temp_group_id,
    })
}

pub(crate) fn is_onebot_event(v: &Value) -> bool {
    v.get("post_type").and_then(Value::as_str).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_group_message_segments_and_mentions() {
        let event = json!({
            "time": 1,
            "self_id": 10000,
            "post_type": "message",
            "message_type": "group",
            "sub_type": "normal",
            "message_id": 42,
            "message_seq": 7,
            "group_id": 20001,
            "group_name": "测试群",
            "user_id": 30001,
            "sender": {"user_id": 30001, "nickname": "小明", "card": "明明", "role": "admin"},
            "message": [
                {"type": "at", "data": {"qq": "10000"}},
                {"type": "text", "data": {"text": " 看图 "}},
                {"type": "image", "data": {"url": "https://example.com/a.png", "summary": "猫"}},
                {"type": "reply", "data": {"id": "99"}},
                {"type": "at", "data": {"qq": "30002", "name": "小红"}},
                {"type": "file", "data": {"name": "报告.pdf", "file_size": 1024, "url": "https://example.com/r.pdf"}}
            ]
        });
        let parsed = parse_message_event("sl-1", &event).expect("parsed");
        let msg = parsed.message;
        assert_eq!(msg.chat_id, "20001");
        assert_eq!(msg.chat_type, ChatType::Group);
        assert_eq!(msg.user_name.as_deref(), Some("明明"));
        assert_eq!(msg.sender_role.as_deref(), Some("admin"));
        assert_eq!(msg.chat_name.as_deref(), Some("测试群"));
        assert!(msg.mentioned_bot);
        assert_eq!(msg.reply_to_message_id.as_deref(), Some("99"));
        assert!(msg.text.contains("看图"));
        assert!(msg.text.contains("[图片: 猫] https://example.com/a.png"));
        assert!(msg.text.contains("@小红"));
        assert!(
            msg.text
                .contains("[文件 报告.pdf (1024B)] https://example.com/r.pdf")
        );
        assert!(!msg.text.contains("@10000"));
        assert_eq!(msg.attachments.len(), 2);
        assert_eq!(msg.attachments[0].kind, "image");
        assert_eq!(
            msg.attachments[0].url.as_deref(),
            Some("https://example.com/a.png")
        );
        assert_eq!(msg.attachments[1].kind, "file");
        assert_eq!(msg.attachments[1].name.as_deref(), Some("报告.pdf"));
        assert_eq!(msg.attachments[1].size, Some(1024));
    }

    #[test]
    fn parses_cq_string_and_group_observed() {
        let event = json!({
            "time": 1,
            "self_id": 10000,
            "post_type": "message",
            "message_type": "group",
            "message_id": 43,
            "group_id": 20001,
            "user_id": 30001,
            "sender": {"nickname": "小明"},
            "message": "[CQ:at,qq=30002] [CQ:text,text=你好]"
        });
        let parsed = parse_message_event("sl-1", &event).expect("parsed");
        assert!(!parsed.message.mentioned_bot);
        assert_eq!(parsed.message.reply_to_message_id, None);
        assert!(parsed.message.text.contains("@30002"));
        assert!(parsed.message.text.contains("你好"));
    }

    #[test]
    fn observed_group_message_keeps_quoted_message_id() {
        let event = json!({
            "time": 1,
            "self_id": 10000,
            "post_type": "message",
            "message_type": "group",
            "message_id": 44,
            "group_id": 20001,
            "user_id": 30001,
            "sender": {"nickname": "小明"},
            "message": [
                {"type": "reply", "data": {"id": "43"}},
                {"type": "text", "data": {"text": "同意"}}
            ]
        });
        let parsed = parse_message_event("sl-1", &event).expect("parsed");
        assert!(!parsed.message.mentioned_bot);
        assert_eq!(parsed.message.reply_to_message_id.as_deref(), Some("43"));
        assert!(parsed.message.text.contains("同意"));
    }

    #[test]
    fn ignores_self_and_empty_messages() {
        let self_event = json!({
            "post_type": "message",
            "message_type": "private",
            "self_id": 10000,
            "user_id": 10000,
            "message_id": 1,
            "message": "hi"
        });
        assert!(parse_message_event("sl-1", &self_event).is_none());
        let empty = json!({
            "post_type": "message",
            "message_type": "private",
            "self_id": 10000,
            "user_id": 30001,
            "message_id": 2,
            "message": []
        });
        assert!(parse_message_event("sl-1", &empty).is_none());
        let group_at_only = json!({
            "post_type": "message",
            "message_type": "group",
            "self_id": 10000,
            "group_id": 20001,
            "user_id": 30001,
            "message_id": 3,
            "message": [{"type": "at", "data": {"qq": "10000"}}]
        });
        let parsed = parse_message_event("sl-1", &group_at_only).expect("parsed");
        assert_eq!(parsed.message.text, "/group");
    }
}

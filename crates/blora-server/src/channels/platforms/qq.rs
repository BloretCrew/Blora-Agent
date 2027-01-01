// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! QQ 官方开放平台机器人适配器（QQ 群聊 @机器人 + QQ 单聊 C2C，以及兼容频道事件解析）。
//!
//! 官方协议要点（参考 https://bot.q.qq.com/wiki/develop/api-v2/ ）：
//! - 凭证：`POST {base}/app/getAppAccessToken` (`appId` + `clientSecret`) 换取 `access_token`，
//!   请求头 `Authorization: QQBot {access_token}`；`expires_in` 可能是字符串或数字。
//! - 网关：`GET {base}/gateway` 获取 WSS 地址（可用 `websocketUrl` 覆盖）；Hello(op=10) ->
//!   Identify(op=2) / Resume(op=6)，心跳 `{"op":1,"d":last_seq}`。
//! - 群聊+C2C 基础 intent：`GROUP_AND_C2C_EVENT = 1 << 25`；扩展 intent `GROUP_MEMBER_EVENT = 1 << 24`
//!   与 `INTERACTION = 1 << 26` 默认探测，未开通（4014）时自动降级回基础订阅，不影响机器人继续使用。
//! - 被动回复携带 `msg_id` 与递增的 `msg_seq`（60 分钟有效；单聊最多 4 次、群聊默认 5 次），
//!   重试复用同一 `msg_id + msg_seq`；过期/次数耗尽或超长任务完成后回退为主动消息。

use super::super::adapter::{
    AdapterError, AdapterRunContext, BoxFuture, ChannelAdapter, ChannelEvent, ChannelState,
    ChatTarget, ChatType, InboundAttachment, InboundMessage, PlatformPermissionsCallback,
    SendOptions, SendReceipt, chunk_text, truncate,
};
use super::super::ws_util::{connect_ws, http_agent, send_text, set_ws_read_timeout};
use base64::Engine;
use blora_types::channels::{
    ChannelConfig, ChannelPermissionInfo, ChannelPermissionStatus, ChannelStore, GroupStore,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::Message;

const TOKEN_REFRESH_MARGIN_SECS: u64 = 120;
/// 官方获取 access_token 的固定地址（正式与沙箱环境共用，业务 OpenAPI 才分沙箱域名）。
pub(crate) const DEFAULT_TOKEN_URL: &str = "https://bots.qq.com/app/getAppAccessToken";
const DEFAULT_C2C_MAX_SEQ: u32 = 4; // 单聊官方上限 4 次
const DEFAULT_GROUP_MAX_SEQ: u32 = 4; // 群聊官方默认上限 5 次：留 1 次余量给后续交互
const SEEN_CAP: usize = 2048;

/// 官方群聊/C2C 基础事件 intent（必须可用，否则无法工作）。
const BASE_INTENT: u64 = 1 << 25;
/// `GROUP_MEMBER_EVENT`：群成员加入/退出、入群申请（需平台权限，默认尝试）。
const INTENT_GROUP_MEMBER: u64 = 1 << 24;
/// `INTERACTION`：消息按钮/快捷菜单等互动回调（需平台权限，默认尝试）。
const INTENT_INTERACTION: u64 = 1 << 26;
const DEFAULT_EXTRA_INTENTS: u64 = INTENT_GROUP_MEMBER | INTENT_INTERACTION;
const SUPPORTED_EXTRA_INTENTS: u64 = INTENT_GROUP_MEMBER | INTENT_INTERACTION;
const EXTRA_INTENTS_ENV: &str = "BLORA_QQ_EXTRA_INTENTS";

const PERM_GROUP_BASE: &str = "qq.group_base";
const PERM_GROUP_MEMBER: &str = "qq.group_member_events";
const PERM_INTERACTION: &str = "qq.interaction_events";
const PERM_GROUP_FULL_MESSAGES: &str = "qq.group_full_messages";
const PERM_PROACTIVE: &str = "qq.proactive_messages";
const PERM_RICH_MEDIA: &str = "qq.rich_media";
const PERM_MARKDOWN: &str = "qq.markdown";
const PERM_BUTTONS: &str = "qq.message_buttons";
const PERM_GROUP_INFO: &str = "qq.group_info";
const PERM_GROUP_MEMBERS_API: &str = "qq.group_members_api";
const PERM_JOIN_REQUEST_APPROVAL: &str = "qq.join_request_approval";
const PERM_GROUP_ADMIN: &str = "qq.group_admin_permissions";
const PERM_PANELS: &str = "qq.command_panels";

/// 解析 `BLORA_QQ_EXTRA_INTENTS`：支持 `none`/`off`/`0` 关闭扩展订阅，
/// 或逗号/空格分隔的 `group_member`、`interaction` 及 bit 序号（24/26）。
fn parse_extra_intents_spec(spec: Option<&str>) -> u64 {
    let Some(raw) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_EXTRA_INTENTS;
    };
    let mut mask = 0u64;
    let mut recognized = false;
    for token in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let token = token.trim().to_ascii_lowercase();
        if token.is_empty() {
            continue;
        }
        match token.as_str() {
            "none" | "off" | "false" | "0" | "disabled" => return 0,
            "all" | "default" => {
                mask |= DEFAULT_EXTRA_INTENTS;
                recognized = true;
            }
            "group_member" | "group_member_event" | "member" | "24" => {
                mask |= INTENT_GROUP_MEMBER;
                recognized = true;
            }
            "interaction" | "interactions" | "interaction_create" | "26" => {
                mask |= INTENT_INTERACTION;
                recognized = true;
            }
            other => tracing::warn!(
                env = EXTRA_INTENTS_ENV,
                value = other,
                "忽略未知的 QQ 扩展 intent 配置项（支持 group_member / interaction / none）"
            ),
        }
    }
    if recognized {
        mask & SUPPORTED_EXTRA_INTENTS
    } else {
        DEFAULT_EXTRA_INTENTS
    }
}

fn resolve_extra_intents_from_env() -> u64 {
    parse_extra_intents_spec(std::env::var(EXTRA_INTENTS_ENV).ok().as_deref())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QqChatKind {
    C2c,
    Group,
    Guild,
}

impl QqChatKind {
    fn passive_seq_limit(self) -> u32 {
        match self {
            Self::C2c => DEFAULT_C2C_MAX_SEQ,
            Self::Group | Self::Guild => DEFAULT_GROUP_MAX_SEQ,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedQqMessage {
    pub message: InboundMessage,
    pub kind: QqChatKind,
    pub dedup_key: String,
}

fn nonempty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_msg_idx(d: &Value) -> String {
    if let Some(ext) = d.pointer("/message_scene/ext").and_then(Value::as_array) {
        for item in ext {
            if let Some(s) = item.as_str()
                && let Some(rest) = s.strip_prefix("msg_idx=")
            {
                return rest.to_owned();
            }
        }
    }
    String::new()
}

fn json_scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(json_scalar_text).collect();
            (!parts.is_empty()).then(|| parts.join("、"))
        }
        _ => None,
    }
}

/// Render a QQ ARK card (`ark_data`) into a compact structured block so the agent
/// can see card type/title/description/link/address instead of only `prompt`.
fn format_ark_data(ark: &Value) -> Option<String> {
    if !ark.is_object() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(kind) = nonempty_str(ark, "ark_type").or_else(|| nonempty_str(ark, "ark_name")) {
        parts.push(format!("类型={}", truncate(kind, 40)));
    }
    if let Some(prompt) = nonempty_str(ark, "prompt") {
        parts.push(format!("提示={}", truncate(prompt, 300)));
    }
    if let Some(fields) = ark.get("fields").and_then(Value::as_object) {
        for (label, keys) in [
            ("标题", &["title"][..]),
            ("描述", &["desc"][..]),
            ("链接", &["jump_url"][..]),
            ("来源", &["source"][..]),
            ("标签", &["tag", "tags"][..]),
            ("昵称", &["nickname"][..]),
            ("地址", &["address"][..]),
        ] {
            for key in keys {
                if let Some(value) = fields.get(*key).and_then(json_scalar_text) {
                    parts.push(format!("{label}={}", truncate(&value, 300)));
                    break;
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("[卡片] {}", parts.join("；")))
    }
}

fn collect_quoted_text(elements: &[Value], out: &mut Vec<String>, depth: usize) {
    if depth >= 4 {
        return;
    }
    for element in elements {
        if let Some(content) = nonempty_str(element, "content") {
            out.push(truncate(content, 600));
        }
        if let Some(ark) = element.get("ark_data").and_then(format_ark_data) {
            out.push(truncate(&ark, 600));
        }
        if let Some(nested) = element.get("msg_elements").and_then(Value::as_array) {
            collect_quoted_text(nested, out, depth + 1);
        }
    }
}

fn format_attachment_meta(att: &Value, ctype: &str) -> String {
    let mut parts = vec![ctype.to_owned()];
    if let (Some(w), Some(h)) = (
        att.get("width").and_then(Value::as_u64),
        att.get("height").and_then(Value::as_u64),
    ) && w > 0
        && h > 0
    {
        parts.push(format!("{w}x{h}"));
    }
    if let Some(size) = att.get("size").and_then(Value::as_u64)
        && size > 0
    {
        parts.push(format!("{size}B"));
    }
    parts.join(", ")
}

fn normalize_qq_media_url(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        raw.to_owned()
    }
}

fn qq_attachment_kind(ctype: &str, filename: Option<&str>) -> &'static str {
    let lower = ctype.trim().to_ascii_lowercase();
    if lower.starts_with("image/") || lower == "image" {
        return "image";
    }
    if lower.starts_with("audio/") || lower.starts_with("voice") || lower == "record" {
        return "audio";
    }
    if lower.starts_with("video/") || lower == "video" {
        return "video";
    }
    match filename
        .and_then(|name| Path::new(name).extension())
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp") => "image",
        Some("mp3" | "wav" | "ogg" | "silk" | "amr" | "m4a") => "audio",
        Some("mp4" | "mov" | "webm" | "mkv") => "video",
        _ => "file",
    }
}

fn strip_leading_mentions(text: &str) -> String {
    let mut s = text.trim();
    loop {
        let rest = s.strip_prefix("<@!").or_else(|| s.strip_prefix("<@"));
        if let Some(rest) = rest
            && let Some(end) = rest.find('>')
        {
            s = rest[end + 1..].trim_start();
            continue;
        }
        break;
    }
    s.to_owned()
}

/// Map mentioned non-bot members (`member_openid` -> nickname) from `d.mentions`.
fn mention_display_map(d: &Value) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(items) = d.get("mentions").and_then(Value::as_array) {
        for item in items {
            if item.get("is_you").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let openid = nonempty_str(item, "member_openid")
                .or_else(|| nonempty_str(item, "id"))
                .unwrap_or("")
                .trim();
            let name = nonempty_str(item, "member_nickname")
                .or_else(|| nonempty_str(item, "username"))
                .unwrap_or("")
                .trim();
            if !openid.is_empty() && !name.is_empty() {
                map.insert(openid.to_owned(), name.to_owned());
            }
        }
    }
    map
}

/// Convert `<@member_openid>` mentions of *other users* into readable `@昵称` so
/// neither the model nor the UI has to read raw openids. `<@all>` becomes
/// `@全体成员`; bot mention tags and unknown tags are left for stripping/pass-through.
fn expand_user_mentions(text: &str, names: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("<@") {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let after_prefix = tail
            .strip_prefix("<@!")
            .map(|s| (s, 3))
            .or_else(|| tail.strip_prefix("<@").map(|s| (s, 2)));
        let Some((inner, open_len)) = after_prefix else {
            out.push_str(&tail[..2]);
            rest = &tail[2..];
            continue;
        };
        let Some(end) = inner.find('>') else {
            out.push_str(tail);
            return out;
        };
        let id = &inner[..end];
        if id == "all" {
            out.push_str("@全体成员");
        } else if let Some(name) = names.get(id) {
            out.push('@');
            out.push_str(name);
        } else {
            // Preserve exact tag (e.g. bot mention handled by strip_leading_mentions).
            out.push_str(&tail[..open_len + end + 1]);
        }
        rest = &inner[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Collect distinct member_openid targets mentioned via `<@id>`, `<@!id>` or
/// `<qqbot-at-user id="..." />` (ignores `<@all>`).
fn extract_mention_targets(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_id = |id: &str| {
        let id = id.trim();
        if !id.is_empty()
            && id != "all"
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && !out.iter().any(|existing| existing == id)
        {
            out.push(id.to_owned());
        }
    };
    let mut rest = text;
    while let Some(pos) = rest.find("<") {
        let tail = &rest[pos..];
        if let Some(after) = tail.strip_prefix("<qqbot-at-user") {
            if let Some(end) = after.find('>') {
                let tag_inner = &after[..end];
                if let Some(id_pos) = tag_inner.find("id=\"") {
                    let val = &tag_inner[id_pos + 4..];
                    if let Some(qend) = val.find('"') {
                        push_id(&val[..qend]);
                    }
                }
                rest = &after[end + 1..];
                continue;
            }
        } else if let Some(after) = tail
            .strip_prefix("<@!")
            .map(|s| (s, 3))
            .or_else(|| tail.strip_prefix("<@").map(|s| (s, 2)))
            .map(|(s, _)| s)
        {
            if let Some(end) = after.find('>') {
                push_id(&after[..end]);
                rest = &after[end + 1..];
                continue;
            }
        }
        rest = &tail[1..];
    }
    out
}

/// Rewrite mention tags into QQ's official markdown `<qqbot-at-user>` tags.
#[cfg(test)]
fn mentions_to_markdown(text: &str) -> String {
    mentions_to_markdown_with(text, true)
}

fn mentions_to_markdown_with(text: &str, allow_at_all: bool) -> String {
    rewrite_mention_tags(text, |id| {
        if id == "all" {
            if allow_at_all {
                "<qqbot-at-everyone />".to_owned()
            } else {
                String::new()
            }
        } else {
            format!("<qqbot-at-user id=\"{id}\" />")
        }
    })
}

/// Rewrite mention tags into legacy `<@id>` text protocol.
#[cfg(test)]
fn mentions_to_legacy_text(text: &str) -> String {
    mentions_to_legacy_text_with(text, true)
}

fn mentions_to_legacy_text_with(text: &str, allow_at_all: bool) -> String {
    rewrite_mention_tags(text, |id| {
        if id == "all" {
            if allow_at_all {
                "@全体成员".to_owned()
            } else {
                String::new()
            }
        } else {
            format!("<@{id}>")
        }
    })
}

/// Rewrite mention tags into plain readable `@昵称` labels (guaranteed deliverable).
#[cfg(test)]
fn mentions_to_plain_labels(text: &str, names: &HashMap<String, String>) -> String {
    mentions_to_plain_labels_with(text, names, true)
}

fn mentions_to_plain_labels_with(
    text: &str,
    names: &HashMap<String, String>,
    allow_at_all: bool,
) -> String {
    rewrite_mention_tags(text, |id| {
        if id == "all" {
            return if allow_at_all {
                "@全体成员".to_owned()
            } else {
                String::new()
            };
        }
        match names
            .get(id)
            .map(String::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            Some(name) => format!("@{name}"),
            None => "@成员".to_owned(),
        }
    })
}

fn rewrite_mention_tags(text: &str, render: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('<') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let after_open: Option<(&str, bool)> = if let Some(s) = tail.strip_prefix("<@!") {
            Some((s, false))
        } else if let Some(s) = tail.strip_prefix("<@") {
            Some((s, false))
        } else if let Some(s) = tail.strip_prefix("<qqbot-at-user") {
            Some((s, true))
        } else {
            None
        };
        let Some((after, is_at_user_tag)) = after_open else {
            out.push('<');
            rest = &tail[1..];
            continue;
        };
        let Some(end) = after.find('>') else {
            out.push_str(tail);
            return out;
        };
        let inner = after[..end].trim_end_matches('/').trim();
        let id_opt = if is_at_user_tag {
            inner
                .find("id=\"")
                .and_then(|i| inner[i + 4..].split('"').next())
                .map(str::trim)
        } else {
            Some(inner)
        };
        if let Some(id) = id_opt.filter(|id| {
            !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        }) {
            out.push_str(&render(id));
            rest = &after[end + 1..];
        } else {
            out.push('<');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Parse an official QQ gateway dispatch event into a unified inbound message.
/// Supports `GROUP_MESSAGE_CREATE` (full group messages) in addition to the @-triggered
/// events; `mentioned_bot` distinguishes whether the bot was mentioned.
pub(crate) fn parse_qq_message_event(
    channel_id: &str,
    event_type: &str,
    d: &Value,
) -> Option<ParsedQqMessage> {
    let author = d.get("author").cloned().unwrap_or(Value::Null);
    if author.get("bot").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    // message_type=104 是“戳一戳”，不触发 Agent 任务。
    if d.get("message_type").and_then(Value::as_i64) == Some(104) {
        return None;
    }

    let (chat_id, chat_type, user_id, kind) = match event_type {
        "GROUP_AT_MESSAGE_CREATE" | "GROUP_MESSAGE_CREATE" => {
            let gid = nonempty_str(d, "group_openid")?;
            let uid =
                nonempty_str(&author, "member_openid").or_else(|| nonempty_str(&author, "id"))?;
            (
                gid.to_owned(),
                ChatType::Group,
                uid.to_owned(),
                QqChatKind::Group,
            )
        }
        "C2C_MESSAGE_CREATE" => {
            let uid =
                nonempty_str(&author, "user_openid").or_else(|| nonempty_str(&author, "id"))?;
            (
                uid.to_owned(),
                ChatType::Dm,
                uid.to_owned(),
                QqChatKind::C2c,
            )
        }
        "AT_MESSAGE_CREATE" => {
            let cid = nonempty_str(d, "channel_id")?;
            let uid = nonempty_str(&author, "id")?;
            (
                cid.to_owned(),
                ChatType::Group,
                uid.to_owned(),
                QqChatKind::Guild,
            )
        }
        "DIRECT_MESSAGE_CREATE" => {
            let cid = nonempty_str(d, "channel_id")?;
            let uid = nonempty_str(&author, "id")?;
            (
                cid.to_owned(),
                ChatType::Dm,
                uid.to_owned(),
                QqChatKind::Guild,
            )
        }
        _ => return None,
    };

    let user_name = nonempty_str(&author, "member_nickname")
        .or_else(|| nonempty_str(&author, "username"))
        .map(str::to_owned);
    let sender_role = nonempty_str(&author, "member_role").map(str::to_owned);

    let mention_names = mention_display_map(d);
    let expanded = expand_user_mentions(nonempty_str(d, "content").unwrap_or(""), &mention_names);
    let mut text = strip_leading_mentions(&expanded);
    let mut ark_block = d.get("ark_data").and_then(format_ark_data);
    if text.is_empty()
        && let Some(ark) = ark_block.take()
    {
        text = ark;
    }

    // 引用消息（message_type=103）把引用正文补充给 Agent 作为上下文，支持嵌套元素。
    if let Some(elements) = d.get("msg_elements").and_then(Value::as_array)
        && !elements.is_empty()
    {
        let mut quoted: Vec<String> = Vec::new();
        collect_quoted_text(elements, &mut quoted, 0);
        let quoted: Vec<String> = quoted.into_iter().take(6).collect();
        if !quoted.is_empty() {
            let quote_block = format!("[引用消息内容]\n{}\n", quoted.join("\n---\n"));
            text = if text.is_empty() {
                format!(
                    "{quote_block}\n（以上是用户引用的消息内容，请据此回应或询问用户需要如何处理。）"
                )
            } else {
                format!("{quote_block}\n用户补充说明：{text}")
            };
        }
    }

    let mut attachments: Vec<InboundAttachment> = Vec::new();
    if let Some(atts) = d.get("attachments").and_then(Value::as_array) {
        for att in atts.iter().take(6) {
            if let Some(asr) = nonempty_str(att, "asr_refer_text") {
                text.push_str(&format!("\n[语音转写] {asr}"));
            }
            let filename = nonempty_str(att, "filename");
            let ctype = nonempty_str(att, "content_type").unwrap_or("file");
            if let Some(raw_url) = nonempty_str(att, "url") {
                let url = normalize_qq_media_url(raw_url);
                let fname = filename.unwrap_or("attachment");
                let meta = format_attachment_meta(att, ctype);
                text.push_str(&format!(
                    "\n[附件 {fname} ({meta})] {}",
                    truncate(&url, 500)
                ));
                let kind = qq_attachment_kind(ctype, filename);
                let mime = ctype
                    .contains('/')
                    .then(|| ctype.trim().to_ascii_lowercase());
                attachments.push(InboundAttachment {
                    kind: kind.to_owned(),
                    url: Some(url),
                    name: filename.map(str::to_owned),
                    mime,
                    size: att.get("size").and_then(Value::as_u64).filter(|n| *n > 0),
                    local: None,
                });
            }
            if let Some(raw_wav) = nonempty_str(att, "voice_wav_url") {
                let wav = normalize_qq_media_url(raw_wav);
                text.push_str(&format!("\n[语音 WAV] {}", truncate(&wav, 500)));
                attachments.push(InboundAttachment {
                    kind: "audio".to_owned(),
                    url: Some(wav),
                    name: Some("voice.wav".to_owned()),
                    mime: Some("audio/wav".to_owned()),
                    size: None,
                    local: None,
                });
            }
        }
    }

    if let Some(ark) = ark_block {
        if text.is_empty() {
            text = ark;
        } else {
            text.push_str(&format!("\n{ark}"));
        }
    }

    let mentioned_bot = if event_type == "GROUP_AT_MESSAGE_CREATE" {
        true
    } else if event_type == "GROUP_MESSAGE_CREATE" {
        d.get("mentions")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.get("is_you").and_then(Value::as_bool) == Some(true))
            })
    } else {
        true
    };

    let mut text = text.trim().to_owned();
    if text.is_empty() {
        if chat_type == ChatType::Group && mentioned_bot {
            // 只 @ 了机器人没带正文时，返回本群状态/申请指引而不是静默丢弃，避免“@了没反应”。
            text = "/group".to_owned();
        } else {
            return None;
        }
    }

    let message_id = nonempty_str(d, "id")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("qq-{}", uuid::Uuid::new_v4().simple()));
    let msg_idx = extract_msg_idx(d);
    let dedup_key = format!("{message_id}:{msg_idx}");
    let reply_to_message_id = if chat_type == ChatType::Group && !mentioned_bot {
        None
    } else {
        Some(message_id.clone())
    };

    Some(ParsedQqMessage {
        message: InboundMessage {
            channel_id: channel_id.to_owned(),
            platform: "qq".to_owned(),
            chat_id,
            chat_type,
            thread_id: None,
            user_id,
            user_name,
            message_id: message_id.clone(),
            text,
            reply_to_message_id,
            mentioned_bot,
            sender_role,
            chat_name: None,
            chat_member_count: None,
            attachments,
        },
        kind,
        dedup_key,
    })
}

fn interaction_resolved(d: &Value) -> Value {
    d.get("resolved")
        .filter(|v| v.is_object())
        .or_else(|| d.pointer("/data/resolved").filter(|v| v.is_object()))
        .cloned()
        .unwrap_or(Value::Null)
}

fn resolve_interaction_id(d: &Value) -> Option<String> {
    let raw = nonempty_str(d, "id")?;
    let trimmed = raw
        .strip_prefix("INTERACTION_CREATE:")
        .unwrap_or(raw)
        .trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedQqInteraction {
    pub id: String,
    pub interaction_type: i64,
    pub scene: String,
    pub needs_ack: bool,
    pub resolved: Value,
    pub message: Option<ParsedQqMessage>,
}

/// 解析官方 `INTERACTION_CREATE` 互动事件。仅 `type=11`（消息按钮）与
/// `type=12`（快捷菜单）需要回应并转为入站消息，其余类型仅记录日志。
pub(crate) fn parse_qq_interaction_event(
    channel_id: &str,
    d: &Value,
) -> Option<ParsedQqInteraction> {
    let id = resolve_interaction_id(d)?;
    let interaction_type = d
        .get("type")
        .and_then(Value::as_i64)
        .or_else(|| d.pointer("/data/type").and_then(Value::as_i64))
        .unwrap_or(0);
    let scene = nonempty_str(d, "scene")
        .map(str::to_owned)
        .or_else(|| match d.get("chat_type").and_then(Value::as_i64) {
            Some(0) => Some("guild".to_owned()),
            Some(1) => Some("group".to_owned()),
            Some(2) => Some("c2c".to_owned()),
            _ => None,
        })
        .unwrap_or_default();
    let resolved = interaction_resolved(d);
    let needs_ack = matches!(interaction_type, 11 | 12);
    let message = if needs_ack {
        build_interaction_message(channel_id, d, &id, interaction_type, &resolved)
    } else {
        None
    };
    Some(ParsedQqInteraction {
        id,
        interaction_type,
        scene,
        needs_ack,
        resolved,
        message,
    })
}

fn build_interaction_message(
    channel_id: &str,
    d: &Value,
    id: &str,
    interaction_type: i64,
    resolved: &Value,
) -> Option<ParsedQqMessage> {
    let group_openid = nonempty_str(d, "group_openid");
    let user_openid = nonempty_str(d, "user_openid");
    let channel_openid = nonempty_str(d, "channel_id");
    let group_member_openid = nonempty_str(d, "group_member_openid");

    let (chat_id, chat_type, user_id, kind) = if let Some(gid) = group_openid {
        (
            gid.to_owned(),
            ChatType::Group,
            group_member_openid
                .or(user_openid)
                .unwrap_or("unknown")
                .to_owned(),
            QqChatKind::Group,
        )
    } else if let Some(uid) = user_openid {
        (
            uid.to_owned(),
            ChatType::Dm,
            uid.to_owned(),
            QqChatKind::C2c,
        )
    } else if let Some(cid) = channel_openid {
        (
            cid.to_owned(),
            ChatType::Group,
            nonempty_str(resolved, "user_id")
                .or(group_member_openid)
                .unwrap_or("unknown")
                .to_owned(),
            QqChatKind::Guild,
        )
    } else {
        return None;
    };

    let button_data = nonempty_str(resolved, "button_data");
    let button_id = nonempty_str(resolved, "button_id");
    let feature_id = nonempty_str(resolved, "feature_id");
    let text = match interaction_type {
        11 => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(data) = button_data {
                parts.push(data.to_owned());
            }
            if let Some(bid) = button_id {
                parts.push(format!("(button_id={bid})"));
            }
            if parts.is_empty() {
                "[按钮回调]".to_owned()
            } else {
                format!("[按钮回调] {}", parts.join(" "))
            }
        }
        12 => {
            if let Some(fid) = feature_id {
                format!("[快捷菜单] {fid}")
            } else if let Some(data) = button_data {
                format!("[快捷菜单] {data}")
            } else {
                "[快捷菜单]".to_owned()
            }
        }
        _ => return None,
    };

    Some(ParsedQqMessage {
        message: InboundMessage {
            channel_id: channel_id.to_owned(),
            platform: "qq".to_owned(),
            chat_id,
            chat_type,
            thread_id: None,
            user_id,
            user_name: None,
            message_id: id.to_owned(),
            text,
            reply_to_message_id: Some(id.to_owned()),
            mentioned_bot: true,
            sender_role: None,
            chat_name: None,
            chat_member_count: None,
            attachments: Vec::new(),
        },
        kind,
        dedup_key: format!("interaction:{id}"),
    })
}

// ---------------------------------------------------------------------------
// HTTP OpenAPI client (access_token cache + idempotent retry)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct QqApi {
    base: String,
    token_url: String,
    app_id: String,
    app_secret: String,
    is_custom_base: bool,
    token_cache: Arc<Mutex<Option<(String, Instant)>>>,
    client: ureq::Agent,
}

fn parse_body_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// 解析换 token 的完整 URL：默认固定 bots.qq.com（沙箱/正式一致）；
/// 若显式配置了自定义 baseUrl（如测试 mock 服务）则默认随自定义 base 走，可用 BLORA_QQ_TOKEN_URL 单独覆盖。
pub(crate) fn resolve_token_url(
    base_url_override: Option<&str>,
    env_token_url: Option<&str>,
) -> String {
    if let Some(env) = env_token_url.map(str::trim).filter(|s| !s.is_empty()) {
        return env.to_owned();
    }
    if let Some(custom) = base_url_override.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("{}/app/getAppAccessToken", custom.trim_end_matches('/'));
    }
    DEFAULT_TOKEN_URL.to_owned()
}

impl QqApi {
    pub fn new(
        base: &str,
        token_url: String,
        is_custom_base: bool,
        app_id: &str,
        app_secret: &str,
    ) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            token_url,
            app_id: app_id.to_owned(),
            app_secret: app_secret.to_owned(),
            is_custom_base,
            token_cache: Arc::new(Mutex::new(None)),
            client: http_agent(20),
        }
    }

    fn raw_request(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let url = format!("{}{}", self.base, path);
        self.request_full_url(method, &url, token, body)
    }

    fn request_full_url(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let mut req = self
            .client
            .request(method, url)
            .set("Content-Type", "application/json; charset=utf-8");
        if let Some(tok) = token {
            req = req.set("Authorization", &format!("QQBot {tok}"));
        }
        let resp = match body {
            Some(b) => req.send_json(b.clone()),
            None => req.call(),
        };
        match resp {
            Ok(r) => {
                let status = r.status();
                let text = r.into_string().unwrap_or_default();
                (status, parse_body_json(&text))
            }
            Err(ureq::Error::Status(code, r)) => {
                let text = r.into_string().unwrap_or_default();
                (code, parse_body_json(&text))
            }
            Err(ureq::Error::Transport(t)) => (
                0,
                json!({"message": format!("网络请求失败: {t}"), "err_code": -1}),
            ),
        }
    }

    pub fn access_token(&self, force: bool) -> Result<String, AdapterError> {
        if !force {
            let cache = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((token, refresh_at)) = cache.as_ref()
                && Instant::now() < *refresh_at
            {
                return Ok(token.clone());
            }
        }
        let (status, body) = self.request_full_url(
            "POST",
            &self.token_url,
            None,
            Some(&json!({
                "appId": self.app_id,
                "clientSecret": self.app_secret,
            })),
        );
        let code = body
            .get("code")
            .and_then(Value::as_i64)
            .or_else(|| body.get("err_code").and_then(Value::as_i64))
            .unwrap_or(0);
        let token = nonempty_str(&body, "access_token");
        if status != 200 || code != 0 || token.is_none() {
            let msg = nonempty_str(&body, "message").unwrap_or("未知错误");
            let hint = match (status, code) {
                (404, 11001) => "凭证接口路径不受支持：官方换 token 固定走 bots.qq.com/app/getAppAccessToken，请升级 Blora 或检查自定义 baseUrl".to_owned(),
                (_, 100016) => "AppID 或 ClientSecret 不正确，请核对 q.qq.com 控制台凭证".to_owned(),
                (_, 100007) => "AppID 无效或机器人状态异常（被封禁/已删除）".to_owned(),
                (_, 10004) => "AppID 对应的机器人不存在，请确认填的是 q.qq.com 机器人的 AppID".to_owned(),
                (_, 100001) => "获取凭证过于频繁，请稍后重试".to_owned(),
                _ => msg.to_owned(),
            };
            let host = url::Url::parse(&self.token_url)
                .ok()
                .and_then(|u| u.host_str().map(|h| format!("{h}{}", u.path())))
                .unwrap_or_else(|| self.token_url.clone());
            let friendly = if hint.contains(msg) {
                format!("QQ 凭证接口失败 (HTTP {status}, code={code}): {hint} [{host}]")
            } else {
                format!("QQ 凭证接口失败 (HTTP {status}, code={code}): {hint}；{msg} [{host}]")
            };
            let retryable = matches!(code, 100001) || status >= 500 || status == 0 || status == 429;
            return Err(AdapterError {
                message: friendly,
                retryable,
                session_expired: false,
            });
        }
        let expires_secs = body
            .get("expires_in")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .unwrap_or(7200)
            .clamp(300, 86_400);
        let token = token.unwrap_or_default().to_owned();
        let refresh_after = Duration::from_secs(
            expires_secs
                .saturating_sub(TOKEN_REFRESH_MARGIN_SECS)
                .max(30),
        );
        *self.token_cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((token.clone(), Instant::now() + refresh_after));
        Ok(token)
    }

    fn invalidate_token(&self) {
        *self.token_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn gateway_url(&self) -> Result<String, AdapterError> {
        if let Ok(v) = self.authorized_call("GET", "/gateway", None)
            && let Some(u) = nonempty_str(&v, "url")
        {
            return Ok(u.to_owned());
        }
        if self.is_custom_base {
            return Err(AdapterError::retryable(
                "从自定义 QQ baseUrl 获取 /gateway 失败（测试环境请在 websocketUrl 显式指定网关地址）"
                    .to_owned(),
            ));
        }
        Ok(if self.base.starts_with("https://sandbox.") {
            "wss://sandbox.api.sgroup.qq.com/websocket/".to_owned()
        } else {
            "wss://api.bot.qq.com/websocket/".to_owned()
        })
    }

    /// Call an OpenAPI endpoint with QQBot auth, refreshing token once on expiry and retrying
    /// transient server errors with the *exact same body* (QQ dedups on msg_id + msg_seq).
    pub fn authorized_call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, AdapterError> {
        let mut force_token = false;
        let mut server_retries = 0usize;
        for _ in 0..6 {
            let token = self.access_token(force_token)?;
            force_token = false;
            let (status, v) = self.raw_request(method, path, Some(&token), body);
            let err_code = v.get("err_code").and_then(Value::as_i64);

            if status == 401 || err_code == Some(40011027) {
                self.invalidate_token();
                force_token = true;
                continue;
            }

            let server_err = err_code.is_some_and(|c| {
                (50_000_000..=59_999_999).contains(&c) || matches!(c, 50001 | 50055001 | 50055002)
            }) || matches!(status, 429 | 500 | 502 | 503 | 504);

            if !(200..300).contains(&status) || err_code.is_some_and(|c| c != 0) {
                if server_err && server_retries < 2 {
                    server_retries += 1;
                    std::thread::sleep(Duration::from_millis(if server_retries == 1 {
                        600
                    } else {
                        1500
                    }));
                    continue;
                }
                let msg = nonempty_str(&v, "message").unwrap_or("请求失败");
                let trace = nonempty_str(&v, "trace_id").unwrap_or("");
                return Err(AdapterError {
                    message: format!(
                        "QQ 接口 {path} 返回错误 (HTTP {status}, err_code={}): {msg}{}",
                        err_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "-".to_owned()),
                        if trace.is_empty() {
                            String::new()
                        } else {
                            format!(" [trace_id={trace}]")
                        }
                    ),
                    retryable: server_err,
                    session_expired: false,
                });
            }
            return Ok(v);
        }
        Err(AdapterError::retryable(
            "QQ access_token 刷新重试后仍鉴权失败，请检查 AppID / AppSecret".to_owned(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Bot slash-command panel sync (QQ OpenAPI /v2/panels)
// ---------------------------------------------------------------------------

/// Stable remark used to recognize the panel owned by Blora Agent.
pub(crate) const QQ_COMMAND_PANEL_REMARK: &str = "blora-agent-commands-v1";

/// Commands available in both QQ C2C and group chats. Names include the leading
/// slash because QQ inserts the item name directly into the chat input box.
pub(crate) const QQ_COMMON_COMMANDS: &[(&str, &str)] = &[
    ("/help", "显示 Blora 命令帮助"),
    ("/status", "查看会话与运行状态"),
    ("/stop", "停止当前任务并清空排队"),
    ("/new", "开启新会话（/reset 同义）"),
    ("/approve", "批准待执行的工具调用"),
    ("/deny", "拒绝待执行的工具调用"),
];

/// Commands only meaningful in QQ group chats.
pub(crate) const QQ_GROUP_COMMANDS: &[(&str, &str)] = &[("/group", "查看本群授权状态")];

pub(crate) fn qq_command_panel(scope: &str) -> Value {
    let mut commands: Vec<(&str, &str)> = QQ_COMMON_COMMANDS.to_vec();
    if scope == "group" {
        commands.extend_from_slice(QQ_GROUP_COMMANDS);
    }
    let items: Vec<Value> = commands
        .iter()
        .map(|(name, desc)| {
            json!({
                "type": "command",
                "name": name,
                "desc": desc,
                "only_admin": false,
            })
        })
        .collect();
    json!({
        "items": items,
        "remark": QQ_COMMAND_PANEL_REMARK,
    })
}

pub(crate) fn qq_command_panel_payload(scope: &str) -> Value {
    json!({
        "scope": scope,
        "target_type": "all",
        "panel": qq_command_panel(scope),
    })
}

fn find_blora_command_panel(list: &Value) -> Option<String> {
    list.get("records")?.as_array()?.iter().find_map(|record| {
        if record.get("target_type").and_then(Value::as_str) != Some("all") {
            return None;
        }
        if record.pointer("/panel/remark").and_then(Value::as_str) != Some(QQ_COMMAND_PANEL_REMARK)
        {
            return None;
        }
        nonempty_str(record, "panel_id").map(str::to_owned)
    })
}

fn sync_command_panel(api: &QqApi, scope: &str) -> Result<(), AdapterError> {
    let list_path = format!("/v2/panels?scope={scope}&limit=50");
    let list = api.authorized_call("GET", &list_path, None)?;
    if let Some(panel_id) = find_blora_command_panel(&list) {
        let path = format!("/v2/panels/{}", url_segment(&panel_id));
        api.authorized_call(
            "PUT",
            &path,
            Some(&json!({ "panel": qq_command_panel(scope) })),
        )?;
    } else {
        api.authorized_call("POST", "/v2/panels", Some(&qq_command_panel_payload(scope)))?;
    }
    Ok(())
}

/// Register Blora's IM commands into QQ's slash-command panel for C2C and group
/// chats. Best-effort: failures are logged and must not block message handling.
fn sync_command_panels(api: &QqApi, shared: &QqShared) {
    if shared.commands_synced.load(Ordering::Relaxed) {
        return;
    }
    let mut all_ok = true;
    let mut any_ok = false;
    let mut last_err: Option<AdapterError> = None;
    for scope in ["c2c", "group"] {
        match sync_command_panel(api, scope) {
            Ok(()) => {
                any_ok = true;
                tracing::info!(scope, "QQ 斜杠命令面板已同步");
            }
            Err(err) => {
                all_ok = false;
                tracing::warn!(
                    scope,
                    error = %err.message,
                    "QQ 斜杠命令面板同步失败（不影响消息收发，将在重连时重试）"
                );
                last_err = Some(err);
            }
        }
    }
    if any_ok {
        shared.record_api_ok(PERM_PANELS);
    } else if let Some(err) = last_err {
        shared.record_api_error(Some(PERM_PANELS), &err);
    }
    if all_ok {
        shared.commands_synced.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Group metadata lookup (GET /v2/groups/{group_openid}/info)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct QqGroupInfo {
    name: Option<String>,
    member_count: Option<u32>,
}

fn parse_group_info(v: &Value) -> Option<QqGroupInfo> {
    let name = nonempty_str(v, "group_name").map(str::to_owned);
    let member_count = v
        .get("group_member_num")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok());
    (name.is_some() || member_count.is_some()).then_some(QqGroupInfo { name, member_count })
}

fn fetch_group_info(api: &QqApi, shared: &QqShared, group_openid: &str) -> Option<QqGroupInfo> {
    {
        let cache = shared.group_info.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((info, at)) = cache.get(group_openid) {
            let ttl = if info.is_some() {
                Duration::from_secs(10 * 60)
            } else {
                Duration::from_secs(2 * 60)
            };
            if at.elapsed() < ttl {
                return info.clone();
            }
        }
    }
    let path = format!("/v2/groups/{}/info", url_segment(group_openid));
    let resolved = match api.authorized_call("GET", &path, None) {
        Ok(v) => {
            shared.record_api_ok(PERM_GROUP_INFO);
            let info = parse_group_info(&v);
            if info.is_none() {
                tracing::debug!(
                    group_openid,
                    data = %v,
                    "QQ 群信息接口未返回群名/成员数"
                );
            }
            info
        }
        Err(err) => {
            shared.record_api_error(Some(PERM_GROUP_INFO), &err);
            tracing::debug!(group_openid, error = %err, "QQ 群信息查询失败（继续处理消息）");
            None
        }
    };
    let mut cache = shared.group_info.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() > 2048 {
        cache.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(10 * 60));
    }
    cache.insert(group_openid.to_owned(), (resolved.clone(), Instant::now()));
    resolved
}

fn parse_group_bot_state(v: &Value) -> QqGroupPermissionState {
    let recv_msg_setting = nonempty_str(v, "recv_msg_setting").map(str::to_owned);
    let allow_proactive_msg = v.get("allow_proactive_msg").and_then(Value::as_bool);
    let member_role = nonempty_str(v, "member_role").map(str::to_owned);
    let admin_permissions = v
        .get("admin_permissions")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let permission = nonempty_str(item, "permission")?;
                    let enabled = item
                        .get("group_authorized")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    Some((permission.to_owned(), enabled))
                })
                .collect::<Vec<_>>()
        });
    let admin_permissions_known = admin_permissions.is_some();
    QqGroupPermissionState {
        recv_msg_setting,
        allow_proactive_msg,
        member_role,
        admin_permissions: admin_permissions.unwrap_or_default(),
        admin_permissions_known,
        join_request_seen: false,
        fetched_at: Some(Instant::now()),
    }
}

fn parse_admin_permissions_snapshot(v: &Value) -> Option<Vec<(String, bool)>> {
    let items = v.get("admin_permissions")?.as_array()?;
    Some(
        items
            .iter()
            .filter_map(|item| {
                let permission = nonempty_str(item, "permission")?;
                let enabled = item
                    .get("group_authorized")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Some((permission.to_owned(), enabled))
            })
            .collect(),
    )
}

fn fetch_group_bot_state(api: &QqApi, shared: &QqShared, group_openid: &str) {
    if group_openid.trim().is_empty() {
        return;
    }
    let path = format!("/v2/groups/{}/bot_state", url_segment(group_openid));
    match api.authorized_call("GET", &path, None) {
        Ok(v) => {
            let parsed = parse_group_bot_state(&v);
            shared.update_permissions(|tracker| {
                let state = tracker.group_mut(group_openid);
                let join_request_seen = state.join_request_seen;
                let fetched_at = Some(Instant::now());
                *state = parsed;
                state.join_request_seen = join_request_seen;
                state.fetched_at = fetched_at;
                tracker.record_api_ok(PERM_GROUP_INFO);
            });
            tracing::debug!(group_openid, "QQ 群内状态已同步");
        }
        Err(err) => {
            shared.record_api_error(Some(PERM_GROUP_INFO), &err);
            shared.update_permissions(|tracker| {
                tracker.touch_group(group_openid);
            });
            tracing::debug!(
                group_openid,
                error = %err,
                "QQ 群内状态查询失败（继续处理消息）"
            );
        }
    }
}

fn refresh_group_bot_states(api: &QqApi, shared: &QqShared, known_groups: &[String]) {
    for group_openid in known_groups.iter().take(20) {
        if shared.needs_group_refresh(group_openid) {
            fetch_group_bot_state(api, shared, group_openid);
        }
    }
}

// ---------------------------------------------------------------------------
// Outbound target & passive reply tracking
// ---------------------------------------------------------------------------

struct PassiveSlot {
    next_seq: u32,
    touched: Instant,
}

#[derive(Default)]
struct OutboundState {
    kinds: HashMap<String, QqChatKind>,
    slots: HashMap<String, PassiveSlot>,
    last_typing: HashMap<String, Instant>,
}

#[derive(Clone, Debug, Default)]
struct IntentNegotiation {
    desired: u64,
    active: u64,
    denied: u64,
    probing: bool,
}

impl IntentNegotiation {
    fn new(desired: u64) -> Self {
        let desired = desired & SUPPORTED_EXTRA_INTENTS;
        Self {
            desired,
            active: desired,
            denied: 0,
            probing: false,
        }
    }

    fn request_intents(&self) -> u64 {
        BASE_INTENT | self.active
    }

    /// 成功完成 Identify 握手（READY）。如果当前是组合被拒后的单 bit 探测，
    /// 则说明其余未包含的扩展位均未开通。
    fn on_ready(&mut self) {
        if self.probing {
            self.denied |= self.desired & !self.active;
            self.probing = false;
        }
    }

    /// 处理网关 4014（intent 无权限）。返回 `true` 表示已缩小订阅范围并应重连；
    /// 返回 `false` 表示基础 intent 本身被拒绝，应由调用方按致命错误处理。
    fn on_rejected(&mut self, requested_extra: u64) -> bool {
        let rejected = requested_extra & SUPPORTED_EXTRA_INTENTS;
        if rejected == 0 {
            return false;
        }
        if !self.probing && rejected.count_ones() > 1 {
            // 组合订阅被拒绝：先探测最低位，其余位在探测成功后再判定为未开通。
            self.active = rejected & rejected.wrapping_neg();
            self.probing = true;
            return true;
        }
        // 单个 intent 被拒绝：标记为未开通并尝试剩余位。
        self.denied |= rejected;
        let remaining = self.desired & !self.denied;
        if remaining == 0 {
            self.active = 0;
            self.probing = false;
        } else {
            self.active = remaining & remaining.wrapping_neg();
            self.probing = true;
        }
        true
    }

    fn warning(&self) -> Option<String> {
        let missing = self.denied & SUPPORTED_EXTRA_INTENTS;
        if missing == 0 {
            return None;
        }
        let mut names = Vec::new();
        if missing & INTENT_GROUP_MEMBER != 0 {
            names.push("群成员变动/入群申请事件(GROUP_MEMBER_EVENT=1<<24)");
        }
        if missing & INTENT_INTERACTION != 0 {
            names.push("消息按钮/快捷菜单互动事件(INTERACTION=1<<26)");
        }
        Some(format!(
            "QQ 扩展事件权限未开通：{}。机器人已自动降级为仅接收群聊/C2C 基础事件(1<<25)，仍可继续正常使用；如需上述能力，请到 QQ 开放平台(q.qq.com) 控制台申请开通对应事件权限，通过后重启渠道即可自动启用。",
            names.join("、")
        ))
    }
}

#[derive(Clone, Debug, Default)]
struct QqGroupPermissionState {
    recv_msg_setting: Option<String>,
    allow_proactive_msg: Option<bool>,
    member_role: Option<String>,
    admin_permissions: Vec<(String, bool)>,
    admin_permissions_known: bool,
    join_request_seen: bool,
    fetched_at: Option<Instant>,
}

#[derive(Clone, Debug)]
struct QqPlatformPermission {
    status: ChannelPermissionStatus,
    detail: Option<String>,
}

fn adapter_error_code(err: &AdapterError) -> Option<i64> {
    let marker = "err_code=";
    let start = err.message.find(marker)? + marker.len();
    let rest = &err.message[start..];
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}

fn permission_info(
    id: impl Into<String>,
    label: impl Into<String>,
    status: ChannelPermissionStatus,
    detail: Option<String>,
    code: Option<&str>,
) -> ChannelPermissionInfo {
    ChannelPermissionInfo {
        id: id.into(),
        label: label.into(),
        status,
        detail,
        code: code.map(str::to_owned),
    }
}

fn role_label(role: Option<&str>) -> &'static str {
    match role {
        Some("owner") => "群主",
        Some("admin") => "管理员",
        Some("member") => "普通成员",
        _ => "未知",
    }
}

const ADMIN_PERMISSION_KEYS: &[(&str, &str)] = &[
    ("remove_member", "移除群成员"),
    ("recall_others_message", "撤回他人消息"),
    ("at_all_members", "@全体成员"),
];

struct QqPermissionTracker {
    base_status: ChannelPermissionStatus,
    base_detail: Option<String>,
    platform: HashMap<&'static str, QqPlatformPermission>,
    groups: HashMap<String, QqGroupPermissionState>,
}

impl Default for QqPermissionTracker {
    fn default() -> Self {
        let mut platform = HashMap::new();
        let mut add = |id: &'static str, status: ChannelPermissionStatus, detail: &str| {
            platform.insert(
                id,
                QqPlatformPermission {
                    status,
                    detail: Some(detail.to_owned()),
                },
            );
        };
        add(
            PERM_GROUP_FULL_MESSAGES,
            ChannelPermissionStatus::Unknown,
            "需群主在群设置中开启「获取全部群聊消息」；连接后会同步群状态",
        );
        add(
            PERM_PROACTIVE,
            ChannelPermissionStatus::Unknown,
            "按群/用户开关决定；群主或用户可在资料卡开启主动消息",
        );
        add(
            PERM_RICH_MEDIA,
            ChannelPermissionStatus::Available,
            "平台默认支持；发送失败时会自动更新",
        );
        add(
            PERM_MARKDOWN,
            ChannelPermissionStatus::Available,
            "平台默认开放；发送失败时会自动更新",
        );
        add(
            PERM_BUTTONS,
            ChannelPermissionStatus::Available,
            "平台默认开放；发送失败时会自动更新",
        );
        add(
            PERM_GROUP_INFO,
            ChannelPermissionStatus::Unknown,
            "收到群消息后自动检测",
        );
        add(
            PERM_GROUP_MEMBERS_API,
            ChannelPermissionStatus::Unknown,
            "平台内邀能力，尚未检测；调用返回 11253 表示无接口权限",
        );
        add(
            PERM_JOIN_REQUEST_APPROVAL,
            ChannelPermissionStatus::Unknown,
            "需要机器人为群管理员；同步群状态后更新",
        );
        add(
            PERM_GROUP_ADMIN,
            ChannelPermissionStatus::Unknown,
            "按群同步管理员权限（移除成员/撤回他人消息/@全体成员）",
        );
        add(
            PERM_PANELS,
            ChannelPermissionStatus::Unknown,
            "连接后同步斜杠命令面板时更新",
        );
        Self {
            base_status: ChannelPermissionStatus::Unknown,
            base_detail: Some("等待连接 QQ 网关".to_owned()),
            platform,
            groups: HashMap::new(),
        }
    }
}

impl QqPermissionTracker {
    fn set_capability(
        &mut self,
        id: &'static str,
        status: ChannelPermissionStatus,
        detail: Option<String>,
    ) -> bool {
        let Some(entry) = self.platform.get_mut(id) else {
            return false;
        };
        if entry.status == status && entry.detail == detail {
            return false;
        }
        entry.status = status;
        entry.detail = detail;
        true
    }

    fn record_api_ok(&mut self, capability: &'static str) -> bool {
        match capability {
            PERM_PANELS => self.set_capability(
                PERM_PANELS,
                ChannelPermissionStatus::Available,
                Some("斜杠命令面板同步成功".to_owned()),
            ),
            PERM_GROUP_INFO => self.set_capability(
                PERM_GROUP_INFO,
                ChannelPermissionStatus::Available,
                Some("群资料/群内状态查询可用".to_owned()),
            ),
            PERM_GROUP_MEMBERS_API => self.set_capability(
                PERM_GROUP_MEMBERS_API,
                ChannelPermissionStatus::Available,
                Some("群成员接口可用".to_owned()),
            ),
            PERM_RICH_MEDIA => self.set_capability(
                PERM_RICH_MEDIA,
                ChannelPermissionStatus::Available,
                Some("富媒体上传/发送成功".to_owned()),
            ),
            PERM_MARKDOWN => self.set_capability(
                PERM_MARKDOWN,
                ChannelPermissionStatus::Available,
                Some("Markdown 消息发送成功".to_owned()),
            ),
            PERM_BUTTONS => self.set_capability(
                PERM_BUTTONS,
                ChannelPermissionStatus::Available,
                Some("消息按钮发送成功".to_owned()),
            ),
            _ => false,
        }
    }

    fn record_api_error(&mut self, capability: Option<&'static str>, err: &AdapterError) -> bool {
        let Some(code) = adapter_error_code(err) else {
            return false;
        };
        let (target, detail) = match code {
            11253 => {
                let Some(cap) = capability else {
                    return false;
                };
                (
                    cap,
                    "应用无接口访问权限（err_code=11253），请在 QQ 开放平台申请对应接口权限"
                        .to_owned(),
                )
            }
            304037 => (
                PERM_BUTTONS,
                "没有发消息按钮组件权限（err_code=304037）".to_owned(),
            ),
            40034127 => (
                PERM_MARKDOWN,
                "无 Markdown 模板权限（err_code=40034127）".to_owned(),
            ),
            40034105 => (
                PERM_PROACTIVE,
                "群聊主动消息开关未开启（err_code=40034105），需群主或管理员在群资料卡开启「机器人主动在群聊内发言」"
                    .to_owned(),
            ),
            40054013 | 40034102 => (
                PERM_PROACTIVE,
                format!("用户已关闭主动消息推送（err_code={code}）"),
            ),
            40054009 | 40034143 | 40034144 => (
                PERM_GROUP_ADMIN,
                format!("无 @全体成员 权限（err_code={code}）"),
            ),
            40064007 | 40064008 => (
                PERM_GROUP_ADMIN,
                format!("未获授权撤回他人消息（err_code={code}）"),
            ),
            40093005 => (
                PERM_RICH_MEDIA,
                "仅群主和管理员可上传文件（err_code=40093005）".to_owned(),
            ),
            40103006 => (
                PERM_GROUP_ADMIN,
                "群管理操作无权限（err_code=40103006）".to_owned(),
            ),
            _ => return false,
        };
        self.set_capability(target, ChannelPermissionStatus::Unavailable, Some(detail))
    }

    fn aggregate_recv_scope(&self) -> Option<(ChannelPermissionStatus, Option<String>)> {
        let known: Vec<&str> = self
            .groups
            .values()
            .filter_map(|g| g.recv_msg_setting.as_deref())
            .collect();
        if known.is_empty() {
            return None;
        }
        let all = known.iter().filter(|s| **s == "all").count();
        if all > 0 {
            Some((
                ChannelPermissionStatus::Available,
                Some(format!(
                    "{all}/{} 个已同步群允许接收全部群聊消息",
                    known.len()
                )),
            ))
        } else {
            Some((
                ChannelPermissionStatus::Unavailable,
                Some(
                    "已同步群仅接收 @ 机器人消息；需群主在群设置中开启「获取全部群聊消息」"
                        .to_owned(),
                ),
            ))
        }
    }

    fn aggregate_proactive(&self) -> Option<(ChannelPermissionStatus, Option<String>)> {
        let known: Vec<bool> = self
            .groups
            .values()
            .filter_map(|g| g.allow_proactive_msg)
            .collect();
        if known.is_empty() {
            return None;
        }
        let enabled = known.iter().filter(|v| **v).count();
        if enabled > 0 {
            Some((
                ChannelPermissionStatus::Available,
                Some(format!(
                    "{enabled}/{} 个已同步群允许机器人主动发言",
                    known.len()
                )),
            ))
        } else {
            Some((
                ChannelPermissionStatus::Unavailable,
                Some("已同步群均未开启机器人主动发言；需群主或管理员在群资料卡开启".to_owned()),
            ))
        }
    }

    fn aggregate_join_request(&self) -> Option<(ChannelPermissionStatus, Option<String>)> {
        if self.groups.values().any(|g| g.join_request_seen) {
            return Some((
                ChannelPermissionStatus::Available,
                Some("已收到入群申请事件（机器人具备群管理员身份）".to_owned()),
            ));
        }
        let known: Vec<&str> = self
            .groups
            .values()
            .filter_map(|g| g.member_role.as_deref())
            .collect();
        if known.is_empty() {
            return None;
        }
        let admins = known
            .iter()
            .filter(|r| matches!(**r, "admin" | "owner"))
            .count();
        if admins > 0 {
            Some((
                ChannelPermissionStatus::Available,
                Some(format!(
                    "{admins}/{} 个已同步群机器人为管理员或群主",
                    known.len()
                )),
            ))
        } else {
            Some((
                ChannelPermissionStatus::Unavailable,
                Some("机器人不是群管理员，无法收到入群申请事件".to_owned()),
            ))
        }
    }

    fn aggregate_admin_permissions(&self) -> Option<(ChannelPermissionStatus, Option<String>)> {
        let known: Vec<&QqGroupPermissionState> = self
            .groups
            .values()
            .filter(|g| g.admin_permissions_known)
            .collect();
        if known.is_empty() {
            return None;
        }
        let mut authorized = 0usize;
        let mut total = 0usize;
        for group in &known {
            for (key, _) in ADMIN_PERMISSION_KEYS {
                total += 1;
                if group
                    .admin_permissions
                    .iter()
                    .any(|(permission, enabled)| permission == key && *enabled)
                {
                    authorized += 1;
                }
            }
        }
        if authorized > 0 {
            Some((
                ChannelPermissionStatus::Available,
                Some(format!("已授权 {authorized}/{total} 项（按已同步群统计）")),
            ))
        } else {
            Some((
                ChannelPermissionStatus::Unavailable,
                Some("已同步群均未授权群管理权限（移除成员/撤回他人消息/@全体成员）".to_owned()),
            ))
        }
    }

    fn effective_platform(&self, id: &'static str) -> (ChannelPermissionStatus, Option<String>) {
        let aggregate = match id {
            PERM_GROUP_FULL_MESSAGES => self.aggregate_recv_scope(),
            PERM_PROACTIVE => self.aggregate_proactive(),
            PERM_JOIN_REQUEST_APPROVAL => self.aggregate_join_request(),
            PERM_GROUP_ADMIN => self.aggregate_admin_permissions(),
            _ => None,
        };
        if let Some(result) = aggregate {
            return result;
        }
        self.platform
            .get(id)
            .map(|entry| (entry.status, entry.detail.clone()))
            .unwrap_or((ChannelPermissionStatus::Unknown, None))
    }

    fn intent_permission(
        &self,
        neg: &IntentNegotiation,
        bit: u64,
        id: &'static str,
        label: &'static str,
        code: &str,
    ) -> ChannelPermissionInfo {
        let (status, detail) = if neg.desired & bit == 0 {
            (
                ChannelPermissionStatus::Disabled,
                Some("已通过 BLORA_QQ_EXTRA_INTENTS 关闭".to_owned()),
            )
        } else if neg.denied & bit != 0 {
            (
                ChannelPermissionStatus::Unavailable,
                Some(
                    "网关返回 4014：平台未开通该事件权限；请在 QQ 开放平台(q.qq.com)申请后重启渠道"
                        .to_owned(),
                ),
            )
        } else if self.base_status == ChannelPermissionStatus::Unavailable {
            (
                ChannelPermissionStatus::Unknown,
                Some("基础事件权限不可用，暂无法探测扩展权限".to_owned()),
            )
        } else if neg.probing {
            (
                ChannelPermissionStatus::Unknown,
                Some("正在探测网关订阅权限".to_owned()),
            )
        } else if neg.active & bit != 0 && self.base_status == ChannelPermissionStatus::Available {
            (
                ChannelPermissionStatus::Available,
                Some("网关已接受订阅".to_owned()),
            )
        } else {
            (
                ChannelPermissionStatus::Unknown,
                Some("等待连接 QQ 网关".to_owned()),
            )
        };
        permission_info(id, label, status, detail, Some(code))
    }

    fn snapshot(&self, neg: &IntentNegotiation) -> Vec<ChannelPermissionInfo> {
        let mut out = Vec::with_capacity(13);
        out.push(permission_info(
            PERM_GROUP_BASE,
            "群聊/C2C 基础事件",
            self.base_status,
            self.base_detail.clone(),
            Some("1<<25"),
        ));
        out.push(self.intent_permission(
            neg,
            INTENT_GROUP_MEMBER,
            PERM_GROUP_MEMBER,
            "群成员变动/入群申请事件",
            "1<<24",
        ));
        out.push(self.intent_permission(
            neg,
            INTENT_INTERACTION,
            PERM_INTERACTION,
            "消息按钮/快捷菜单互动事件",
            "1<<26",
        ));
        for (id, label, code) in [
            (
                PERM_GROUP_FULL_MESSAGES,
                "群聊全量消息",
                "GROUP_MESSAGE_CREATE",
            ),
            (PERM_PROACTIVE, "主动消息", "proactive_msg"),
            (
                PERM_RICH_MEDIA,
                "富媒体消息（图片/视频/语音/文件）",
                "msg_type=7",
            ),
            (PERM_MARKDOWN, "Markdown 消息", "msg_type=2"),
            (PERM_BUTTONS, "消息按钮/键盘", "keyboard"),
            (
                PERM_GROUP_INFO,
                "群资料/群内状态查询",
                "GET /v2/groups/{id}/info",
            ),
            (
                PERM_GROUP_MEMBERS_API,
                "群成员列表/详情",
                "GET /v2/groups/{id}/members",
            ),
            (
                PERM_JOIN_REQUEST_APPROVAL,
                "入群申请审批",
                "GROUP_JOIN_REQUEST",
            ),
            (
                PERM_GROUP_ADMIN,
                "群管理权限（移除成员/撤回他人消息/@全体成员）",
                "admin_permissions",
            ),
            (PERM_PANELS, "斜杠命令面板", "GET/POST/PUT /v2/panels"),
        ] {
            let (status, detail) = self.effective_platform(id);
            out.push(permission_info(id, label, status, detail, Some(code)));
        }
        out
    }

    fn group_snapshot(&self) -> BTreeMap<String, Vec<ChannelPermissionInfo>> {
        let mut out = BTreeMap::new();
        for (group_id, group) in &self.groups {
            let mut items = Vec::new();
            let (status, detail) = match group.recv_msg_setting.as_deref() {
                Some("all") => (
                    ChannelPermissionStatus::Available,
                    Some("群主已允许机器人接收全部群聊消息".to_owned()),
                ),
                Some("only_mention") => (
                    ChannelPermissionStatus::Unavailable,
                    Some("仅接收 @ 机器人消息".to_owned()),
                ),
                Some("mention_and_context") => (
                    ChannelPermissionStatus::Unavailable,
                    Some("仅接收 @ 机器人及上下文消息".to_owned()),
                ),
                Some(other) => (
                    ChannelPermissionStatus::Unknown,
                    Some(format!("群消息范围：{other}")),
                ),
                None => (
                    ChannelPermissionStatus::Unknown,
                    Some("尚未同步群状态".to_owned()),
                ),
            };
            items.push(permission_info(
                "qq.group.recv_scope",
                "群聊全量消息",
                status,
                detail,
                Some("GROUP_MESSAGE_CREATE"),
            ));

            let (status, detail) = match group.allow_proactive_msg {
                Some(true) => (
                    ChannelPermissionStatus::Available,
                    Some("群主已允许机器人主动在群内发言".to_owned()),
                ),
                Some(false) => (
                    ChannelPermissionStatus::Unavailable,
                    Some("群主未开启机器人主动发言，可在群资料卡中开启".to_owned()),
                ),
                None => (
                    ChannelPermissionStatus::Unknown,
                    Some("尚未同步群状态".to_owned()),
                ),
            };
            items.push(permission_info(
                "qq.group.proactive",
                "群内主动消息",
                status,
                detail,
                Some("allow_proactive_msg"),
            ));

            let is_admin = matches!(group.member_role.as_deref(), Some("admin" | "owner"));
            let (status, detail) = if group.join_request_seen || is_admin {
                (
                    ChannelPermissionStatus::Available,
                    Some(format!(
                        "机器人角色：{}",
                        role_label(group.member_role.as_deref())
                    )),
                )
            } else if group.member_role.is_some() {
                (
                    ChannelPermissionStatus::Unavailable,
                    Some(format!(
                        "机器人角色：{}；需要群管理员身份才能收到入群申请",
                        role_label(group.member_role.as_deref())
                    )),
                )
            } else {
                (
                    ChannelPermissionStatus::Unknown,
                    Some("尚未同步群内角色".to_owned()),
                )
            };
            items.push(permission_info(
                "qq.group.join_request_approval",
                "入群申请审批",
                status,
                detail,
                Some("GROUP_JOIN_REQUEST"),
            ));

            for (key, label) in ADMIN_PERMISSION_KEYS {
                let (status, detail) = if !group.admin_permissions_known {
                    (
                        ChannelPermissionStatus::Unknown,
                        Some("尚未同步管理员权限".to_owned()),
                    )
                } else if let Some((_, enabled)) = group
                    .admin_permissions
                    .iter()
                    .find(|(permission, _)| permission == key)
                {
                    if *enabled {
                        (
                            ChannelPermissionStatus::Available,
                            Some("群主已授权".to_owned()),
                        )
                    } else {
                        (
                            ChannelPermissionStatus::Unavailable,
                            Some("群主未授权该项管理员权限".to_owned()),
                        )
                    }
                } else {
                    (
                        ChannelPermissionStatus::Unavailable,
                        Some("机器人当前不是群管理员".to_owned()),
                    )
                };
                items.push(permission_info(
                    format!("qq.group.admin.{key}"),
                    *label,
                    status,
                    detail,
                    Some(*key),
                ));
            }
            out.insert(group_id.clone(), items);
        }
        out
    }

    fn needs_group_refresh(&self, group_id: &str) -> bool {
        self.groups
            .get(group_id)
            .and_then(|g| g.fetched_at)
            .map_or(true, |at| at.elapsed() > Duration::from_secs(5 * 60))
    }

    fn touch_group(&mut self, group_id: &str) {
        self.groups
            .entry(group_id.to_owned())
            .or_default()
            .fetched_at = Some(Instant::now());
    }

    fn group_mut(&mut self, group_id: &str) -> &mut QqGroupPermissionState {
        self.groups.entry(group_id.to_owned()).or_default()
    }
}

#[derive(Default)]
struct QqShared {
    out: Mutex<OutboundState>,
    seen_order: Mutex<VecDeque<String>>,
    seen_set: Mutex<HashSet<String>>,
    session: Mutex<Option<(String, i64)>>,
    /// Cached user nicknames: user_openid -> (resolved name, looked-up at).
    names: Mutex<HashMap<String, (Option<String>, Instant)>>,
    /// Cached group metadata: group_openid -> (info, looked-up at).
    group_info: Mutex<HashMap<String, (Option<QqGroupInfo>, Instant)>>,
    /// Extra intent negotiation state across reconnects.
    intents: Mutex<IntentNegotiation>,
    /// Structured QQ platform permission state.
    permissions: Mutex<QqPermissionTracker>,
    /// Publisher wired by `QqAdapter::run` to push permission snapshots to ChannelManager.
    permissions_cb: Mutex<Option<PlatformPermissionsCallback>>,
    /// Whether the bot command panels were already registered in this process.
    commands_synced: AtomicBool,
}

impl QqShared {
    fn remember_seen(&self, key: &str) -> bool {
        let mut set = self.seen_set.lock().unwrap_or_else(|e| e.into_inner());
        if !set.insert(key.to_owned()) {
            return false;
        }
        drop(set);
        let mut order = self.seen_order.lock().unwrap_or_else(|e| e.into_inner());
        order.push_back(key.to_owned());
        if order.len() > SEEN_CAP
            && let Some(oldest) = order.pop_front()
        {
            self.seen_set
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&oldest);
        }
        true
    }

    fn record_target(&self, chat_id: &str, kind: QqChatKind) {
        self.out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kinds
            .insert(chat_id.to_owned(), kind);
    }

    fn invalidate_group_info(&self, group_openid: &str) {
        self.group_info
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(group_openid);
    }

    fn lookup_kind(&self, chat_id: &str) -> QqChatKind {
        self.out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kinds
            .get(chat_id)
            .copied()
            .unwrap_or(QqChatKind::C2c)
    }

    fn reserve_seq(&self, anchor: &str, limit: u32) -> Option<u32> {
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        if out.slots.len() > 4096 {
            out.slots
                .retain(|_, s| s.touched.elapsed() < Duration::from_secs(3600));
        }
        let slot = out.slots.entry(anchor.to_owned()).or_insert(PassiveSlot {
            next_seq: 1,
            touched: Instant::now(),
        });
        slot.touched = Instant::now();
        if slot.next_seq > limit {
            return None;
        }
        let seq = slot.next_seq;
        slot.next_seq += 1;
        Some(seq)
    }

    fn known_group_ids(&self) -> Vec<String> {
        self.out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kinds
            .iter()
            .filter(|(_, kind)| **kind == QqChatKind::Group)
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn set_permissions_publisher(&self, cb: PlatformPermissionsCallback) {
        *self
            .permissions_cb
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cb);
        self.publish_permissions();
    }

    fn publish_permissions(&self) {
        let cb = self
            .permissions_cb
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(cb) = cb else {
            return;
        };
        let neg = self
            .intents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (platform, groups) = {
            let tracker = self.permissions.lock().unwrap_or_else(|e| e.into_inner());
            (tracker.snapshot(&neg), tracker.group_snapshot())
        };
        cb(platform, groups);
    }

    fn update_permissions(&self, f: impl FnOnce(&mut QqPermissionTracker)) {
        {
            let mut tracker = self.permissions.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut tracker);
        }
        self.publish_permissions();
    }

    fn update_group_permissions(
        &self,
        group_id: &str,
        f: impl FnOnce(&mut QqGroupPermissionState),
    ) {
        if group_id.trim().is_empty() {
            return;
        }
        self.update_permissions(|tracker| {
            let state = tracker.group_mut(group_id);
            f(state);
        });
    }

    fn needs_group_refresh(&self, group_id: &str) -> bool {
        self.permissions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .needs_group_refresh(group_id)
    }

    fn set_base_permission(&self, status: ChannelPermissionStatus, detail: impl Into<String>) {
        let detail = detail.into();
        self.update_permissions(|tracker| {
            tracker.base_status = status;
            tracker.base_detail = Some(detail);
        });
    }

    fn record_api_ok(&self, capability: &'static str) {
        self.update_permissions(|tracker| {
            tracker.record_api_ok(capability);
        });
    }

    fn record_api_error(&self, capability: Option<&'static str>, err: &AdapterError) {
        self.update_permissions(|tracker| {
            tracker.record_api_error(capability, err);
        });
    }
}

pub(crate) struct QqAdapter {
    cfg: ChannelConfig,
    api: QqApi,
    ws_url_override: Option<String>,
    shared: Arc<QqShared>,
    store: Option<Arc<ChannelStore>>,
}

impl QqAdapter {
    #[allow(dead_code)]
    pub fn new(cfg: &ChannelConfig) -> Self {
        Self::new_with_store_opt(cfg, None)
    }

    pub fn new_with_store(cfg: &ChannelConfig, store: Arc<ChannelStore>) -> Self {
        Self::new_with_store_opt(cfg, Some(store))
    }

    fn new_with_store_opt(cfg: &ChannelConfig, store: Option<Arc<ChannelStore>>) -> Self {
        let app_id = cfg.app_id.clone().unwrap_or_default().trim().to_owned();
        let app_secret = cfg.app_secret.clone().unwrap_or_default().trim().to_owned();
        let is_custom_base = cfg
            .base_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let token_url = resolve_token_url(
            cfg.base_url.as_deref(),
            std::env::var("BLORA_QQ_TOKEN_URL").ok().as_deref(),
        );
        let api = QqApi::new(
            &cfg.qq_api_base(),
            token_url,
            is_custom_base,
            &app_id,
            &app_secret,
        );
        let extra_intents = resolve_extra_intents_from_env();
        tracing::info!(
            channel = %cfg.id,
            extra_intents,
            "QQ 扩展事件订阅配置（未开通时自动降级，不影响群聊/单聊基础能力）"
        );
        let shared = QqShared {
            intents: Mutex::new(IntentNegotiation::new(extra_intents)),
            ..QqShared::default()
        };
        Self {
            cfg: cfg.clone(),
            api,
            ws_url_override: cfg.websocket_url.clone().filter(|s| !s.trim().is_empty()),
            shared: Arc::new(shared),
            store,
        }
    }

    fn known_group_ids(&self) -> Vec<String> {
        let mut ids = self.shared.known_group_ids();
        if let Some(store) = &self.store {
            let group_store = GroupStore::load(store.root());
            ids.extend(group_store.approved_group_ids(&self.cfg.id));
        }
        ids.sort();
        ids.dedup();
        ids
    }

    fn chat_kind_and_url(&self, target: &ChatTarget) -> (QqChatKind, String) {
        let kind = self.shared.lookup_kind(&target.chat_id);
        let id = url_segment(&target.chat_id);
        let path = match kind {
            QqChatKind::C2c => format!("/v2/users/{id}/messages"),
            QqChatKind::Group => format!("/v2/groups/{id}/messages"),
            QqChatKind::Guild => format!("/channels/{id}/messages"),
        };
        (kind, path)
    }

    fn send_text_inner<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
        options: SendOptions,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        let (kind, path) = self.chat_kind_and_url(target);
        let anchor = reply_to
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                target
                    .reply_anchor_message_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
            });
        let text = text.to_owned();
        let shared = Arc::clone(&self.shared);
        let api = self.api.clone();
        let ark = self.cfg.ark_template_id.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                post_message_rich(
                    &api,
                    &shared,
                    kind,
                    &path,
                    &text,
                    anchor.as_deref(),
                    &options,
                    ark.as_deref(),
                )
            })
            .await
            .map_err(|e| AdapterError::retryable(format!("QQ 发送任务异常: {e}")))?
        })
    }
}

fn url_segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn strip_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        let trimmed = word.trim_end_matches(char::is_whitespace);
        let suffix = &word[trimmed.len()..];
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            out.push_str("[链接]");
        } else {
            out.push_str(trimmed);
        }
        out.push_str(suffix);
    }
    out
}

fn classify_ws_close(
    code: u16,
    reason: &str,
    session: &Mutex<Option<(String, i64)>>,
) -> AdapterError {
    match code {
        4013 | 4014 => AdapterError::fatal(format!(
            "QQ 基础事件订阅权限不足（关闭码 {code}: {reason}）。请到 QQ 开放平台（q.qq.com）控制台为机器人开通「QQ 群聊 / C2C 单聊」能力后重启渠道（基础 intent 为 1<<25 群聊与单聊事件）。"
        )),
        4001 | 4002 | 4010 | 4012 => {
            AdapterError::fatal(format!("QQ WebSocket 协议/参数错误（关闭码 {code}: {reason}）"))
        }
        4915 => AdapterError::fatal(
            "QQ 机器人已被封禁（4915），请登录 q.qq.com 查看平台处罚状态。".to_owned(),
        ),
        4914 => AdapterError::fatal(
            "QQ 机器人当前已下架、仅允许沙箱环境连接（4914）。调试可在设置里开启「沙箱环境」（domain=sandbox），或先在 q.qq.com 提交上线审核。"
                .to_owned(),
        ),
        4006 | 4007 => {
            *session.lock().unwrap_or_else(|e| e.into_inner()) = None;
            AdapterError::retryable(format!("QQ 会话已失效（关闭码 {code}），将重新 Identify 登录"))
        }
        _ => AdapterError::retryable(format!(
            "QQ WebSocket 连接关闭（关闭码 {code}: {reason}），将尝试断线重连"
        )),
    }
}

fn handle_interaction_event(api: &QqApi, shared: &QqShared, ctx: &AdapterRunContext, d: &Value) {
    let Some(parsed) = parse_qq_interaction_event(&ctx.channel_id, d) else {
        tracing::warn!(
            channel_id = %ctx.channel_id,
            data = %d,
            "QQ 互动事件缺少必要字段（已忽略）"
        );
        return;
    };
    let r = &parsed.resolved;
    tracing::info!(
        channel_id = %ctx.channel_id,
        event = "INTERACTION_CREATE",
        interaction_id = %parsed.id,
        interaction_type = parsed.interaction_type,
        scene = %parsed.scene,
        chat_type = d.get("chat_type").and_then(serde_json::Value::as_i64),
        group_openid = nonempty_str(d, "group_openid").unwrap_or(""),
        group_member_openid = nonempty_str(d, "group_member_openid").unwrap_or(""),
        user_openid = nonempty_str(d, "user_openid").unwrap_or(""),
        guild_id = nonempty_str(d, "guild_id").unwrap_or(""),
        qq_channel_id = nonempty_str(d, "channel_id").unwrap_or(""),
        button_data = nonempty_str(r, "button_data").unwrap_or(""),
        button_id = nonempty_str(r, "button_id").unwrap_or(""),
        feature_id = nonempty_str(r, "feature_id").unwrap_or(""),
        message_id = nonempty_str(r, "message_id").unwrap_or(""),
        feedback_opt = nonempty_str(r, "feedback_opt").unwrap_or(""),
        checked = r.get("checked").and_then(serde_json::Value::as_i64),
        action = nonempty_str(r, "action").unwrap_or(""),
        authorize_data = %r
            .get("authorize_data")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        needs_ack = parsed.needs_ack,
        "QQ 收到互动事件"
    );

    let dedup_key = format!("interaction:{}", parsed.id);
    if !shared.remember_seen(&dedup_key) {
        tracing::debug!(
            channel_id = %ctx.channel_id,
            interaction_id = %parsed.id,
            "QQ 忽略重复的互动事件"
        );
        return;
    }

    if parsed.needs_ack {
        let path = format!("/interactions/{}", url_segment(&parsed.id));
        match api.authorized_call("PUT", &path, Some(&json!({"code": 0}))) {
            Ok(_) => {
                shared.record_api_ok(PERM_INTERACTION);
                tracing::info!(
                    channel_id = %ctx.channel_id,
                    interaction_id = %parsed.id,
                    "QQ 已回应互动事件（code=0）"
                );
            }
            Err(err) => {
                shared.record_api_error(Some(PERM_INTERACTION), &err);
                tracing::warn!(
                    channel_id = %ctx.channel_id,
                    interaction_id = %parsed.id,
                    error = %err,
                    "QQ 回应互动事件失败（仍继续处理，用户侧可能显示超时）"
                );
            }
        }
    }

    if let Some(mut parsed_msg) = parsed.message {
        if parsed_msg.message.chat_type == ChatType::Group
            && parsed_msg.kind == QqChatKind::Group
            && let Some(info) = fetch_group_info(api, shared, &parsed_msg.message.chat_id)
        {
            parsed_msg.message.chat_name = info.name;
            parsed_msg.message.chat_member_count = info.member_count;
        }
        tracing::info!(
            channel_id = %ctx.channel_id,
            interaction_id = %parsed.id,
            chat_id = %parsed_msg.message.chat_id,
            user_id = %parsed_msg.message.user_id,
            text = %parsed_msg.message.text,
            "QQ 互动事件转为入站消息"
        );
        shared.record_target(&parsed_msg.message.chat_id, parsed_msg.kind);
        let _ = ctx
            .inbound
            .blocking_send(ChannelEvent::Message(parsed_msg.message));
    }
}

fn run_ws_session_blocking(
    api: &QqApi,
    ws_url_override: Option<&str>,
    shared: &QqShared,
    known_groups: &[String],
    mut ctx: AdapterRunContext,
) -> Result<(), AdapterError> {
    let ws_url = match ws_url_override {
        Some(u) => u.to_owned(),
        None => api.gateway_url()?,
    };
    tracing::info!(
        channel_id = %ctx.channel_id,
        ws_url = %ws_url,
        "QQ 正在连接 WebSocket 网关"
    );
    let access_token = api.access_token(false)?;
    let mut ws = connect_ws(&ws_url, &[], 16 * 1024 * 1024).map_err(|e| AdapterError {
        message: format!("连接 QQ WebSocket 失败: {e}"),
        retryable: true,
        session_expired: false,
    })?;
    set_ws_read_timeout(&ws, Duration::from_millis(100));

    let mut last_seq: Option<i64> = None;
    let mut hb_interval_ms: u64 = 45_000;
    let mut got_hello = false;
    let mut authed_sent = false;
    let hello_deadline = Instant::now() + Duration::from_secs(15);
    let mut last_hb = Instant::now();
    let mut last_ack = Instant::now();
    let mut requested_extra: u64 = 0;

    loop {
        let stop_now = {
            let flag = ctx.stop.borrow_and_update();
            *flag
        } || ctx.stop.has_changed().is_err();
        if stop_now {
            let _ = ws.close(None);
            return Ok(());
        }

        match ws.read() {
            Ok(Message::Text(t)) => {
                let v: Value = match serde_json::from_str(&t) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let op = v.get("op").and_then(Value::as_i64).unwrap_or(-1);
                match op {
                    10 => {
                        got_hello = true;
                        hb_interval_ms = v
                            .pointer("/d/heartbeat_interval")
                            .and_then(Value::as_u64)
                            .unwrap_or(45_000)
                            .clamp(3_000, 300_000);
                        set_ws_read_timeout(&ws, Duration::from_millis(120));
                        let sess = shared
                            .session
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        let (frame, extra) = match sess {
                            Some((sid, seq)) => {
                                let extra = shared
                                    .intents
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .active;
                                last_seq = Some(seq);
                                (
                                    json!({
                                        "op": 6,
                                        "d": {
                                            "token": format!("QQBot {access_token}"),
                                            "session_id": sid,
                                            "seq": seq,
                                        }
                                    }),
                                    extra,
                                )
                            }
                            None => {
                                let (intents, extra) = {
                                    let neg =
                                        shared.intents.lock().unwrap_or_else(|e| e.into_inner());
                                    (neg.request_intents(), neg.active)
                                };
                                (
                                    json!({
                                        "op": 2,
                                        "d": {
                                            "token": format!("QQBot {access_token}"),
                                            "intents": intents,
                                            "shard": [0, 1],
                                            "properties": {
                                                "$os": "linux",
                                                "$browser": "blora-agent",
                                                "$device": "blora-agent"
                                            }
                                        }
                                    }),
                                    extra,
                                )
                            }
                        };
                        requested_extra = extra;
                        send_text(&mut ws, &frame.to_string()).map_err(|e| {
                            AdapterError::retryable(format!("QQ 登录包发送失败: {e}"))
                        })?;
                        authed_sent = true;
                        last_hb = Instant::now() - Duration::from_millis(hb_interval_ms);
                        last_ack = Instant::now();
                    }
                    0 => {
                        if let Some(s) = v.get("s").and_then(Value::as_i64) {
                            last_seq = Some(s);
                            let mut lock = shared.session.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some((_, stored_seq)) = lock.as_mut() {
                                *stored_seq = s;
                            }
                        }
                        let t = v.get("t").and_then(Value::as_str).unwrap_or("");
                        let d = v.get("d").cloned().unwrap_or(Value::Null);
                        match t {
                            "READY" => {
                                if let Some(sid) = nonempty_str(&d, "session_id") {
                                    let seq = last_seq.unwrap_or(0);
                                    *shared.session.lock().unwrap_or_else(|e| e.into_inner()) =
                                        Some((sid.to_owned(), seq));
                                }
                                let warning = {
                                    let mut neg =
                                        shared.intents.lock().unwrap_or_else(|e| e.into_inner());
                                    neg.on_ready();
                                    neg.warning()
                                };
                                shared.set_base_permission(
                                    ChannelPermissionStatus::Available,
                                    "已连接 QQ 网关（基础 intent 1<<25 已接受）",
                                );
                                last_ack = Instant::now();
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    session_id = nonempty_str(&d, "session_id").unwrap_or(""),
                                    last_seq = last_seq,
                                    "QQ 网关 READY（登录成功）"
                                );
                                if let Some(warning) = &warning {
                                    tracing::warn!(
                                        channel_id = %ctx.channel_id,
                                        warning = %warning,
                                        "QQ 扩展事件权限未开通，已自动降级（基础功能正常）"
                                    );
                                }
                                ctx.set_status(ChannelState::Online, warning);
                                refresh_group_bot_states(api, shared, known_groups);
                            }
                            "RESUMED" => {
                                let warning = shared
                                    .intents
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .warning();
                                shared.set_base_permission(
                                    ChannelPermissionStatus::Available,
                                    "会话已恢复（基础 intent 1<<25）",
                                );
                                last_ack = Instant::now();
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    "QQ 网关 RESUMED（会话恢复成功）"
                                );
                                ctx.set_status(ChannelState::Online, warning);
                                refresh_group_bot_states(api, shared, known_groups);
                            }
                            "GROUP_AT_MESSAGE_CREATE"
                            | "GROUP_MESSAGE_CREATE"
                            | "C2C_MESSAGE_CREATE"
                            | "AT_MESSAGE_CREATE"
                            | "DIRECT_MESSAGE_CREATE" => {
                                if let Some(mut parsed) =
                                    parse_qq_message_event(&ctx.channel_id, t, &d)
                                    && shared.remember_seen(&parsed.dedup_key)
                                {
                                    if parsed.message.chat_type == ChatType::Group
                                        && parsed.kind == QqChatKind::Group
                                        && let Some(info) =
                                            fetch_group_info(api, shared, &parsed.message.chat_id)
                                    {
                                        parsed.message.chat_name = info.name;
                                        parsed.message.chat_member_count = info.member_count;
                                    }
                                    if parsed.kind == QqChatKind::Group
                                        && !parsed.message.chat_id.is_empty()
                                    {
                                        let group_id = parsed.message.chat_id.clone();
                                        if t == "GROUP_MESSAGE_CREATE" {
                                            shared.update_group_permissions(&group_id, |group| {
                                                group.recv_msg_setting = Some("all".to_owned());
                                            });
                                        }
                                        if shared.needs_group_refresh(&group_id) {
                                            fetch_group_bot_state(api, shared, &group_id);
                                        }
                                    }
                                    tracing::info!(
                                        channel_id = %ctx.channel_id,
                                        event = t,
                                        chat_id = %parsed.message.chat_id,
                                        chat_name = parsed.message.chat_name.as_deref().unwrap_or(""),
                                        chat_member_count = parsed.message.chat_member_count,
                                        user_id = %parsed.message.user_id,
                                        sender_role = parsed.message.sender_role.as_deref().unwrap_or(""),
                                        mentioned_bot = parsed.message.mentioned_bot,
                                        author_id = %d.pointer("/author/id").and_then(|v| v.as_str()).unwrap_or(""),
                                        user_openid = %d.pointer("/author/user_openid").and_then(|v| v.as_str()).unwrap_or(""),
                                        union_openid = %d.pointer("/author/union_openid").and_then(|v| v.as_str()).unwrap_or(""),
                                        text_len = parsed.message.text.chars().count(),
                                        "QQ 收到入站消息事件"
                                    );
                                    shared.record_target(&parsed.message.chat_id, parsed.kind);
                                    let event = if parsed.message.chat_type == ChatType::Group
                                        && !parsed.message.mentioned_bot
                                    {
                                        ChannelEvent::GroupObserved(parsed.message)
                                    } else {
                                        ChannelEvent::Message(parsed.message)
                                    };
                                    let _ = ctx.inbound.blocking_send(event);
                                } else {
                                    tracing::info!(
                                        channel_id = %ctx.channel_id,
                                        event = t,
                                        "QQ 消息事件被解析器过滤或字段缺失"
                                    );
                                }
                            }
                            "GROUP_ADD_ROBOT" | "GROUP_DEL_ROBOT" => {
                                let group_openid = nonempty_str(&d, "group_openid").unwrap_or("");
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    group_openid,
                                    op_member_openid = nonempty_str(&d, "op_member_openid").unwrap_or(""),
                                    union_group_openid = nonempty_str(&d, "union_group_openid").unwrap_or(""),
                                    timestamp = nonempty_str(&d, "timestamp").unwrap_or(""),
                                    "QQ 机器人进出群事件"
                                );
                                if !group_openid.is_empty() {
                                    shared.invalidate_group_info(group_openid);
                                    if t == "GROUP_DEL_ROBOT" {
                                        shared.update_permissions(|tracker| {
                                            tracker.groups.remove(group_openid);
                                        });
                                    }
                                }
                            }
                            "GROUP_BOT_RECV_SCOPE_CHANGE" => {
                                let group_openid =
                                    nonempty_str(&d, "group_openid").unwrap_or("").to_owned();
                                let recv_msg_setting =
                                    nonempty_str(&d, "recv_msg_setting").map(str::to_owned);
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    group_openid = %group_openid,
                                    op_member_openid = nonempty_str(&d, "op_member_openid").unwrap_or(""),
                                    recv_msg_setting = recv_msg_setting.as_deref().unwrap_or(""),
                                    previous_recv_msg_setting = nonempty_str(&d, "previous_recv_msg_setting").unwrap_or(""),
                                    "QQ 群接收消息范围变更事件"
                                );
                                if !group_openid.is_empty() {
                                    shared.update_group_permissions(&group_openid, |group| {
                                        group.recv_msg_setting = recv_msg_setting;
                                    });
                                }
                            }
                            "GROUP_BOT_PROACTIVE_MSG_CHANGE" => {
                                let group_openid =
                                    nonempty_str(&d, "group_openid").unwrap_or("").to_owned();
                                let allow = d
                                    .get("allow_proactive_msg")
                                    .and_then(serde_json::Value::as_bool);
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    group_openid = %group_openid,
                                    op_member_openid = nonempty_str(&d, "op_member_openid").unwrap_or(""),
                                    allow_proactive_msg = allow,
                                    previous_allow_proactive_msg = d.get("previous_allow_proactive_msg").and_then(serde_json::Value::as_bool),
                                    "QQ 群主动消息开关变更事件"
                                );
                                if !group_openid.is_empty() {
                                    shared.update_group_permissions(&group_openid, |group| {
                                        group.allow_proactive_msg = allow;
                                    });
                                }
                            }
                            "GROUP_BOT_PERMISSION_CHANGE" => {
                                let group_openid =
                                    nonempty_str(&d, "group_openid").unwrap_or("").to_owned();
                                let changes = d
                                    .get("changes")
                                    .and_then(serde_json::Value::as_array)
                                    .map(|items| {
                                        items
                                            .iter()
                                            .filter_map(|item| {
                                                let permission = nonempty_str(item, "permission")?;
                                                let enabled = item
                                                    .get("enabled")
                                                    .and_then(serde_json::Value::as_bool)
                                                    .unwrap_or(false);
                                                Some((permission.to_owned(), enabled))
                                            })
                                            .collect::<Vec<_>>()
                                    });
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    group_openid = %group_openid,
                                    op_member_openid = nonempty_str(&d, "op_member_openid").unwrap_or(""),
                                    changes = %d.get("changes").cloned().unwrap_or(serde_json::Value::Null),
                                    "QQ 机器人群管理权限变更事件"
                                );
                                if !group_openid.is_empty()
                                    && let Some(changes) = changes
                                {
                                    shared.update_group_permissions(&group_openid, |group| {
                                        group.admin_permissions_known = true;
                                        for (permission, enabled) in changes {
                                            if let Some(existing) = group
                                                .admin_permissions
                                                .iter_mut()
                                                .find(|(p, _)| *p == permission)
                                            {
                                                existing.1 = enabled;
                                            } else {
                                                group.admin_permissions.push((permission, enabled));
                                            }
                                        }
                                    });
                                }
                            }
                            "GROUP_MEMBER_ROLE_CHANGE" => {
                                let group_openid =
                                    nonempty_str(&d, "group_openid").unwrap_or("").to_owned();
                                let member_role =
                                    nonempty_str(&d, "member_role").map(str::to_owned);
                                let admin_permissions = parse_admin_permissions_snapshot(&d);
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    group_openid = %group_openid,
                                    op_member_openid = nonempty_str(&d, "op_member_openid").unwrap_or(""),
                                    member_role = member_role.as_deref().unwrap_or(""),
                                    previous_member_role = nonempty_str(&d, "previous_member_role").unwrap_or(""),
                                    admin_permissions = %d.get("admin_permissions").cloned().unwrap_or(serde_json::Value::Null),
                                    "QQ 机器人群内角色变更事件"
                                );
                                if !group_openid.is_empty() {
                                    shared.update_group_permissions(&group_openid, |group| {
                                        if member_role.is_some() {
                                            group.member_role = member_role;
                                        }
                                        if let Some(permissions) = admin_permissions {
                                            group.admin_permissions = permissions;
                                            group.admin_permissions_known = true;
                                        }
                                    });
                                }
                            }
                            "GROUP_MEMBER_ADD" | "GROUP_MEMBER_REMOVE" => {
                                let group_openid = nonempty_str(&d, "group_openid").unwrap_or("");
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    group_openid,
                                    member_openid = nonempty_str(&d, "member_openid").unwrap_or(""),
                                    user_openid = nonempty_str(&d, "user_openid").unwrap_or(""),
                                    union_group_openid = nonempty_str(&d, "union_group_openid").unwrap_or(""),
                                    timestamp = d
                                        .get("timestamp")
                                        .and_then(json_scalar_text)
                                        .unwrap_or_default(),
                                    "QQ 群成员变动事件"
                                );
                                if !group_openid.is_empty() {
                                    shared.invalidate_group_info(group_openid);
                                }
                            }
                            "GROUP_JOIN_REQUEST" => {
                                let verify = d
                                    .get("verify_info")
                                    .cloned()
                                    .unwrap_or(serde_json::Value::Null);
                                let group_openid =
                                    nonempty_str(&d, "group_openid").unwrap_or("").to_owned();
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    group_openid = %group_openid,
                                    join_request_id = nonempty_str(&d, "join_request_id").unwrap_or(""),
                                    member_openid = nonempty_str(&d, "member_openid").unwrap_or(""),
                                    union_openid = nonempty_str(&d, "union_openid").unwrap_or(""),
                                    username = nonempty_str(&d, "username").unwrap_or(""),
                                    apply_at = nonempty_str(&d, "apply_at").unwrap_or(""),
                                    apply_source = nonempty_str(&d, "apply_source").unwrap_or(""),
                                    invited_by = nonempty_str(&d, "invited_by").unwrap_or(""),
                                    bot = d.get("bot").and_then(serde_json::Value::as_bool),
                                    risk_tips = nonempty_str(&d, "risk_tips").unwrap_or(""),
                                    verify_method = nonempty_str(&verify, "method").unwrap_or(""),
                                    verify_message = nonempty_str(&verify, "verify_message").unwrap_or(""),
                                    verify_info = %verify,
                                    auto_approved = %d.get("auto_approved").cloned().unwrap_or(serde_json::Value::Null),
                                    "QQ 收到入群申请事件（仅记录日志，未自动审批）"
                                );
                                if !group_openid.is_empty() {
                                    shared.update_group_permissions(&group_openid, |group| {
                                        group.join_request_seen = true;
                                    });
                                }
                            }
                            "INTERACTION_CREATE" => {
                                handle_interaction_event(api, shared, &ctx, &d);
                            }
                            "FRIEND_ADD" | "FRIEND_DEL" => {
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    openid = nonempty_str(&d, "openid").unwrap_or(""),
                                    scene = d.get("scene").and_then(json_scalar_text).unwrap_or_default(),
                                    scene_param = nonempty_str(&d, "scene_param").unwrap_or(""),
                                    union_openid = d.pointer("/author/union_openid").and_then(serde_json::Value::as_str).unwrap_or(""),
                                    timestamp = nonempty_str(&d, "timestamp").unwrap_or(""),
                                    "QQ 用户好友关系变更事件"
                                );
                            }
                            "C2C_MSG_RECEIVE" | "C2C_MSG_REJECT" => {
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    openid = nonempty_str(&d, "openid").unwrap_or(""),
                                    timestamp = nonempty_str(&d, "timestamp").unwrap_or(""),
                                    "QQ 单聊主动消息开关事件"
                                );
                            }
                            "GROUP_MSG_RECEIVE" | "GROUP_MSG_REJECT" => {
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    data = %d,
                                    "QQ 收到已下线的旧群消息开关事件（官方已合并到 GROUP_BOT_RECV_SCOPE_CHANGE）"
                                );
                            }
                            "SUBSCRIBE_MESSAGE_STATUS" => {
                                tracing::info!(
                                    channel_id = %ctx.channel_id,
                                    event = t,
                                    data = %d,
                                    "QQ 订阅消息授权状态事件"
                                );
                            }
                            _ => {
                                if !t.is_empty() {
                                    tracing::info!(
                                        channel_id = %ctx.channel_id,
                                        event = t,
                                        "QQ 收到其它网关事件（未进入消息处理分支）"
                                    );
                                }
                            }
                        }
                    }
                    7 => {
                        let _ = ws.close(None);
                        return Err(AdapterError::retryable(
                            "QQ 网关下发重连指令（op=7），准备恢复会话".to_owned(),
                        ));
                    }
                    9 => {
                        let can_resume = v.get("d").and_then(Value::as_bool).unwrap_or(false);
                        if !can_resume {
                            *shared.session.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        }
                        let _ = ws.close(None);
                        return Err(AdapterError::retryable(format!(
                            "QQ 会话校验未通过（op=9, resume={can_resume}），正在重连"
                        )));
                    }
                    11 => {
                        last_ack = Instant::now();
                    }
                    _ => {}
                }
            }
            Ok(Message::Ping(bytes)) => {
                let _ = ws.send(Message::Pong(bytes));
            }
            Ok(Message::Close(frame)) => {
                let code = frame.as_ref().map(|f| u16::from(f.code)).unwrap_or(0);
                let reason = frame
                    .as_ref()
                    .map(|f| f.reason.to_string())
                    .unwrap_or_default();
                tracing::warn!(
                    channel_id = %ctx.channel_id,
                    code,
                    reason = %reason,
                    "QQ WebSocket 收到关闭帧"
                );
                let _ = ws.close(None);
                if code == 4014 && requested_extra != 0 {
                    let (downgraded, next_intents, warning) = {
                        let mut neg = shared.intents.lock().unwrap_or_else(|e| e.into_inner());
                        let changed = neg.on_rejected(requested_extra);
                        (changed, neg.request_intents(), neg.warning())
                    };
                    if downgraded {
                        // 清除旧会话，确保下次重连用降级后的 intents 重新 Identify。
                        *shared.session.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        shared.publish_permissions();
                        tracing::warn!(
                            channel_id = %ctx.channel_id,
                            code,
                            reason = %reason,
                            requested_extra,
                            next_intents,
                            "QQ 网关拒绝了部分扩展事件订阅，已自动降级并重连"
                        );
                        let msg = match warning {
                            Some(w) => format!(
                                "QQ 网关拒绝扩展事件订阅（关闭码 4014: {reason}），已自动降级为 intents={next_intents} 并重连；{w}"
                            ),
                            None => format!(
                                "QQ 网关拒绝扩展事件订阅（关闭码 4014: {reason}），已自动降级为 intents={next_intents} 并重连；如平台尚未开通扩展事件权限，请到 QQ 开放平台(q.qq.com) 申请，未开通期间机器人会自动回退基础事件继续运行。"
                            ),
                        };
                        return Err(AdapterError::retryable(msg));
                    }
                }
                let err = classify_ws_close(code, &reason, &shared.session);
                if matches!(code, 4013 | 4014) && !err.retryable {
                    shared.set_base_permission(
                        ChannelPermissionStatus::Unavailable,
                        format!(
                            "QQ 基础事件权限不足（关闭码 {code}: {reason}）。请到 QQ 开放平台（q.qq.com）控制台为机器人开通「QQ 群聊 / C2C 单聊」能力后重启渠道（基础 intent 为 1<<25 群聊与单聊事件）。"
                        ),
                    );
                }
                return Err(err);
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(ref e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                // Poll timeout: fall through to handshake deadline and heartbeat timers.
            }
            Err(err) => {
                return Err(AdapterError::retryable(format!(
                    "QQ WebSocket 读取异常: {err}"
                )));
            }
        }

        if !got_hello && Instant::now() > hello_deadline {
            return Err(AdapterError::retryable(
                "QQ WebSocket 等待 Hello 超时".to_owned(),
            ));
        }

        if authed_sent {
            let hb_every =
                Duration::from_millis((hb_interval_ms * 9) / 10).max(Duration::from_millis(1000));
            if last_hb.elapsed() >= hb_every {
                let hb = json!({ "op": 1, "d": last_seq });
                if send_text(&mut ws, &hb.to_string()).is_err() {
                    return Err(AdapterError::retryable("QQ 心跳发送失败".to_owned()));
                }
                last_hb = Instant::now();
            }
            let ack_timeout =
                Duration::from_millis(hb_interval_ms * 2).max(Duration::from_secs(60));
            if last_ack.elapsed() > ack_timeout {
                return Err(AdapterError::retryable(
                    "QQ 心跳长时间未收到 ACK，重连网关".to_owned(),
                ));
            }
        }
    }
}

impl ChannelAdapter for QqAdapter {
    fn max_message_length(&self) -> usize {
        1600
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

    fn run<'a>(&'a self, ctx: AdapterRunContext) -> BoxFuture<'a, Result<(), AdapterError>> {
        let cfg = self.cfg.clone();
        let api = self.api.clone();
        let ws_url_override = self.ws_url_override.clone();
        let shared = Arc::clone(&self.shared);
        let known_groups = self.known_group_ids();
        shared.set_permissions_publisher(ctx.permissions.clone());
        Box::pin(async move {
            if let Err(e) = cfg.validate(true) {
                ctx.set_status(ChannelState::Error, Some(e.clone()));
                return Err(AdapterError::fatal(e));
            }
            ctx.set_status(ChannelState::Starting, None);
            tokio::task::spawn_blocking(move || {
                sync_command_panels(&api, &shared);
                run_ws_session_blocking(
                    &api,
                    ws_url_override.as_deref(),
                    &shared,
                    &known_groups,
                    ctx,
                )
            })
            .await
            .map_err(|e| AdapterError::retryable(format!("QQ WS 工作线程异常: {e}")))?
        })
    }

    fn send_text<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        self.send_text_inner(target, text, reply_to, SendOptions::default())
    }

    fn send_text_with_options<'a>(
        &'a self,
        target: &'a ChatTarget,
        text: &'a str,
        reply_to: Option<&'a str>,
        options: &'a SendOptions,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        self.send_text_inner(target, text, reply_to, options.clone())
    }

    fn send_group_notice<'a>(
        &'a self,
        group_id: &'a str,
        text: &'a str,
    ) -> BoxFuture<'a, Result<SendReceipt, AdapterError>> {
        // Group authorization notices are sent by the admin side (TUI/Web/CLI) and may arrive
        // before any inbound message from that group, so always route to the group endpoint.
        let group_id = group_id.to_owned();
        let text = text.to_owned();
        let shared = Arc::clone(&self.shared);
        let api = self.api.clone();
        let ark = self.cfg.ark_template_id.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let path = format!("/v2/groups/{}/messages", url_segment(&group_id));
                post_message_rich(
                    &api,
                    &shared,
                    QqChatKind::Group,
                    &path,
                    &text,
                    None,
                    &SendOptions::default(),
                    ark.as_deref(),
                )
            })
            .await
            .map_err(|e| AdapterError::retryable(format!("QQ 群通知任务异常: {e}")))?
        })
    }

    fn fetch_user_name<'a>(
        &'a self,
        _chat_id: &'a str,
        user_id: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        let user_id = user_id.trim().to_owned();
        let api = self.api.clone();
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            if user_id.is_empty() {
                return None;
            }
            {
                let cache = shared.names.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((name, at)) = cache.get(&user_id) {
                    let ttl = if name.is_some() {
                        Duration::from_secs(12 * 3600)
                    } else {
                        Duration::from_secs(5 * 60)
                    };
                    if at.elapsed() < ttl {
                        return name.clone();
                    }
                }
            }
            let path = format!("/v2/users/{}/info", url_segment(&user_id));
            let resolved = tokio::task::spawn_blocking(move || {
                api.authorized_call("GET", &path, None)
                    .ok()
                    .and_then(|v| {
                        nonempty_str(&v, "username")
                            .map(str::trim)
                            .map(str::to_owned)
                    })
                    .filter(|name| !name.is_empty())
            })
            .await
            .ok()
            .flatten();
            if let Some(name) = &resolved {
                let mut cache = shared.names.lock().unwrap_or_else(|e| e.into_inner());
                cache.insert(user_id, (Some(name.clone()), Instant::now()));
            } else {
                let mut cache = shared.names.lock().unwrap_or_else(|e| e.into_inner());
                cache.insert(user_id, (None, Instant::now()));
            }
            resolved
        })
    }

    fn send_typing<'a>(&'a self, target: &'a ChatTarget, typing: bool) -> BoxFuture<'a, ()> {
        if !typing || self.shared.lookup_kind(&target.chat_id) != QqChatKind::C2c {
            return Box::pin(async {});
        }
        let path = format!("/v2/users/{}/messages", url_segment(&target.chat_id));
        let chat_id = target.chat_id.clone();
        {
            let mut out = self.shared.out.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(last) = out.last_typing.get(&chat_id)
                && last.elapsed() < Duration::from_secs(4)
            {
                return Box::pin(async {});
            }
            out.last_typing.insert(chat_id, Instant::now());
        }
        let api = self.api.clone();
        Box::pin(async move {
            let _ = tokio::task::spawn_blocking(move || {
                api.authorized_call(
                    "POST",
                    &path,
                    Some(&json!({
                        "msg_type": 6,
                        "input_notify": { "input_type": 1, "input_second": 8 }
                    })),
                )
            })
            .await;
        })
    }
}

const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
enum RichSegment {
    Text(String),
    Image { alt: String, src: String },
    File { name: String, src: String },
}

fn parse_md_link(input: &str) -> Option<(String, String, usize)> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let close_bracket = input[1..].find(']')? + 1;
    if bytes.get(close_bracket + 1) != Some(&b'(') {
        return None;
    }
    let after = &input[close_bracket + 2..];
    let close_paren = after.find(')')?;
    let target = after[..close_paren].trim();
    if target.is_empty() || target.contains('\n') {
        return None;
    }
    let label = input[1..close_bracket].trim().to_owned();
    let consumed = close_bracket + 2 + close_paren + 1;
    Some((label, target.to_owned(), consumed))
}

fn parse_rich_segments(text: &str) -> Vec<RichSegment> {
    let mut segments = Vec::new();
    let mut buf = String::new();
    let mut i = 0usize;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("![")
            && let Some((alt, src, consumed)) = parse_md_link(&rest[1..])
        {
            if !buf.is_empty() {
                segments.push(RichSegment::Text(std::mem::take(&mut buf)));
            }
            segments.push(RichSegment::Image { alt, src });
            i += 1 + consumed;
            continue;
        }
        if rest.starts_with('[')
            && let Some((label, target, consumed)) = parse_md_link(rest)
        {
            if target.starts_with("http://")
                || target.starts_with("https://")
                || target.starts_with("mailto:")
            {
                buf.push_str(&rest[..consumed]);
            } else {
                if !buf.is_empty() {
                    segments.push(RichSegment::Text(std::mem::take(&mut buf)));
                }
                segments.push(RichSegment::File {
                    name: label,
                    src: target,
                });
            }
            i += consumed;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    if !buf.is_empty() {
        segments.push(RichSegment::Text(buf));
    }
    segments
}

fn looks_markdown(text: &str) -> bool {
    text.contains("**")
        || text.contains("__")
        || text.contains("```")
        || text.contains('`')
        || text.contains("](")
        || text.lines().any(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with('#')
                || trimmed.starts_with("- ")
                || trimmed.starts_with("* ")
                || trimmed.starts_with("> ")
                || trimmed.starts_with("1. ")
        })
}

fn merge_receipt(target: &mut SendReceipt, source: SendReceipt) {
    if source.message_id.is_some() {
        target.message_id = source.message_id;
    }
    target.degraded.extend(source.degraded);
    target.failures.extend(source.failures);
}

fn files_path_for(message_path: &str) -> String {
    message_path
        .strip_suffix("/messages")
        .map(|prefix| format!("{prefix}/files"))
        .unwrap_or_else(|| message_path.to_owned())
}

fn resolve_local_media(
    workspace: Option<&Path>,
    src: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, String), String> {
    let workspace = workspace.ok_or_else(|| "当前会话未配置工作区，无法读取本地文件".to_owned())?;
    let ws = workspace
        .canonicalize()
        .map_err(|e| format!("工作区不可用: {e}"))?;
    let raw = Path::new(src.trim());
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        ws.join(raw)
    };
    let canonical = candidate
        .canonicalize()
        .map_err(|e| format!("文件不存在或无法读取: {e}"))?;
    if !canonical.starts_with(&ws) {
        return Err("路径超出当前会话工作区范围".to_owned());
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| format!("无法读取文件信息: {e}"))?;
    if !meta.is_file() {
        return Err("目标不是普通文件".to_owned());
    }
    if meta.len() as usize > max_bytes {
        return Err(format!("文件过大（上限 {} MB）", max_bytes / 1024 / 1024));
    }
    let bytes = std::fs::read(&canonical).map_err(|e| format!("读取文件失败: {e}"))?;
    let name = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("file")
        .to_owned();
    Ok((bytes, name))
}

fn download_media(url: &str, max_bytes: usize) -> Result<(Vec<u8>, String), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("仅支持 http/https 远程 URL".to_owned());
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .redirects(2)
        .build();
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("下载失败: {e}"))?;
    let name = url::Url::parse(url)
        .ok()
        .and_then(|u| u.path_segments().and_then(|s| s.last().map(str::to_owned)))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "download".to_owned());
    let mut bytes = Vec::new();
    resp.into_reader()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取远程内容失败: {e}"))?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "远程文件过大（上限 {} MB）",
            max_bytes / 1024 / 1024
        ));
    }
    Ok((bytes, name))
}

fn resolve_media(
    workspace: Option<&Path>,
    src: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, String), String> {
    if src.starts_with("http://") || src.starts_with("https://") {
        download_media(src, max_bytes)
    } else {
        resolve_local_media(workspace, src, max_bytes)
    }
}

fn upload_qq_media(
    api: &QqApi,
    shared: &QqShared,
    kind: QqChatKind,
    message_path: &str,
    file_type: u8,
    bytes: &[u8],
    file_name: &str,
) -> Result<String, AdapterError> {
    if kind == QqChatKind::Guild {
        return Err(AdapterError::fatal("QQ 频道暂不支持富媒体上传"));
    }
    let files_path = files_path_for(message_path);
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    let body = json!({
        "file_type": file_type,
        "file_data": encoded,
        "file_name": file_name,
        "srv_send_msg": false,
    });
    match api.authorized_call("POST", &files_path, Some(&body)) {
        Ok(v) => {
            shared.record_api_ok(PERM_RICH_MEDIA);
            nonempty_str(&v, "file_info")
                .map(str::to_owned)
                .ok_or_else(|| AdapterError::fatal("QQ 富媒体上传响应缺少 file_info"))
        }
        Err(err) => {
            shared.record_api_error(Some(PERM_RICH_MEDIA), &err);
            Err(err)
        }
    }
}

fn capability_for_message_body(body: &Value) -> Option<&'static str> {
    match body.get("msg_type").and_then(Value::as_u64) {
        Some(2) => Some(PERM_MARKDOWN),
        Some(7) => Some(PERM_RICH_MEDIA),
        _ if body.get("keyboard").is_some() => Some(PERM_BUTTONS),
        _ => None,
    }
}

fn send_media_message(
    api: &QqApi,
    shared: &QqShared,
    kind: QqChatKind,
    path: &str,
    file_info: &str,
    anchor: Option<&str>,
    limit: u32,
) -> Result<SendReceipt, AdapterError> {
    let reserved = anchor.and_then(|a| shared.reserve_seq(a, limit));
    let mut body = json!({ "msg_type": 7, "media": { "file_info": file_info } });
    if let (Some(a), Some(seq)) = (anchor.filter(|_| reserved.is_some()), reserved) {
        body["msg_id"] = json!(a);
        if kind != QqChatKind::Guild {
            body["msg_seq"] = json!(seq);
        }
    }
    try_send_once(api, shared, path, &body, "")
}

fn try_send_ark(
    api: &QqApi,
    shared: &QqShared,
    path: &str,
    template_id: &str,
    text: &str,
    base: &Value,
) -> Result<SendReceipt, AdapterError> {
    let template_value = match template_id.trim().parse::<i64>() {
        Ok(n) => json!(n),
        Err(_) => json!(template_id.trim()),
    };
    let mut body = base.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.remove("content");
    }
    body["msg_type"] = json!(3);
    body["ark"] = json!({
        "template_id": template_value,
        "kv": [ { "key": "#TEXT#", "value": text } ],
    });
    try_send_once(api, shared, path, &body, text)
}

#[allow(clippy::too_many_arguments)]
fn send_text_variant(
    api: &QqApi,
    shared: &QqShared,
    kind: QqChatKind,
    path: &str,
    text: &str,
    anchor: Option<&str>,
    allow_at_all: bool,
    ark_template_id: Option<&str>,
) -> Result<SendReceipt, AdapterError> {
    let limit = kind.passive_seq_limit();
    let reserved = anchor.and_then(|a| shared.reserve_seq(a, limit));
    let mut base = match kind {
        QqChatKind::Guild => json!({ "content": text }),
        _ => json!({ "msg_type": 0, "content": text }),
    };
    if let (Some(a), Some(seq)) = (anchor.filter(|_| reserved.is_some()), reserved) {
        base["msg_id"] = json!(a);
        if kind != QqChatKind::Guild {
            base["msg_seq"] = json!(seq);
        }
    }

    if kind == QqChatKind::Group
        && let Some(template_id) = ark_template_id.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(receipt) = try_send_ark(api, shared, path, template_id, text, &base)
    {
        return Ok(receipt);
    }

    if kind == QqChatKind::Group {
        let targets = extract_mention_targets(text);
        let has_mentions = text.contains("<@") || text.contains("<qqbot-at-user");
        let md_text = mentions_to_markdown_with(text, allow_at_all);
        let md_needed = !targets.is_empty() || has_mentions || looks_markdown(text);
        if md_needed {
            let mut md_body = base.clone();
            if let Some(obj) = md_body.as_object_mut() {
                obj.remove("content");
            }
            md_body["msg_type"] = json!(2);
            md_body["markdown"] = json!({ "content": md_text });
            if !md_text.trim().is_empty()
                && let Ok(receipt) = try_send_once(api, shared, path, &md_body, &md_text)
            {
                return Ok(receipt);
            }
            if !targets.is_empty() || has_mentions {
                let legacy_text = mentions_to_legacy_text_with(text, allow_at_all);
                if legacy_text.trim() != text.trim() {
                    let mut legacy_body = base.clone();
                    legacy_body["msg_type"] = json!(0);
                    legacy_body["content"] = json!(legacy_text);
                    if let Ok(mut receipt) =
                        try_send_once(api, shared, path, &legacy_body, &legacy_text)
                    {
                        receipt.degraded.push(
                            "markdown mention send failed; used legacy mention text".to_owned(),
                        );
                        return Ok(receipt);
                    }
                }
                let cached_names: HashMap<String, String> = {
                    let cache = shared.names.lock().unwrap_or_else(|e| e.into_inner());
                    cache
                        .iter()
                        .filter_map(|(id, (name, _))| {
                            name.as_ref().map(|n| (id.clone(), n.clone()))
                        })
                        .collect()
                };
                let label_text = mentions_to_plain_labels_with(text, &cached_names, allow_at_all);
                let mut label_body = base.clone();
                label_body["msg_type"] = json!(0);
                label_body["content"] = json!(label_text);
                let mut receipt = send_plain_body(
                    api, shared, path, label_body, label_text, anchor, limit, reserved,
                )?;
                receipt
                    .degraded
                    .push("markdown mention send failed; used plain @labels".to_owned());
                return Ok(receipt);
            }
            let mut plain_body = base.clone();
            plain_body["msg_type"] = json!(0);
            plain_body["content"] = json!(text);
            let mut receipt = send_plain_body(
                api,
                shared,
                path,
                plain_body,
                text.to_owned(),
                anchor,
                limit,
                reserved,
            )?;
            receipt
                .degraded
                .push("markdown send failed; fell back to plain text".to_owned());
            return Ok(receipt);
        }
    }

    send_plain_body(
        api,
        shared,
        path,
        base,
        text.to_owned(),
        anchor,
        limit,
        reserved,
    )
}

#[allow(clippy::too_many_arguments)]
fn send_rich_text_chunks(
    api: &QqApi,
    shared: &QqShared,
    kind: QqChatKind,
    path: &str,
    text: &str,
    anchor: Option<&str>,
    allow_at_all: bool,
    ark_template_id: Option<&str>,
    receipt: &mut SendReceipt,
    first_sent: &mut bool,
    last_error: &mut Option<AdapterError>,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    for chunk in chunk_text(trimmed, 1600) {
        match send_text_variant(
            api,
            shared,
            kind,
            path,
            &chunk,
            anchor,
            allow_at_all,
            ark_template_id,
        ) {
            Ok(source) => {
                merge_receipt(receipt, source);
                *first_sent = true;
            }
            Err(err) => {
                receipt
                    .failures
                    .push(format!("消息分段发送失败: {}", err.message));
                *last_error = Some(err);
            }
        }
    }
}

fn post_message_rich(
    api: &QqApi,
    shared: &QqShared,
    kind: QqChatKind,
    path: &str,
    text: &str,
    anchor: Option<&str>,
    options: &SendOptions,
    ark_template_id: Option<&str>,
) -> Result<SendReceipt, AdapterError> {
    let limit = kind.passive_seq_limit();
    let segments = parse_rich_segments(text);
    let mut receipt = SendReceipt::default();
    let mut first_sent = false;
    let mut last_error: Option<AdapterError> = None;

    for segment in segments {
        match segment {
            RichSegment::Text(chunk) => {
                send_rich_text_chunks(
                    api,
                    shared,
                    kind,
                    path,
                    &chunk,
                    anchor,
                    options.allow_at_all,
                    ark_template_id,
                    &mut receipt,
                    &mut first_sent,
                    &mut last_error,
                );
            }
            RichSegment::Image { alt, src } => {
                match resolve_media(options.workspace.as_deref(), &src, MAX_IMAGE_BYTES) {
                    Ok((bytes, file_name)) => {
                        let sent = upload_qq_media(api, shared, kind, path, 1, &bytes, &file_name)
                            .and_then(|file_info| {
                                send_media_message(
                                    api, shared, kind, path, &file_info, anchor, limit,
                                )
                            });
                        match sent {
                            Ok(source) => {
                                merge_receipt(&mut receipt, source);
                                first_sent = true;
                            }
                            Err(err) => {
                                receipt
                                    .failures
                                    .push(format!("图片发送失败，已降级为文本: {}", err.message));
                                let fallback =
                                    if src.starts_with("http://") || src.starts_with("https://") {
                                        if alt.trim().is_empty() {
                                            src.clone()
                                        } else {
                                            format!("[图片: {}] {}", alt, src)
                                        }
                                    } else if alt.trim().is_empty() {
                                        format!("[图片] {src}")
                                    } else {
                                        format!("[图片: {alt}] {src}")
                                    };
                                send_rich_text_chunks(
                                    api,
                                    shared,
                                    kind,
                                    path,
                                    &fallback,
                                    anchor,
                                    options.allow_at_all,
                                    ark_template_id,
                                    &mut receipt,
                                    &mut first_sent,
                                    &mut last_error,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        receipt
                            .failures
                            .push(format!("图片无法读取，已保留为文本: {err}"));
                        let fallback = if alt.trim().is_empty() {
                            format!("![图片]({src})")
                        } else {
                            format!("![{alt}]({src})")
                        };
                        send_rich_text_chunks(
                            api,
                            shared,
                            kind,
                            path,
                            &fallback,
                            anchor,
                            options.allow_at_all,
                            ark_template_id,
                            &mut receipt,
                            &mut first_sent,
                            &mut last_error,
                        );
                    }
                }
            }
            RichSegment::File { name, src } => {
                if src.starts_with("http://") || src.starts_with("https://") {
                    let fallback = if name.trim().is_empty() {
                        src.clone()
                    } else {
                        format!("[{name}]({src})")
                    };
                    send_rich_text_chunks(
                        api,
                        shared,
                        kind,
                        path,
                        &fallback,
                        anchor,
                        options.allow_at_all,
                        ark_template_id,
                        &mut receipt,
                        &mut first_sent,
                        &mut last_error,
                    );
                    continue;
                }
                match resolve_local_media(options.workspace.as_deref(), &src, MAX_FILE_BYTES) {
                    Ok((bytes, resolved_name)) => {
                        let display_name = if name.trim().is_empty() {
                            resolved_name.clone()
                        } else {
                            name.clone()
                        };
                        let sent =
                            upload_qq_media(api, shared, kind, path, 4, &bytes, &resolved_name)
                                .and_then(|file_info| {
                                    send_media_message(
                                        api, shared, kind, path, &file_info, anchor, limit,
                                    )
                                });
                        match sent {
                            Ok(source) => {
                                merge_receipt(&mut receipt, source);
                                first_sent = true;
                            }
                            Err(err) => {
                                receipt
                                    .failures
                                    .push(format!("文件发送失败，已降级为文本: {}", err.message));
                                let fallback = format!("[文件: {display_name}] {src}");
                                send_rich_text_chunks(
                                    api,
                                    shared,
                                    kind,
                                    path,
                                    &fallback,
                                    anchor,
                                    options.allow_at_all,
                                    ark_template_id,
                                    &mut receipt,
                                    &mut first_sent,
                                    &mut last_error,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        receipt
                            .failures
                            .push(format!("文件无法读取，已保留为文本: {err}"));
                        let fallback = format!("[{name}]({src})");
                        send_rich_text_chunks(
                            api,
                            shared,
                            kind,
                            path,
                            &fallback,
                            anchor,
                            options.allow_at_all,
                            ark_template_id,
                            &mut receipt,
                            &mut first_sent,
                            &mut last_error,
                        );
                    }
                }
            }
        }
    }

    if first_sent || receipt.message_id.is_some() {
        Ok(receipt)
    } else if let Some(err) = last_error {
        Err(err)
    } else {
        Ok(receipt)
    }
}

#[allow(clippy::too_many_arguments)]
fn send_plain_body(
    api: &QqApi,
    shared: &QqShared,
    path: &str,
    body: Value,
    text: String,
    anchor: Option<&str>,
    limit: u32,
    reserved: Option<u32>,
) -> Result<SendReceipt, AdapterError> {
    match try_send_once(api, shared, path, &body, &text) {
        Ok(receipt) => Ok(receipt),
        Err(err) => {
            if err.message.contains("err_code=40054010") && text.contains("http") {
                let cleaned = strip_urls(&text);
                if cleaned != text {
                    let mut b2 = body.clone();
                    b2["content"] = json!(cleaned);
                    if let Some(a) = anchor.filter(|_| reserved.is_some())
                        && let Some(seq) = shared.reserve_seq(a, limit)
                    {
                        b2["msg_seq"] = json!(seq);
                    }
                    let v = api.authorized_call("POST", path, Some(&b2))?;
                    return Ok(SendReceipt {
                        message_id: nonempty_str(&v, "id").map(str::to_owned),
                        degraded: vec!["URL stripped after 40054010".to_owned()],
                        ..SendReceipt::default()
                    });
                }
            }
            Err(err)
        }
    }
}

fn try_send_once(
    api: &QqApi,
    shared: &QqShared,
    path: &str,
    body: &Value,
    _plain: &str,
) -> Result<SendReceipt, AdapterError> {
    let capability = capability_for_message_body(body);
    let result = match api.authorized_call("POST", path, Some(body)) {
        Ok(v) => Ok(SendReceipt {
            message_id: nonempty_str(&v, "id").map(str::to_owned),
            ..SendReceipt::default()
        }),
        Err(err) => {
            let passive_expired = ["40034005", "304103", "40034128", "40034024", "40034027"]
                .iter()
                .any(|code| err.message.contains(&format!("err_code={code}")));
            if passive_expired && body.get("msg_id").is_some() {
                let mut b = body.clone();
                if let Some(obj) = b.as_object_mut() {
                    obj.remove("msg_id");
                    obj.remove("msg_seq");
                }
                match api.authorized_call("POST", path, Some(&b)) {
                    Ok(v) => Ok(SendReceipt {
                        message_id: nonempty_str(&v, "id").map(str::to_owned),
                        degraded: vec![
                            "passive anchor expired; resent as proactive message".to_owned(),
                        ],
                        ..SendReceipt::default()
                    }),
                    Err(retry_err) => Err(retry_err),
                }
            } else {
                Err(err)
            }
        }
    };
    match &result {
        Ok(_) => {
            if let Some(cap) = capability {
                shared.record_api_ok(cap);
            }
        }
        Err(err) => {
            shared.record_api_error(capability, err);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_segments_parse_mentions_media_and_fallbacks() {
        let segments = parse_rich_segments(
            "看 ![图](img.png) 和 [报告](docs/a.pdf) 以及 [链接](https://example.com) <@U1> <@all>",
        );
        assert_eq!(
            segments,
            vec![
                RichSegment::Text("看 ".to_owned()),
                RichSegment::Image {
                    alt: "图".to_owned(),
                    src: "img.png".to_owned()
                },
                RichSegment::Text(" 和 ".to_owned()),
                RichSegment::File {
                    name: "报告".to_owned(),
                    src: "docs/a.pdf".to_owned()
                },
                RichSegment::Text(" 以及 [链接](https://example.com) <@U1> <@all>".to_owned()),
            ]
        );
        assert_eq!(
            mentions_to_markdown_with("hi <@U1> <@all>", true),
            "hi <qqbot-at-user id=\"U1\" /> <qqbot-at-everyone />"
        );
        assert_eq!(
            mentions_to_markdown_with("hi <@U1> <@all>", false),
            "hi <qqbot-at-user id=\"U1\" /> "
        );
        let names = HashMap::from([("U1".to_owned(), "小明".to_owned())]);
        assert_eq!(
            mentions_to_plain_labels_with("<@U1> <@all>", &names, false),
            "@小明 "
        );
        assert_eq!(
            files_path_for("/v2/groups/G1/messages"),
            "/v2/groups/G1/files"
        );
        assert!(looks_markdown("# 标题"));
        assert!(looks_markdown("**加粗**"));
        assert!(!looks_markdown("普通文本"));
    }

    #[test]
    fn local_media_resolution_enforces_workspace_and_size_limits() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.txt"), b"hello").unwrap();
        let (bytes, name) = resolve_local_media(Some(&ws), "a.txt", 1024).unwrap();
        assert_eq!(bytes, b"hello");
        assert_eq!(name, "a.txt");

        let outside = dir.path().join("secret.txt");
        std::fs::write(&outside, b"secret").unwrap();
        let err = resolve_local_media(Some(&ws), "../secret.txt", 1024).unwrap_err();
        assert!(err.contains("超出"), "{err}");
        let err = resolve_local_media(Some(&ws), "a.txt", 2).unwrap_err();
        assert!(err.contains("过大"), "{err}");
        assert!(resolve_local_media(None, "a.txt", 1024).is_err());
    }

    #[test]
    fn expands_mentions_to_names_and_builds_outbound_mention_variants() {
        let d = json!({
            "mentions": [
                { "member_openid": "M1", "member_nickname": "小明", "username": "小明QQ", "is_you": false },
                { "member_openid": "BOT1", "is_you": true }
            ]
        });
        let names = mention_display_map(&d);
        assert_eq!(names.get("M1").map(String::as_str), Some("小明"));
        assert!(!names.contains_key("BOT1"));

        let expanded = expand_user_mentions("<@BOT1> <@M1> 帮我看下 <@all>", &names);
        assert_eq!(expanded, "<@BOT1> @小明 帮我看下 @全体成员");
        assert_eq!(
            strip_leading_mentions(&expanded),
            "@小明 帮我看下 @全体成员"
        );

        // User mention at the very beginning is NOT stripped away.
        let start_mention = expand_user_mentions("<@M1> 你怎么看", &names);
        assert_eq!(strip_leading_mentions(&start_mention), "@小明 你怎么看");

        let targets =
            extract_mention_targets("问下 <@!M1> 和 <qqbot-at-user id=\"M2\" /> 与 <@M1>、<@all>");
        assert_eq!(targets, vec!["M1".to_owned(), "M2".to_owned()]);
        assert_eq!(
            mentions_to_markdown("hi <@M1> <qqbot-at-user id=\"M2\"/>"),
            "hi <qqbot-at-user id=\"M1\" /> <qqbot-at-user id=\"M2\" />"
        );
        assert_eq!(
            mentions_to_legacy_text("<qqbot-at-user id=\"M2\" /> 好"),
            "<@M2> 好"
        );
        let mut label_names = HashMap::new();
        label_names.insert("M1".to_owned(), "小明".to_owned());
        assert_eq!(
            mentions_to_plain_labels("<@M1> 和 <@UNKNOWN>", &label_names),
            "@小明 和 @成员"
        );
        assert!(extract_mention_targets("没有提及").is_empty());
    }

    #[test]
    fn parse_group_event_preserves_mentioned_user_names() {
        let g = json!({
            "id": "MSG_MENTION_1",
            "group_openid": "GROUP_OPENID_1",
            "content": "<@OTHER_1> 看看这个",
            "message_type": 0,
            "author": { "member_openid": "M1", "member_nickname": "小明", "member_role": "admin" },
            "mentions": [ { "member_openid": "OTHER_1", "member_nickname": "小红", "is_you": false } ]
        });
        let parsed = parse_qq_message_event("qq-main", "GROUP_AT_MESSAGE_CREATE", &g).unwrap();
        assert_eq!(parsed.message.text, "@小红 看看这个");
        assert_eq!(parsed.message.user_name.as_deref(), Some("小明"));
        assert_eq!(parsed.message.sender_role.as_deref(), Some("admin"));
    }

    #[test]
    fn parse_group_event_enriches_ark_quotes_attachments_and_group_info() {
        let g = json!({
            "id": "MSG_RICH_1",
            "group_openid": "GROUP_OPENID_1",
            "content": "",
            "message_type": 3,
            "author": { "member_openid": "M1", "username": "小明", "member_role": "owner" },
            "ark_data": {
                "ark_type": "feed",
                "prompt": "看看卡片",
                "fields": {
                    "title": "周末活动",
                    "desc": "一起去爬山",
                    "jump_url": "https://example.com/event",
                    "address": "北京香山"
                }
            },
            "msg_elements": [{
                "content": "被引用的第一层",
                "msg_elements": [{ "content": "嵌套的第二层" }]
            }],
            "attachments": [
                {
                    "url": "//img.example/a.png", "filename": "a.png",
                    "content_type": "image/png", "width": 800, "height": 600, "size": 2048
                },
                {
                    "url": "//voice.example/v.silk", "content_type": "voice",
                    "asr_refer_text": "明天见", "voice_wav_url": "//voice.example/v.wav"
                }
            ]
        });
        let parsed = parse_qq_message_event("qq-main", "GROUP_AT_MESSAGE_CREATE", &g).unwrap();
        assert_eq!(parsed.message.sender_role.as_deref(), Some("owner"));
        let text = &parsed.message.text;
        assert!(text.contains("[卡片]"));
        assert!(text.contains("类型=feed"));
        assert!(text.contains("标题=周末活动"));
        assert!(text.contains("描述=一起去爬山"));
        assert!(text.contains("链接=https://example.com/event"));
        assert!(text.contains("地址=北京香山"));
        assert!(text.contains("被引用的第一层"));
        assert!(text.contains("嵌套的第二层"));
        assert!(text.contains("(image/png, 800x600, 2048B)"));
        assert!(text.contains("[语音转写] 明天见"));
        assert!(text.contains("[语音 WAV] https://voice.example/v.wav"));
        assert_eq!(parsed.message.attachments.len(), 3);
        assert_eq!(parsed.message.attachments[0].kind, "image");
        assert_eq!(parsed.message.attachments[0].name.as_deref(), Some("a.png"));
        assert_eq!(
            parsed.message.attachments[0].url.as_deref(),
            Some("https://img.example/a.png")
        );
        assert_eq!(
            parsed.message.attachments[0].mime.as_deref(),
            Some("image/png")
        );
        assert_eq!(parsed.message.attachments[1].kind, "audio");
        assert_eq!(parsed.message.attachments[2].kind, "audio");
        assert_eq!(
            parsed.message.attachments[2].mime.as_deref(),
            Some("audio/wav")
        );

        let info = parse_group_info(&json!({
            "group_name": "测试群",
            "group_member_num": 42,
            "owner_openid": "OWNER_1"
        }))
        .unwrap();
        assert_eq!(info.name.as_deref(), Some("测试群"));
        assert_eq!(info.member_count, Some(42));
        assert!(parse_group_info(&json!({})).is_none());
    }

    #[test]
    fn parses_group_at_and_c2c_events_and_filters_noise() {
        let g = json!({
            "id": "MSG_G1",
            "group_openid": "GROUP_OPENID_1",
            "content": " 看看这张风景照 ",
            "message_type": 0,
            "timestamp": "2026-07-21T10:05:00+08:00",
            "author": {
                "id": "M1", "member_openid": "MEMBER_OPENID_1", "member_nickname": "小明", "username": "小明"
            },
            "attachments": [{
                "content_type": "image/jpeg", "filename": "photo.jpg",
                "url": "//multimedia.nt.qq.com.cn/download?appid=1&rkey=abc", "size": 100
            }],
            "message_scene": { "source": "default", "ext": ["msg_idx=IDX_1=="] }
        });
        let parsed = parse_qq_message_event("qq-main", "GROUP_AT_MESSAGE_CREATE", &g).unwrap();
        assert_eq!(parsed.kind, QqChatKind::Group);
        assert_eq!(parsed.message.chat_type, ChatType::Group);
        assert_eq!(parsed.message.chat_id, "GROUP_OPENID_1");
        assert_eq!(parsed.message.user_id, "MEMBER_OPENID_1");
        assert_eq!(parsed.message.user_name.as_deref(), Some("小明"));
        assert!(parsed.message.mentioned_bot);
        assert!(parsed.message.text.contains("看看这张风景照"));
        assert!(
            parsed
                .message
                .text
                .contains("https://multimedia.nt.qq.com.cn/download")
        );
        assert_eq!(parsed.dedup_key, "MSG_G1:IDX_1==");
        assert_eq!(
            parsed.message.target().reply_anchor_message_id.as_deref(),
            Some("MSG_G1")
        );
        assert_eq!(parsed.message.attachments.len(), 1);
        assert_eq!(parsed.message.attachments[0].kind, "image");
        assert_eq!(
            parsed.message.attachments[0].name.as_deref(),
            Some("photo.jpg")
        );
        assert_eq!(
            parsed.message.attachments[0].url.as_deref(),
            Some("https://multimedia.nt.qq.com.cn/download?appid=1&rkey=abc")
        );

        // 引用消息 + 纯引用无正文
        let mut quote = g.clone();
        quote["content"] = json!(" ");
        quote["message_type"] = json!(103);
        quote["msg_elements"] = json!([{"content": "今日学习计划已完成"}]);
        let qp = parse_qq_message_event("qq-main", "GROUP_AT_MESSAGE_CREATE", &quote).unwrap();
        assert!(qp.message.text.contains("今日学习计划已完成"));

        let c = json!({
            "id": "MSG_C1",
            "content": "私聊你好",
            "message_type": 0,
            "author": { "id": "U1", "user_openid": "USER_OPENID_1", "username": "小红" }
        });
        let cp = parse_qq_message_event("qq-main", "C2C_MESSAGE_CREATE", &c).unwrap();
        assert_eq!(cp.kind, QqChatKind::C2c);
        assert_eq!(cp.message.chat_type, ChatType::Dm);
        assert_eq!(cp.message.chat_id, "USER_OPENID_1");
        assert_eq!(cp.message.user_id, "USER_OPENID_1");
        assert_eq!(cp.message.text, "私聊你好");

        // bot 自身消息、戳一戳不处理；全量群消息按 @ 与否区分触发
        let mut bot = c.clone();
        bot["author"]["bot"] = json!(true);
        assert!(parse_qq_message_event("qq-main", "C2C_MESSAGE_CREATE", &bot).is_none());
        let mut nudge = c.clone();
        nudge["message_type"] = json!(104);
        assert!(parse_qq_message_event("qq-main", "C2C_MESSAGE_CREATE", &nudge).is_none());
        let observed = parse_qq_message_event("qq-main", "GROUP_MESSAGE_CREATE", &g).unwrap();
        assert_eq!(observed.kind, QqChatKind::Group);
        assert_eq!(observed.message.chat_id, "GROUP_OPENID_1");
        assert!(!observed.message.mentioned_bot);
        assert!(observed.message.reply_to_message_id.is_none());
        assert!(observed.message.text.contains("看看这张风景照"));

        let mut mentioned = g.clone();
        mentioned["mentions"] = json!([{ "id": "BOT", "is_you": true }]);
        let mentioned =
            parse_qq_message_event("qq-main", "GROUP_MESSAGE_CREATE", &mentioned).unwrap();
        assert!(mentioned.message.mentioned_bot);
        assert_eq!(
            mentioned.message.reply_to_message_id.as_deref(),
            Some("MSG_G1")
        );

        let mut empty_observed = g.clone();
        empty_observed["content"] = json!("");
        empty_observed["attachments"] = json!([]);
        assert!(
            parse_qq_message_event("qq-main", "GROUP_MESSAGE_CREATE", &empty_observed).is_none()
        );

        assert!(parse_qq_message_event("qq-main", "GROUP_AT_MESSAGE_CREATE", &json!({})).is_none());

        // 只 @ 机器人、没有正文的群消息不再丢弃，返回群状态查询
        let only_mention = json!({
            "id": "MSG_G_ONLY_AT", "group_openid": "GROUP_OPENID_1",
            "content": "<@12096838661621140204> ", "message_type": 0,
            "author": {"id": "M1", "member_openid": "MEMBER_OPENID_1", "username": "小明"}
        });
        let mp =
            parse_qq_message_event("qq-main", "GROUP_AT_MESSAGE_CREATE", &only_mention).unwrap();
        assert_eq!(mp.message.text, "/group");

        // 支持 <@...> 和 <@!...> 两种提及前缀剥离
        assert_eq!(strip_leading_mentions("<@123> <@!456>  /group "), "/group");
    }

    #[test]
    fn close_codes_and_url_strip_behave_per_official_rules() {
        let session = Mutex::new(Some(("s1".to_owned(), 42i64)));
        let e4014 = classify_ws_close(4014, "intent no permission", &session);
        assert!(!e4014.retryable);
        assert!(e4014.message.contains("4014") && e4014.message.contains("q.qq.com"));

        let e4914 = classify_ws_close(4914, "only sandbox", &session);
        assert!(!e4914.retryable && e4914.message.contains("沙箱"));

        let e4915 = classify_ws_close(4915, "banned", &session);
        assert!(!e4915.retryable && e4915.message.contains("封禁"));

        let e4006 = classify_ws_close(4006, "invalid session", &session);
        assert!(e4006.retryable);
        assert!(session.lock().unwrap().is_none());

        let e4009 = classify_ws_close(4009, "expired", &session);
        assert!(e4009.retryable);

        assert_eq!(
            strip_urls("看这个 https://example.com/a?b=1 很不错"),
            "看这个 [链接] 很不错"
        );
        assert_eq!(url_segment("group/openid+1"), "group%2Fopenid%2B1");
    }

    #[test]
    fn seq_slots_enforce_limit_and_dedup_window() {
        let shared = QqShared::default();
        assert_eq!(shared.reserve_seq("m1", 4), Some(1));
        assert_eq!(shared.reserve_seq("m1", 4), Some(2));
        assert_eq!(shared.reserve_seq("m1", 4), Some(3));
        assert_eq!(shared.reserve_seq("m1", 4), Some(4));
        assert_eq!(shared.reserve_seq("m1", 4), None);
        assert!(shared.remember_seen("k1"));
        assert!(!shared.remember_seen("k1"));
    }

    #[test]
    fn token_url_is_fixed_to_bots_qq_com_even_in_sandbox() {
        // 沙箱业务地址为 sandbox.api.sgroup.qq.com，但换 token 仍必须走 bots.qq.com（防 404 code=11001 回归）
        let mut cfg = ChannelConfig::new("qq", "qq-sb-token");
        cfg.domain = "sandbox".to_owned();
        let adapter = QqAdapter::new(&cfg);
        assert_eq!(adapter.api.base, "https://sandbox.api.sgroup.qq.com");
        assert_eq!(adapter.api.token_url, DEFAULT_TOKEN_URL);
        assert_eq!(
            adapter.api.token_url,
            "https://bots.qq.com/app/getAppAccessToken"
        );

        // 正式环境同样固定 bots.qq.com
        let prod_cfg = ChannelConfig::new("qq", "qq-prod-token");
        let prod_api = QqAdapter::new(&prod_cfg);
        assert_eq!(prod_api.api.token_url, DEFAULT_TOKEN_URL);

        // 自定义 baseUrl（如本地 mock）默认跟随自定义 base，同时支持显式 token URL 覆盖
        assert_eq!(
            resolve_token_url(Some("http://127.0.0.1:12345"), None),
            "http://127.0.0.1:12345/app/getAppAccessToken"
        );
        assert_eq!(
            resolve_token_url(None, Some("https://proxy.example.com/token")),
            "https://proxy.example.com/token"
        );
        assert_eq!(
            resolve_token_url(
                Some("http://127.0.0.1:12345"),
                Some("https://proxy.example.com/token")
            ),
            "https://proxy.example.com/token"
        );
    }

    #[test]
    fn parses_extra_intent_env_spec() {
        assert_eq!(parse_extra_intents_spec(None), DEFAULT_EXTRA_INTENTS);
        assert_eq!(parse_extra_intents_spec(Some("")), DEFAULT_EXTRA_INTENTS);
        assert_eq!(parse_extra_intents_spec(Some("none")), 0);
        assert_eq!(parse_extra_intents_spec(Some("off")), 0);
        assert_eq!(
            parse_extra_intents_spec(Some("group_member")),
            INTENT_GROUP_MEMBER
        );
        assert_eq!(
            parse_extra_intents_spec(Some("interaction")),
            INTENT_INTERACTION
        );
        assert_eq!(
            parse_extra_intents_spec(Some("group_member, interaction")),
            DEFAULT_EXTRA_INTENTS
        );
        assert_eq!(parse_extra_intents_spec(Some("24")), INTENT_GROUP_MEMBER);
        assert_eq!(parse_extra_intents_spec(Some("26")), INTENT_INTERACTION);
        // 未知配置项回退默认；与合法项混用时只保留合法项
        assert_eq!(
            parse_extra_intents_spec(Some("bogus")),
            DEFAULT_EXTRA_INTENTS
        );
        assert_eq!(
            parse_extra_intents_spec(Some("bogus,interaction")),
            INTENT_INTERACTION
        );
    }

    #[test]
    fn intent_negotiation_downgrades_on_4014_without_breaking_base() {
        // 组合订阅直接成功
        let mut neg = IntentNegotiation::new(DEFAULT_EXTRA_INTENTS);
        assert_eq!(neg.request_intents(), BASE_INTENT | DEFAULT_EXTRA_INTENTS);
        neg.on_ready();
        assert!(neg.warning().is_none());

        // 组合被拒 -> 探测 bit24 成功 -> 判定 bit26 未开通
        let mut neg = IntentNegotiation::new(DEFAULT_EXTRA_INTENTS);
        assert!(neg.on_rejected(DEFAULT_EXTRA_INTENTS));
        assert_eq!(neg.active, INTENT_GROUP_MEMBER);
        assert_eq!(neg.request_intents(), BASE_INTENT | INTENT_GROUP_MEMBER);
        neg.on_ready();
        assert_eq!(neg.active, INTENT_GROUP_MEMBER);
        assert_eq!(neg.denied, INTENT_INTERACTION);
        let w = neg.warning().expect("warning when interaction denied");
        assert!(w.contains("1<<26") && w.contains("q.qq.com"));
        assert!(!w.contains("GROUP_MEMBER_EVENT"));

        // 组合被拒 -> 探测 bit24 也被拒 -> 探测 bit26 成功
        let mut neg = IntentNegotiation::new(DEFAULT_EXTRA_INTENTS);
        assert!(neg.on_rejected(DEFAULT_EXTRA_INTENTS));
        assert!(neg.on_rejected(INTENT_GROUP_MEMBER));
        assert_eq!(neg.active, INTENT_INTERACTION);
        neg.on_ready();
        assert_eq!(neg.denied, INTENT_GROUP_MEMBER);
        assert_eq!(neg.request_intents(), BASE_INTENT | INTENT_INTERACTION);

        // 两者都被拒 -> 回退基础 1<<25
        let mut neg = IntentNegotiation::new(DEFAULT_EXTRA_INTENTS);
        assert!(neg.on_rejected(DEFAULT_EXTRA_INTENTS));
        assert!(neg.on_rejected(INTENT_GROUP_MEMBER));
        assert!(neg.on_rejected(INTENT_INTERACTION));
        assert_eq!(neg.active, 0);
        assert!(!neg.probing);
        assert_eq!(neg.request_intents(), BASE_INTENT);
        neg.on_ready();
        let w = neg.warning().unwrap();
        assert!(w.contains("GROUP_MEMBER_EVENT") && w.contains("INTERACTION"));

        // 基础 intent 本身被拒 -> 返回 false 交由致命错误处理
        let mut neg = IntentNegotiation::new(0);
        assert!(!neg.on_rejected(0));
    }

    #[test]
    fn parses_interaction_events_for_buttons_menus_and_feedback() {
        let group_btn = json!({
            "id": "INTERACTION_CREATE:IID_1",
            "type": 11,
            "scene": "group",
            "chat_type": 1,
            "group_openid": "GROUP_OPENID_1",
            "group_member_openid": "MEMBER_1",
            "data": {
                "type": 11,
                "resolved": {
                    "button_data": "approve_task",
                    "button_id": "btn_ok",
                    "message_id": "MSG_G1"
                }
            }
        });
        let p = parse_qq_interaction_event("qq-main", &group_btn).unwrap();
        assert_eq!(p.id, "IID_1");
        assert_eq!(p.interaction_type, 11);
        assert_eq!(p.scene, "group");
        assert!(p.needs_ack);
        let msg = p.message.unwrap();
        assert_eq!(msg.kind, QqChatKind::Group);
        assert_eq!(msg.message.chat_id, "GROUP_OPENID_1");
        assert_eq!(msg.message.chat_type, ChatType::Group);
        assert_eq!(msg.message.user_id, "MEMBER_1");
        assert_eq!(msg.message.message_id, "IID_1");
        assert_eq!(msg.message.reply_to_message_id.as_deref(), Some("IID_1"));
        assert!(msg.message.mentioned_bot);
        assert!(msg.message.text.contains("[按钮回调]"));
        assert!(msg.message.text.contains("approve_task"));
        assert!(msg.message.text.contains("button_id=btn_ok"));
        assert_eq!(msg.dedup_key, "interaction:IID_1");

        let c2c_menu = json!({
            "id": "IID_2",
            "type": 12,
            "scene": "c2c",
            "chat_type": 2,
            "user_openid": "USER_OPENID_1",
            "resolved": { "feature_id": "FEATURE_9" }
        });
        let p = parse_qq_interaction_event("qq-main", &c2c_menu).unwrap();
        assert!(p.needs_ack);
        let msg = p.message.unwrap();
        assert_eq!(msg.kind, QqChatKind::C2c);
        assert_eq!(msg.message.chat_id, "USER_OPENID_1");
        assert_eq!(msg.message.chat_type, ChatType::Dm);
        assert_eq!(msg.message.text, "[快捷菜单] FEATURE_9");

        let feedback = json!({
            "id": "IID_3",
            "type": 13,
            "scene": "c2c",
            "user_openid": "USER_OPENID_1",
            "data": { "resolved": { "feedback_opt": "LIKE", "checked": 1 } }
        });
        let p = parse_qq_interaction_event("qq-main", &feedback).unwrap();
        assert_eq!(p.interaction_type, 13);
        assert!(!p.needs_ack);
        assert!(p.message.is_none());
        assert_eq!(p.resolved["feedback_opt"], json!("LIKE"));

        assert!(parse_qq_interaction_event("qq-main", &json!({"type": 11})).is_none());
    }

    #[test]
    fn command_panel_payload_lists_blora_im_commands_within_qq_limits() {
        let c2c = qq_command_panel_payload("c2c");
        assert_eq!(c2c["scope"], "c2c");
        assert_eq!(c2c["target_type"], "all");
        assert_eq!(c2c["panel"]["remark"], QQ_COMMAND_PANEL_REMARK);
        let c2c_items = c2c["panel"]["items"].as_array().unwrap();
        let c2c_names: Vec<&str> = c2c_items
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect();
        for expected in ["/help", "/status", "/stop", "/new", "/approve", "/deny"] {
            assert!(
                c2c_names.contains(&expected),
                "missing {expected}: {c2c_names:?}"
            );
        }
        assert!(!c2c_names.contains(&"/group"));

        let group = qq_command_panel_payload("group");
        let group_items = group["panel"]["items"].as_array().unwrap();
        let group_names: Vec<&str> = group_items
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect();
        assert!(group_names.contains(&"/help"));
        assert!(group_names.contains(&"/group"));

        for scope in ["c2c", "group"] {
            let panel = qq_command_panel(scope);
            let items = panel["items"].as_array().unwrap();
            assert!(items.len() <= 20);
            for item in items {
                assert_eq!(item["type"], "command");
                assert_eq!(item["only_admin"], false);
                let name = item["name"].as_str().unwrap();
                let desc = item["desc"].as_str().unwrap();
                assert!(name.starts_with('/'), "{name}");
                assert!(name.chars().count() <= 14, "{name}");
                assert!(desc.chars().count() <= 30, "{desc}");
            }
        }
    }

    #[test]
    fn finds_only_the_global_blora_command_panel() {
        let list = json!({
            "records": [
                {
                    "panel_id": "p_specific",
                    "target_type": "specific",
                    "panel": { "remark": QQ_COMMAND_PANEL_REMARK }
                },
                {
                    "panel_id": "p_other",
                    "target_type": "all",
                    "panel": { "remark": "another-panel" }
                },
                {
                    "panel_id": "p_blora",
                    "target_type": "all",
                    "panel": { "remark": QQ_COMMAND_PANEL_REMARK }
                }
            ]
        });
        assert_eq!(find_blora_command_panel(&list).as_deref(), Some("p_blora"));
        assert!(find_blora_command_panel(&json!({})).is_none());
    }

    #[test]
    fn sync_command_panels_creates_and_updates_global_panels() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let calls_for_server = Arc::clone(&calls);
        let server = std::thread::spawn(move || {
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, content_len) = loop {
                    let n = stream.read(&mut chunk).unwrap();
                    if n == 0 {
                        break (buf.len(), 0);
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]);
                        let len = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + len {
                            break (pos, len);
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let first = head.lines().next().unwrap_or("").to_string();
                let body = String::from_utf8_lossy(
                    &buf[head_end + 4..(head_end + 4 + content_len).min(buf.len())],
                )
                .to_string();
                calls_for_server.lock().unwrap().push((first.clone(), body));
                let response = if first.starts_with("POST /app/getAppAccessToken") {
                    json!({"access_token": "tok", "expires_in": 7200})
                } else if first.starts_with("GET /v2/panels?scope=c2c") {
                    json!({"records": [], "next_cursor": "", "is_end": true})
                } else if first.starts_with("POST /v2/panels") {
                    json!({"panel_id": "p_c2c_new"})
                } else if first.starts_with("GET /v2/panels?scope=group") {
                    json!({
                        "records": [{
                            "panel_id": "p_group",
                            "target_type": "all",
                            "panel": { "remark": QQ_COMMAND_PANEL_REMARK }
                        }],
                        "next_cursor": "",
                        "is_end": true
                    })
                } else if first.starts_with("PUT /v2/panels/p_group") {
                    json!({"version": 2})
                } else {
                    json!({"err_code": 400, "message": format!("unexpected {first}")})
                };
                let text = response.to_string();
                let status = if text.contains("unexpected") {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let api = QqApi::new(
            &format!("http://{addr}"),
            format!("http://{addr}/app/getAppAccessToken"),
            true,
            "app",
            "secret",
        );
        let shared = QqShared::default();
        sync_command_panels(&api, &shared);
        server.join().unwrap();
        assert!(shared.commands_synced.load(Ordering::Relaxed));
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 5, "{calls:?}");
        assert!(calls.iter().any(|(first, body)| {
            first.starts_with("POST /v2/panels")
                && body.contains("\"scope\":\"c2c\"")
                && body.contains("/help")
                && !body.contains("/group")
        }));
        assert!(calls.iter().any(|(first, body)| {
            first.starts_with("PUT /v2/panels/p_group")
                && body.contains("/group")
                && body.contains(QQ_COMMAND_PANEL_REMARK)
        }));
    }

    #[test]
    fn permission_tracker_maps_intents_errors_and_group_state() {
        let shared = QqShared {
            intents: Mutex::new(IntentNegotiation::new(DEFAULT_EXTRA_INTENTS)),
            ..QqShared::default()
        };
        shared.set_base_permission(ChannelPermissionStatus::Available, "READY");
        {
            let mut neg = shared.intents.lock().unwrap();
            neg.on_rejected(INTENT_GROUP_MEMBER | INTENT_INTERACTION);
            neg.on_rejected(INTENT_GROUP_MEMBER);
            neg.on_ready();
        }
        shared.publish_permissions();

        let panel_err = AdapterError {
            message: "QQ 接口 /v2/panels 返回错误 (HTTP 200, err_code=11253): 无权限".to_owned(),
            retryable: false,
            session_expired: false,
        };
        shared.record_api_error(Some(PERM_PANELS), &panel_err);
        let proactive_err = AdapterError {
            message: "QQ 接口 /v2/groups/G1/messages 返回错误 (HTTP 200, err_code=40034105): 主动消息开关未开"
                .to_owned(),
            retryable: false,
            session_expired: false,
        };
        shared.record_api_error(None, &proactive_err);
        shared.update_group_permissions("G1", |group| {
            group.recv_msg_setting = Some("only_mention".to_owned());
            group.allow_proactive_msg = Some(false);
            group.member_role = Some("admin".to_owned());
            group.admin_permissions = vec![("remove_member".to_owned(), true)];
            group.admin_permissions_known = true;
        });

        let tracker = shared.permissions.lock().unwrap();
        let neg = shared.intents.lock().unwrap();
        let snapshot = tracker.snapshot(&neg);
        let by_id = |id: &str| snapshot.iter().find(|p| p.id == id).unwrap().clone();
        assert_eq!(
            by_id(PERM_GROUP_BASE).status,
            ChannelPermissionStatus::Available
        );
        assert_eq!(
            by_id(PERM_GROUP_MEMBER).status,
            ChannelPermissionStatus::Unavailable
        );
        assert_eq!(
            by_id(PERM_INTERACTION).status,
            ChannelPermissionStatus::Available
        );
        assert_eq!(
            by_id(PERM_GROUP_FULL_MESSAGES).status,
            ChannelPermissionStatus::Unavailable
        );
        assert_eq!(
            by_id(PERM_JOIN_REQUEST_APPROVAL).status,
            ChannelPermissionStatus::Available
        );
        assert_eq!(
            by_id(PERM_GROUP_ADMIN).status,
            ChannelPermissionStatus::Available
        );
        assert_eq!(
            by_id(PERM_PANELS).status,
            ChannelPermissionStatus::Unavailable
        );
        assert_eq!(
            by_id(PERM_PROACTIVE).status,
            ChannelPermissionStatus::Unavailable
        );

        let groups = tracker.group_snapshot();
        let g1 = &groups["G1"];
        assert!(
            g1.iter()
                .any(|p| p.label == "移除群成员" && p.status == ChannelPermissionStatus::Available)
        );
        assert!(
            g1.iter()
                .any(|p| p.label == "撤回他人消息"
                    && p.status == ChannelPermissionStatus::Unavailable)
        );
    }

    #[test]
    fn parse_group_bot_state_reads_fields() {
        let state = parse_group_bot_state(&json!({
            "recv_msg_setting": "all",
            "allow_proactive_msg": true,
            "member_role": "owner",
            "admin_permissions": [
                {"permission": "at_all_members", "group_authorized": true}
            ]
        }));
        assert_eq!(state.recv_msg_setting.as_deref(), Some("all"));
        assert_eq!(state.allow_proactive_msg, Some(true));
        assert_eq!(state.member_role.as_deref(), Some("owner"));
        assert!(state.admin_permissions_known);
        assert_eq!(
            state.admin_permissions[0],
            ("at_all_members".to_owned(), true)
        );
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Pure helpers for group-chat timeline blocks embedded in IM prompts.

/// Opening tag for the formatted group timeline block.
pub const GROUP_TIMELINE_OPEN: &str = "<group-timeline>";
/// Closing tag for the formatted group timeline block.
pub const GROUP_TIMELINE_CLOSE: &str = "</group-timeline>";

/// Remove one or more `<group-timeline>...</group-timeline>` blocks from text.
pub fn strip_group_timeline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(GROUP_TIMELINE_OPEN) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + GROUP_TIMELINE_OPEN.len()..];
        if let Some(end) = after_open.find(GROUP_TIMELINE_CLOSE) {
            rest = &after_open[end + GROUP_TIMELINE_CLOSE.len()..];
        } else {
            rest = after_open;
            break;
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Whether the assistant reply is the silent marker (`[SILENT]`) and should not be sent.
pub fn is_silent_marker(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.eq_ignore_ascii_case("[SILENT]") || trimmed == "【SILENT】"
}

/// One group message parsed from a `<group-timeline>` block (or loaded from the
/// persisted group timeline store for display purposes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupTimelineEntry {
    pub sender_name: String,
    pub sender_id: String,
    pub is_bot: bool,
    pub content: String,
    pub message_id: Option<String>,
    pub timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

/// Extract all `<group-timeline>` blocks from `text`, returning the parsed
/// entries in order. Used by UI renderers to show group messages instead of a
/// stripped opaque prompt.
#[must_use]
pub fn parse_group_timelines(text: &str) -> Vec<GroupTimelineEntry> {
    let mut entries = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(GROUP_TIMELINE_OPEN) {
        let after_open = &rest[start + GROUP_TIMELINE_OPEN.len()..];
        let Some(end) = after_open.find(GROUP_TIMELINE_CLOSE) else {
            break;
        };
        for line in after_open[..end].lines() {
            if let Some(entry) = parse_timeline_line(line.trim()) {
                entries.push(entry);
            }
        }
        rest = &after_open[end + GROUP_TIMELINE_CLOSE.len()..];
    }
    entries
}

fn parse_timeline_line(line: &str) -> Option<GroupTimelineEntry> {
    // Format from dispatcher: `[YYYY-MM-DD HH:MM:SS] Name (openid: id[, role: r]): body [message_id: mid]`
    let rest = line.strip_prefix('[')?;
    let (time_str, rest) = rest.split_once(']')?;
    let rest = rest.trim_start();
    let (name, after_openid) = rest.split_once("(openid: ")?;
    let (meta_part, after_paren) = after_openid.split_once(')')?;
    let sender_id = meta_part
        .split(',')
        .next()
        .unwrap_or(meta_part)
        .trim()
        .to_owned();
    let body = after_paren
        .strip_prefix(':')
        .unwrap_or(after_paren)
        .trim_start();
    // message_id is the trailing tag; other optional tags come before it.
    let mut content = body;
    let mut message_id = None;
    if let Some(idx) = body.rfind(" [message_id: ") {
        if body[idx + " [message_id: ".len()..].ends_with(']') {
            message_id = Some(
                body[idx + " [message_id: ".len()..body.len() - 1]
                    .trim()
                    .to_owned(),
            );
            content = &body[..idx];
        }
    }
    for marker in [" [mentioned_bot]", " [reply_to: ", " [attachments: "] {
        if let Some(idx) = content.rfind(marker) {
            let suffix = &content[idx..];
            if marker != " [mentioned_bot]" || suffix == " [mentioned_bot]" {
                content = &content[..idx];
            }
        }
    }
    let timestamp = chrono::DateTime::parse_from_str(
        &format!("{} +0000", time_str.trim()),
        "%Y-%m-%d %H:%M:%S %z",
    )
    .map(|dt| dt.with_timezone(&chrono::Utc))
    .ok();
    let name = name.trim().to_owned();
    let is_bot = name == "Blora" || sender_id == "bot";
    Some(GroupTimelineEntry {
        sender_name: if name.is_empty() {
            sender_id.clone()
        } else {
            name
        },
        sender_id,
        is_bot,
        content: content.trim().to_owned(),
        message_id,
        timestamp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_timeline_blocks_and_detects_silent_marker() {
        let text = "<group-timeline>\n[10:00] 小明: hi\n</group-timeline>\n\n实际回复";
        assert_eq!(strip_group_timeline(text), "实际回复");
        assert_eq!(strip_group_timeline("没有时间线"), "没有时间线");
        assert!(is_silent_marker(" [silent] "));
        assert!(!is_silent_marker("[SILENT] 继续"));
    }

    #[test]
    fn parses_timeline_entries_from_dispatcher_format() {
        let text = "<group-timeline>\n\
            [2027-01-01 14:49:03] 不愧是 (openid: 3104996718, role: member): @1279943882 介绍一下自己 [mentioned_bot] [message_id: -1]\n\
            [2027-01-01 14:49:13] Blora (openid: bot, role: bot): 大家好 [message_id: bot-1]\n\
            </group-timeline>\n\n<im-meta>{\"name\":\"群聊主动唤醒\",\"id\":\"system\"}</im-meta>\n请判断";
        let entries = parse_group_timelines(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].sender_name, "不愧是");
        assert_eq!(entries[0].sender_id, "3104996718");
        assert_eq!(entries[0].content, "@1279943882 介绍一下自己");
        assert_eq!(entries[0].message_id.as_deref(), Some("-1"));
        assert!(entries[0].timestamp.is_some());
        assert!(!entries[0].is_bot);
        assert!(entries[1].is_bot);
        assert_eq!(entries[1].content, "大家好");
    }
}

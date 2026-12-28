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
}

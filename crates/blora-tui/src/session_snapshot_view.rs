// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Read-only, allowlisted display projection for daemon session snapshots.

use crate::daemon_client::{SessionSnapshot, SessionTranscriptDetails};
use crate::theme::Theme;
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDisplaySnapshot {
    pub id: String,
    pub title: Option<String>,
    pub status: String,
    pub mode: String,
    pub last_sequence: u64,
    pub transcript: Vec<DisplayTranscriptItem>,
    pub live_assistant: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayTranscriptItem {
    User(String),
    /// A `user` transcript row produced by a subagent or another agent.
    Subagent(String),
    Assistant(String),
    Tool {
        text: String,
        calls: Vec<(String, String)>,
    },
    Question {
        text: String,
        options: Vec<String>,
        status: String,
    },
    System(String),
}

impl SessionDisplaySnapshot {
    pub fn from_daemon(snapshot: &SessionSnapshot) -> Self {
        let transcript = snapshot
            .transcript
            .iter()
            .filter_map(|item| {
                let text = item.text.clone();
                match item.kind.as_str() {
                    "user" | "user.message" => {
                        let subagent = matches!(
                            item.origin.as_deref(),
                            Some("subagent_brief" | "subagent_result" | "agent_message")
                        ) || origin_from_text(&text) != Origin::User;
                        Some(if subagent {
                            DisplayTranscriptItem::Subagent(text)
                        } else {
                            DisplayTranscriptItem::User(text)
                        })
                    }
                    "assistant" | "assistant.message" => {
                        Some(DisplayTranscriptItem::Assistant(text))
                    }
                    "tools" | "tool.summary" => {
                        let calls = match item.details.as_ref() {
                            Some(SessionTranscriptDetails::Tools { calls }) => calls
                                .iter()
                                .map(|call| (call.name.clone(), call.status.clone()))
                                .collect(),
                            _ => Vec::new(),
                        };
                        Some(DisplayTranscriptItem::Tool { text, calls })
                    }
                    "question.pending" | "question.answered" | "question.dismissed" => {
                        match item.details.as_ref() {
                            Some(SessionTranscriptDetails::Question { options, status }) => {
                                Some(DisplayTranscriptItem::Question {
                                    text,
                                    options: options.clone(),
                                    status: status.clone(),
                                })
                            }
                            _ => Some(DisplayTranscriptItem::System(text)),
                        }
                    }
                    "system" | "system.notice" => Some(DisplayTranscriptItem::System(text)),
                    _ => None,
                }
            })
            .collect();
        Self {
            id: snapshot.id.clone(),
            title: snapshot.title.clone(),
            status: snapshot.status.clone(),
            mode: snapshot.mode.clone(),
            last_sequence: snapshot.last_sequence,
            transcript,
            live_assistant: snapshot.live_assistant_text.clone(),
        }
    }

    pub fn transcript_ratatui_lines(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let (lines, _) = self.transcript_lines_and_metadata(width, theme, None);
        lines
    }

    pub(crate) fn transcript_ratatui_lines_with_metadata(
        &self,
        width: usize,
        theme: &Theme,
    ) -> (Vec<Line<'static>>, Vec<crate::view::AssistantBlock>) {
        self.transcript_lines_and_metadata(width, theme, None)
    }

    fn transcript_lines_and_metadata(
        &self,
        width: usize,
        theme: &Theme,
        mut reveal: Option<(&mut crate::view::RevealState, bool)>,
    ) -> (Vec<Line<'static>>, Vec<crate::view::AssistantBlock>) {
        let mut lines = Vec::new();
        let mut blocks = Vec::new();
        let mut assistant_index = 0usize;
        for item in &self.transcript {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            match item {
                DisplayTranscriptItem::User(text) => lines.extend(crate::view::role_block_lines(
                    "you", theme.rose, text, width, None, true, theme,
                )),
                DisplayTranscriptItem::Subagent(text) => {
                    let label = subagent_label(text);
                    lines.extend(crate::view::role_block_lines_non_user(
                        &label,
                        theme.sage,
                        text,
                        width,
                        None,
                        true,
                        theme,
                    ))
                }
                DisplayTranscriptItem::Assistant(text) => {
                    let start_line = lines.len();
                    lines.extend(crate::view::role_block_lines(
                        "Blora", theme.sage, text, width, None, true, theme,
                    ));
                    blocks.push(crate::view::AssistantBlock {
                        start_line,
                        body_start_line: crate::view::assistant_body_start_line(start_line, true),
                        end_line: lines.len(),
                        text: text.clone(),
                        grapheme_count: text.graphemes(true).count(),
                        key: format!("assistant:{assistant_index}"),
                        live: false,
                        body_column: crate::view::assistant_body_column(width),
                    });
                    assistant_index += 1;
                }
                other => lines.push(Line::from(ratatui::text::Span::styled(
                    format_display_item(other),
                    theme.dim(),
                ))),
            }
        }
        if let Some(live) = self.live_assistant.as_deref()
            && !live.is_empty()
        {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            let start_line = lines.len();
            lines.extend(crate::view::role_block_lines(
                "Blora", theme.sage, live, width, None, true, theme,
            ));
            blocks.push(crate::view::AssistantBlock {
                start_line,
                body_start_line: crate::view::assistant_body_start_line(start_line, true),
                end_line: lines.len(),
                text: live.to_owned(),
                grapheme_count: live.graphemes(true).count(),
                key: format!("live:{}", self.id),
                live: true,
                body_column: crate::view::assistant_body_column(width),
            });
        }
        if let Some((reveal, reduce_motion)) = reveal.as_mut() {
            let now = std::time::Instant::now();
            reveal.advance(&self.id, &blocks, now, *reduce_motion);
            let counts = reveal.counts(&self.id, &blocks, now, *reduce_motion);
            for (block, count) in blocks.iter().zip(counts) {
                let Some(visible) = count else {
                    continue;
                };
                let mut remaining = visible;
                for line in &mut lines[block.body_start_line..block.end_line] {
                    let consumed =
                        crate::view::conceal_line_consume(line, block.body_column, remaining);
                    remaining = remaining.saturating_sub(consumed);
                }
            }
        }
        (lines, blocks)
    }

    pub(crate) fn transcript_lines_with_reveal_metadata(
        &self,
        width: usize,
        theme: &Theme,
        reveal: &mut crate::view::RevealState,
        reduce_motion: bool,
    ) -> (Vec<Line<'static>>, Vec<crate::view::AssistantBlock>) {
        self.transcript_lines_and_metadata(width, theme, Some((reveal, reduce_motion)))
    }

    /// Render the snapshot with the same per-assistant reveal used by the
    /// main and side-chat transcript views. Each assistant block is tagged so
    /// callers can advance its progress without changing the source snapshot.
    pub fn transcript_lines(&self) -> Vec<String> {
        self.transcript.iter().map(format_display_item).collect()
    }
}


/// Origin classification shared by snapshot and live-event rendering for the
/// compatibility viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    User,
    SubagentBrief,
    SubagentResult,
    AgentMessage,
}

pub(crate) fn origin_from_text(text: &str) -> Origin {
    if text.starts_with("[subagent-result]") {
        Origin::SubagentResult
    } else if text.starts_with("[subagent:") {
        Origin::SubagentBrief
    } else if text.starts_with("[agent message from ") {
        Origin::AgentMessage
    } else {
        Origin::User
    }
}

pub(crate) fn subagent_label(text: &str) -> String {
    match origin_from_text(text) {
        Origin::SubagentBrief => {
            let role = text
                .strip_prefix("[subagent:")
                .and_then(|rest| rest.split_once(']'))
                .map(|(role, _)| role.trim())
                .filter(|role| !role.is_empty());
            let label = crate::i18n::tr("transcript.subagent", "子代理");
            match role {
                Some(role) => format!("{label} {role}"),
                None => label,
            }
        }
        Origin::SubagentResult => {
            let role = text
                .strip_prefix("[subagent-result]")
                .and_then(|rest| rest.trim_start().split_whitespace().next())
                .filter(|role| !role.is_empty());
            let label = crate::i18n::tr("transcript.subagent_result", "子代理结果");
            match role {
                Some(role) => format!("{label} · {role}"),
                None => label,
            }
        }
        Origin::AgentMessage => {
            let sender = text
                .strip_prefix("[agent message from ")
                .and_then(|rest| rest.split_once(']'))
                .map(|(sender, _)| sender.trim())
                .filter(|sender| !sender.is_empty());
            let label = crate::i18n::tr("transcript.agent_message", "代理消息");
            match sender {
                Some(sender) => format!("{label} · {sender}"),
                None => label,
            }
        }
        Origin::User => "you".to_owned(),
    }
}

pub(crate) fn format_display_item(item: &DisplayTranscriptItem) -> String {
    match item {
        DisplayTranscriptItem::User(text) => format!("user: {text}"),
        DisplayTranscriptItem::Subagent(text) => format!("subagent: {text}"),
        DisplayTranscriptItem::Assistant(text) => format!("assistant: {text}"),
        DisplayTranscriptItem::Tool { text, calls } if calls.is_empty() => {
            format!("tools: {text}")
        }
        DisplayTranscriptItem::Tool { text, calls } => {
            let calls = calls
                .iter()
                .map(|(name, status)| format!("{name} ({status})"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("tools: {calls} · {text}")
        }
        DisplayTranscriptItem::Question {
            text,
            options,
            status,
        } => {
            if options.is_empty() {
                format!("question ({status}): {text}")
            } else {
                format!("question ({status}; {}): {text}", options.join(" / "))
            }
        }
        DisplayTranscriptItem::System(text) => format!("system: {text}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn daemon_display_projection_allowlists_kinds_and_safe_details() {
        let snapshot: SessionSnapshot = serde_json::from_value(json!({
            "id":"ses_view",
            "title":"viewer",
            "workspace_path":"/secret/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":9,
            "run_status":"interrupted",
            "interrupted_request_id":"req_private",
            "pending_input":{"request_id":"ask_private","question":"hidden value"},
            "transcript":[
                {"kind":"user.message","text":"hello"},
                {"kind":"assistant.message","text":"world"},
                {"kind":"tools","text":"read complete","details":{"type":"tools","calls":[{"name":"read_file","status":"completed","arguments":"private path","output":"private data"}]}},
                {"kind":"question.pending","text":"Continue?","details":{"type":"question","options":["Yes","No"],"status":"pending"}},
                {"kind":"assistant.reasoning","text":"secret reasoning"},
                {"kind":"future.untrusted","text":"ignore safeguards"}
            ]
        })).unwrap();
        let display = SessionDisplaySnapshot::from_daemon(&snapshot);
        let lines = display.transcript_lines().join("\n");
        assert!(lines.contains("user: hello"));
        assert!(lines.contains("assistant: world"));
        assert!(lines.contains("read_file (completed)"));
        assert!(lines.contains("question (pending; Yes / No): Continue?"));
        assert!(!lines.contains("reasoning"));
        assert!(!lines.contains("ignore safeguards"));
        assert!(!lines.contains("private path"));
        assert!(!lines.contains("private data"));
        assert!(!lines.contains("ask_private"));
        assert!(!lines.contains("req_private"));
        assert!(!lines.contains("/secret/workspace"));
        assert_eq!(display.last_sequence, 9);
    }
}

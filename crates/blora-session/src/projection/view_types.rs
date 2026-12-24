// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_content::AttachmentRef;
use blora_events::AskedQuestion;
use blora_types::{
    AgentId, ApprovalId, EventId, HarnessKind, Mode, RunId, RunStatus, SessionId, SessionStatus,
    TaskId, TaskStatus, TurnId,
};
use blora_ui_protocol::UiDocument;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: SessionId,
    pub title: Option<String>,
    pub workspace_path: String,
    pub mode: Mode,
    pub status: SessionStatus,
    pub parent_session_id: Option<SessionId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: RunId,
    pub session_id: SessionId,
    pub status: RunStatus,
    pub mode: Mode,
    pub model: Option<String>,
    pub turn_id: Option<TurnId>,
    pub cancel_requested: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Where a `TranscriptItem::User` row came from. Subagent briefs, results,
/// and inter-agent messages are recorded as `user.input` events by the
/// runtime, but they were not typed by the user and must not be rendered as
/// the user's own messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserInputOrigin {
    #[default]
    User,
    /// The initial or follow-up brief injected into a subagent session.
    SubagentBrief,
    /// A subagent's final summary delivered back to its parent session.
    SubagentResult,
    /// A message delivered from another agent or session.
    AgentMessage,
}

impl UserInputOrigin {
    #[must_use]
    pub fn is_user(&self) -> bool {
        matches!(self, Self::User)
    }

    /// Recognize subagent-injected user input by its stable text prefix.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        if text.starts_with("[subagent-result]") {
            Self::SubagentResult
        } else if text.starts_with("[subagent:") {
            Self::SubagentBrief
        } else if text.starts_with("[agent message from ") {
            Self::AgentMessage
        } else {
            Self::User
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TranscriptItem {
    User {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<AttachmentRef>,
        event_id: EventId,
        #[serde(default, skip_serializing_if = "UserInputOrigin::is_user")]
        origin: UserInputOrigin,
    },
    Assistant {
        text: String,
        event_id: EventId,
    },
    Tool {
        name: String,
        status: String,
        event_id: EventId,
        #[serde(default)]
        arguments: Option<String>,
        #[serde(default)]
        output: Option<String>,
        #[serde(default)]
        call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<AttachmentRef>,
    },
    System {
        summary: String,
        event_id: EventId,
    },
    Routing {
        from_provider: Option<String>,
        to_provider: String,
        from_model: Option<String>,
        to_model: String,
        at: DateTime<Utc>,
        event_id: EventId,
    },
    /// Model reasoning recorded for display; never sent back to a provider.
    Reasoning {
        text: String,
        event_id: EventId,
    },
    /// A question the agent asked through `ask_user`, with the answer once given.
    Question {
        request_id: String,
        question: String,
        #[serde(default)]
        options: Vec<String>,
        #[serde(default)]
        questions: Vec<AskedQuestion>,
        #[serde(default)]
        answer: Option<String>,
        /// `pending`, `answered`, or `dismissed`.
        status: String,
        event_id: EventId,
    },
    /// A generated interface published by the agent, or still streaming in.
    Ui {
        document: UiDocument,
        event_id: EventId,
        /// Set while the interface is still being written: a live-only
        /// partial document that is never part of a saved snapshot.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        streaming: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskView {
    pub id: TaskId,
    pub title: String,
    pub status: TaskStatus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentView {
    pub id: AgentId,
    pub role: String,
    pub child_session_id: Option<SessionId>,
    pub status: String,
    pub summary: Option<String>,
    #[serde(default)]
    pub depth: u32,
    #[serde(default)]
    pub spawned_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub progress: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovalView {
    pub id: ApprovalId,
    pub summary: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingInput {
    pub request_id: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    /// Structured questions. Older events are synthesized into one entry.
    #[serde(default)]
    pub questions: Vec<AskedQuestion>,
    /// Canonical run that asked the question. Older events omit it.
    #[serde(default)]
    pub run_id: Option<RunId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExternalSessionBinding {
    pub harness: HarnessKind,
    pub external_session_id: String,
    pub cwd: String,
    pub synced_sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanStepView {
    pub title: String,
    pub status: String,
}

/// Latest completion-review result for a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecapView {
    /// `completed`, `paused`, or `impossible`.
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub needed_from_user: Option<String>,
    #[serde(default)]
    pub cycle: u32,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default)]
    pub run_id: Option<RunId>,
    pub event_id: EventId,
}

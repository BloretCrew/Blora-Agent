// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Pure sidebar grouping logic: buckets, ordering, and display metadata.
//!
//! This module deliberately has no ratatui dependency. It answers "which
//! sessions belong in which sidebar bucket, in what order" given raw summaries
//! plus a small view context, so both the desktop sidebar and the mobile drawer
//! (which share one renderer) consume the same decisions.

use blora_storage::SessionSummary;
use blora_types::SessionStatus;
use std::path::Path;

/// A sidebar bucket. Buckets are mutually exclusive per session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionBucket {
    /// Pinned sessions that are otherwise ordinary recent sessions.
    Pinned,
    /// Sessions that need the user: waiting, interrupted, or running.
    Attention,
    /// Ordinary active, top-level sessions.
    Recent,
    /// Subagent child sessions.
    Child,
    /// Archived sessions.
    Archived,
}

impl SessionBucket {
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Attention => "attention",
            Self::Recent => "recent",
            Self::Child => "child",
            Self::Archived => "archived",
        }
    }
}

/// A session needing the user, with a severity ordering for display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AttentionKind {
    WaitingApproval,
    WaitingInput,
    Interrupted,
    Running,
    Other,
}

impl AttentionKind {
    pub fn from_run_status(status: Option<&str>) -> Option<Self> {
        Some(match status? {
            "waiting_approval" => Self::WaitingApproval,
            "waiting_input" => Self::WaitingInput,
            "interrupted" => Self::Interrupted,
            "running" | "queued" | "compacting" => Self::Running,
            "paused" => Self::Other,
            _ => return None,
        })
    }

    pub fn is_moving(self) -> bool {
        self == Self::Running
    }

    pub fn marker(self) -> &'static str {
        match self {
            Self::WaitingApproval => "?",
            Self::WaitingInput => "!",
            Self::Interrupted => "⚠",
            Self::Running => "·",
            Self::Other => "⏸",
        }
    }
}

/// Which layout the sidebar uses. All three share the same row renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarMode {
    #[default]
    Status,
    Projects,
    Tabs,
}

impl SidebarMode {
    pub fn parse(value: &str) -> Self {
        match value {
            "projects" => Self::Projects,
            "tabs" => Self::Tabs,
            _ => Self::Status,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Projects => "projects",
            Self::Tabs => "tabs",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Status => Self::Projects,
            Self::Projects => Self::Tabs,
            Self::Tabs => Self::Status,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Status => "状态",
            Self::Projects => "项目",
            Self::Tabs => "标签",
        }
    }
}

/// The four filters of the tabs view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SidebarTab {
    #[default]
    All,
    Attention,
    Pinned,
    Archived,
}

impl SidebarTab {
    pub const ALL: [Self; 4] = [Self::All, Self::Attention, Self::Pinned, Self::Archived];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Attention => "待处理",
            Self::Pinned => "置顶",
            Self::Archived => "归档",
        }
    }

    pub fn matches(self, session: &SessionSummary, placement: &SessionPlacement) -> bool {
        match self {
            Self::All => placement.bucket != SessionBucket::Archived,
            Self::Attention => placement.bucket == SessionBucket::Attention,
            Self::Pinned => session.pinned,
            Self::Archived => placement.bucket == SessionBucket::Archived,
        }
    }
}

/// Whether the attention bucket aggregates across projects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AttentionScope {
    #[default]
    All,
    CurrentProject,
}

impl AttentionScope {
    pub fn parse(value: &str) -> Self {
        match value {
            "current-project" => Self::CurrentProject,
            _ => Self::All,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::CurrentProject => "current-project",
        }
    }
}

/// Inputs beyond the raw session list.
pub struct GroupingContext<'a> {
    /// Workspace of the active session; rows in this workspace are "current".
    pub workspace: &'a Path,
    /// Index of the active session (always kept, even if empty).
    pub active_index: usize,
    pub hide_empty: bool,
    pub attention_scope: AttentionScope,
}

/// One grouped bucket plus its sessions in display order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketedGroup {
    pub bucket: SessionBucket,
    /// Indices into the source `sessions` slice.
    pub sessions: Vec<usize>,
}

/// A session's classification result, used by the renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionPlacement {
    pub bucket: SessionBucket,
    pub attention: Option<AttentionKind>,
    /// True when the session's workspace differs from the active workspace.
    pub foreign_project: bool,
}

/// Classify every session and return the non-empty buckets in display order.
pub fn group_sessions(
    sessions: &[SessionSummary],
    context: &GroupingContext<'_>,
) -> Vec<BucketedGroup> {
    let mut pinned = Vec::new();
    let mut attention = Vec::new();
    let mut recent = Vec::new();
    let mut child = Vec::new();
    let mut archived = Vec::new();

    for (index, session) in sessions.iter().enumerate() {
        if context.hide_empty
            && index != context.active_index
            && crate::view::is_empty_session(None, Some(session))
        {
            continue;
        }
        match classify(session, context) {
            None => {}
            Some(SessionBucket::Archived) => archived.push(index),
            Some(SessionBucket::Child) => child.push(index),
            Some(SessionBucket::Attention) => attention.push(index),
            Some(SessionBucket::Pinned) => pinned.push(index),
            Some(SessionBucket::Recent) => recent.push(index),
        }
    }

    attention.sort_by_key(|index| attention_sort_key(&sessions[*index], *index));
    pinned.sort_by_key(|index| recent_sort_key(&sessions[*index], *index));
    recent.sort_by_key(|index| recent_sort_key(&sessions[*index], *index));
    child.sort_by_key(|index| recent_sort_key(&sessions[*index], *index));
    archived.sort_by_key(|index| recent_sort_key(&sessions[*index], *index));

    [
        (SessionBucket::Pinned, pinned),
        (SessionBucket::Attention, attention),
        (SessionBucket::Recent, recent),
        (SessionBucket::Child, child),
        (SessionBucket::Archived, archived),
    ]
    .into_iter()
    .filter(|(_, sessions)| !sessions.is_empty())
    .map(|(bucket, sessions)| BucketedGroup { bucket, sessions })
    .collect()
}

/// Single-session classification for the status view. Order matters: archived
/// and child win over state, then attention, then pin, then plain recent.
/// Returns `None` for ordinary sessions of another project: the status view's
/// recent list stays scoped to the active project, while attention and pins
/// aggregate across projects.
pub fn classify(session: &SessionSummary, context: &GroupingContext<'_>) -> Option<SessionBucket> {
    let same_project = Path::new(&session.workspace_path) == context.workspace;
    if session.status == SessionStatus::Archived {
        return Some(SessionBucket::Archived);
    }
    if session.parent_session_id.is_some() {
        return Some(SessionBucket::Child);
    }
    if AttentionKind::from_run_status(session.latest_run_status.as_deref()).is_some() {
        let in_scope = context.attention_scope == AttentionScope::All || same_project;
        if in_scope {
            return Some(SessionBucket::Attention);
        }
    }
    if session.pinned {
        return Some(SessionBucket::Pinned);
    }
    same_project.then_some(SessionBucket::Recent)
}

/// Placement metadata without needing a full GroupingContext (used to style
/// rows that were already bucketed).
pub fn placement(session: &SessionSummary, active_workspace: &Path) -> SessionPlacement {
    let attention =
        if session.status == SessionStatus::Archived || session.parent_session_id.is_some() {
            None
        } else {
            AttentionKind::from_run_status(session.latest_run_status.as_deref())
        };
    SessionPlacement {
        bucket: if session.status == SessionStatus::Archived {
            SessionBucket::Archived
        } else if session.parent_session_id.is_some() {
            SessionBucket::Child
        } else if attention.is_some() {
            SessionBucket::Attention
        } else if session.pinned {
            SessionBucket::Pinned
        } else {
            SessionBucket::Recent
        },
        attention,
        foreign_project: Path::new(&session.workspace_path) != active_workspace,
    }
}

fn attention_sort_key(session: &SessionSummary, index: usize) -> (AttentionKind, i64, usize) {
    let kind = AttentionKind::from_run_status(session.latest_run_status.as_deref())
        .unwrap_or(AttentionKind::Other);
    // Newest first within a severity: negate the timestamp.
    (kind, -(session.updated_at.timestamp_millis()), index)
}

fn recent_sort_key(session: &SessionSummary, index: usize) -> (bool, i64, usize) {
    (
        !session.pinned,
        -(session.updated_at.timestamp_millis()),
        index,
    )
}

/// Extract a readable role name from a `subagent:<role>` child title.
pub fn child_role_label(title: Option<&str>) -> Option<String> {
    let title = title?.trim();
    let role = title.strip_prefix("subagent:")?.trim();
    (!role.is_empty()).then(|| role.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_types::{Mode, SessionId};

    fn id(seed: u32) -> SessionId {
        SessionId::parse(format!("ses_{seed:04}")).unwrap()
    }

    fn session(
        name: &str,
        workspace: &str,
        status: SessionStatus,
        run_status: Option<&str>,
        pinned: bool,
        parent: Option<&str>,
        minutes_ago: i64,
    ) -> SessionSummary {
        let seed = name.bytes().fold(0u32, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(u32::from(b))
        });
        SessionSummary {
            id: id(seed),
            parent_session_id: parent.map(|p| {
                id(p.bytes().fold(0u32, |acc, b| {
                    acc.wrapping_mul(31).wrapping_add(u32::from(b))
                }))
            }),
            title: Some(name.to_owned()),
            workspace_path: workspace.to_owned(),
            mode: Mode::Code,
            status,
            updated_at: chrono::Utc::now() - chrono::Duration::minutes(minutes_ago),
            last_sequence: 4,
            latest_run_status: run_status.map(str::to_owned),
            pinned,
        }
    }

    fn context<'a>(workspace: &'a Path, active: usize) -> GroupingContext<'a> {
        GroupingContext {
            workspace,
            active_index: active,
            hide_empty: false,
            attention_scope: AttentionScope::All,
        }
    }

    fn ids(sessions: &[SessionSummary], group: &BucketedGroup) -> Vec<String> {
        group
            .sessions
            .iter()
            .map(|index| sessions[*index].title.clone().unwrap_or_default())
            .collect()
    }

    #[test]
    fn buckets_are_mutually_exclusive_and_ordered_by_severity() {
        let current = Path::new("/repo/current");
        let sessions = vec![
            session(
                "ses_a",
                "/repo/current",
                SessionStatus::Active,
                Some("running"),
                false,
                None,
                5,
            ),
            session(
                "ses_b",
                "/repo/other",
                SessionStatus::Active,
                Some("waiting_input"),
                false,
                None,
                9,
            ),
            session(
                "ses_c",
                "/repo/current",
                SessionStatus::Active,
                Some("waiting_approval"),
                false,
                None,
                12,
            ),
            session(
                "ses_d",
                "/repo/current",
                SessionStatus::Active,
                None,
                true,
                None,
                20,
            ),
            session(
                "ses_e",
                "/repo/current",
                SessionStatus::Active,
                None,
                false,
                None,
                30,
            ),
            session(
                "ses_f",
                "/repo/current",
                SessionStatus::Active,
                None,
                false,
                Some("ses_parent"),
                40,
            ),
            session(
                "ses_g",
                "/repo/current",
                SessionStatus::Archived,
                Some("waiting_approval"),
                false,
                None,
                50,
            ),
            session(
                "ses_h",
                "/repo/current",
                SessionStatus::Active,
                Some("interrupted"),
                false,
                None,
                60,
            ),
        ];
        let groups = group_sessions(&sessions, &context(current, 4));
        let names: Vec<_> = groups.iter().map(|group| group.bucket).collect();
        assert_eq!(
            names,
            vec![
                SessionBucket::Pinned,
                SessionBucket::Attention,
                SessionBucket::Recent,
                SessionBucket::Child,
                SessionBucket::Archived
            ]
        );
        let attention = groups
            .iter()
            .find(|g| g.bucket == SessionBucket::Attention)
            .unwrap();
        assert_eq!(
            ids(&sessions, attention),
            vec!["ses_c", "ses_b", "ses_h", "ses_a"],
            "approval > input > interrupted > running"
        );
        let pinned = groups
            .iter()
            .find(|g| g.bucket == SessionBucket::Pinned)
            .unwrap();
        assert_eq!(ids(&sessions, pinned), vec!["ses_d"]);
        // Archived stays archived even while it reports waiting_approval.
        let archived = groups
            .iter()
            .find(|g| g.bucket == SessionBucket::Archived)
            .unwrap();
        assert_eq!(ids(&sessions, archived), vec!["ses_g"]);
    }

    #[test]
    fn attention_wins_over_pin_for_bucketing() {
        let current = Path::new("/repo/current");
        let sessions = vec![session(
            "ses_pinned_waiting",
            "/repo/current",
            SessionStatus::Active,
            Some("waiting_input"),
            true,
            None,
            4,
        )];
        let groups = group_sessions(&sessions, &context(current, 0));
        let names: Vec<_> = groups.iter().map(|group| group.bucket).collect();
        assert_eq!(names, vec![SessionBucket::Attention]);
        assert!(groups.iter().all(|g| g.bucket != SessionBucket::Pinned));
    }

    #[test]
    fn status_view_recent_stays_project_scoped() {
        let current = Path::new("/repo/current");
        let sessions = vec![
            session(
                "ses_a",
                "/repo/current",
                SessionStatus::Active,
                None,
                false,
                None,
                5,
            ),
            session(
                "ses_b",
                "/repo/other",
                SessionStatus::Active,
                None,
                false,
                None,
                3,
            ),
        ];
        let groups = group_sessions(&sessions, &context(current, 0));
        let recent = groups
            .iter()
            .find(|g| g.bucket == SessionBucket::Recent)
            .unwrap();
        assert_eq!(ids(&sessions, recent), vec!["ses_a"]);
    }

    #[test]
    fn attention_scope_current_project_filters_foreign_sessions() {
        let current = Path::new("/repo/current");
        let sessions = vec![
            session(
                "ses_a",
                "/repo/current",
                SessionStatus::Active,
                Some("waiting_input"),
                false,
                None,
                5,
            ),
            session(
                "ses_b",
                "/repo/other",
                SessionStatus::Active,
                Some("waiting_approval"),
                false,
                None,
                9,
            ),
        ];
        let mut ctx = context(current, 0);
        ctx.attention_scope = AttentionScope::CurrentProject;
        let groups = group_sessions(&sessions, &ctx);
        let attention = groups
            .iter()
            .find(|g| g.bucket == SessionBucket::Attention)
            .unwrap();
        assert_eq!(ids(&sessions, attention), vec!["ses_a"]);
    }

    #[test]
    fn hide_empty_keeps_the_active_session_and_spares_attention() {
        let current = Path::new("/repo/current");
        let mut empty = session(
            "ses_empty",
            "/repo/current",
            SessionStatus::Active,
            None,
            false,
            None,
            3,
        );
        empty.last_sequence = 0;
        empty.title = None;
        let mut empty_active = empty.clone();
        empty_active.id = SessionId::generate();
        empty_active.title = Some("active".to_owned());
        let sessions = vec![empty, empty_active];
        let mut ctx = context(current, 1);
        ctx.hide_empty = true;
        let groups = group_sessions(&sessions, &ctx);
        let recent = groups
            .iter()
            .find(|g| g.bucket == SessionBucket::Recent)
            .unwrap();
        assert_eq!(ids(&sessions, recent), vec!["active"]);
    }

    #[test]
    fn child_role_label_and_markers() {
        assert_eq!(
            child_role_label(Some("subagent:reviewer")),
            Some("reviewer".to_owned())
        );
        assert_eq!(child_role_label(Some("plain")), None);
        assert_eq!(child_role_label(None), None);
        assert_eq!(AttentionKind::WaitingApproval.marker(), "?");
        assert!(AttentionKind::Running.is_moving());
        assert!(!AttentionKind::WaitingInput.is_moving());
    }
}

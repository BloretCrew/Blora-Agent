// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Sidebar state, project/session lists, and mobile drawer rendering.

use super::*;
use ratatui::widgets::Paragraph;
use std::path::Path;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SidebarCacheKey {
    sessions: usize,
    active_index: usize,
    hide_empty: bool,
    revision: u64,
    mode: Mode,
}

#[derive(Clone, Debug, Default)]
struct SidebarCache {
    key: Option<SidebarCacheKey>,
    projects: Vec<(String, String)>,
    indices: Vec<usize>,
    groups: Vec<usize>,
    dms: Vec<usize>,
    sessions_snapshot: Vec<SidebarSessionSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SidebarSessionSnapshot {
    id: blora_types::SessionId,
    parent_session_id: Option<blora_types::SessionId>,
    workspace_path: String,
    title: Option<String>,
    mode: Mode,
    last_sequence: u64,
    latest_run_status: Option<String>,
}

fn sessions_match_cache(cache: &SidebarCache, sessions: &[SessionSummary]) -> bool {
    cache.sessions_snapshot.len() == sessions.len()
        && cache
            .sessions_snapshot
            .iter()
            .zip(sessions)
            .all(|(cached, session)| {
                cached.id == session.id
                    && cached.parent_session_id == session.parent_session_id
                    && cached.workspace_path == session.workspace_path
                    && cached.title == session.title
                    && cached.mode == session.mode
                    && cached.last_sequence == session.last_sequence
                    && cached.latest_run_status == session.latest_run_status
            })
}

fn capture_sessions(sessions: &[SessionSummary]) -> Vec<SidebarSessionSnapshot> {
    sessions
        .iter()
        .map(|session| SidebarSessionSnapshot {
            id: session.id.clone(),
            parent_session_id: session.parent_session_id.clone(),
            workspace_path: session.workspace_path.clone(),
            title: session.title.clone(),
            mode: session.mode,
            last_sequence: session.last_sequence,
            latest_run_status: session.latest_run_status.clone(),
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImChatKind {
    Group,
    Dm,
}

const IM_PLATFORM_LABELS: &[&str] = &["QQ", "飞书", "企微", "微信", "bluebubbles"];

fn im_chat_kind(title: &str) -> Option<ImChatKind> {
    let (prefix, _) = title.split_once(" · ")?;
    if let Some(base) = prefix.strip_suffix('群')
        && (base.is_empty() || IM_PLATFORM_LABELS.contains(&base))
    {
        return Some(ImChatKind::Group);
    }
    IM_PLATFORM_LABELS
        .contains(&prefix)
        .then_some(ImChatKind::Dm)
}

fn is_group_chat_session(session: &SessionSummary) -> bool {
    session.mode == Mode::Group
        || session
            .title
            .as_deref()
            .map(str::trim)
            .and_then(im_chat_kind)
            == Some(ImChatKind::Group)
}

fn is_dm_session(session: &SessionSummary) -> bool {
    session
        .title
        .as_deref()
        .map(str::trim)
        .and_then(im_chat_kind)
        == Some(ImChatKind::Dm)
}

pub(crate) fn sidebar_session_mode(
    sessions: &[SessionSummary],
    index: usize,
    projection: Option<&blora_session::SessionProjection>,
) -> Mode {
    projection
        .and_then(|projection| projection.session.as_ref().map(|session| session.mode))
        .or_else(|| sessions.get(index).map(|session| session.mode))
        .unwrap_or(Mode::Code)
}

#[derive(Debug, Default)]
pub struct SidebarState {
    pub projects: usize,
    pub sessions: usize,
    pub collapsed: bool,
    width: Option<u16>,
    active: Option<String>,
    workspace: Option<String>,
    mode: Option<Mode>,
    height: u16,
    pub(crate) notice_scroll: std::cell::Cell<usize>,
    pub(crate) notice_max: std::cell::Cell<usize>,
    pub(super) notice_body: std::cell::RefCell<String>,
    drawer: std::cell::Cell<MobileDrawer>,
    drawer_progress: std::cell::Cell<f64>,
    cache: std::cell::RefCell<SidebarCache>,
    fallback_title: std::cell::RefCell<Option<(blora_types::SessionId, u64, Option<String>)>>,
    cache_revision: std::cell::Cell<u64>,
}

impl Clone for SidebarState {
    fn clone(&self) -> Self {
        Self {
            projects: self.projects,
            sessions: self.sessions,
            collapsed: self.collapsed,
            width: self.width,
            active: self.active.clone(),
            workspace: self.workspace.clone(),
            mode: self.mode,
            height: self.height,
            notice_scroll: self.notice_scroll.clone(),
            notice_max: self.notice_max.clone(),
            notice_body: self.notice_body.clone(),
            drawer: std::cell::Cell::new(self.drawer.get()),
            drawer_progress: std::cell::Cell::new(self.drawer_progress.get()),
            cache: std::cell::RefCell::new(self.cache.borrow().clone()),
            fallback_title: self.fallback_title.clone(),
            cache_revision: self.cache_revision.clone(),
        }
    }
}

impl SidebarState {
    fn sidebar_key(
        &self,
        sessions: &[SessionSummary],
        index: usize,
        mode: Mode,
    ) -> SidebarCacheKey {
        SidebarCacheKey {
            sessions: sessions.len(),
            active_index: index,
            hide_empty: crate::settings::hide_empty_sessions(),
            revision: self.cache_revision.get(),
            mode,
        }
    }

    fn project_entries(
        sessions: &[SessionSummary],
        mode: Mode,
        active_workspace: &Path,
    ) -> Vec<(String, String)> {
        let mut paths: Vec<String> = sessions
            .iter()
            .filter(|session| {
                session.mode == mode || Path::new(&session.workspace_path) == active_workspace
            })
            .map(|session| session.workspace_path.clone())
            .collect();
        paths.sort();
        paths.dedup();
        let mut entries = Vec::new();
        for project in paths {
            let name = Path::new(&project)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| project.clone());
            entries.push((project, name));
        }
        entries
    }

    fn render_lists(
        &self,
        sessions: &[SessionSummary],
        index: usize,
        active_workspace: &Path,
        mode: Mode,
    ) -> std::cell::Ref<'_, SidebarCache> {
        let key = self.sidebar_key(sessions, index, mode);
        let cache_matches = {
            let cache = self.cache.borrow();
            cache.key.as_ref() == Some(&key) && sessions_match_cache(&cache, sessions)
        };
        if !cache_matches {
            let projects = Self::project_entries(sessions, mode, active_workspace);
            let indices = sidebar_session_indices(sessions, active_workspace, index, mode);
            let groups = group_chat_indices(sessions, index);
            let dms = dm_chat_indices(sessions, index);
            let mut cache = self.cache.borrow_mut();
            cache.projects = projects;
            cache.indices = indices;
            cache.groups = groups;
            cache.dms = dms;
            cache.key = Some(key);
            cache.sessions_snapshot = capture_sessions(sessions);
        }
        self.cache.borrow()
    }

    fn sync_cache(
        &mut self,
        sessions: &[SessionSummary],
        index: usize,
        active_workspace: &Path,
        mode: Mode,
    ) {
        let key = self.sidebar_key(sessions, index, mode);
        let cache = self.cache.get_mut();
        if cache.key.as_ref() != Some(&key) || !sessions_match_cache(cache, sessions) {
            cache.projects = Self::project_entries(sessions, mode, active_workspace);
            cache.indices = sidebar_session_indices(sessions, active_workspace, index, mode);
            cache.groups = group_chat_indices(sessions, index);
            cache.dms = dm_chat_indices(sessions, index);
            cache.key = Some(key);
            cache.sessions_snapshot = capture_sessions(sessions);
        }
    }

    pub(crate) fn invalidate_cache(&self) {
        self.cache_revision
            .set(self.cache_revision.get().wrapping_add(1));
    }

    pub(crate) fn clear_notice(&self) {
        self.notice_body.borrow_mut().clear();
        self.notice_scroll.set(0);
        self.notice_max.set(0);
    }

    pub(crate) fn scroll_notice(&self, delta: isize) {
        self.notice_scroll.set(
            self.notice_scroll
                .get()
                .saturating_add_signed(delta)
                .min(self.notice_max.get()),
        );
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MobileDrawer {
    #[default]
    None,
    Left,
    Right,
}

pub(crate) fn is_empty_session(
    projection: Option<&blora_session::SessionProjection>,
    summary: Option<&SessionSummary>,
) -> bool {
    projection.map_or_else(
        || {
            summary.is_some_and(|session| {
                !session.has_user_input
                    && session
                        .title
                        .as_deref()
                        .map(str::trim)
                        .map_or(true, |title| title.is_empty() || title == "tui")
                    && session.latest_run_status.is_none()
                    && session.parent_session_id.is_none()
            })
        },
        |proj| {
            // Configuring the initial routing (for example from the
            // new-conversation defaults) appends a routing notice; it does not
            // make the conversation any less empty.
            proj.transcript
                .iter()
                .all(|item| matches!(item, blora_session::TranscriptItem::Routing { .. }))
                && proj.runs.is_empty()
        },
    )
}

pub(crate) fn canvas_regions(area: Rect) -> (Option<Rect>, Rect) {
    if area.width < 100 || area.height < 18 {
        return (None, area);
    }
    (
        Some(Rect::new(area.x, area.y, 28, area.height)),
        Rect::new(area.x + 28, area.y, area.width - 28, area.height),
    )
}

fn sidebar_list_heights(height: u16) -> (usize, usize) {
    let available = height.saturating_sub(11) as usize;
    let projects = (available / 3).clamp(1, 4);
    (projects, available.saturating_sub(projects))
}

fn sidebar_group_heights(height: u16) -> (usize, usize) {
    let available = height.saturating_sub(11) as usize;
    let groups = (available / 3).clamp(1, 4);
    (groups, available.saturating_sub(groups).max(1))
}

pub(crate) fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let mut out = String::new();
    let mut count = 0usize;
    for ch in first_line.chars() {
        if count >= 15 {
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
    }
    (!out.is_empty()).then_some(out)
}

/// Internal child sessions (recap reviews and subagent workers) are created
/// with a parent link and a reserved title. They are reachable through the
/// Agents panel or session actions, but should not clutter the sidebar's
/// recent-session list. Forks are parented too, yet they are user-facing
/// sessions and stay listed.
pub(crate) fn is_hidden_child_session(session: &SessionSummary) -> bool {
    if session.parent_session_id.is_none() {
        return false;
    }
    match session.title.as_deref().map(str::trim) {
        Some(title) if title.starts_with("[recap") || title.starts_with("subagent:") => true,
        Some(_) => false,
        None => true,
    }
}

fn sidebar_session_indices(
    sessions: &[SessionSummary],
    workspace: &Path,
    active_index: usize,
    mode: Mode,
) -> Vec<usize> {
    let hide_empty = crate::settings::hide_empty_sessions();
    sessions
        .iter()
        .enumerate()
        .filter(|(index, session)| {
            Path::new(&session.workspace_path) == workspace
                && (session.mode == mode || *index == active_index)
                && (session.status != blora_types::SessionStatus::Archived
                    || *index == active_index)
                && (*index == active_index
                    || (!is_hidden_child_session(session)
                        && (!hide_empty || !is_empty_session(None, Some(session)))))
        })
        .map(|(index, _)| index)
        .collect()
}

fn group_chat_indices(sessions: &[SessionSummary], active_index: usize) -> Vec<usize> {
    let mut indices: Vec<usize> = sessions
        .iter()
        .enumerate()
        .filter(|(index, session)| *index == active_index || !is_hidden_child_session(session))
        .filter(|(_, session)| is_group_chat_session(session))
        .map(|(index, _)| index)
        .collect();
    if let Some(session) = sessions.get(active_index)
        && session.mode == Mode::Group
        && !indices.contains(&active_index)
        && !is_dm_session(session)
    {
        indices.push(active_index);
    }
    indices
}

fn dm_chat_indices(sessions: &[SessionSummary], active_index: usize) -> Vec<usize> {
    sessions
        .iter()
        .enumerate()
        .filter(|(index, session)| {
            (*index == active_index || !is_hidden_child_session(session)) && is_dm_session(session)
        })
        .map(|(index, _)| index)
        .collect()
}

impl SidebarState {
    pub fn regions(&self, area: Rect) -> (Option<Rect>, Rect) {
        if area.width < 58 || area.height < 18 {
            return (None, area);
        }
        let width = if self.collapsed {
            3
        } else {
            self.width
                .unwrap_or(28)
                .clamp(18, area.width.saturating_sub(40).max(18))
        };
        (
            (!self.collapsed).then_some(Rect::new(area.x, area.y, width, area.height)),
            Rect::new(area.x + width, area.y, area.width - width, area.height),
        )
    }

    pub fn resize(&mut self, area: Rect, column: u16) {
        self.width = Some(
            column
                .saturating_sub(area.x)
                .saturating_add(1)
                .clamp(18, area.width.saturating_sub(40).max(18)),
        );
    }

    pub fn drawer(&self) -> MobileDrawer {
        self.drawer.get()
    }
    pub fn set_drawer(&self, drawer: MobileDrawer) {
        self.drawer.set(drawer);
    }
    pub(crate) fn close_unavailable_drawer(&self, width: u16, height: u16) -> bool {
        let drawer = self.drawer();
        let redundant = match drawer {
            MobileDrawer::Left => width >= 100 && height >= 18,
            MobileDrawer::Right => width >= 124 && height >= 18,
            MobileDrawer::None => false,
        };
        if !redundant {
            return false;
        }
        self.set_drawer(MobileDrawer::None);
        true
    }
    pub fn drawer_progress(&self) -> f64 {
        self.drawer_progress.get()
    }
    pub fn set_drawer_progress(&self, progress: f64) {
        self.drawer_progress.set(progress);
    }
    pub fn sync(
        &mut self,
        sessions: &[SessionSummary],
        index: usize,
        workspace: &Path,
        height: u16,
    ) {
        let active_workspace = sessions
            .get(index)
            .map(|session| Path::new(&session.workspace_path))
            .unwrap_or(workspace);
        let active = sessions.get(index).map(|session| session.id.to_string());
        let mode = sessions
            .get(index)
            .map(|session| session.mode)
            .unwrap_or(Mode::Code);
        let path = active_workspace.display().to_string();
        let mode_changed = self.mode != Some(mode);
        self.sync_cache(sessions, index, active_workspace, mode);
        let cache = self.cache.borrow();
        let projects = &cache.projects;
        let indices = &cache.indices;
        if mode == Mode::Group {
            let (group_height, dm_height) = sidebar_group_heights(height);
            if self.workspace.as_ref() != Some(&path) || mode_changed {
                self.sessions = 0;
                self.projects = 0;
            }
            if self.active != active
                || self.workspace.as_ref() != Some(&path)
                || mode_changed
                || self.height != height
            {
                if let Some(position) = cache.groups.iter().position(|target| *target == index) {
                    reveal_sidebar_row(&mut self.projects, position, group_height);
                }
                if let Some(position) = cache.dms.iter().position(|target| *target == index) {
                    reveal_sidebar_row(&mut self.sessions, position, dm_height);
                }
            }
            self.projects = self
                .projects
                .min(cache.groups.len().saturating_sub(group_height));
            self.sessions = self.sessions.min(cache.dms.len().saturating_sub(dm_height));
            self.height = height;
            self.active = active;
            self.mode = Some(mode);
            self.workspace = Some(path);
            return;
        }
        let (project_height, session_height) = sidebar_list_heights(height);
        if self.workspace.as_ref() != Some(&path) {
            self.sessions = 0;
            if let Some(position) = projects.iter().position(|(project, _)| project == &path) {
                reveal_sidebar_row(&mut self.projects, position, project_height);
            }
        }
        if self.active != active
            || self.workspace.as_ref() != Some(&path)
            || self.height != height
            || mode_changed
        {
            if let Some(position) = indices.iter().position(|target| *target == index) {
                reveal_sidebar_row(&mut self.sessions, position, session_height);
            }
        }
        self.projects = self
            .projects
            .min(projects.len().saturating_sub(project_height));
        self.sessions = self
            .sessions
            .min(indices.len().saturating_sub(session_height));
        self.height = height;
        self.active = active;
        self.mode = Some(mode);
        self.workspace = Some(path);
    }

    pub fn scroll(&mut self, hits: &HitMap, col: u16, row: u16, up: bool) -> bool {
        if hits.modal || !hits.sidebar.is_some_and(|rect| contains(rect, col, row)) {
            return false;
        }
        let target = if hits
            .sidebar_projects
            .is_some_and(|rect| contains(rect, col, row))
        {
            Some((&mut self.projects, hits.sidebar_project_max))
        } else if hits
            .sidebar_sessions
            .is_some_and(|rect| contains(rect, col, row))
        {
            Some((&mut self.sessions, hits.sidebar_session_max))
        } else {
            None
        };
        if let Some((offset, max)) = target {
            *offset = if up {
                offset.saturating_sub(3)
            } else {
                offset.saturating_add(3).min(max)
            };
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_empty_session_ignores_config_events_and_sequence() {
        let session = SessionSummary {
            id: blora_types::SessionId::generate(),
            parent_session_id: None,
            title: None,
            workspace_path: "/work".to_owned(),
            mode: Mode::Code,
            status: blora_types::SessionStatus::Active,
            updated_at: chrono::Utc::now(),
            last_sequence: 4,
            latest_run_status: None,
            has_user_input: false,
        };
        assert!(is_empty_session(None, Some(&session)));

        let with_input = SessionSummary {
            has_user_input: true,
            ..session.clone()
        };
        assert!(!is_empty_session(None, Some(&with_input)));

        let named = SessionSummary {
            title: Some("草稿".to_owned()),
            ..session.clone()
        };
        assert!(!is_empty_session(None, Some(&named)));

        let tui_placeholder = SessionSummary {
            title: Some("tui".to_owned()),
            ..session
        };
        assert!(is_empty_session(None, Some(&tui_placeholder)));
    }

    #[test]
    fn drawer_closes_only_when_its_layout_threshold_is_crossed() {
        let sidebar = SidebarState::default();
        sidebar.set_drawer(MobileDrawer::Left);
        assert!(!sidebar.close_unavailable_drawer(99, 18));
        assert!(sidebar.close_unavailable_drawer(100, 18));
        assert_eq!(sidebar.drawer(), MobileDrawer::None);

        sidebar.set_drawer(MobileDrawer::Right);
        assert!(!sidebar.close_unavailable_drawer(124, 17));
        assert!(sidebar.close_unavailable_drawer(124, 18));
        assert_eq!(sidebar.drawer(), MobileDrawer::None);
    }
}

fn reveal_sidebar_row(offset: &mut usize, position: usize, height: usize) {
    if position < *offset {
        *offset = position;
    } else if position >= offset.saturating_add(height) {
        *offset = position.saturating_add(1).saturating_sub(height);
    }
}

/// One sidebar row sitting on the glass. Selected rows carry the droplet: a
/// capsule that is lighter than the glass; hovered rows get a fainter one.
fn sidebar_row(
    frame: &mut Frame<'_>,
    area: Rect,
    text: &str,
    hit: Option<Hit>,
    selected: bool,
    model: &FrameModel<'_>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let hovered = hit.is_some()
        && model
            .pointer
            .is_some_and(|(col, row)| contains(area, col, row));
    let caption = hit.is_none() || matches!(hit, Some(Hit::ProjectPicker));
    let fill = if selected || hovered {
        theme.bg_select
    } else {
        theme.bg
    };
    let style = if selected {
        theme.fg(theme.text).bg(fill).add_modifier(Modifier::BOLD)
    } else if caption {
        theme.fg(theme.text_mute).bg(fill)
    } else {
        theme.fg(theme.text).bg(fill)
    };
    let safe = sanitize_title(text);
    let text = ellipsize(&safe, area.width.saturating_sub(3) as usize);
    let marker = if selected && model.running && matches!(hit, Some(Hit::SidebarSession(_))) {
        Span::styled(
            format!("{} ", spinner(model.tick)),
            theme.rose_bold().bg(fill),
        )
    } else if selected {
        Span::styled("▸ ", theme.fg(theme.accent).bg(fill))
    } else if hovered {
        Span::styled("· ", theme.fg(theme.text_dim).bg(fill))
    } else {
        Span::styled("  ", style)
    };
    let spans = vec![marker, Span::styled(text, style)];
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(fill)),
        area,
    );
    if let Some(hit) = hit {
        hits.sidebar_rows.push((area, hit));
    }
}

pub fn render_sidebar(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    hits.sidebar = Some(area);
    frame.render_widget(
        Block::default()
            .borders(ratatui::widgets::Borders::RIGHT)
            .border_style(theme.fg(theme.hairline))
            .style(theme.base()),
        area,
    );
    if let Some(dialog) = model.settings_dialog {
        render_settings_sidebar(frame, area, model, dialog, theme, hits);
        return;
    }
    let row = |y| Rect::new(area.x + 1, area.y + y, area.width - 3, 1);
    let brand_glyph = if model.running {
        spinner(model.tick)
    } else {
        '✦'
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!("{brand_glyph} "), theme.rose_bold()),
            Span::styled("Blora", theme.fg(theme.text).add_modifier(Modifier::BOLD)),
        ]))
        .style(theme.base()),
        row(1),
    );
    let new_disabled = is_empty_session(model.projection, model.sessions.get(model.index));
    let new_area = row(3);
    if new_disabled {
        frame.render_widget(
            Paragraph::new(ellipsize(
                &format!(" + {}", i18n::tr("sidebar.new", "新建会话")),
                new_area.width as usize,
            ))
            .style(theme.mute()),
            new_area,
        );
    } else {
        sidebar_row(
            frame,
            new_area,
            &format!("+ {}", i18n::tr("sidebar.new", "新建会话")),
            Some(Hit::Hint(HintAction::New)),
            false,
            model,
            theme,
            hits,
        );
    }
    sidebar_row(
        frame,
        row(4),
        &format!("⌕ {}", i18n::tr("sidebar.search", "搜索会话")),
        Some(Hit::SessionPicker),
        false,
        model,
        theme,
        hits,
    );
    let active_workspace = model
        .sessions
        .get(model.index)
        .map(|session| Path::new(&session.workspace_path))
        .unwrap_or(model.workspace);
    let mode = sidebar_session_mode(model.sessions, model.index, model.projection);
    let cache = model
        .sidebar
        .render_lists(model.sessions, model.index, active_workspace, mode);
    if mode == Mode::Group {
        render_group_sidebar_lists(frame, area, model, &cache, theme, hits);
    } else {
        let projects = &cache.projects;
        let indices = &cache.indices;
        let (project_height, session_height) = sidebar_list_heights(area.height);
        hits.sidebar_projects = Some(Rect::new(
            area.x,
            area.y + 7,
            area.width - 1,
            project_height as u16,
        ));
        hits.sidebar_sessions = Some(Rect::new(
            area.x,
            area.y + 9 + project_height as u16,
            area.width - 1,
            session_height as u16,
        ));
        hits.sidebar_project_max = projects.len().saturating_sub(project_height);
        hits.sidebar_session_max = indices.len().saturating_sub(session_height);
        let proj_arrows = match (
            model.sidebar.projects > 0,
            model.sidebar.projects < hits.sidebar_project_max,
        ) {
            (true, true) => " ▲▼",
            (true, false) => " ▲",
            (false, true) => " ▼",
            (false, false) => "",
        };
        sidebar_row(
            frame,
            row(6),
            &format!(
                "⌂ {}{} ›",
                i18n::tr("sidebar.projects", "项目"),
                proj_arrows
            ),
            Some(Hit::ProjectPicker),
            false,
            model,
            theme,
            hits,
        );
        for (visible, (index, (path, name))) in projects
            .iter()
            .enumerate()
            .skip(model.sidebar.projects.min(hits.sidebar_project_max))
            .take(project_height)
            .enumerate()
        {
            sidebar_row(
                frame,
                row(7 + visible as u16),
                name,
                Some(Hit::ProjectPickerRow(index)),
                Path::new(path) == active_workspace,
                model,
                theme,
                hits,
            );
        }
        let sess_arrows = match (
            model.sidebar.sessions > 0,
            model.sidebar.sessions < hits.sidebar_session_max,
        ) {
            (true, true) => " ▲▼",
            (true, false) => " ▲",
            (false, true) => " ▼",
            (false, false) => "",
        };
        sidebar_row(
            frame,
            row(8 + project_height as u16),
            &format!(
                "◷ {}{}",
                i18n::tr("sidebar.recent", "最近会话"),
                sess_arrows
            ),
            None,
            false,
            model,
            theme,
            hits,
        );
        if indices.is_empty() {
            sidebar_row(
                frame,
                row(9 + project_height as u16),
                &i18n::tr("sidebar.empty", "暂无会话"),
                None,
                false,
                model,
                theme,
                hits,
            );
        }
        for (visible, index) in indices
            .iter()
            .skip(model.sidebar.sessions.min(hits.sidebar_session_max))
            .take(session_height)
            .enumerate()
        {
            let title = sidebar_session_title(model, *index);
            sidebar_row(
                frame,
                row(9 + project_height as u16 + visible as u16),
                &title,
                Some(Hit::SidebarSession(*index)),
                *index == model.index,
                model,
                theme,
                hits,
            );
        }
    }
    sidebar_row(
        frame,
        row(area.height - 2),
        &format!("⚙ {}", i18n::tr("sidebar.settings", "设置")),
        Some(Hit::SidebarSettings),
        false,
        model,
        theme,
        hits,
    );
    render_sidebar_user(frame, area, model, theme);
}

fn sidebar_session_title(model: &FrameModel<'_>, index: usize) -> String {
    let projection_fallback =
        model
            .projection
            .filter(|_| index == model.index)
            .and_then(|projection| {
                let session_id = projection
                    .session
                    .as_ref()
                    .map(|session| session.id.clone());
                if let Some(session_id) = session_id.as_ref() {
                    let mut cached = model.sidebar.fallback_title.borrow_mut();
                    if let Some((cached_id, sequence, title)) = cached.as_ref()
                        && cached_id == session_id
                        && *sequence == projection.last_sequence
                    {
                        return title.clone();
                    }
                    let title = projection.transcript.iter().find_map(|item| match item {
                        blora_session::TranscriptItem::User { text, origin, .. }
                            if origin.is_user() =>
                        {
                            fallback_title_from_text(text)
                        }
                        _ => None,
                    });
                    *cached = Some((session_id.clone(), projection.last_sequence, title.clone()));
                    return title;
                }
                projection.transcript.iter().find_map(|item| match item {
                    blora_session::TranscriptItem::User { text, origin, .. }
                        if origin.is_user() =>
                    {
                        fallback_title_from_text(text)
                    }
                    _ => None,
                })
            });
    model
        .projection
        .filter(|_| index == model.index)
        .and_then(|projection| projection.session.as_ref())
        .and_then(|session| session.title.as_deref())
        .or(model.sessions[index].title.as_deref())
        .map(str::trim)
        .filter(|title| !title.is_empty() && *title != "tui")
        .map(str::to_owned)
        .or(projection_fallback)
        .unwrap_or_else(|| i18n::tr("session.untitled", "未命名会话"))
}

fn render_group_sidebar_lists(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    cache: &SidebarCache,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let row = |y| Rect::new(area.x + 1, area.y + y, area.width - 3, 1);
    let (group_height, dm_height) = sidebar_group_heights(area.height);
    let groups = &cache.groups;
    let dms = &cache.dms;
    hits.sidebar_projects = Some(Rect::new(
        area.x,
        area.y + 7,
        area.width - 1,
        group_height as u16,
    ));
    hits.sidebar_sessions = Some(Rect::new(
        area.x,
        area.y + 8 + group_height as u16,
        area.width - 1,
        dm_height as u16,
    ));
    hits.sidebar_project_max = groups.len().saturating_sub(group_height);
    hits.sidebar_session_max = dms.len().saturating_sub(dm_height);
    let group_arrows = match (
        model.sidebar.projects > 0,
        model.sidebar.projects < hits.sidebar_project_max,
    ) {
        (true, true) => " ▲▼",
        (true, false) => " ▲",
        (false, true) => " ▼",
        (false, false) => "",
    };
    sidebar_row(
        frame,
        row(6),
        &format!("◉ 群聊{group_arrows}"),
        None,
        false,
        model,
        theme,
        hits,
    );
    if groups.is_empty() {
        sidebar_row(frame, row(7), "暂无群聊", None, false, model, theme, hits);
    }
    for (visible, index) in groups
        .iter()
        .skip(model.sidebar.projects.min(hits.sidebar_project_max))
        .take(group_height)
        .enumerate()
    {
        let title = sidebar_session_title(model, *index);
        sidebar_row(
            frame,
            row(7 + visible as u16),
            &title,
            Some(Hit::SidebarSession(*index)),
            *index == model.index,
            model,
            theme,
            hits,
        );
    }
    let dm_arrows = match (
        model.sidebar.sessions > 0,
        model.sidebar.sessions < hits.sidebar_session_max,
    ) {
        (true, true) => " ▲▼",
        (true, false) => " ▲",
        (false, true) => " ▼",
        (false, false) => "",
    };
    sidebar_row(
        frame,
        row(7 + group_height as u16),
        &format!("✉ 私聊{dm_arrows}"),
        None,
        false,
        model,
        theme,
        hits,
    );
    if dms.is_empty() {
        sidebar_row(
            frame,
            row(8 + group_height as u16),
            "暂无私聊",
            None,
            false,
            model,
            theme,
            hits,
        );
    }
    for (visible, index) in dms
        .iter()
        .skip(model.sidebar.sessions.min(hits.sidebar_session_max))
        .take(dm_height)
        .enumerate()
    {
        let title = sidebar_session_title(model, *index);
        sidebar_row(
            frame,
            row(8 + group_height as u16 + visible as u16),
            &title,
            Some(Hit::SidebarSession(*index)),
            *index == model.index,
            model,
            theme,
            hits,
        );
    }
}

fn render_settings_sidebar(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let row = |y| Rect::new(area.x + 1, area.y + y, area.width - 3, 1);
    sidebar_row(
        frame,
        row(1),
        &format!("← {}", i18n::tr("sidebar.back", "返回")),
        Some(Hit::SettingsBack),
        false,
        model,
        theme,
        hits,
    );
    sidebar_row(
        frame,
        row(3),
        &format!("⚙ {}", i18n::tr("sidebar.settings", "设置")),
        None,
        false,
        model,
        theme,
        hits,
    );
    let group_visible = dialog.channels.qq_online() || dialog.channels.group_online;
    enum Entry {
        Header(&'static str),
        Page(&'static crate::settings::SettingsPageMeta),
    }
    let mut entries: Vec<Entry> = Vec::new();
    for group in crate::settings::SettingsGroup::ALL {
        let pages: Vec<&'static crate::settings::SettingsPageMeta> =
            crate::settings::group_pages(group)
                .filter(|meta| meta.index != crate::settings::GROUP_SETTINGS_PAGE || group_visible)
                .collect();
        if pages.is_empty() {
            continue;
        }
        entries.push(Entry::Header(group.title()));
        for meta in pages {
            entries.push(Entry::Page(meta));
        }
    }
    let start_y = 5u16;
    let footer_limit = area.height.saturating_sub(2);
    let visible_rows = footer_limit.saturating_sub(start_y) as usize;
    if visible_rows == 0 {
        render_sidebar_user(frame, area, model, theme);
        return;
    }
    let selected = entries
        .iter()
        .position(|entry| matches!(entry, Entry::Page(meta) if meta.index == dialog.page))
        .unwrap_or(0);
    let start = if entries.len() <= visible_rows {
        0
    } else {
        selected
            .saturating_sub(visible_rows.saturating_sub(1) / 2)
            .min(entries.len() - visible_rows)
    };
    let mut y = start_y;
    for entry in entries.into_iter().skip(start).take(visible_rows) {
        let rect = row(y);
        match entry {
            Entry::Header(title) => {
                let label = ellipsize(&format!("─ {title} ─"), usize::from(rect.width));
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        label,
                        theme.fg(theme.text_dim).add_modifier(Modifier::BOLD),
                    ))
                    .style(theme.base()),
                    rect,
                );
            }
            Entry::Page(meta) => {
                let label = format!("{} {}", meta.icon, meta.title);
                sidebar_row(
                    frame,
                    rect,
                    &label,
                    Some(Hit::SettingsTab(meta.index)),
                    meta.index == dialog.page,
                    model,
                    theme,
                    hits,
                );
                hits.settings_tabs.push((rect, meta.index));
            }
        }
        y += 1;
    }
    let footer_y = area.height.saturating_sub(2);
    if y < footer_y && area.height >= 20 {
        let status = if dialog.daemon.available {
            "Daemon 已连接"
        } else {
            "本地模式"
        };
        let text = format!("{} · {status}", crate::theme::palette().name_zh());
        frame.render_widget(
            Paragraph::new(ellipsize(&text, usize::from(area.width.saturating_sub(3))))
                .style(theme.mute()),
            row(footer_y),
        );
    }
    render_sidebar_user(frame, area, model, theme);
}

fn render_sidebar_user(frame: &mut Frame<'_>, area: Rect, model: &FrameModel<'_>, theme: &Theme) {
    let row = |y| Rect::new(area.x + 1, area.y + y, area.width - 3, 1);
    let is_guest = model.user_label.trim().is_empty() || model.user_label == "you";
    let user_area = row(area.height - 1);
    let user_spans = if is_guest {
        vec![
            Span::styled("○ ", theme.mute()),
            Span::styled(
                ellipsize(
                    &i18n::tr("sidebar.guest", "未登录"),
                    user_area.width.saturating_sub(3) as usize,
                ),
                theme.mute(),
            ),
        ]
    } else {
        vec![
            Span::styled("● ", theme.fg(theme.sage)),
            Span::styled(
                ellipsize(
                    &sanitize_title(model.user_label),
                    user_area.width.saturating_sub(3) as usize,
                ),
                theme.fg(theme.text),
            ),
        ]
    };
    frame.render_widget(
        Paragraph::new(Line::from(user_spans)).style(theme.base()),
        user_area,
    );
}

pub fn render_mobile_drawer(
    frame: &mut Frame<'_>,
    terminal: Rect,
    model: &FrameModel<'_>,
    drawer: MobileDrawer,
    progress: f64,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let Some(side) = (drawer != MobileDrawer::None).then_some(drawer) else {
        return;
    };
    let progress = progress.clamp(0.0, 1.0);
    dim_region(frame.buffer_mut(), terminal, (1.0 - progress) * 0.68, theme);
    let max_width = if side == MobileDrawer::Left && terminal.width >= 20 {
        terminal.width.saturating_sub(4).min(40)
    } else {
        terminal.width
    };
    let target_width = max_width.min(terminal.width).max(1);
    let width = ((target_width as f64 * progress).round() as u16).clamp(1, target_width);
    let area = match side {
        MobileDrawer::Left => Rect::new(terminal.x, terminal.y, width, terminal.height),
        MobileDrawer::Right => Rect::new(
            terminal.right().saturating_sub(width),
            terminal.y,
            width,
            terminal.height,
        ),
        MobileDrawer::None => return,
    };
    if progress >= 0.75 || side == MobileDrawer::Right {
        let close = Rect::new(
            if side == MobileDrawer::Right {
                area.x.min(terminal.right().saturating_sub(1))
            } else {
                area.x
            },
            area.y,
            1,
            1,
        );
        hits.mobile_drawer_close = Some(close);
        hits.mobile_drawer_dismiss = match side {
            MobileDrawer::Left => Some(Rect::new(
                area.right().saturating_sub(1),
                area.y,
                terminal
                    .right()
                    .saturating_sub(area.right().saturating_sub(1)),
                area.height,
            )),
            MobileDrawer::Right => Some(Rect::new(
                terminal.x,
                terminal.y,
                area.x.saturating_sub(terminal.x),
                terminal.height,
            )),
            MobileDrawer::None => None,
        };
    }
    if side == MobileDrawer::Left {
        if progress >= 0.75 {
            hits.mobile_left_rows.clear();
            let sidebar_area = area;
            let mut left_hits = HitMap::default();
            frame.render_widget(ratatui::widgets::Clear, sidebar_area);
            frame.render_widget(Block::default().style(theme.base()), sidebar_area);
            render_sidebar(frame, sidebar_area, model, theme, &mut left_hits);
            hits.mobile_left_rows = left_hits.sidebar_rows;
            let close = Rect::new(area.right().saturating_sub(2), area.y, 1, 1);
            frame.render_widget(
                Paragraph::new("×").style(theme.fg(theme.rose).bg(theme.bg)),
                close,
            );
            hits.mobile_drawer_close = Some(close);
            hits.mobile_drawer_dismiss = Some(Rect::new(
                area.right(),
                area.y,
                terminal.right().saturating_sub(area.right()),
                area.height,
            ));
        }
    } else if progress >= 0.75 {
        let close = Rect::new(area.x, area.y, 1, 1);
        frame.render_widget(Paragraph::new("×").style(theme.fg(theme.rose)), close);
        hits.mobile_drawer_close = Some(close);
        hits.mobile_drawer_dismiss = Some(Rect::new(
            terminal.x,
            terminal.y,
            area.x.saturating_sub(terminal.x),
            terminal.height,
        ));
    }
}

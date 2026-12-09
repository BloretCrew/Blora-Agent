// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Sidebar state, grouped session rows, and mobile drawer rendering.

use super::*;
use crate::session_groups::{
    self, AttentionKind, AttentionScope, BucketedGroup, GroupingContext, SessionBucket,
    SidebarMode, SidebarTab,
};
use ratatui::widgets::Paragraph;
use std::collections::HashSet;
use std::path::Path;

const BUCKETS: usize = 5;

#[derive(Debug)]
pub struct SidebarState {
    /// Scroll offset of the project list.
    pub projects: usize,
    /// Scroll offset of the session content list.
    pub sessions: usize,
    pub collapsed: bool,
    width: Option<u16>,
    active: Option<String>,
    workspace: Option<String>,
    height: u16,
    pub(crate) notice_scroll: std::cell::Cell<usize>,
    pub(crate) notice_max: std::cell::Cell<usize>,
    pub(super) notice_body: std::cell::RefCell<String>,
    drawer: std::cell::Cell<MobileDrawer>,
    drawer_progress: std::cell::Cell<f64>,
    pub mode: SidebarMode,
    pub attention_scope: AttentionScope,
    pub tab: SidebarTab,
    collapsed_groups: [bool; BUCKETS],
    expanded_projects: HashSet<String>,
}

impl Default for SidebarState {
    fn default() -> Self {
        let mut collapsed_groups = [false; BUCKETS];
        collapsed_groups[SessionBucket::Child as usize] = true;
        collapsed_groups[SessionBucket::Archived as usize] = true;
        Self {
            projects: 0,
            sessions: 0,
            collapsed: false,
            width: None,
            active: None,
            workspace: None,
            height: 0,
            notice_scroll: std::cell::Cell::new(0),
            notice_max: std::cell::Cell::new(0),
            notice_body: std::cell::RefCell::new(String::new()),
            drawer: std::cell::Cell::new(MobileDrawer::None),
            drawer_progress: std::cell::Cell::new(0.0),
            mode: SidebarMode::Status,
            attention_scope: AttentionScope::All,
            tab: SidebarTab::All,
            collapsed_groups,
            expanded_projects: HashSet::new(),
        }
    }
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
            height: self.height,
            notice_scroll: self.notice_scroll.clone(),
            notice_max: self.notice_max.clone(),
            notice_body: self.notice_body.clone(),
            drawer: std::cell::Cell::new(self.drawer.get()),
            drawer_progress: std::cell::Cell::new(self.drawer_progress.get()),
            mode: self.mode,
            attention_scope: self.attention_scope,
            tab: self.tab,
            collapsed_groups: self.collapsed_groups,
            expanded_projects: self.expanded_projects.clone(),
        }
    }
}

impl SidebarState {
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

    pub fn is_group_collapsed(&self, bucket: SessionBucket) -> bool {
        self.collapsed_groups[bucket as usize]
    }

    pub fn toggle_group(&mut self, bucket: SessionBucket) {
        let slot = &mut self.collapsed_groups[bucket as usize];
        *slot = !*slot;
    }

    pub fn toggle_project(&mut self, path: &str) {
        if !self.expanded_projects.remove(path) {
            self.expanded_projects.insert(path.to_owned());
        }
    }

    pub fn project_expanded(&self, path: &str) -> bool {
        self.expanded_projects.contains(path)
    }

    /// Apply a click that only mutates local sidebar layout (no session or
    /// backend work). Returns true when the hit was consumed.
    pub fn record_click(&mut self, hit: &Hit) -> bool {
        match hit {
            Hit::SidebarGroup(bucket) => {
                self.toggle_group(*bucket);
                true
            }
            Hit::SidebarMode => {
                self.mode = self.mode.cycle();
                self.sessions = 0;
                true
            }
            Hit::SidebarTab(index) => {
                if let Some(tab) = SidebarTab::ALL.get(*index) {
                    self.tab = *tab;
                    self.sessions = 0;
                }
                true
            }
            Hit::SidebarProject(path) => {
                self.toggle_project(path);
                true
            }
            _ => false,
        }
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
                session.last_sequence <= 1
                    && session.title.is_none()
                    && session.latest_run_status.is_none()
                    && session.parent_session_id.is_none()
            })
        },
        |proj| proj.transcript.is_empty() && proj.runs.is_empty(),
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

pub(crate) fn fallback_title_from_text(text: &str) -> Option<String> {
    let first_line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let mut out = String::new();
    for (count, ch) in first_line.chars().enumerate() {
        if count >= 15 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    (!out.is_empty()).then_some(out)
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

    pub fn grouping_context<'a>(&self, workspace: &'a Path, index: usize) -> GroupingContext<'a> {
        GroupingContext {
            workspace,
            active_index: index,
            hide_empty: crate::settings::hide_empty_sessions(),
            attention_scope: self.attention_scope,
        }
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
        let path = active_workspace.display().to_string();
        let context = self.grouping_context(active_workspace, index);
        let projects = crate::project_paths(sessions);
        let project_height = project_list_height(height, projects.len());
        let content = content_rows(sessions, self, &context);
        let capacity = content_capacity(self.mode, height, projects.len());

        if self.workspace.as_ref() != Some(&path) {
            self.projects = 0;
            self.sessions = 0;
            if let Some(position) = projects.iter().position(|project| project == &path) {
                reveal_sidebar_row(&mut self.projects, position, project_height);
            }
            // Reveal the active project in the tree view when it changes.
            self.expanded_projects.insert(path.clone());
        }
        if self.active != active || self.workspace.as_ref() != Some(&path) || self.height != height
        {
            if let Some(position) = content.iter().position(|row| {
                matches!(
                    row,
                    ContentRow::Session { index: target, .. } if *target == index
                )
            }) {
                reveal_sidebar_row(&mut self.sessions, position, capacity);
            }
        }
        self.projects = self
            .projects
            .min(projects.len().saturating_sub(project_height));
        self.sessions = self.sessions.min(content.len().saturating_sub(capacity));
        self.height = height;
        self.active = active;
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
        // Over the sidebar but not over a scrollable list: consume the wheel so
        // it never falls through to the transcript.
        true
    }
}

/// Rows of the scrollable session content area.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ContentRow {
    Group { bucket: SessionBucket, count: usize },
    Session { index: usize },
    Project { path: String, expanded: bool },
}

fn project_list_height(height: u16, projects: usize) -> usize {
    let available = height.saturating_sub(12) as usize;
    (available / 3).clamp(1, 4).min(projects)
}

fn content_top_for(mode: SidebarMode, height: u16, projects: usize) -> u16 {
    match mode {
        SidebarMode::Status => 8 + project_list_height(height, projects) as u16,
        SidebarMode::Tabs => 8,
        SidebarMode::Projects => 7,
    }
}

fn content_capacity(mode: SidebarMode, height: u16, projects: usize) -> usize {
    height
        .saturating_sub(2)
        .saturating_sub(content_top_for(mode, height, projects)) as usize
}

fn content_rows(
    sessions: &[SessionSummary],
    state: &SidebarState,
    context: &GroupingContext<'_>,
) -> Vec<ContentRow> {
    let active_workspace = context.workspace;
    let mut rows = Vec::new();
    match state.mode {
        SidebarMode::Status => {
            for group in session_groups::group_sessions(sessions, context) {
                push_group(&mut rows, sessions, state, group);
            }
        }
        SidebarMode::Tabs => {
            let mut indices: Vec<usize> = sessions
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    *index == context.active_index || {
                        !context.hide_empty || !is_empty_session(None, Some(&sessions[*index]))
                    }
                })
                .filter(|(_, session)| {
                    let placement = session_groups::placement(session, active_workspace);
                    state.tab.matches(session, &placement)
                })
                .map(|(index, _)| index)
                .collect();
            indices.sort_by_key(|index| {
                let session = &sessions[*index];
                let placement = session_groups::placement(session, active_workspace);
                let attention = placement.bucket == SessionBucket::Attention;
                let kind = AttentionKind::from_run_status(session.latest_run_status.as_deref())
                    .unwrap_or(AttentionKind::Other);
                (
                    !attention,
                    kind,
                    -(session.updated_at.timestamp_millis()),
                    *index,
                )
            });
            rows.extend(
                indices
                    .into_iter()
                    .map(|index| ContentRow::Session { index }),
            );
        }
        SidebarMode::Projects => {
            let groups = session_groups::group_sessions(sessions, context);
            if let Some(attention) = groups
                .iter()
                .find(|group| group.bucket == SessionBucket::Attention)
                .cloned()
            {
                push_group(&mut rows, sessions, state, attention);
            }
            for path in crate::project_paths(sessions) {
                let expanded = state.project_expanded(&path);
                rows.push(ContentRow::Project {
                    path: path.clone(),
                    expanded,
                });
                if !expanded {
                    continue;
                }
                let mut indices: Vec<usize> = sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, session)| session.workspace_path == path)
                    .filter(|(index, _)| {
                        *index == context.active_index
                            || !context.hide_empty
                            || !is_empty_session(None, Some(&sessions[*index]))
                    })
                    .filter(|(_, session)| {
                        let placement = session_groups::placement(session, active_workspace);
                        matches!(
                            placement.bucket,
                            SessionBucket::Recent | SessionBucket::Pinned
                        )
                    })
                    .map(|(index, _)| index)
                    .collect();
                indices.sort_by_key(|index| {
                    let session = &sessions[*index];
                    (
                        !session.pinned,
                        -(session.updated_at.timestamp_millis()),
                        *index,
                    )
                });
                rows.extend(
                    indices
                        .into_iter()
                        .map(|index| ContentRow::Session { index }),
                );
            }
            for bucket in [SessionBucket::Child, SessionBucket::Archived] {
                if let Some(group) = groups.iter().find(|group| group.bucket == bucket).cloned() {
                    push_group(&mut rows, sessions, state, group);
                }
            }
        }
    }
    rows
}

fn push_group(
    rows: &mut Vec<ContentRow>,
    _sessions: &[SessionSummary],
    state: &SidebarState,
    group: BucketedGroup,
) {
    let collapsed = state.is_group_collapsed(group.bucket);
    let count = group.sessions.len();
    rows.push(ContentRow::Group {
        bucket: group.bucket,
        count,
    });
    if !collapsed {
        rows.extend(
            group
                .sessions
                .into_iter()
                .map(|index| ContentRow::Session { index }),
        );
    }
}

fn reveal_sidebar_row(offset: &mut usize, position: usize, height: usize) {
    if height == 0 {
        return;
    }
    if position < *offset {
        *offset = position;
    } else if position >= offset.saturating_add(height) {
        *offset = position.saturating_add(1).saturating_sub(height);
    }
}

/// One sidebar row sitting on the glass. Selected rows carry the droplet: a
/// capsule that is lighter than the glass; hovered rows get a fainter one.
#[allow(clippy::too_many_arguments)]
fn sidebar_row(
    frame: &mut Frame<'_>,
    area: Rect,
    spans: Vec<Span<'static>>,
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
    let fill = if selected || hovered {
        theme.bg_select
    } else {
        theme.bg
    };
    let mut spans = spans;
    for span in spans.iter_mut() {
        let patch = Span::styled(span.content.clone(), Style::default().bg(fill));
        span.style = span.style.patch(patch.style);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(fill)),
        area,
    );
    if let Some(hit) = hit {
        hits.sidebar_rows.push((area, hit));
    }
}

fn row_span(text: String, style: Style) -> Vec<Span<'static>> {
    vec![Span::styled("  ", style), Span::styled(text, style)]
}

fn header_span(text: String, theme: &Theme, caption: bool) -> Vec<Span<'static>> {
    let style = if caption {
        theme.fg(theme.text_mute)
    } else {
        theme.fg(theme.text_dim)
    };
    vec![Span::styled("  ", style), Span::styled(text, style)]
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
            row_span(
                format!("+ {}", i18n::tr("sidebar.new", "新建会话")),
                theme.fg(theme.text),
            ),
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
        row_span(
            format!("⌕ {}", i18n::tr("sidebar.search", "搜索会话")),
            theme.fg(theme.text),
        ),
        Some(Hit::SessionPicker),
        false,
        model,
        theme,
        hits,
    );
    let mode_label = model.sidebar.mode.label_zh();
    sidebar_row(
        frame,
        row(6),
        row_span(
            format!("⌷ {} ›", i18n::tr("sidebar.view", "视图")),
            theme.fg(theme.text_dim),
        ),
        Some(Hit::SidebarMode),
        false,
        model,
        theme,
        hits,
    );
    // Trailing mode label sits on the same row, right-aligned.
    let mode_area = Rect::new(
        area.x
            + area
                .width
                .saturating_sub(4 + mode_label.chars().count() as u16),
        area.y + 6,
        (mode_label.chars().count() as u16).min(area.width.saturating_sub(4)),
        1,
    );
    frame.render_widget(
        Paragraph::new(mode_label).style(theme.fg(theme.text_mute)),
        mode_area,
    );

    let active_workspace = model
        .sessions
        .get(model.index)
        .map(|session| Path::new(&session.workspace_path))
        .unwrap_or(model.workspace);
    let context = model
        .sidebar
        .grouping_context(active_workspace, model.index);
    let projects = crate::project_paths(model.sessions);
    let project_height = project_list_height(area.height, projects.len());
    let content = content_rows(model.sessions, model.sidebar, &context);
    let capacity = content_capacity(model.sidebar.mode, area.height, projects.len());

    let content_y = content_top_for(model.sidebar.mode, area.height, projects.len());
    if model.sidebar.mode == SidebarMode::Status {
        sidebar_row(
            frame,
            row(7),
            header_span(
                format!(
                    "⌂ {}{} ›",
                    i18n::tr("sidebar.projects_short", "项目"),
                    scroll_arrows(
                        model.sidebar.projects,
                        projects.len().saturating_sub(project_height)
                    )
                ),
                theme,
                true,
            ),
            Some(Hit::ProjectPicker),
            false,
            model,
            theme,
            hits,
        );
        hits.sidebar_projects = Some(Rect::new(
            area.x,
            area.y + 8,
            area.width - 1,
            project_height as u16,
        ));
        hits.sidebar_project_max = projects.len().saturating_sub(project_height);
        for (visible, (index, path)) in projects
            .iter()
            .enumerate()
            .skip(model.sidebar.projects.min(hits.sidebar_project_max))
            .take(project_height)
            .enumerate()
        {
            let name = project_display_name(path);
            sidebar_row(
                frame,
                row(8 + visible as u16),
                row_span(
                    name.clone(),
                    if Path::new(path) == active_workspace {
                        theme.fg(theme.text)
                    } else {
                        theme.fg(theme.text_dim)
                    },
                ),
                Some(Hit::ProjectPickerRow(index)),
                Path::new(path) == active_workspace,
                model,
                theme,
                hits,
            );
        }
    }
    if model.sidebar.mode == SidebarMode::Tabs {
        let mut x = area.x + 1;
        for (index, tab) in SidebarTab::ALL.iter().enumerate() {
            let selected = *tab == model.sidebar.tab;
            let label = format!(" {} ", tab.label_zh());
            let width = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
            let rect = Rect::new(x, area.y + 7, width.min(area.width.saturating_sub(1)), 1);
            let style = if selected {
                theme.fg(theme.on_accent).bg(theme.accent)
            } else {
                theme.fg(theme.text_mute).bg(theme.bg)
            };
            frame.render_widget(Paragraph::new(label).style(style), rect);
            hits.sidebar_rows.push((rect, Hit::SidebarTab(index)));
            x = x.saturating_add(width).saturating_add(1);
            if x >= area.right() {
                break;
            }
        }
    }

    let content_top = content_y;
    let content_bottom = area.height.saturating_sub(2);
    let visible_capacity = (content_bottom.saturating_sub(content_top) as usize).min(capacity);
    let scroll = model
        .sidebar
        .sessions
        .min(content.len().saturating_sub(visible_capacity));
    hits.sidebar_sessions = Some(Rect::new(
        area.x,
        area.y + content_top,
        area.width - 1,
        visible_capacity as u16,
    ));
    hits.sidebar_session_max = content.len().saturating_sub(visible_capacity);
    if content.is_empty() && visible_capacity > 0 {
        sidebar_row(
            frame,
            row(content_top),
            row_span(
                i18n::tr("sidebar.empty", "暂无会话"),
                theme.fg(theme.text_mute),
            ),
            None,
            false,
            model,
            theme,
            hits,
        );
    }
    for (offset, item) in content
        .iter()
        .skip(scroll)
        .take(visible_capacity)
        .enumerate()
    {
        let y = content_top + offset as u16;
        match item {
            ContentRow::Group { bucket, count } => {
                let collapsed = model.sidebar.is_group_collapsed(*bucket);
                let chevron = if collapsed { "▸" } else { "▾" };
                let title = bucket_title(*bucket);
                sidebar_row(
                    frame,
                    row(y),
                    header_span(format!("{chevron} {title} ({count})"), theme, true),
                    Some(Hit::SidebarGroup(*bucket)),
                    false,
                    model,
                    theme,
                    hits,
                );
            }
            ContentRow::Session { index } => {
                render_session_row(frame, row(y), *index, model, theme, hits);
            }
            ContentRow::Project { path, expanded } => {
                let chevron = if *expanded { "▾" } else { "▸" };
                let name = project_display_name(path);
                sidebar_row(
                    frame,
                    row(y),
                    row_span(
                        format!("{chevron} {name}"),
                        if Path::new(path) == active_workspace {
                            theme.fg(theme.text)
                        } else {
                            theme.fg(theme.text_dim)
                        },
                    ),
                    Some(Hit::SidebarProject(path.clone())),
                    false,
                    model,
                    theme,
                    hits,
                );
            }
        }
    }

    sidebar_row(
        frame,
        row(area.height - 2),
        row_span(
            format!("⚙ {}", i18n::tr("sidebar.settings", "设置")),
            theme.fg(theme.text),
        ),
        Some(Hit::SidebarSettings),
        model.settings_dialog.is_some(),
        model,
        theme,
        hits,
    );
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

fn render_session_row(
    frame: &mut Frame<'_>,
    area: Rect,
    index: usize,
    model: &FrameModel<'_>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let Some(session) = model.sessions.get(index) else {
        return;
    };
    let selected = index == model.index;
    let active_workspace = model
        .sessions
        .get(model.index)
        .map(|session| Path::new(&session.workspace_path))
        .unwrap_or(model.workspace);
    let placement = session_groups::placement(session, active_workspace);
    let title = display_title(session, index, model);
    let suffix = placement
        .foreign_project
        .then(|| project_display_name(&session.workspace_path))
        .filter(|name| !name.is_empty());
    let moving = placement.attention.is_some_and(AttentionKind::is_moving);
    let marker = if moving {
        format!("{} ", spinner(model.tick))
    } else if selected {
        "▸ ".to_owned()
    } else if let Some(kind) = placement.attention {
        format!("{} ", kind.marker())
    } else if model
        .pointer
        .is_some_and(|(col, row)| contains(area, col, row))
    {
        "· ".to_owned()
    } else {
        "  ".to_owned()
    };
    let star = if session.pinned { "★" } else { "☆" };
    let text_width = area.width.saturating_sub(4) as usize;
    let mut text = title;
    if let Some(suffix) = suffix {
        text.push_str(" · ");
        text.push_str(&suffix);
    }
    let text = ellipsize(&sanitize_title(&text), text_width);
    let style = if selected {
        theme
            .fg(theme.text)
            .bg(theme.bg_select)
            .add_modifier(Modifier::BOLD)
    } else {
        theme.fg(theme.text)
    };
    let marker_style = if placement.attention.is_some() || selected {
        theme.fg(theme.rose)
    } else {
        theme.fg(theme.text_dim)
    };
    let star_rect = Rect::new(area.x + area.width.saturating_sub(1), area.y, 1, 1);
    hits.sidebar_rows.push((star_rect, Hit::SidebarPin(index)));
    let star_style = if session.pinned {
        theme.fg(theme.rose)
    } else if model
        .pointer
        .is_some_and(|(col, row)| contains(star_rect, col, row))
    {
        theme.fg(theme.text_dim)
    } else {
        theme.fg(theme.hairline)
    };
    let spans = vec![
        Span::styled(marker, marker_style),
        Span::styled(text, style),
        Span::styled(star, star_style),
    ];
    sidebar_row(
        frame,
        area,
        spans,
        Some(Hit::SidebarSession(index)),
        selected,
        model,
        theme,
        hits,
    );
}

fn display_title(session: &SessionSummary, index: usize, model: &FrameModel<'_>) -> String {
    let projection_fallback =
        model
            .projection
            .filter(|_| index == model.index)
            .and_then(|projection| {
                projection.transcript.iter().find_map(|item| match item {
                    blora_session::TranscriptItem::User { text, .. } => {
                        fallback_title_from_text(text)
                    }
                    _ => None,
                })
            });
    let raw = model
        .projection
        .filter(|_| index == model.index)
        .and_then(|projection| projection.session.as_ref())
        .and_then(|session| session.title.as_deref())
        .or(session.title.as_deref())
        .map(str::trim)
        .filter(|title| !title.is_empty() && *title != "tui")
        .map(str::to_owned)
        .or(projection_fallback);
    if session.parent_session_id.is_some() {
        if let Some(role) = session_groups::child_role_label(raw.as_deref()) {
            return role;
        }
    }
    raw.unwrap_or_else(|| i18n::tr("session.untitled", "未命名会话"))
}

fn bucket_title(bucket: SessionBucket) -> String {
    let (key, fallback) = match bucket {
        SessionBucket::Pinned => ("sidebar.pinned", "置顶"),
        SessionBucket::Attention => ("sidebar.attention", "待处理"),
        SessionBucket::Recent => ("sidebar.recent", "最近会话"),
        SessionBucket::Child => ("sidebar.child", "子会话"),
        SessionBucket::Archived => ("sidebar.archived", "已归档"),
    };
    i18n::tr(key, fallback)
}

fn project_display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.to_owned())
}

fn scroll_arrows(offset: usize, max: usize) -> &'static str {
    match (offset > 0, offset < max) {
        (true, true) => " ▲▼",
        (true, false) => " ▲",
        (false, true) => " ▼",
        (false, false) => "",
    }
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
    let width = ((terminal.width as f64 * progress).round() as u16).clamp(1, terminal.width.max(1));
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
            frame.render_widget(Block::default().style(theme.on_glass()), area);
            render_sidebar(frame, sidebar_area, model, theme, &mut left_hits);
            hits.mobile_left_rows = left_hits.sidebar_rows;
            let close = Rect::new(area.x, area.y, 1, 1);
            frame.render_widget(Paragraph::new("×").style(theme.fg(theme.rose)), close);
            hits.mobile_drawer_close = Some(close);
            hits.mobile_drawer_dismiss = Some(Rect::new(
                area.right().saturating_sub(1),
                area.y,
                terminal
                    .right()
                    .saturating_sub(area.right().saturating_sub(1)),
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn child_and_archived_groups_start_collapsed_and_toggle_independently() {
        let mut sidebar = SidebarState::default();
        assert!(sidebar.is_group_collapsed(SessionBucket::Child));
        assert!(sidebar.is_group_collapsed(SessionBucket::Archived));
        assert!(!sidebar.is_group_collapsed(SessionBucket::Attention));
        sidebar.toggle_group(SessionBucket::Child);
        assert!(!sidebar.is_group_collapsed(SessionBucket::Child));
        assert!(sidebar.is_group_collapsed(SessionBucket::Archived));
    }

    #[test]
    fn project_expansion_toggles_by_path() {
        let mut sidebar = SidebarState::default();
        assert!(!sidebar.project_expanded("/repo/a"));
        sidebar.toggle_project("/repo/a");
        assert!(sidebar.project_expanded("/repo/a"));
        sidebar.toggle_project("/repo/a");
        assert!(!sidebar.project_expanded("/repo/a"));
    }
}

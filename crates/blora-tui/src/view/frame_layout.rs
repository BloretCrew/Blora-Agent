// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Main-frame vertical constraints and semantic region mapping.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::{Block, Paragraph};

use super::{FrameModel, HitMap, MobileDrawer, Theme, dim_region, render_mobile_drawer};

pub(super) struct FrameGeometry {
    pub terminal: Rect,
    /// Where the sidebar, sheet and right panel are laid out. Equal to
    /// `terminal` unless the Liquid desktop frames them in a window.
    pub workspace: Rect,
    pub content: Rect,
    pub sidebar: Option<Rect>,
    pub narrow: bool,
    pub right_narrow: bool,
    pub drawer: MobileDrawer,
}

#[cfg(test)]
pub(super) fn geometry(area: Rect, model: &FrameModel<'_>) -> FrameGeometry {
    geometry_in(area, area, model)
}

/// Responsive thresholds follow the terminal; regions follow the workspace.
pub(super) fn geometry_in(
    terminal: Rect,
    workspace: Rect,
    model: &FrameModel<'_>,
) -> FrameGeometry {
    let area = workspace;
    let narrow = terminal.width < 100 || terminal.height < 18;
    let right_narrow = terminal.width < 124 || terminal.height < 18;
    let drawer = match model.mobile_drawer {
        MobileDrawer::Left if narrow => MobileDrawer::Left,
        MobileDrawer::Right if right_narrow => MobileDrawer::Right,
        _ => MobileDrawer::None,
    };
    let (main, _) = model
        .right_panel
        .map_or((area, None), |panel| panel.regions(area));
    let (sidebar, mut content) = if narrow {
        (None, area)
    } else {
        model.sidebar.regions(main)
    };
    content.width = main.right().saturating_sub(content.x);
    FrameGeometry {
        terminal,
        workspace,
        content,
        sidebar,
        narrow,
        right_narrow,
        drawer,
    }
}

/// Height requested for the plan/subagent strip. A banner without a
/// transcript should not squeeze it out.
pub(super) fn requested_presence(
    model: &FrameModel<'_>,
    area_height: u16,
    terminal_width: u16,
) -> u16 {
    let wanted = super::presence::presence_height(model, area_height, terminal_width);
    if wanted == 0 {
        return 0;
    }
    let tiny = area_height < 11;
    let keep_approval = !model.pending.is_empty() && !tiny;
    let compact = area_height < 14 || terminal_width < 60;
    let chrome: u16 = if tiny {
        2
    } else if compact {
        4
    } else {
        6
    };
    let approval = u16::from(keep_approval);
    let minimum_body = chrome
        .saturating_add(approval)
        .saturating_add(if tiny || area_height < 22 { 2 } else { 4 })
        .saturating_add(1);
    let free = area_height.saturating_sub(minimum_body);
    wanted.min(free)
}

pub(super) struct FrameRegions {
    pub header: Rect,
    pub rule: Rect,
    pub transcript: Rect,
    pub approval: Option<Rect>,
    pub overlay: Option<Rect>,
    pub presence: Option<Rect>,
    pub composer: Rect,
    pub status: Rect,
    pub hints: Rect,
}

#[cfg(test)]
pub(super) fn split(
    area: Rect,
    tiny: bool,
    keep_approval: bool,
    extra: u16,
    presence: u16,
) -> FrameRegions {
    split_in(area, tiny, keep_approval, extra, presence, true, None)
}

/// Split the sheet. With `desktop` the header lives in the window title bar and
/// the hints in the dock, so the sheet only keeps a top padding row, the
/// transcript, the composer field (with rounded caps) and the status line.
#[allow(clippy::too_many_arguments)]
pub(super) fn split_in(
    area: Rect,
    tiny: bool,
    keep_approval: bool,
    extra: u16,
    presence: u16,
    show_hints: bool,
    desktop: Option<(Rect, Rect)>,
) -> FrameRegions {
    if let Some((header, hints)) = desktop {
        let mut constraints = [Constraint::Length(1); 7];
        let mut count = 0usize;
        constraints[count] = Constraint::Length(1);
        count += 1;
        constraints[count] = Constraint::Min(1);
        count += 1;
        if keep_approval {
            constraints[count] = Constraint::Length(1);
            count += 1;
        }
        if extra > 0 {
            constraints[count] = Constraint::Length(extra);
            count += 1;
        }
        if presence > 0 {
            constraints[count] = Constraint::Length(presence);
            count += 1;
        }
        constraints[count] = Constraint::Length(4);
        count += 1;
        constraints[count] = Constraint::Length(1);
        count += 1;
        let chunks = Layout::vertical(constraints[..count].iter().copied()).split(area);
        let mut index = 2;
        let approval = keep_approval.then(|| {
            index += 1;
            chunks[index - 1]
        });
        let overlay = (extra > 0).then(|| {
            index += 1;
            chunks[index - 1]
        });
        let presence = (presence > 0).then(|| {
            index += 1;
            chunks[index - 1]
        });
        return FrameRegions {
            header,
            rule: chunks[0],
            transcript: chunks[1],
            approval,
            overlay,
            presence,
            composer: chunks[index],
            status: chunks[index + 1],
            hints,
        };
    }
    let mut constraints = [Constraint::Length(1); 9];
    let mut count = 1usize;
    if !tiny {
        constraints[count] = Constraint::Length(1);
        count += 1;
    }
    constraints[count] = Constraint::Min(1);
    count += 1;
    if keep_approval {
        constraints[count] = Constraint::Length(1);
        count += 1;
    }
    if extra > 0 {
        constraints[count] = Constraint::Length(extra);
        count += 1;
    }
    if presence > 0 {
        constraints[count] = Constraint::Length(presence);
        count += 1;
    }
    constraints[count] = Constraint::Length(if tiny || area.height < 22 { 2 } else { 4 });
    count += 1;
    if !tiny {
        constraints[count] = Constraint::Length(1);
        count += 1;
    }
    if show_hints {
        constraints[count] = Constraint::Length(1);
        count += 1;
    }

    let chunks = Layout::vertical(constraints[..count].iter().copied()).split(area);
    let mut index = 0;
    let header = chunks[index];
    index += 1;
    let rule = if tiny {
        Rect::new(area.x, area.y, 0, 0)
    } else {
        let rect = chunks[index];
        index += 1;
        rect
    };
    let transcript = chunks[index];
    index += 1;
    let approval = if keep_approval {
        let rect = chunks[index];
        index += 1;
        Some(rect)
    } else {
        None
    };
    let overlay = if extra > 0 {
        let rect = chunks[index];
        index += 1;
        Some(rect)
    } else {
        None
    };
    let presence = if presence > 0 {
        let rect = chunks[index];
        index += 1;
        Some(rect)
    } else {
        None
    };
    let composer = chunks[index];
    index += 1;
    let status = if tiny {
        Rect::new(area.x, area.bottom(), 0, 0)
    } else {
        let rect = chunks[index];
        index += 1;
        rect
    };
    let hints = if show_hints {
        chunks[index]
    } else {
        Rect::new(area.x, area.bottom(), 0, 0)
    };

    FrameRegions {
        header,
        rule,
        transcript,
        approval,
        overlay,
        presence,
        composer,
        status,
        hints,
    }
}

/// A wide glyph painted by the underlying sheet may straddle the drawer's
/// left edge. Clearing only the drawer leaves its leading half behind, and
/// the terminal then swallows the drawer's first character on that row.
fn clear_wide_left_edge(buf: &mut ratatui::buffer::Buffer, area: Rect) {
    let Some(x) = area.x.checked_sub(1) else {
        return;
    };
    for y in area.y..area.bottom() {
        if let Some(cell) = buf.cell_mut((x, y))
            && unicode_width::UnicodeWidthStr::width(cell.symbol()) > 1
        {
            cell.set_symbol(" ");
        }
    }
}

pub(super) fn render_panels(
    frame: &mut Frame<'_>,
    model: &FrameModel<'_>,
    terminal_area: Rect,
    area: Rect,
    right_narrow: bool,
    drawer: MobileDrawer,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if let Some(panel) = model.right_panel {
        if panel.video_fullscreen() {
            frame.render_widget(ratatui::widgets::Clear, terminal_area);
            frame.render_widget(Block::default().style(theme.base()), terminal_area);
            panel.set_video_fullscreen_area(terminal_area);
            panel.draw(frame, model, terminal_area);
            hits.mobile_drawer_actions = panel.mobile_hits();
            hits.side_tool_summary_rows = panel.chat_tool_rows();
            return;
        }
    }

    if drawer == MobileDrawer::Right {
        let progress = model.drawer_progress.clamp(0.0, 1.0);
        let target_width = if terminal_area.width >= 20 {
            terminal_area.width.saturating_sub(4).min(48)
        } else {
            terminal_area.width
        };
        let width = (target_width as f64 * progress)
            .round()
            .clamp(0.0, f64::from(target_width)) as u16;
        let panel_area = Rect::new(
            terminal_area.right().saturating_sub(width),
            terminal_area.y,
            width,
            terminal_area.height,
        );
        let dismiss = Rect::new(
            terminal_area.x,
            terminal_area.y,
            panel_area.x.saturating_sub(terminal_area.x),
            terminal_area.height,
        );
        dim_region(frame.buffer_mut(), dismiss, progress * 0.68, theme);
        frame.render_widget(ratatui::widgets::Clear, panel_area);
        clear_wide_left_edge(frame.buffer_mut(), panel_area);
        frame.render_widget(Block::default().style(theme.base()), panel_area);
        if let Some(panel) = model.right_panel {
            panel.set_mobile_area(Some(panel_area));
            panel.draw(frame, model, panel_area);
            hits.mobile_drawer_actions = panel.mobile_hits();
            hits.side_tool_summary_rows = panel.chat_tool_rows();
        }
        hits.mobile_drawer_dismiss = Some(dismiss);
        // Mirror the tab-bar close control; fall back to a cell inside the terminal when
        // the panel (or its tab bar) is not wide enough to paint it yet.
        let close_from_tabs = hits
            .mobile_drawer_actions
            .iter()
            .find_map(|(rect, action)| {
                matches!(action, crate::right_panel::Action::CloseDrawer).then_some(*rect)
            });
        let close = close_from_tabs.unwrap_or_else(|| {
            let x = panel_area
                .right()
                .saturating_sub(1)
                .min(terminal_area.right().saturating_sub(1).max(terminal_area.x));
            Rect::new(x, terminal_area.y, 1, 1)
        });
        if close_from_tabs.is_none() {
            frame.render_widget(
                Paragraph::new("×").style(theme.fg(theme.rose).bg(theme.bg)),
                close,
            );
        }
        hits.mobile_drawer_close = Some(close);
    } else if let Some(panel) = model.right_panel {
        if !right_narrow {
            panel.set_mobile_area(None);
            panel.draw(frame, model, area);
        } else {
            panel.set_mobile_area(None);
        }
        hits.side_tool_summary_rows = panel.chat_tool_rows();
    }

    if drawer != MobileDrawer::None {
        render_mobile_drawer(
            frame,
            terminal_area,
            model,
            drawer,
            model.drawer_progress,
            theme,
            hits,
        );
    }
}

pub(super) fn render_sidebar_chrome(
    frame: &mut Frame<'_>,
    workspace: Rect,
    sidebar: Option<Rect>,
    narrow: bool,
    model: &FrameModel<'_>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if narrow {
        return;
    }
    let button = Rect::new(
        sidebar.map_or(workspace.x, |rect| rect.right().saturating_sub(4)),
        workspace.y + 1,
        3,
        1,
    );
    let hovered = model
        .pointer
        .is_some_and(|(col, row)| button.contains((col, row).into()));
    let fill = if hovered { theme.bg_select } else { theme.bg };
    frame.render_widget(
        Paragraph::new(if model.sidebar.collapsed {
            " › "
        } else {
            " ‹ "
        })
        .style(theme.fg(theme.text_dim).bg(fill).add_modifier(if hovered {
            ratatui::style::Modifier::BOLD
        } else {
            ratatui::style::Modifier::empty()
        })),
        button,
    );
    hits.sidebar_rows.push((button, super::Hit::SidebarToggle));
    hits.sidebar_divider = sidebar.map(|rect| Rect::new(rect.right() - 1, rect.y, 1, rect.height));
}

#[cfg(test)]
mod tests {
    use super::{geometry, split};
    use crate::view::{FrameModel, MobileDrawer, SidebarState};
    use ratatui::layout::Rect;

    #[test]
    fn semantic_regions_stay_ordered_with_optional_rows() {
        for (area, tiny, approval, overlay, presence) in [
            (Rect::new(0, 0, 80, 24), false, true, 3, 4),
            (Rect::new(0, 0, 40, 10), true, false, 1, 0),
            (Rect::new(4, 2, 120, 16), false, false, 0, 2),
        ] {
            let regions = split(area, tiny, approval, overlay, presence);
            assert_eq!(regions.header.y, area.y);
            assert!(regions.transcript.y >= regions.header.bottom());
            assert!(regions.composer.y >= regions.transcript.bottom());
            assert_eq!(regions.hints.bottom(), area.bottom());
            assert_eq!(regions.approval.is_some(), approval);
            assert_eq!(regions.overlay.is_some(), overlay > 0);
            assert_eq!(regions.presence.is_some(), presence > 0);
            if let Some(rect) = regions.presence {
                assert!(
                    rect.y
                        >= regions
                            .overlay
                            .map_or(regions.transcript.bottom(), |r| r.bottom())
                );
                assert!(regions.composer.y >= rect.bottom());
            }
            if tiny {
                assert_eq!(regions.rule.width, 0);
                assert_eq!(regions.status.height, 0);
            }
        }
    }

    #[test]
    fn responsive_geometry_only_activates_requested_drawers_at_thresholds() {
        let sessions = Vec::new();
        let workspace = std::path::Path::new(".");
        let sidebar = SidebarState::default();
        let model = FrameModel {
            suppress_cursor: false,
            dialog_stack: &[],
            workspace,
            sessions: &sessions,
            index: 0,
            sidebar: &sidebar,
            right_panel: None,
            mobile_drawer: MobileDrawer::Right,
            drawer_progress: 0.0,
            projection: None,
            pending: &[],
            input: "",
            status: "",
            notice: None,
            paste_preview: None,
            image_attachments: &[],
            image_zoom: None,
            passport_dialog: None,
            provider_dialog: None,
            add_provider_dialog: None,
            theme_dialog: None,
            connect_dialog: None,
            context_dialog: None,
            harness_dialog: None,
            mcp_dialog: None,
            permission_dialog: None,
            settings_dialog: None,
            tool_dialog: None,
            tool_detail_dialog: None,
            slash_hits: &[],
            slash_selected: 0,
            mentions: None,
            search: None,
            hide_tools: false,
            message_roles: true,
            scroll: 0,
            permission_mode: blora_policy::PermissionMode::Ask,
            model: "",
            provider: "",
            mode_menu: None,
            project_picker: None,
            folder_picker: None,
            question_dialog: None,
            session_picker: None,
            git_dialog: None,
            git_status: None,
            user_label: "",
            running: false,
            tick: 0,
            pointer: None,
            reduce_motion: false,
            text_selection: None,
        };
        let compact = geometry(Rect::new(0, 0, 123, 24), &model);
        assert!(compact.right_narrow);
        assert_eq!(compact.drawer, MobileDrawer::Right);
        assert!(!compact.narrow);
        let wide = geometry(Rect::new(0, 0, 124, 24), &model);
        assert!(!wide.right_narrow);
        assert_eq!(wide.drawer, MobileDrawer::None);
        assert_eq!(wide.terminal, Rect::new(0, 0, 124, 24));
        assert!(wide.content.width <= wide.terminal.width);
        let terminal = Rect::new(0, 0, 160, 40);
        let workspace = crate::view::liquid::workspace_area(terminal);
        let framed = super::geometry_in(terminal, workspace, &model);
        assert!(!framed.right_narrow && !framed.narrow);
        assert!(framed.content.x >= workspace.x && framed.content.right() <= workspace.right());
    }

    #[test]
    fn desktop_split_moves_header_and_hints_out_of_the_sheet() {
        let area = Rect::new(4, 3, 100, 30);
        let header = Rect::new(0, 2, 140, 1);
        let dock = Rect::new(0, 39, 140, 1);
        let regions = super::split_in(area, false, true, 2, 3, true, Some((header, dock)));
        assert_eq!(regions.header, header);
        assert_eq!(regions.hints, dock);
        assert_eq!(regions.rule.y, area.y);
        assert_eq!(regions.composer.height, 4);
        assert_eq!(regions.status.bottom(), area.bottom());
        assert!(regions.approval.is_some() && regions.overlay.is_some());
    }
}

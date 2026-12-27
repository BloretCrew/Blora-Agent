// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Main-frame orchestration: layout regions, render ordered content, and compose modals.

use super::*;

pub(super) fn draw(
    frame: &mut Frame<'_>,
    model: &FrameModel<'_>,
    transcript_cache: &mut TranscriptCache,
) -> HitMap {
    let theme = Theme::current();
    let full = frame.area();
    let desk = liquid::desktop(full);
    let geometry = frame_layout::geometry_in(full, desk.map_or(full, |desk| desk.workspace), model);
    let terminal_area = geometry.terminal;
    let workspace = geometry.workspace;
    let area = geometry.content;
    let sidebar = geometry.sidebar;
    let narrow = geometry.narrow;
    let right_narrow = geometry.right_narrow;
    let drawer = geometry.drawer;
    if let Some(desk) = desk {
        let buf = frame.buffer_mut();
        liquid::paint_wallpaper(buf, full, &theme);
        liquid::paint_shadow(buf, desk.window, &theme);
        liquid::paint_glass(buf, desk.window, liquid::Edge::Full, &theme);
        // The paper sheet sits inside the glass frame to the right of the
        // sidebar; the sidebar itself stays directly on the glass layer.
        let sheet_x = sidebar.map_or(area.x, |rect| rect.right());
        let sheet = Rect::new(
            sheet_x,
            workspace.y,
            workspace.right().saturating_sub(sheet_x),
            workspace.height,
        );
        liquid::paint_sheet(buf, sheet, &theme);
    } else {
        frame.render_widget(Block::default().style(theme.base()), workspace);
    }

    let overlay_plan = overlay_layout::OverlayLayout::plan(model, area.height, terminal_area.width);
    let mention_height = overlay_plan.mention_height;
    let overlay_visibility = overlay_plan.visibility;
    let show_slash = overlay_visibility.show_slash;
    let show_notice = overlay_visibility.show_notice;
    if model.notice.is_none() {
        model.sidebar.clear_notice();
    }
    let show_approval = !model.pending.is_empty();
    let tiny = area.height < 11;
    let keep_approval = show_approval && !tiny;

    let show_hints = show_slash || show_approval || model.running;
    let presence_height = frame_layout::requested_presence(model, area.height, terminal_area.width);
    let regions = frame_layout::split_in(
        area,
        tiny,
        keep_approval,
        overlay_plan.extra_height,
        presence_height,
        show_hints,
        desk.map(|desk| (desktop::header_rect(desk), desk.dock)),
    );
    let frame_layout::FrameRegions {
        header,
        rule,
        transcript,
        approval,
        overlay,
        presence: presence_rect,
        composer,
        status,
        hints,
    } = regions;

    let mut hits = HitMap {
        transcript: inset(transcript),
        composer: inset(composer),
        overlay: overlay.map(inset),
        notice: show_notice,
        slash_open: show_slash,
        mobile_drawer_active: drawer != MobileDrawer::None,
        ..HitMap::default()
    };
    if let Some(sidebar) = sidebar {
        render_sidebar(frame, sidebar, model, &theme, &mut hits);
        if desk.is_some() {
            // Sidebar sits on the window's glass layer rather than the sheet.
            liquid::recolor_bg(frame.buffer_mut(), sidebar, theme.bg, theme.glass);
            liquid::recolor_bg(
                frame.buffer_mut(),
                sidebar,
                theme.bg_select,
                theme.glass_select,
            );
        }
    }
    render_header(frame, header, model, &theme, &mut hits);
    if desk.is_some() {
        liquid::recolor_bg(frame.buffer_mut(), header, theme.bg, theme.glass);
        liquid::recolor_bg(frame.buffer_mut(), header, theme.bg_raised, theme.glass);
        desktop::render_window_controls(frame, desk.unwrap(), model, &theme, &mut hits);
    }
    frame_layout::render_sidebar_chrome(
        frame, workspace, sidebar, narrow, model, &theme, &mut hits,
    );
    if let Some(desk) = desk {
        // The collapse affordance on the glass sidebar uses glass tones too.
        if let Some(button) = hits
            .sidebar_rows
            .iter()
            .find_map(|(rect, hit)| matches!(hit, Hit::SidebarToggle).then_some(*rect))
        {
            liquid::recolor_bg(frame.buffer_mut(), button, theme.bg, theme.glass);
            liquid::recolor_bg(
                frame.buffer_mut(),
                button,
                theme.bg_select,
                theme.glass_select,
            );
        }
        desktop::render_topbar(frame, desk.topbar, model, &theme);
    }
    if !tiny && desk.is_none() {
        render_rule(frame, rule, &theme);
    }
    if let Some(dialog) = model.settings_dialog {
        let bottom = if desk.is_some() {
            workspace.bottom()
        } else {
            composer.bottom().max(status.bottom()).max(hints.bottom())
        };
        let page = Rect::new(
            transcript.x,
            transcript.y,
            transcript.width,
            bottom.saturating_sub(transcript.y),
        );
        let page_hits = render_settings_page(frame, page, model, dialog, &theme);
        // Settings is a page, not a modal: keep sidebar/header hits reachable
        // so the user can switch sessions while it is open, while background
        // transcript/composer hits stay blocked.
        hits.settings_rows = page_hits.settings_rows;
        hits.settings_tabs = page_hits.settings_tabs;
        hits.settings_channel_rows = page_hits.settings_channel_rows;
        hits.modal_area = page_hits.modal_area;
        hits.transcript = Rect::default();
        hits.composer = Rect::default();
        hits.overlay = None;
        hits.notice = false;
        hits.slash_open = false;
    } else {
        render_transcript(
            frame,
            transcript,
            model,
            &theme,
            &mut hits,
            transcript_cache,
        );
        if let Some(rect) = approval {
            render_approval(frame, rect, model, &theme, &mut hits);
        }
        if let Some(rect) = overlay {
            if show_slash {
                render_slash(frame, rect, model, &theme, &mut hits);
            } else if let Some(mentions) = model.mentions.filter(|_| mention_height > 0) {
                crate::conversation::render_mentions(frame, inset(rect), mentions, &theme);
            } else if let Some(body) = model.notice {
                render_scrollable_notice(frame, rect, body, &theme, model.sidebar);
            } else if let Some(body) = model.paste_preview {
                render_notice(frame, rect, body, &theme);
            }
        }
        if let Some(rect) = presence_rect {
            presence::render_presence(frame, rect, model, &theme);
        }
        render_composer(frame, composer, model, &theme, &mut hits);
        if !tiny {
            render_status(frame, status, model, &theme);
        }
        if desk.is_none() && show_hints && !hints.is_empty() {
            render_hints(frame, hints, model, &theme, &mut hits);
        }
    }
    if let Some(desk) = desk {
        desktop::render_dock(frame, desk.dock, model, &theme, &mut hits);
    }
    frame_layout::render_panels(
        frame,
        model,
        terminal_area,
        area,
        header,
        right_narrow,
        narrow,
        drawer,
        &theme,
        &mut hits,
    );
    modal_stack::render(frame, terminal_area, model, &theme, hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn liquid_desktop_paints_wallpaper_window_and_dock_hits() {
        let sessions = Vec::new();
        let sidebar = SidebarState::default();
        let model = FrameModel {
            suppress_cursor: false,
            dialog_stack: &[],
            workspace: std::path::Path::new("."),
            sessions: &sessions,
            index: 0,
            sidebar: &sidebar,
            right_panel: None,
            mobile_drawer: MobileDrawer::None,
            drawer_progress: 0.0,
            projection: None,
            pending: &[],
            input: "",
            status: "",
            notice: None,
            paste_preview: None,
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
            user_label: "tester",
            running: false,
            tick: 1,
            pointer: None,
            reduce_motion: false,
            text_selection: None,
        };
        let theme = Theme::current();
        let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
        let mut cache = TranscriptCache::default();
        let mut hits = HitMap::default();
        terminal
            .draw(|frame| hits = draw(frame, &model, &mut cache))
            .unwrap();
        let buf = terminal.backend().buffer();
        let desk = liquid::desktop(buf.area).unwrap();
        assert_eq!(liquid::workspace_area(buf.area), desk.workspace);
        // Wallpaper corner paints the wallpaper palette (not the sheet colour).
        assert_ne!(buf[(0, 5)].bg, theme.bg);
        // Sheet interior sits on the calm paper colour.
        assert_eq!(buf[(desk.window.x + 1, desk.chrome.y)].bg, theme.glass);
        // Red window control hit target quits and sits on the chrome row.
        let (close_rect, action) = hits
            .hints
            .iter()
            .find(|(_, action)| *action == HintAction::Quit)
            .expect("window close traffic light hit");
        assert_eq!(*action, HintAction::Quit);
        assert_eq!(close_rect.y, desk.chrome.y);
    }
}

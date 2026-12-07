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
    let geometry =
        frame_layout::geometry_in(full, desk.map_or(full, |desk| desk.workspace), model);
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
    }
    frame.render_widget(Block::default().style(theme.base()), workspace);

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

    let regions = frame_layout::split_in(
        area,
        tiny,
        keep_approval,
        overlay_plan.extra_height,
        desk.map(|desk| (desktop::header_rect(desk), desk.dock)),
    );
    let frame_layout::FrameRegions {
        header,
        rule,
        transcript,
        approval,
        overlay,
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
    }
    if let Some(settings) = model.settings_dialog {
        session_dialogs::render_settings_page(frame, area, model, settings, &theme, &mut hits);
        frame_layout::render_sidebar_chrome(
            frame,
            workspace,
            sidebar,
            narrow,
            model,
            &theme,
            &mut hits,
        );
    } else {
        render_header(frame, header, model, &theme, &mut hits);
        if desk.is_some() {
            // The header sits in the window title bar, on glass.
            let buf = frame.buffer_mut();
            liquid::recolor_bg(buf, header, theme.bg_select, theme.glass_select);
            liquid::recolor_bg(buf, header, theme.bg, theme.glass);
        }
        frame_layout::render_sidebar_chrome(
            frame,
            workspace,
            sidebar,
            narrow,
            model,
            &theme,
            &mut hits,
        );
        if !tiny && desk.is_none() {
            render_rule(frame, rule, &theme);
        }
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
        render_composer(frame, composer, model, &theme, &mut hits);
        if !tiny {
            render_status(frame, status, model, &theme);
        }
        if desk.is_some() {
            desktop::render_dock(frame, hints, model, &theme, &mut hits);
        } else {
            render_hints(frame, hints, model, &theme, &mut hits);
        }
    }
    if desk.is_some() {
        liquid::round_sheet(frame.buffer_mut(), area, &theme);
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
    if let Some(desk) = desk {
        desktop::render_topbar(frame, desk.topbar, model, &theme);
        desktop::render_window_controls(frame, desk, model, &theme, &mut hits);
    }
    modal_stack::render(frame, terminal_area, model, &theme, hits)
}

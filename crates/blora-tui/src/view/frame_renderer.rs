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
    let geometry = frame_layout::geometry(frame.area(), model);
    let terminal_area = geometry.terminal;
    let area = geometry.content;
    let sidebar = geometry.sidebar;
    let narrow = geometry.narrow;
    let right_narrow = geometry.right_narrow;
    let drawer = geometry.drawer;
    frame.render_widget(Block::default().style(theme.base()), terminal_area);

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

    let regions = frame_layout::split(area, tiny, keep_approval, overlay_plan.extra_height);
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
            terminal_area,
            sidebar,
            narrow,
            model,
            &theme,
            &mut hits,
        );
    } else {
        render_header(frame, header, model, &theme, &mut hits);
        frame_layout::render_sidebar_chrome(
            frame,
            terminal_area,
            sidebar,
            narrow,
            model,
            &theme,
            &mut hits,
        );
        if !tiny {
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
        render_hints(frame, hints, model, &theme, &mut hits);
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

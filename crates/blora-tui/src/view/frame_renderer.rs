// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Main-frame orchestration: layout regions, render ordered content, and compose modals.

use super::*;

pub(super) fn draw(
    frame: &mut Frame<'_>,
    model: &FrameModel<'_>,
    transcript_cache: &mut TranscriptCache,
) -> HitMap {
    draw_with_intro(frame, model, transcript_cache, false).0
}

pub(super) fn draw_with_intro(
    frame: &mut Frame<'_>,
    model: &FrameModel<'_>,
    transcript_cache: &mut TranscriptCache,
    collect_intro: bool,
) -> (HitMap, super::IntroRegions) {
    let theme = Theme::current();
    let full = frame.area();
    let geometry = frame_layout::geometry_in(full, full, model);
    let terminal_area = geometry.terminal;
    let workspace = geometry.workspace;
    let area = geometry.content;
    let sidebar = geometry.sidebar;
    let narrow = geometry.narrow;
    let right_narrow = geometry.right_narrow;
    let drawer = geometry.drawer;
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

    let show_hints = show_slash || show_approval || model.running;
    let presence_height = frame_layout::requested_presence(model, area.height, terminal_area.width);
    let regions = frame_layout::split_in(
        area,
        tiny,
        keep_approval,
        overlay_plan.extra_height,
        presence_height,
        show_hints,
        None,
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
    }
    let show_left_toggle = drawer != MobileDrawer::Left && (narrow || drawer != MobileDrawer::None);
    let show_right_toggle = drawer != MobileDrawer::Right && right_narrow;
    render_header(
        frame,
        header,
        model,
        &theme,
        &mut hits,
        show_left_toggle,
        show_right_toggle,
    );
    frame_layout::render_sidebar_chrome(
        frame, workspace, sidebar, narrow, model, &theme, &mut hits,
    );
    if !tiny {
        render_rule(frame, rule, &theme);
    }
    if let Some(dialog) = model.settings_dialog {
        let bottom = composer.bottom().max(status.bottom()).max(hints.bottom());
        let page = Rect::new(
            transcript.x,
            transcript.y,
            transcript.width,
            bottom.saturating_sub(transcript.y),
        );
        let page_hits = render_settings_page_with_options(
            frame,
            page,
            model,
            dialog,
            &theme,
            sidebar.is_none(),
        );
        // Settings is a page, not a modal: keep sidebar/header hits reachable
        // so the user can switch sessions while it is open, while background
        // transcript/composer hits stay blocked.
        hits.settings_rows = page_hits.settings_rows;
        hits.settings_tabs.extend(page_hits.settings_tabs);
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
        if show_hints && !hints.is_empty() {
            render_hints(frame, hints, model, &theme, &mut hits);
        }
    }
    frame_layout::render_panels(
        frame,
        model,
        terminal_area,
        area,
        right_narrow,
        drawer,
        &theme,
        &mut hits,
    );
    let intro = if collect_intro {
        let right_panel = if narrow || right_narrow || drawer == MobileDrawer::Right {
            None
        } else {
            model
                .right_panel
                .and_then(|panel| panel.regions(workspace).1)
                .filter(|rect| !rect.is_empty())
                .map(|rect| rect.intersection(workspace))
        };
        let middle = [approval, overlay, presence_rect]
            .into_iter()
            .flatten()
            .reduce(|acc, rect| acc.union(rect));
        super::IntroRegions {
            sidebar,
            header: if rule.height > 0 {
                header.union(rule)
            } else {
                header
            },
            transcript,
            middle,
            composer,
            status,
            hints,
            right_panel,
        }
    } else {
        super::IntroRegions::default()
    };
    let mut composed = modal_stack::render(frame, terminal_area, model, &theme, hits);
    if !composed.modal {
        let hovered = model.pointer.and_then(|(col, row)| {
            composed
                .image_rows
                .iter()
                .find(|(rect, _)| contains(*rect, col, row))
                .map(|(_, target)| target.clone())
        });
        if let Some(target) = hovered {
            super::render_hover_bubble(frame, model, &theme, &target);
            composed.hovered_image = Some(target);
        }
    }
    (composed, intro)
}

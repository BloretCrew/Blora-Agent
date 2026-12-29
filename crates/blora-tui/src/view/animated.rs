// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Animated modal rendering and cached layer composition.

use super::{
    DialogId, FrameModel, HitMap, Theme, TranscriptCache, blend_region, composite_fade,
    copy_region, dim_region, ease_backdrop_weight, paint_drop_shadow, render_layer, retheme_layer,
    snapshot_region,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Paragraph};

pub fn draw_animated(
    frame: &mut Frame<'_>,
    model: Option<&FrameModel<'_>>,
    transcript_cache: &mut TranscriptCache,
    visuals: &mut crate::dialogs::DialogVisuals,
    now: std::time::Instant,
    guide: Option<&mut crate::onboarding::Onboarding>,
    username: &str,
    logged_in: bool,
) -> HitMap {
    draw_animated_impl(
        frame,
        model,
        transcript_cache,
        visuals,
        now,
        guide,
        username,
        logged_in,
        None,
        false,
        None,
    )
}

pub fn draw_animated_with_content(
    frame: &mut Frame<'_>,
    model: Option<&FrameModel<'_>>,
    transcript_cache: &mut TranscriptCache,
    visuals: &mut crate::dialogs::DialogVisuals,
    now: std::time::Instant,
    guide: Option<&mut crate::onboarding::Onboarding>,
    username: &str,
    logged_in: bool,
    animation: &mut super::ContentAnimation,
    reduce_motion: bool,
) -> HitMap {
    draw_animated_impl(
        frame,
        model,
        transcript_cache,
        visuals,
        now,
        guide,
        username,
        logged_in,
        Some(animation),
        reduce_motion,
        None,
    )
}

pub fn draw_animated_with_content_and_exit_confirm(
    frame: &mut Frame<'_>,
    model: Option<&FrameModel<'_>>,
    transcript_cache: &mut TranscriptCache,
    visuals: &mut crate::dialogs::DialogVisuals,
    now: std::time::Instant,
    guide: Option<&mut crate::onboarding::Onboarding>,
    username: &str,
    logged_in: bool,
    animation: &mut super::ContentAnimation,
    reduce_motion: bool,
    exit_confirm: Option<usize>,
) -> HitMap {
    draw_animated_impl(
        frame,
        model,
        transcript_cache,
        visuals,
        now,
        guide,
        username,
        logged_in,
        Some(animation),
        reduce_motion,
        exit_confirm,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_animated_impl(
    frame: &mut Frame<'_>,
    model: Option<&FrameModel<'_>>,
    transcript_cache: &mut TranscriptCache,
    visuals: &mut crate::dialogs::DialogVisuals,
    now: std::time::Instant,
    mut guide: Option<&mut crate::onboarding::Onboarding>,
    username: &str,
    logged_in: bool,
    mut animation: Option<&mut super::ContentAnimation>,
    reduce_motion: bool,
    exit_confirm: Option<usize>,
) -> HitMap {
    let theme = Theme::current();
    let area = frame.area();
    let mut intro_regions = super::IntroRegions::default();
    let session_id = model
        .and_then(|model| model.projection)
        .and_then(|projection| projection.session.as_ref())
        .map(|session| session.id.as_str());
    let has_settings_page = model.is_some_and(|model| model.settings_dialog.is_some());
    let side_chat = model
        .and_then(|model| model.right_panel)
        .and_then(|panel| panel.side_chat_intro_target());
    let mut hits = if let Some(model) = model {
        let mut base = model.clone();
        base.dialog_stack = &[];
        base.suppress_cursor |= !visuals.layers.is_empty();
        let (base_hits, regions) =
            super::frame_renderer::draw_with_intro(frame, &base, transcript_cache, true);
        intro_regions = regions;
        base_hits
    } else {
        frame.render_widget(Block::default().style(theme.base()), area);
        frame.render_widget(
            Paragraph::new("终端较小，请扩大窗口；/onboarding 打开引导"),
            area,
        );
        HitMap::default()
    };
    let top_is_settings = model
        .as_ref()
        .is_some_and(|model| model.dialog_stack.last().copied() == Some(DialogId::Settings));
    let base_hits = top_is_settings.then(|| hits.clone());
    let count = visuals.layers.len();
    if model.as_ref().is_some_and(|model| model.suppress_cursor) && count == 0 {
        frame.set_cursor_position((area.x, area.y));
    }
    // Settings lives in the main conversation area, so it has no visual layer.
    let visible_layer = visuals
        .layers
        .iter()
        .any(|layer| layer.id != DialogId::Settings);
    if visible_layer {
        let depth: f64 = visuals
            .layers
            .iter()
            .filter(|layer| layer.id != DialogId::Settings)
            .map(|layer| ease_backdrop_weight(layer.weight(now)))
            .sum();
        dim_region(frame.buffer_mut(), area, depth, &theme);
    }
    let mut above: f64 = visuals
        .layers
        .iter()
        .filter(|layer| layer.id != DialogId::Settings)
        .map(|layer| layer.weight(now))
        .sum();
    let settings_index = visuals
        .layers
        .iter()
        .rposition(|layer| layer.id == DialogId::Settings);
    for index in 0..count {
        let is_settings = visuals.layers[index].id == DialogId::Settings;
        if is_settings {
            continue;
        }
        above -= visuals.layers[index].weight(now);
        let settings_above = settings_index.is_some_and(|settings| settings > index);
        let visual = &mut visuals.layers[index];
        let mut layer_hits = HitMap {
            modal: true,
            ..HitMap::default()
        };
        if visual.live() {
            // Live layers are drawn straight into the frame before being
            // composited from their snapshot. Restore the pre-draw frame so the
            // unshifted copy does not linger under the animated one.
            let weight = visual.weight(now).clamp(0.0, 1.0);
            let backup = (weight < 0.999).then(|| frame.buffer_mut().clone());
            let rect = if visual.id == DialogId::Onboarding {
                guide.as_deref_mut().map(|guide| {
                    guide.draw(frame, username, logged_in);
                    guide.render_area(area)
                })
            } else if let Some(model) = model {
                let mut layer_model = model.clone();
                if index + 1 != count || settings_above || is_settings {
                    layer_model.pointer = None;
                }
                layer_hits = render_layer(frame, area, &layer_model, visual.id, &theme);
                layer_hits.modal_area
            } else {
                None
            };
            visual.layer = rect.map(|rect| snapshot_region(frame.buffer_mut(), rect));
            visual.theme = Some(theme);
            if let Some(backup) = backup
                && rect.is_some()
            {
                copy_region(&backup, frame.buffer_mut());
            }
        }
        let weight = visual.weight(now).clamp(0.0, 1.0);
        let stack_retain = 0.72_f64.powf(above.max(0.0)).max(0.35);
        if let Some(raw) = visual.layer.as_mut() {
            if let Some(old) = visual.theme
                && old != theme
            {
                retheme_layer(raw, old, theme);
                visual.theme = Some(theme);
            }
            let layer = if stack_retain < 0.999 {
                let mut layer = raw.clone();
                let layer_area = layer.area;
                blend_region(&mut layer, layer_area, stack_retain, &theme);
                Some(layer)
            } else {
                None
            };
            let rect: Rect = raw.area;
            paint_drop_shadow(frame.buffer_mut(), rect, weight, &theme);
            let source = layer.as_ref().unwrap_or(raw);
            composite_fade(source, frame.buffer_mut(), weight, &theme);
        }
        hits = layer_hits;
    }
    if let Some(base_hits) = base_hits {
        hits = base_hits;
    }
    if let Some(selected) = exit_confirm {
        super::render_exit_confirm_dialog(
            frame,
            area,
            model.and_then(|model| model.pointer),
            selected,
            &theme,
            &mut hits,
        );
    }
    if let Some(animation) = animation.as_deref_mut() {
        let mut screen_regions = intro_regions;
        if session_id.is_some() && !has_settings_page {
            // The transcript slot reveals row by row via the session intro;
            // keep it out of the whole-region fade to avoid double fading.
            screen_regions.transcript = Rect::default();
        }
        animation.set_intro_regions(screen_regions);
        let mut targets = Vec::with_capacity(2);
        if let Some(session_id) = session_id {
            targets.push(super::SessionIntroTarget {
                id: session_id,
                region: (!has_settings_page && !intro_regions.transcript.is_empty())
                    .then_some(intro_regions.transcript),
            });
        }
        if let Some((id, region)) = side_chat.as_ref() {
            targets.push(super::SessionIntroTarget {
                id,
                region: Some(*region),
            });
        }
        animation.sync_session_intros(&targets, now, reduce_motion);
        animation.present(frame, now, reduce_motion);
    }
    hits
}

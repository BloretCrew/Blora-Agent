// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Animated modal rendering and cached layer composition.

use super::{
    DialogId, FrameModel, HitMap, Theme, TranscriptCache, blend_region, copy_region,
    copy_region_offset, dim_region, draw, ease_backdrop_weight, paint_drop_shadow, render_layer,
    retheme_layer, snapshot_region,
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
    mut guide: Option<&mut crate::onboarding::Onboarding>,
    username: &str,
    logged_in: bool,
) -> HitMap {
    let theme = Theme::current();
    let area = frame.area();
    let mut hits = if let Some(model) = model {
        let mut base = model.clone();
        base.dialog_stack = &[];
        base.suppress_cursor |= !visuals.layers.is_empty();
        draw(frame, &base, transcript_cache)
    } else {
        frame.render_widget(Block::default().style(theme.base()), area);
        frame.render_widget(
            Paragraph::new("终端较小，请扩大窗口；/onboarding 打开引导"),
            area,
        );
        HitMap::default()
    };
    let count = visuals.layers.len();
    if model.as_ref().is_some_and(|model| model.suppress_cursor) && count == 0 {
        frame.set_cursor_position((area.x, area.y));
    }
    let depth: f64 = visuals
        .layers
        .iter()
        .filter(|layer| layer.id != DialogId::Settings)
        .map(|layer| ease_backdrop_weight(layer.weight(now)))
        .sum();
    dim_region(frame.buffer_mut(), area, depth, &theme);
    for index in 0..count {
        if visuals.layers[index].id == DialogId::Settings {
            continue;
        }
        let above: f64 = visuals.layers[index + 1..]
            .iter()
            .filter(|layer| layer.id != DialogId::Settings)
            .map(|layer| layer.weight(now))
            .sum();
        let visual = &mut visuals.layers[index];
        let mut layer_hits = HitMap {
            modal: true,
            ..HitMap::default()
        };
        if visual.live() {
            // Live layers are drawn straight into the frame before being
            // composited from their snapshot. Restore the pre-draw frame so the
            // unshifted copy does not linger under the animated one.
            let backup = frame.buffer_mut().clone();
            let rect = if visual.id == DialogId::Onboarding {
                guide.as_deref_mut().map(|guide| {
                    guide.draw(frame, username, logged_in);
                    guide.render_area(area)
                })
            } else if let Some(model) = model {
                let mut layer_model = model.clone();
                if index + 1 != count {
                    layer_model.pointer = None;
                }
                layer_hits = render_layer(frame, area, &layer_model, visual.id, &theme);
                layer_hits.modal_area
            } else {
                None
            };
            visual.layer = rect.map(|rect| snapshot_region(frame.buffer_mut(), rect));
            visual.theme = Some(theme);
            if rect.is_some() {
                copy_region(&backup, frame.buffer_mut());
            }
        }
        if let Some(raw) = &visual.layer {
            let mut layer = raw.clone();
            if let Some(old) = visual.theme {
                retheme_layer(&mut layer, old, theme);
            }
            let rect: Rect = layer.area;
            let weight = visual.weight(now).clamp(0.0, 1.0);
            let dy = ((1.0 - weight) * 2.0).round() as i16;
            let shifted_rect = Rect::new(
                rect.x,
                rect.y.saturating_add(dy.max(0) as u16),
                rect.width,
                rect.height,
            );
            paint_drop_shadow(frame.buffer_mut(), shifted_rect, weight, &theme);
            let retain = (0.72_f64.powf(above.max(0.0)) * (0.35 + 0.65 * weight)).max(0.35);
            if retain < 0.999 {
                blend_region(&mut layer, rect, retain, &theme);
            }
            copy_region_offset(&layer, frame.buffer_mut(), dy);
        }
        hits = layer_hits;
    }
    hits
}

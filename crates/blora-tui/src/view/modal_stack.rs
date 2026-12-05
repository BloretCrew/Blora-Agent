// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Rendering and hit-map composition for the active modal dialog stack.

use super::{DialogId, FrameModel, HitMap, Theme, dim_region, render_layer};
use ratatui::Frame;
use ratatui::layout::Rect;

pub(super) fn render(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    theme: &Theme,
    mut hits: HitMap,
) -> HitMap {
    let modal_count = model
        .dialog_stack
        .iter()
        .filter(|id| **id != DialogId::Settings)
        .count();
    dim_region(
        frame.buffer_mut(),
        area,
        modal_count as f64,
        theme,
    );
    for (index, id) in model.dialog_stack.iter().copied().enumerate() {
        if id == DialogId::Settings {
            continue;
        }
        if id == DialogId::Onboarding {
            hits = HitMap {
                modal: true,
                ..HitMap::default()
            };
            continue;
        }
        let mut layer_model = model.clone();
        if index + 1 < model.dialog_stack.len() {
            layer_model.pointer = None;
        }
        let dialog_hits = render_layer(frame, area, &layer_model, id, theme);
        if let Some(rect) = dialog_hits.modal_area {
            dim_region(
                frame.buffer_mut(),
                rect,
                (model.dialog_stack.len() - index - 1) as f64,
                theme,
            );
        }
        hits = dialog_hits;
    }
    hits
}

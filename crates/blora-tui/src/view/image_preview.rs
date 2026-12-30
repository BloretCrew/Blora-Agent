// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Floating image hover bubble and enlarged image preview dialog.

use super::*;
use crate::terminal_image;
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use std::path::PathBuf;
use unicode_width::UnicodeWidthStr;

/// State of the centered enlarged image preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageZoomDialog {
    pub path: PathBuf,
    pub label: String,
    pub fullscreen: bool,
}

impl ImageZoomDialog {
    pub fn new(target: ImageTarget) -> Self {
        Self {
            path: target.path,
            label: target.label,
            fullscreen: false,
        }
    }
}

pub(crate) fn render_hover_bubble(
    frame: &mut Frame<'_>,
    model: &FrameModel<'_>,
    theme: &Theme,
    target: &ImageTarget,
) {
    if model.image_zoom.is_some() {
        return;
    }
    let Some(pointer) = model.pointer else {
        return;
    };
    let full = frame.area();
    if full.width < 12 || full.height < 5 {
        return;
    }
    let max_cols = terminal_image::preview_cols();
    let max_rows = terminal_image::preview_rows();
    let is_video = target.kind == ImageKind::Video;
    let rendered = if is_video {
        crate::video::render_preview_poster(&target.path, max_cols, max_rows)
    } else {
        terminal_image::render_preview_image(&target.path, max_cols, max_rows)
    };
    let (image_cols, image_rows, image_lines) = match rendered.as_ref() {
        Some(image) => (image.cols, image.rows, image.lines()),
        None => (0, 0, Vec::new()),
    };
    let inner_width = if image_cols > 0 {
        image_cols
            .max(24)
            .min(usize::from(full.width.saturating_sub(4)).max(1))
    } else {
        24usize.min(usize::from(full.width.saturating_sub(4)).max(1))
    };
    let max_inner_height = usize::from(full.height.saturating_sub(4)).max(1);
    let rows = image_rows.min(max_inner_height.saturating_sub(1));
    let inner_height = if rendered.is_some() {
        rows + 1
    } else {
        2.min(max_inner_height)
    };
    let bubble_width = u16::try_from(inner_width + 2)
        .unwrap_or(full.width)
        .min(full.width);
    let bubble_height = u16::try_from(inner_height + 2)
        .unwrap_or(full.height)
        .min(full.height);
    let prefer_above = pointer.1 >= full.y.saturating_add(bubble_height + 1);
    let y = if prefer_above {
        pointer.1.saturating_sub(bubble_height + 1)
    } else {
        pointer
            .1
            .saturating_add(2)
            .min(full.bottom().saturating_sub(bubble_height))
    };
    let y = y.clamp(full.y, full.bottom().saturating_sub(bubble_height));
    let x = if pointer.0.saturating_add(bubble_width).saturating_add(2) <= full.right() {
        pointer.0.saturating_add(2)
    } else {
        pointer.0.saturating_sub(bubble_width)
    };
    let x = x.clamp(full.x, full.right().saturating_sub(bubble_width));
    let area = Rect::new(x, y, bubble_width, bubble_height);
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.fg(theme.hairline))
        .style(theme.base().bg(theme.bg_raised));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let title = if is_video {
        let info = crate::video::probe_cached(&target.path)
            .map(|info| crate::video::video_info_label(&info))
            .filter(|label| !label.is_empty());
        match info {
            Some(info) => format!("{} · {} · 点击播放", target.label, info),
            None => format!("{} · 点击播放", target.label),
        }
    } else {
        format!("{} · 点击放大", target.label)
    };
    let header = Line::from(Span::styled(
        ellipsize(&title, usize::from(inner.width)),
        theme.fg(theme.text).add_modifier(Modifier::BOLD),
    ));
    let mut lines = vec![header];
    if rendered.is_some() {
        for line in image_lines
            .into_iter()
            .take(usize::from(inner.height.saturating_sub(1)))
        {
            lines.push(line);
        }
    } else {
        lines.push(Line::from(Span::styled(
            ellipsize(
                if is_video {
                    "无法读取视频封面（Enter 内嵌播放或点击外部播放）"
                } else {
                    "无法读取图片预览"
                },
                usize::from(inner.width),
            ),
            theme.dim(),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines).style(theme.base().bg(theme.bg_raised)),
        inner,
    );
}

pub(crate) fn render_zoom_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    pointer: Option<(u16, u16)>,
    dialog: &ImageZoomDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let max_cols = if dialog.fullscreen {
        usize::from(area.width.saturating_sub(4)).max(20)
    } else {
        usize::from(area.width.saturating_sub(12)).max(20)
    };
    let max_rows = if dialog.fullscreen {
        usize::from(area.height.saturating_sub(4)).max(3)
    } else {
        usize::from(area.height.saturating_sub(10)).max(3)
    };
    let rendered = terminal_image::render_zoomed_image(&dialog.path, max_cols, max_rows);
    let (image_cols, image_rows, image_lines) = match rendered.as_ref() {
        Some(image) => (image.cols, image.rows, Some(image.lines())),
        None => (0, 0, None),
    };
    let compact_width = if image_cols > 0 {
        u16::try_from(image_cols + 8)
            .unwrap_or(area.width)
            .max(32)
            .min(area.width.saturating_sub(4))
    } else {
        40u16.min(area.width.saturating_sub(4))
    };
    let compact_height = if image_rows > 0 {
        u16::try_from(image_rows + 4)
            .unwrap_or(area.height)
            .max(5)
            .min(area.height.saturating_sub(2))
    } else {
        7u16.min(area.height.saturating_sub(2))
    };
    let modal = if dialog.fullscreen {
        dialog_outer(area, compact_width, compact_height, true, false).unwrap_or(area)
    } else {
        let Some(modal) = dialog_outer(area, compact_width, compact_height, false, false) else {
            return;
        };
        modal
    };
    let mut local_hits = HitMap::default();
    let title = format!("图片预览 · {} · 绿色按钮切换全屏", dialog.label);
    let title = ellipsize(&title, usize::from(modal.width.saturating_sub(12).max(8)));
    let inner = paint_dialog_frame(frame, modal, &title, pointer, theme, &mut local_hits);
    hits.modal = true;
    hits.modal_area = Some(modal);
    hits.traffic_lights = local_hits.traffic_lights;
    if inner.height < 3 {
        return;
    }
    let body = Rect::new(
        inner.x,
        inner.y.saturating_add(1),
        inner.width,
        inner.height.saturating_sub(2),
    );
    if let Some(image_lines) = image_lines {
        let draw_cols = u16::try_from(image_cols)
            .unwrap_or(body.width)
            .min(body.width);
        let draw_rows = u16::try_from(image_rows)
            .unwrap_or(body.height)
            .min(body.height);
        let draw_area = Rect::new(
            body.x
                .saturating_add(body.width.saturating_sub(draw_cols) / 2),
            body.y
                .saturating_add(body.height.saturating_sub(draw_rows) / 2),
            draw_cols,
            draw_rows,
        );
        let lines = image_lines
            .into_iter()
            .take(usize::from(draw_rows))
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(lines).style(theme.base().bg(theme.bg)),
            draw_area,
        );
    } else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                ellipsize(
                    &format!("无法读取图片：{}", dialog.path.display()),
                    usize::from(body.width),
                ),
                theme.dim(),
            )))
            .style(theme.base()),
            body,
        );
    }
    let hint = if dialog.fullscreen {
        "Esc / 点击任意处关闭 · 绿色按钮退出全屏"
    } else {
        "Esc / 点击任意处关闭 · 绿色按钮全屏"
    };
    let hint_width = hint.width();
    let hint_row = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    let pad = usize::from(hint_row.width).saturating_sub(hint_width) / 2;
    frame.render_widget(
        Paragraph::new(format!("{}{hint}", " ".repeat(pad))).style(theme.mute()),
        hint_row,
    );
}

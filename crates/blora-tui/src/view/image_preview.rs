// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Floating image hover bubble and enlarged image preview dialog.

use super::*;
use crate::terminal_image;
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use unicode_width::UnicodeWidthStr;

/// State of the centered enlarged image preview.
pub struct ImageZoomDialog {
    pub path: PathBuf,
    pub label: String,
    pub fullscreen: bool,
    gif: Option<ZoomGif>,
    gif_failed: bool,
    gif_dims: Option<(u32, u32)>,
    pub(super) frame: Option<Arc<terminal_image::RenderedImage>>,
}

struct ZoomGif {
    playback: crate::video::GifPlayback,
    cols: usize,
    rows: usize,
    paused: bool,
}

impl ImageZoomDialog {
    pub fn new(target: ImageTarget) -> Self {
        Self {
            path: target.path,
            label: target.label,
            fullscreen: false,
            gif: None,
            gif_failed: false,
            gif_dims: None,
            frame: None,
        }
    }

    fn is_gif(&self) -> bool {
        crate::video::is_gif_path(&self.path)
    }

    pub(crate) fn is_animating(&self) -> bool {
        self.gif.as_ref().is_some_and(|gif| !gif.paused)
    }

    pub(crate) fn poll_animation(&mut self, area: Rect, now: Instant, reduce_motion: bool) -> bool {
        if !self.is_gif() || self.gif_failed {
            return false;
        }
        let dims = match self.gif_dims {
            Some(dims) => dims,
            None => match image::image_dimensions(&self.path) {
                Ok((width, height)) if width > 0 && height > 0 => {
                    self.gif_dims = Some((width, height));
                    (width, height)
                }
                _ => {
                    self.gif_failed = true;
                    return false;
                }
            },
        };
        let (max_cols, max_rows) = if self.fullscreen {
            let controls = u16::from(area.height > 1);
            (
                usize::from(area.width).max(1),
                usize::from(area.height.saturating_sub(controls)).max(1),
            )
        } else {
            (
                usize::from(area.width.saturating_sub(12)).max(20),
                usize::from(area.height.saturating_sub(10)).max(3),
            )
        };
        let (cols, rows) = terminal_image::grid_for_fill(dims.0, dims.1, max_cols, max_rows);
        if self
            .gif
            .as_ref()
            .is_none_or(|gif| gif.cols != cols || gif.rows != rows)
        {
            match crate::video::GifPlayback::load(
                &self.path,
                cols,
                rows,
                0,
                terminal_image::ImageProtocol::Unicode,
            ) {
                Some(playback) => {
                    self.frame = playback.current_frame();
                    self.gif = Some(ZoomGif {
                        playback,
                        cols,
                        rows,
                        paused: reduce_motion,
                    });
                    return true;
                }
                None => {
                    self.gif_failed = true;
                    return false;
                }
            }
        }
        let Some(gif) = self.gif.as_mut() else {
            return false;
        };
        gif.paused = reduce_motion;
        if gif.paused {
            return false;
        }
        if let Some(frame) = gif.playback.poll(now) {
            self.frame = Some(frame);
            return true;
        }
        false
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
    let is_gif = crate::video::is_gif_path(&target.path);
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
    } else if is_gif {
        format!("{} · 动图 · 点击放大", target.label)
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
    if dialog.fullscreen {
        render_zoom_fullscreen(frame, area, pointer, dialog, theme, hits);
        return;
    }
    let max_cols = usize::from(area.width.saturating_sub(12)).max(20);
    let max_rows = usize::from(area.height.saturating_sub(10)).max(3);
    let rendered = dialog
        .frame
        .as_ref()
        .map(Arc::clone)
        .or_else(|| terminal_image::render_zoomed_image(&dialog.path, max_cols, max_rows));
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
    let Some(modal) = dialog_outer(area, compact_width, compact_height, false, false) else {
        return;
    };
    let mut local_hits = HitMap::default();
    let kind = if dialog.is_gif() {
        "动图预览"
    } else {
        "图片预览"
    };
    let title = format!("{kind} · {} · 绿色按钮切换全屏", dialog.label);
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
    let hint_row = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    draw_zoom_control_row(
        frame,
        hint_row,
        "Esc / 点击任意处关闭",
        false,
        pointer,
        theme,
        hits,
    );
}

fn render_zoom_fullscreen(
    frame: &mut Frame<'_>,
    area: Rect,
    pointer: Option<(u16, u16)>,
    dialog: &ImageZoomDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(theme.base().bg(theme.bg)), area);
    hits.modal = true;
    hits.modal_area = Some(area);
    let controls_height = u16::from(area.height > 1);
    let body = Rect::new(
        area.x,
        area.y,
        area.width,
        area.height.saturating_sub(controls_height),
    );
    let rendered = dialog.frame.as_ref().map(Arc::clone).or_else(|| {
        terminal_image::render_zoomed_image(
            &dialog.path,
            usize::from(body.width),
            usize::from(body.height),
        )
    });
    if let Some(image) = rendered.as_ref() {
        let draw_cols = u16::try_from(image.cols)
            .unwrap_or(body.width)
            .min(body.width);
        let draw_rows = u16::try_from(image.rows)
            .unwrap_or(body.height)
            .min(body.height);
        if draw_cols > 0 && draw_rows > 0 {
            let draw_area = Rect::new(
                body.x
                    .saturating_add(body.width.saturating_sub(draw_cols) / 2),
                body.y
                    .saturating_add(body.height.saturating_sub(draw_rows) / 2),
                draw_cols,
                draw_rows,
            );
            let lines = image
                .lines()
                .into_iter()
                .take(usize::from(draw_rows))
                .collect::<Vec<_>>();
            frame.render_widget(
                Paragraph::new(lines).style(theme.base().bg(theme.bg)),
                draw_area,
            );
        }
    } else if body.height > 0 {
        let message = ellipsize(
            &format!("无法读取图片：{}", dialog.path.display()),
            usize::from(body.width),
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(message, theme.dim())))
                .style(theme.base().bg(theme.bg)),
            Rect::new(body.x, body.y + body.height / 2, body.width, 1),
        );
    }
    if controls_height > 0 {
        let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        let kind = if dialog.is_gif() {
            "动图预览"
        } else {
            "图片预览"
        };
        draw_zoom_control_row(
            frame,
            row,
            &format!("{kind} · {}", dialog.label),
            true,
            pointer,
            theme,
            hits,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_zoom_control_row(
    frame: &mut Frame<'_>,
    row: Rect,
    text: &str,
    fullscreen: bool,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if row.width == 0 || row.height == 0 {
        return;
    }
    if fullscreen {
        frame.render_widget(
            Paragraph::new(" ".repeat(usize::from(row.width)))
                .style(theme.base().bg(theme.bg_raised)),
            row,
        );
    }
    let toggle_label = if fullscreen {
        "[退出全屏]"
    } else {
        "[全屏]"
    };
    let close_label = "[关闭]";
    let toggle_width = toggle_label.width() as u16;
    let close_width = close_label.width() as u16;
    let mut right = row.right();
    let toggle_rect = if toggle_width <= row.width {
        right = right.saturating_sub(toggle_width);
        Rect::new(right, row.y, toggle_width, 1)
    } else {
        Rect::default()
    };
    let close_rect = if toggle_rect.width > 0 {
        right = right.saturating_sub(1);
        if close_width <= right.saturating_sub(row.x) {
            right = right.saturating_sub(close_width);
            Rect::new(right, row.y, close_width, 1)
        } else {
            Rect::default()
        }
    } else if close_width <= row.width {
        right = right.saturating_sub(close_width);
        Rect::new(right, row.y, close_width, 1)
    } else {
        Rect::default()
    };
    let text_width = right.saturating_sub(row.x).saturating_sub(1);
    if text_width > 0 {
        let style = if fullscreen {
            theme.fg(theme.text_dim).bg(theme.bg_raised)
        } else {
            theme.mute()
        };
        frame.render_widget(
            Paragraph::new(ellipsize(text, usize::from(text_width))).style(style),
            Rect::new(row.x, row.y, text_width, 1),
        );
    }
    if toggle_rect.width > 0 {
        draw_zoom_button(frame, toggle_rect, toggle_label, pointer, fullscreen, theme);
        hits.image_zoom_toggle = Some(toggle_rect);
    }
    if close_rect.width > 0 {
        draw_zoom_button(frame, close_rect, close_label, pointer, fullscreen, theme);
        hits.image_zoom_close = Some(close_rect);
    }
}

fn draw_zoom_button(
    frame: &mut Frame<'_>,
    rect: Rect,
    label: &str,
    pointer: Option<(u16, u16)>,
    fullscreen: bool,
    theme: &Theme,
) {
    let hovered = pointer.is_some_and(|(column, row)| {
        column >= rect.x && column < rect.right() && row >= rect.y && row < rect.bottom()
    });
    let base = if fullscreen {
        theme.fg(theme.rose).bg(theme.bg_raised)
    } else {
        theme.fg(theme.rose)
    };
    let style = if hovered {
        base.bg(theme.bg_select).add_modifier(Modifier::BOLD)
    } else {
        base
    };
    frame.render_widget(Paragraph::new(label.to_owned()).style(style), rect);
}

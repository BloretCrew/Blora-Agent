// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! File-pane rendering: tabs, explorer, editor/preview viewport, search bar.

use crate::right_panel::editor::Editor;
use crate::right_panel::{Action, RightPanel, layout};
use crate::terminal_image::{self, RenderedImage};
use crate::video::{format_duration, video_info_label};
use crate::{i18n, theme::Theme};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    widgets::{Block, Borders, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

use super::MediaKind;
use crate::right_panel::document_picker::draw_search_field;

impl RightPanel {
    pub(in crate::right_panel) fn draw_files(
        &self,
        frame: &mut Frame<'_>,
        pointer: Option<(u16, u16)>,
        mut body: Rect,
        hits: &mut Vec<(Rect, Action)>,
        editor_focus: bool,
        suppress_cursor: bool,
        theme: Theme,
    ) -> Option<Rect> {
        if body.height == 0 || body.width == 0 {
            return None;
        }
        let mut ordered_hits = Vec::new();
        let files = &self.files;
        self.explorer_area.set(None);
        if editor_focus && body.width >= 72 && files.preview_path.is_some() {
            let explorer = Rect::new(body.x, body.y, (body.width / 4).clamp(18, 28), body.height);
            self.explorer_area.set(Some(explorer));
            frame.render_widget(
                Block::default()
                    .borders(Borders::RIGHT)
                    .border_style(theme.fg(theme.hairline)),
                explorer,
            );
            let count = explorer.height.saturating_sub(1) as usize;
            let start = files.selected.saturating_sub(count.saturating_sub(1));
            let has_above = start > 0;
            let has_below = start + count < files.entries.len();
            let header_label = match (self.explorer_focused, has_above, has_below) {
                (true, true, true) => "● 文件 ▲▼ / F6编辑",
                (true, true, false) => "● 文件 ▲ / F6编辑",
                (true, false, true) => "● 文件 ▼ / F6编辑",
                (true, false, false) => "● 文件 / F6编辑",
                (false, true, true) => "文件 ▲▼ / F6聚焦",
                (false, true, false) => "文件 ▲ / F6聚焦",
                (false, false, true) => "文件 ▼ / F6聚焦",
                (false, false, false) => "文件 / F6聚焦",
            };
            frame.render_widget(
                Paragraph::new(header_label).style(theme.fg(theme.rose)),
                Rect::new(explorer.x, explorer.y, explorer.width.saturating_sub(1), 1),
            );
            for (row, (index, entry)) in files
                .entries
                .iter()
                .enumerate()
                .skip(start)
                .take(count)
                .enumerate()
            {
                let rect = Rect::new(
                    explorer.x,
                    explorer.y + row as u16 + 1,
                    explorer.width.saturating_sub(1),
                    1,
                );
                let name = entry.path.file_name().unwrap_or_default().to_string_lossy();
                let active_file = files.preview_path.as_ref() == Some(&entry.path);
                let row_hovered = layout::hovered(rect, pointer);
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} {}{} {}",
                        if index == files.selected { "›" } else { " " },
                        "  ".repeat(
                            entry
                                .path
                                .strip_prefix(&files.directory)
                                .unwrap_or(&entry.path)
                                .components()
                                .count()
                                .saturating_sub(1)
                        ),
                        if entry.directory {
                            if files.expanded.contains(&entry.path) {
                                "▾"
                            } else {
                                "▸"
                            }
                        } else {
                            " "
                        },
                        name,
                    ))
                    .style(if active_file {
                        theme
                            .fg(theme.rose)
                            .bg(theme.bg_select)
                            .add_modifier(Modifier::BOLD)
                    } else if row_hovered {
                        theme.fg(theme.text).bg(theme.bg_select)
                    } else {
                        theme.fg(theme.text)
                    }),
                    rect,
                );
                ordered_hits.push((rect, Action::File(index)));
            }
            body.x += explorer.width;
            body.width = body.width.saturating_sub(explorer.width);
        }
        let tabs_y = body.y;
        if !files.documents.is_empty() && body.height >= 4 {
            let arrows =
                files.documents.len() > (body.width / 12).max(1) as usize && body.width > 4;
            let tabs_width = body.width.saturating_sub(if arrows { 4 } else { 0 });
            if arrows {
                for (offset, label, backwards) in [(0, "‹", true), (2, "›", false)] {
                    let rect = Rect::new(body.right() - 4 + offset, tabs_y, 2, 1);
                    frame.render_widget(Paragraph::new(label).style(theme.fg(theme.rose)), rect);
                    ordered_hits.push((rect, Action::DocumentCycle(backwards)));
                }
            }
            let capacity = (tabs_width / 12).max(1) as usize;
            let count = files.documents.len().min(capacity);
            let start = files
                .active_document
                .unwrap_or(0)
                .saturating_sub(count.saturating_sub(1));
            let tab_width = (tabs_width / count as u16).max(1);
            for (visible, (index, document)) in files
                .documents
                .iter()
                .enumerate()
                .skip(start)
                .take(count)
                .enumerate()
            {
                let x = body.x + visible as u16 * tab_width;
                let width = if visible + 1 == count {
                    (body.x + tabs_width).saturating_sub(x)
                } else {
                    tab_width.min(body.right().saturating_sub(x))
                };
                let rect = Rect::new(x, tabs_y, width, 1);
                let name = document
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                let dirty = document.editor.as_ref().is_some_and(Editor::dirty)
                    || files.active_document == Some(index) && files.dirty();
                let selected = files.active_document == Some(index);
                let close_rect = Rect::new(
                    rect.right().saturating_sub(1),
                    rect.y,
                    u16::from(width > 1),
                    1,
                );
                let tab_hovered = layout::hovered(rect, pointer);
                frame.render_widget(
                    Paragraph::new(layout::clip(
                        &format!(
                            "{}{}{}{}",
                            if visible == 0 && start > 0 {
                                "‹ "
                            } else {
                                ""
                            },
                            name,
                            if dirty { " •" } else { "" },
                            if visible + 1 == count && start + count < files.documents.len() {
                                " ›"
                            } else {
                                ""
                            }
                        ),
                        width.saturating_sub(2) as usize,
                    ))
                    .style(if selected {
                        theme
                            .fg(theme.rose)
                            .bg(theme.bg_select)
                            .add_modifier(Modifier::BOLD)
                    } else if tab_hovered {
                        theme.fg(theme.text).bg(theme.bg_select)
                    } else {
                        theme.fg(theme.text_dim)
                    }),
                    rect,
                );
                ordered_hits.push((rect, Action::Document(document.path.clone())));
                if width > 1 {
                    let close_hovered = layout::hovered(close_rect, pointer);
                    frame.render_widget(
                        Paragraph::new("×").style(if close_hovered {
                            theme
                                .fg(theme.rose)
                                .bg(theme.bg_select)
                                .add_modifier(Modifier::BOLD)
                        } else if selected {
                            theme.fg(theme.text_dim).bg(theme.bg_select)
                        } else {
                            theme.fg(theme.text_dim)
                        }),
                        close_rect,
                    );
                    ordered_hits.push((close_rect, Action::CloseDocument(document.path.clone())));
                }
            }
        }
        let top = if files.documents.is_empty() || body.height < 4 {
            body.y
        } else {
            body.y + 1
        };
        let save_width = body.width.min(9);
        let back = Rect::new(body.x, top, body.width.saturating_sub(save_width), 1);
        let path = files.preview_path.as_ref().unwrap_or(&files.directory);
        let relative = path.strip_prefix(&files.root).unwrap_or(path);
        let label = if relative.as_os_str().is_empty() {
            files.root.display().to_string()
        } else {
            format!("/{}", relative.display())
        };
        frame.render_widget(
            Paragraph::new(format!(
                "‹ {}{}",
                label,
                if files.dirty() { " *" } else { "" }
            ))
            .style(theme.fg(theme.rose)),
            back,
        );
        ordered_hits.push((
            back,
            if files.preview_path.is_some() {
                Action::Explorer
            } else {
                Action::Back
            },
        ));
        let button = Rect::new(back.right(), top, save_width, 1);
        let editing = files.editor.is_some();
        let button_style = if layout::hovered(button, pointer) {
            theme
                .fg(theme.rose)
                .bg(theme.bg_select)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.fg(theme.rose)
        };
        frame.render_widget(
            Paragraph::new(if editing {
                i18n::tr("right.file_save", "[保存 ^S]")
            } else {
                i18n::tr("right.file_refresh", "[刷新 r]")
            })
            .style(button_style),
            button,
        );
        ordered_hits.push((
            button,
            if editing {
                Action::FileSave
            } else {
                Action::Refresh
            },
        ));
        let mut content = Rect::new(
            body.x,
            top + 1,
            body.width,
            body.bottom().saturating_sub(top + 2),
        );
        let find_view = files.editor.as_ref().and_then(Editor::find_view);
        let goto_view = files.editor.as_ref().and_then(Editor::goto_view);
        let search_bar = if editing && (find_view.is_some() || goto_view.is_some()) {
            let rows = if find_view.as_ref().is_some_and(|view| view.replace) {
                2
            } else {
                1
            };
            let bar = Rect::new(
                content.x,
                content.y,
                content.width,
                rows.min(content.height),
            );
            content.y += bar.height;
            content.height = content.height.saturating_sub(bar.height);
            Some(bar)
        } else {
            None
        };
        let mut position;
        if editing {
            let editor = files.editor.as_ref().expect("checked editor");
            let dark = theme.is_dark();
            let total = editor.line_count();
            let view_rows = content.height as usize;
            let max = total.saturating_sub(view_rows);
            files.max_scroll.set(max);
            let offset = files.scroll.min(max);
            let digits = (total.max(1)).ilog10() as usize + 1;
            let gutter = (digits as u16 + 1).min(content.width);
            let has_scrollbar = total > view_rows && view_rows > 0 && content.width > gutter + 4;
            let scrollbar_w = u16::from(has_scrollbar);
            let width = content.width.saturating_sub(gutter + scrollbar_w);
            let max_width = editor.max_width(dark);
            files
                .max_horizontal
                .set(max_width.saturating_sub(width as usize));
            let horizontal = files.horizontal.min(files.max_horizontal.get() + 1);
            editor.set_viewport_rows(view_rows);
            editor.ensure_viewport(offset, view_rows.max(1), dark);
            let (cursor_row, cursor_column) = editor.position();
            let (thumb_start, thumb_len) = if has_scrollbar {
                let len = ((view_rows * view_rows) / total.max(1)).clamp(1, view_rows);
                let top_pos = if max == 0 {
                    0
                } else {
                    (offset * (view_rows.saturating_sub(len))) / max
                };
                (top_pos, len)
            } else {
                (0, 0)
            };
            let mut num_buf = String::with_capacity(digits + 1);
            for row in 0..view_rows {
                let index = offset + row;
                let y = content.y + row as u16;
                if index >= total {
                    if gutter > 1 {
                        use std::fmt::Write as _;
                        num_buf.clear();
                        let _ = write!(&mut num_buf, "{:>digits$}", "~");
                        frame.render_widget(
                            Paragraph::new(num_buf.as_str()).style(theme.fg(theme.hairline)),
                            Rect::new(content.x, y, gutter.saturating_sub(1), 1),
                        );
                    }
                    continue;
                }
                let number = Rect::new(content.x, y, gutter.saturating_sub(1), 1);
                let num_style = if index == cursor_row {
                    theme.fg(theme.rose).add_modifier(Modifier::BOLD)
                } else {
                    theme.fg(theme.text_dim)
                };
                {
                    use std::fmt::Write as _;
                    num_buf.clear();
                    let _ = write!(&mut num_buf, "{:>digits$}", index + 1);
                }
                frame.render_widget(Paragraph::new(num_buf.as_str()).style(num_style), number);
                let text = Rect::new(content.x + gutter, y, width, 1);
                frame.render_widget(
                    Paragraph::new(editor.render_line(
                        index,
                        width as usize,
                        horizontal,
                        dark,
                        &theme,
                    )),
                    text,
                );
                if has_scrollbar {
                    let is_thumb = row >= thumb_start && row < thumb_start + thumb_len;
                    frame.render_widget(
                        Paragraph::new(if is_thumb { "┃" } else { "│" }).style(theme.fg(
                            if is_thumb {
                                theme.text_dim
                            } else {
                                theme.hairline
                            },
                        )),
                        Rect::new(content.right() - 1, y, 1, 1),
                    );
                }
            }
            if let Some(bar) = search_bar {
                if let Some(goto) = goto_view {
                    draw_search_field(
                        frame,
                        Rect::new(bar.x, bar.y, bar.width, 1),
                        "行: ",
                        goto,
                        goto.len(),
                        !suppress_cursor && self.focused && files.pending_leave.is_none(),
                    );
                } else if let Some(view) = find_view.as_ref() {
                    let replacement_row = view.replace && view.focus_replace;
                    for row in 0..bar.height {
                        let replacing = row == 1 || (bar.height == 1 && replacement_row);
                        let active = replacing == replacement_row;
                        let label = if replacing { "替: " } else { "找: " };
                        let (value, cursor) = if replacing {
                            (view.replacement, view.replacement_cursor)
                        } else {
                            (view.query, view.query_cursor)
                        };
                        draw_search_field(
                            frame,
                            Rect::new(bar.x, bar.y + row, bar.width, 1),
                            label,
                            value,
                            cursor,
                            !suppress_cursor
                                && self.focused
                                && active
                                && files.pending_leave.is_none(),
                        );
                    }
                }
            }
            let (row, column) = (cursor_row, cursor_column);
            let display_column = editor.display_column(editor.cursor());
            let sel_badge = editor
                .selected_text()
                .map(|s| format!(" · 选中 {}字", s.chars().count()))
                .unwrap_or_default();
            let scroll_badge = if total > view_rows && max > 0 {
                if offset == 0 {
                    " · Top".to_owned()
                } else if offset >= max {
                    " · Bot".to_owned()
                } else {
                    format!(" · {}%", (offset * 100) / max)
                }
            } else {
                String::new()
            };
            position = format!(
                "{}{} {}:{}{}{} · {}",
                editor.language(),
                if editor.dirty() { " *" } else { "" },
                row + 1,
                column + 1,
                sel_badge,
                scroll_badge,
                "^S保存 ^F查找 ^P快开 ^W关 F6树 F11专注"
            );
            if goto_view.is_some() {
                position = "Enter跳转 Esc关闭".into();
            } else if let Some(view) = find_view.as_ref() {
                let current = view.current.map_or(0, |index| index + 1);
                let case_badge = if view.case_sensitive { " [Aa]" } else { "" };
                position = if view.replace {
                    format!(
                        "{current}/{}{} Tab切换 Enter替换 ^Enter全部 Esc关闭",
                        view.matches, case_badge
                    )
                } else {
                    format!(
                        "{current}/{}{} Enter下一处 Shift+Enter上一处 Esc关闭",
                        view.matches, case_badge
                    )
                };
            }
            if !suppress_cursor
                && self.focused
                && !self.explorer_focused
                && find_view.is_none()
                && goto_view.is_none()
                && files.comparison.is_none()
                && files.pending_leave.is_none()
                && row >= offset
                && row - offset < content.height as usize
                && display_column >= horizontal
                && display_column - horizontal < width as usize
            {
                frame.set_cursor_position((
                    content.x + gutter + (display_column - horizontal) as u16,
                    content.y + (row - offset) as u16,
                ));
            }
            if !files.message.is_empty() {
                position = format!("{} · {position}", files.message);
            }
        } else if let Some(media) = files.media.as_ref() {
            files.max_scroll.set(0);
            files.max_horizontal.set(0);
            let media_label = files
                .preview_path
                .as_ref()
                .and_then(|path| path.file_name())
                .or_else(|| media.path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            match media.kind {
                MediaKind::Image => {
                    files
                        .media_viewport
                        .set((content.width as usize, content.height as usize));
                    let gif = files.gif.as_ref();
                    let rendered = if let Some(gif) = gif {
                        gif.frame.clone()
                    } else {
                        terminal_image::render_preview_image(
                            &media.path,
                            content.width as usize,
                            content.height as usize,
                        )
                    };
                    let mut parts = vec![if gif.is_some() {
                        "动图".to_owned()
                    } else {
                        "图片".to_owned()
                    }];
                    if let Some((width, height)) = media.dimensions {
                        parts.push(format!("{width}x{height}"));
                    }
                    parts.push(format_media_size(media.size));
                    if rendered.is_some() {
                        parts.push("点击放大".to_owned());
                    }
                    let zoom_action = Action::MediaZoom {
                        path: media.path.clone(),
                        label: media_label,
                    };
                    let mut buttons: Vec<(&str, Action)> = Vec::new();
                    if let Some(gif) = gif {
                        if gif.paused {
                            parts.push("已暂停".to_owned());
                            buttons.push(("[播放]", Action::MediaToggle));
                        } else {
                            buttons.push(("[暂停]", Action::MediaToggle));
                        }
                    }
                    buttons.push(("[放大]", zoom_action.clone()));
                    if let Some(image) = rendered.as_ref() {
                        let area = draw_rendered_media(frame, content, image);
                        if !area.is_empty() {
                            ordered_hits.push((area, zoom_action.clone()));
                        }
                    } else {
                        draw_media_message(frame, content, "无法读取图片预览", &theme);
                    }
                    if !files.message.is_empty() {
                        parts.insert(0, files.message.clone());
                    }
                    if body.height > 1 {
                        let row = Rect::new(body.x, body.bottom() - 1, body.width, 1);
                        draw_status_with_buttons(
                            frame,
                            row,
                            &parts.join(" · "),
                            &buttons,
                            pointer,
                            &theme,
                            &mut ordered_hits,
                        );
                    }
                    position = String::new();
                }
                MediaKind::Video => {
                    let controls_row = (body.height > 1)
                        .then(|| Rect::new(body.x, body.bottom() - 1, body.width, 1));
                    let info_row = (body.height > 2)
                        .then(|| Rect::new(body.x, body.bottom() - 2, body.width, 1));
                    let media_content = if info_row.is_some() {
                        Rect::new(
                            content.x,
                            content.y,
                            content.width,
                            content.height.saturating_sub(1),
                        )
                    } else {
                        content
                    };
                    files
                        .media_viewport
                        .set((media_content.width as usize, media_content.height as usize));
                    if let Some(rendered) =
                        files.video.as_ref().and_then(|video| video.frame.as_ref())
                    {
                        let _ = draw_rendered_media(frame, media_content, rendered);
                    } else {
                        let hint = files
                            .video
                            .as_ref()
                            .and_then(|video| video.error.clone())
                            .unwrap_or_else(|| {
                                if files.video.as_ref().is_some_and(|video| !video.paused) {
                                    "正在加载视频…".to_owned()
                                } else {
                                    "按 Space 播放".to_owned()
                                }
                            });
                        draw_media_message(frame, media_content, &hint, &theme);
                    }
                    if !media_content.is_empty() {
                        ordered_hits.push((media_content, Action::MediaToggle));
                    }
                    let (position_ms, finished, playing) =
                        files.video.as_ref().map_or((0, false, false), |video| {
                            (video.position_ms, video.finished, video.is_playing())
                        });
                    let duration_ms = media.info.as_ref().map_or(0, |info| info.duration_ms);
                    let time = if duration_ms > 0 {
                        format!(
                            "{}/{}",
                            format_duration(position_ms),
                            format_duration(duration_ms)
                        )
                    } else {
                        format_duration(position_ms)
                    };
                    let action = if playing {
                        "播放中"
                    } else if finished {
                        "已结束"
                    } else {
                        "已暂停"
                    };
                    let info_label = media
                        .info
                        .as_ref()
                        .map(video_info_label)
                        .filter(|label| !label.is_empty())
                        .map(|label| format!(" · {label}"))
                        .unwrap_or_default();
                    let mut info = format!("视频 {time}{info_label} · {action}");
                    let has_error = files
                        .video
                        .as_ref()
                        .is_some_and(|video| video.error.is_some());
                    if let Some(error) = files.video.as_ref().and_then(|video| video.error.as_ref())
                    {
                        info = format!("{error} · {info}");
                    }
                    if !files.message.is_empty() {
                        info = format!("{} · {info}", files.message);
                    }
                    if let Some(row) = info_row {
                        frame.render_widget(
                            Paragraph::new(layout::clip(&info, usize::from(row.width))).style(
                                if has_error || !files.message.is_empty() {
                                    theme.fg(theme.rust)
                                } else {
                                    theme.fg(theme.text_dim)
                                },
                            ),
                            row,
                        );
                    }
                    if let Some(row) = controls_row {
                        frame.render_widget(
                            Paragraph::new(" ".repeat(usize::from(row.width)))
                                .style(theme.base().bg(theme.bg_raised)),
                            row,
                        );
                        let toggle_label = if playing {
                            "[⏸]"
                        } else if finished {
                            "[↻]"
                        } else {
                            "[▶]"
                        };
                        let buttons: Vec<(&str, Action)> = if row.width >= 34 {
                            vec![
                                (toggle_label, Action::MediaToggle),
                                ("[-5s]", Action::MediaSeek(-super::SEEK_STEP_MS)),
                                ("[+5s]", Action::MediaSeek(super::SEEK_STEP_MS)),
                                ("[↻]", Action::MediaReplay),
                                ("[外部]", Action::MediaExternal),
                                ("[全屏]", Action::MediaFullscreen),
                            ]
                        } else if row.width >= 21 {
                            vec![
                                (toggle_label, Action::MediaToggle),
                                ("[↻]", Action::MediaReplay),
                                ("[外部]", Action::MediaExternal),
                                ("[全屏]", Action::MediaFullscreen),
                            ]
                        } else if row.width >= 15 {
                            vec![
                                (toggle_label, Action::MediaToggle),
                                ("[↻]", Action::MediaReplay),
                                ("[全屏]", Action::MediaFullscreen),
                            ]
                        } else {
                            vec![
                                (toggle_label, Action::MediaToggle),
                                ("[全屏]", Action::MediaFullscreen),
                            ]
                        };
                        let _ = draw_button_row(
                            frame,
                            row,
                            &buttons,
                            pointer,
                            &theme,
                            &mut ordered_hits,
                            true,
                        );
                    }
                    position = String::new();
                }
                MediaKind::Audio => {
                    files
                        .media_viewport
                        .set((content.width as usize, content.height as usize));
                    draw_media_message(
                        frame,
                        content,
                        "音频文件 · 按 o 或点击使用外部播放器",
                        &theme,
                    );
                    if !content.is_empty() {
                        ordered_hits.push((content, Action::MediaExternal));
                    }
                    if body.height > 1 {
                        let row = Rect::new(body.x, body.bottom() - 1, body.width, 1);
                        let mut status = format!("音频 · {}", format_media_size(media.size));
                        if !files.message.is_empty() {
                            status = format!("{} · {status}", files.message);
                        }
                        draw_status_with_buttons(
                            frame,
                            row,
                            &status,
                            &[("[外部播放]", Action::MediaExternal)],
                            pointer,
                            &theme,
                            &mut ordered_hits,
                        );
                    }
                    position = String::new();
                }
            }
        } else if let Some(preview_text) = files.preview.as_deref() {
            let dark = theme.is_dark();
            let preview_path = files.preview_path.as_deref().unwrap_or(&files.directory);
            let mut cache = files.preview_cache.borrow_mut();
            if cache
                .as_ref()
                .is_none_or(|cached| !cached.matches(preview_path, preview_text))
            {
                *cache = Some(super::editor::Preview::new(
                    preview_path,
                    preview_text.to_owned(),
                    dark,
                ));
            }
            let preview = cache.as_ref().expect("preview cache populated");
            let total = preview.line_count();
            let view_rows = content.height as usize;
            let max = total.saturating_sub(view_rows);
            files.max_scroll.set(max);
            let offset = files.scroll.min(max);
            let digits = (total.max(1)).ilog10() as usize + 1;
            let gutter = (digits as u16 + 1).min(content.width);
            let has_scrollbar = total > view_rows && view_rows > 0 && content.width > gutter + 4;
            let scrollbar_w = u16::from(has_scrollbar);
            let width = content.width.saturating_sub(gutter + scrollbar_w);
            let max_width = preview.max_width(dark);
            files
                .max_horizontal
                .set(max_width.saturating_sub(width as usize));
            let horizontal = files.horizontal.min(files.max_horizontal.get());
            preview.ensure_viewport(offset, view_rows.max(1), dark);
            let (thumb_start, thumb_len) = if has_scrollbar {
                let len = ((view_rows * view_rows) / total.max(1)).clamp(1, view_rows);
                let top_pos = if max == 0 {
                    0
                } else {
                    (offset * (view_rows.saturating_sub(len))) / max
                };
                (top_pos, len)
            } else {
                (0, 0)
            };
            let mut num_buf = String::with_capacity(digits + 1);
            for row in 0..view_rows {
                let index = offset + row;
                let y = content.y + row as u16;
                if index >= total {
                    if gutter > 1 {
                        use std::fmt::Write as _;
                        num_buf.clear();
                        let _ = write!(&mut num_buf, "{:>digits$}", "~");
                        frame.render_widget(
                            Paragraph::new(num_buf.as_str()).style(theme.fg(theme.hairline)),
                            Rect::new(content.x, y, gutter.saturating_sub(1), 1),
                        );
                    }
                    continue;
                }
                let number = Rect::new(content.x, y, gutter.saturating_sub(1), 1);
                {
                    use std::fmt::Write as _;
                    num_buf.clear();
                    let _ = write!(&mut num_buf, "{:>digits$}", index + 1);
                }
                frame.render_widget(
                    Paragraph::new(num_buf.as_str()).style(theme.fg(theme.text_dim)),
                    number,
                );
                let text = Rect::new(content.x + gutter, y, width, 1);
                frame.render_widget(
                    Paragraph::new(preview.render_line(index, width as usize, horizontal, &theme)),
                    text,
                );
                if has_scrollbar {
                    let is_thumb = row >= thumb_start && row < thumb_start + thumb_len;
                    let bar_char = if is_thumb { "┃" } else { "│" };
                    let bar_style = if is_thumb {
                        theme.fg(theme.rose)
                    } else {
                        theme.fg(theme.hairline)
                    };
                    frame.render_widget(
                        Paragraph::new(bar_char).style(bar_style),
                        Rect::new(content.x + gutter + width, y, 1, 1),
                    );
                }
            }
            let scroll_badge = if total > view_rows && max > 0 {
                if offset == 0 {
                    " · Top".to_owned()
                } else if offset >= max {
                    " · Bot".to_owned()
                } else {
                    format!(" · {}%", (offset * 100) / max)
                }
            } else {
                String::new()
            };
            position = format!(
                "{} · 只读 {}/{}{}",
                preview.language(),
                offset + 1,
                total,
                scroll_badge
            );
            if !files.message.is_empty() {
                position = format!("{} · {position}", files.message);
            }
        } else if !files.message.is_empty() {
            frame.render_widget(
                Paragraph::new(files.message.as_str()).wrap(Wrap { trim: false }),
                content,
            );
            position = String::new();
        } else {
            let start = files
                .selected
                .saturating_sub(content.height.saturating_sub(1) as usize);
            for (row, (index, entry)) in files
                .entries
                .iter()
                .enumerate()
                .skip(start)
                .take(content.height as usize)
                .enumerate()
            {
                let rect = Rect::new(content.x, content.y + row as u16, content.width, 1);
                let label = format!(
                    "{} {}{}",
                    if index == files.selected { "›" } else { " " },
                    entry.path.file_name().unwrap_or_default().to_string_lossy(),
                    if entry.directory { "/" } else { "" }
                );
                let style = if index == files.selected || layout::hovered(rect, pointer) {
                    theme.fg(theme.rose).bg(theme.hairline)
                } else {
                    theme.fg(theme.text)
                };
                frame.render_widget(Paragraph::new(label).style(style), rect);
                ordered_hits.push((rect, Action::File(index)));
            }
            position = format!(
                "{} / {}",
                if files.entries.is_empty() {
                    0
                } else {
                    files.selected + 1
                },
                files.entries.len()
            );
        }
        if body.height > 1 && !position.is_empty() {
            let msg_lower = files.message.to_ascii_lowercase();
            let status_style = if !files.message.is_empty()
                && (files.message.contains("失败")
                    || files.message.contains("错误")
                    || msg_lower.contains("error")
                    || msg_lower.contains("failed"))
            {
                theme.fg(theme.rust)
            } else {
                theme.fg(theme.text_dim)
            };
            frame.render_widget(
                Paragraph::new(position).style(status_style),
                Rect::new(body.x, body.bottom() - 1, body.width, 1),
            );
        }
        if let Some(comparison) = &files.comparison {
            hits.clear();
            frame.render_widget(Block::default().style(theme.base()), body);
            let header = Rect::new(body.x, body.y, body.width, body.height.min(2));
            frame.render_widget(
                Paragraph::new("磁盘差异 · Esc保留草稿\nR重新加载并丢弃草稿 · ↑↓滚动")
                    .style(theme.fg(theme.rose)),
                header,
            );
            if header.height > 0 {
                hits.push((
                    Rect::new(header.x, header.y, header.width, 1),
                    Action::CompareKeep,
                ));
            }
            if header.height > 1 {
                hits.push((
                    Rect::new(header.x, header.y + 1, header.width, 1),
                    Action::CompareReload,
                ));
            }
            let diff = Rect::new(
                body.x,
                header.bottom(),
                body.width,
                body.height.saturating_sub(header.height),
            );
            for (row, line) in comparison
                .lines
                .iter()
                .skip(comparison.scroll)
                .take(diff.height as usize)
                .enumerate()
            {
                let style = if line.starts_with('+') {
                    theme.fg(theme.rose).bg(theme.hairline)
                } else if line.starts_with('-') {
                    theme.fg(theme.text_dim).add_modifier(Modifier::CROSSED_OUT)
                } else {
                    theme.fg(theme.text)
                };
                frame.render_widget(
                    Paragraph::new(line.as_str()).style(style),
                    Rect::new(diff.x, diff.y + row as u16, diff.width, 1),
                );
            }
            return None;
        }
        if files.pending_leave.is_some() {
            frame.render_widget(Block::default().style(theme.base()), content);
            frame.render_widget(
                Paragraph::new("有未保存修改").style(theme.fg(theme.rose)),
                Rect::new(content.x, content.y, content.width, content.height.min(1)),
            );
            let labels = [
                (
                    i18n::tr("right.file_confirm_save", "[S 保存]"),
                    Action::FileConfirm(true),
                ),
                (
                    i18n::tr("right.file_confirm_discard", "[D 放弃]"),
                    Action::FileConfirm(false),
                ),
                (
                    i18n::tr("right.file_confirm_cancel", "[C 取消]"),
                    Action::FileCancel,
                ),
            ];
            if (2..4).contains(&content.height) {
                let row = Rect::new(content.x, content.bottom() - 1, content.width, 1);
                let areas = ratatui::layout::Layout::horizontal(
                    [ratatui::layout::Constraint::Ratio(1, 3); 3],
                )
                .split(row);
                for ((label, action), area) in labels.into_iter().zip(areas.iter().copied()) {
                    frame.render_widget(Paragraph::new(label).style(theme.fg(theme.rose)), area);
                    ordered_hits.push((area, action));
                }
                prepend_file_hits(hits, &ordered_hits);
                return None;
            }
            for (index, (label, action)) in labels.into_iter().enumerate() {
                if index + 1 >= content.height as usize {
                    break;
                }
                let rect = Rect::new(content.x, content.y + index as u16 + 1, content.width, 1);
                frame.render_widget(Paragraph::new(label).style(theme.fg(theme.rose)), rect);
                ordered_hits.push((rect, action));
            }
            if !files.message.is_empty() && content.height > 7 {
                frame.render_widget(
                    Paragraph::new(files.message.as_str()).wrap(Wrap { trim: false }),
                    Rect::new(content.x, content.y + 7, content.width, content.height - 7),
                );
            }
        }
        prepend_file_hits(hits, &ordered_hits);
        files.editor.as_ref().map(|_| content)
    }

    pub(in crate::right_panel) fn draw_video_fullscreen(
        &self,
        frame: &mut Frame<'_>,
        pointer: Option<(u16, u16)>,
        area: Rect,
        hits: &mut Vec<(Rect, Action)>,
        theme: Theme,
    ) {
        if area.is_empty() {
            return;
        }
        let files = &self.files;
        let Some(media) = files.media.as_ref() else {
            return;
        };
        frame.render_widget(Block::default().style(theme.base()), area);
        files.max_scroll.set(0);
        files.max_horizontal.set(0);
        let controls_row =
            (area.height > 1).then(|| Rect::new(area.x, area.bottom() - 1, area.width, 1));
        let content = Rect::new(
            area.x,
            area.y,
            area.width,
            area.height
                .saturating_sub(u16::from(controls_row.is_some())),
        );
        files
            .media_viewport
            .set((content.width as usize, content.height as usize));
        let mut ordered_hits = Vec::new();
        if let Some(row) = controls_row {
            frame.render_widget(
                Paragraph::new(" ".repeat(usize::from(row.width)))
                    .style(theme.base().bg(theme.bg_raised)),
                row,
            );
            ordered_hits.push((row, Action::MediaChrome));
        }
        if let Some(rendered) = files.video.as_ref().and_then(|video| video.frame.as_ref()) {
            let _ = draw_rendered_media(frame, content, rendered);
        } else {
            let hint = files
                .video
                .as_ref()
                .and_then(|video| video.error.clone())
                .unwrap_or_else(|| {
                    if files.video.as_ref().is_some_and(|video| !video.paused) {
                        "正在加载视频…".to_owned()
                    } else {
                        "按 Space 播放".to_owned()
                    }
                });
            draw_media_message(frame, content, &hint, &theme);
        }
        if !content.is_empty() {
            ordered_hits.push((content, Action::MediaToggle));
        }
        if let Some(row) = controls_row {
            let (position_ms, finished, playing) =
                files.video.as_ref().map_or((0, false, false), |video| {
                    (video.position_ms, video.finished, video.is_playing())
                });
            let duration_ms = media.info.as_ref().map_or(0, |info| info.duration_ms);
            let time = if duration_ms > 0 {
                format!(
                    "{}/{}",
                    format_duration(position_ms),
                    format_duration(duration_ms)
                )
            } else {
                format_duration(position_ms)
            };
            let info_label = media
                .info
                .as_ref()
                .map(video_info_label)
                .filter(|label| !label.is_empty())
                .map(|label| format!(" · {label}"))
                .unwrap_or_default();
            let label = files
                .preview_path
                .as_ref()
                .and_then(|path| path.file_name())
                .or_else(|| media.path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut info = if label.is_empty() {
                format!("▣ 全屏 · {time}{info_label}")
            } else {
                format!("▣ 全屏 · {label} · {time}{info_label}")
            };
            let has_error = files
                .video
                .as_ref()
                .is_some_and(|video| video.error.is_some());
            if let Some(error) = files.video.as_ref().and_then(|video| video.error.as_ref()) {
                info = format!("{error} · {info}");
            }
            if !files.message.is_empty() {
                info = format!("{} · {info}", files.message);
            }
            let toggle_label = if playing {
                "[⏸ 暂停]"
            } else if finished {
                "[↻ 重播]"
            } else {
                "[▶ 播放]"
            };
            let buttons: Vec<(&str, Action)> = if row.width >= 64 {
                vec![
                    (toggle_label, Action::MediaToggle),
                    ("[◀ 5s]", Action::MediaSeek(-super::SEEK_STEP_MS)),
                    ("[5s ▶]", Action::MediaSeek(super::SEEK_STEP_MS)),
                    ("[↻ 重播]", Action::MediaReplay),
                    ("[⤢ 外部播放]", Action::MediaExternal),
                    ("[✕ 退出全屏]", Action::MediaFullscreen),
                ]
            } else if row.width >= 36 {
                let compact = if playing {
                    "[⏸]"
                } else if finished {
                    "[↻]"
                } else {
                    "[▶]"
                };
                vec![
                    (compact, Action::MediaToggle),
                    ("[-5s]", Action::MediaSeek(-super::SEEK_STEP_MS)),
                    ("[+5s]", Action::MediaSeek(super::SEEK_STEP_MS)),
                    ("[↻]", Action::MediaReplay),
                    ("[外部]", Action::MediaExternal),
                    ("[全屏]", Action::MediaFullscreen),
                ]
            } else {
                let compact = if playing {
                    "[⏸]"
                } else if finished {
                    "[↻]"
                } else {
                    "[▶]"
                };
                vec![
                    (compact, Action::MediaToggle),
                    ("[外部]", Action::MediaExternal),
                    ("[全屏]", Action::MediaFullscreen),
                ]
            };
            let left = draw_button_row(
                frame,
                row,
                &buttons,
                pointer,
                &theme,
                &mut ordered_hits,
                true,
            );
            let text_width = left.saturating_sub(row.x).saturating_sub(1);
            if text_width > 0 {
                frame.render_widget(
                    Paragraph::new(layout::clip(&info, usize::from(text_width))).style(
                        if has_error || !files.message.is_empty() {
                            theme.fg(theme.rust).bg(theme.bg_raised)
                        } else {
                            theme.fg(theme.text_dim).bg(theme.bg_raised)
                        },
                    ),
                    Rect::new(row.x, row.y, text_width, 1),
                );
            }
        }
        prepend_file_hits(hits, &ordered_hits);
    }
}

fn draw_rendered_media(frame: &mut Frame<'_>, content: Rect, rendered: &RenderedImage) -> Rect {
    let cols = rendered.cols.min(usize::from(content.width)) as u16;
    let rows = rendered.rows.min(usize::from(content.height)) as u16;
    if cols == 0 || rows == 0 {
        return Rect::default();
    }
    let x = content.x + (content.width - cols) / 2;
    let y = content.y + (content.height - rows) / 2;
    for (row, line) in rendered.lines().into_iter().take(rows as usize).enumerate() {
        frame.render_widget(Paragraph::new(line), Rect::new(x, y + row as u16, cols, 1));
    }
    Rect::new(x, y, cols, rows)
}

fn draw_media_message(frame: &mut Frame<'_>, content: Rect, message: &str, theme: &Theme) {
    let y = content.y + content.height.saturating_sub(1) / 2;
    frame.render_widget(
        Paragraph::new(message.to_owned()).style(theme.fg(theme.text_dim)),
        Rect::new(content.x, y, content.width, 1),
    );
}

fn format_media_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn draw_status_with_buttons(
    frame: &mut Frame<'_>,
    row: Rect,
    text: &str,
    buttons: &[(&str, Action)],
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut Vec<(Rect, Action)>,
) {
    let left = draw_button_row(frame, row, buttons, pointer, theme, hits, false);
    let width = left.saturating_sub(row.x).saturating_sub(1);
    if width > 0 {
        frame.render_widget(
            Paragraph::new(layout::clip(text, usize::from(width))).style(theme.fg(theme.text_dim)),
            Rect::new(row.x, row.y, width, 1),
        );
    }
}

fn draw_button_row(
    frame: &mut Frame<'_>,
    row: Rect,
    buttons: &[(&str, Action)],
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut Vec<(Rect, Action)>,
    on_bar: bool,
) -> u16 {
    if row.width == 0 || row.height == 0 || buttons.is_empty() {
        return row.right();
    }
    let gap: u16 = 1;
    let widths: Vec<u16> = buttons
        .iter()
        .map(|(label, _)| label.width() as u16)
        .collect();
    let total =
        widths.iter().sum::<u16>() + gap.saturating_mul(buttons.len().saturating_sub(1) as u16);
    if total <= row.width {
        let start = row.right() - total;
        let mut x = start;
        for ((label, action), width) in buttons.iter().zip(widths.iter().copied()) {
            if width == 0 {
                continue;
            }
            let rect = Rect::new(x, row.y, width, 1);
            draw_media_button(frame, rect, label, pointer, on_bar, theme);
            hits.push((rect, action.clone()));
            x = x.saturating_add(width).saturating_add(gap);
        }
        return start;
    }
    let mut x = row.right();
    for ((label, action), width) in buttons.iter().zip(widths.iter().copied()).rev() {
        if width == 0 {
            continue;
        }
        if width > x.saturating_sub(row.x) {
            continue;
        }
        x = x.saturating_sub(width);
        let rect = Rect::new(x, row.y, width, 1);
        draw_media_button(frame, rect, label, pointer, on_bar, theme);
        hits.push((rect, action.clone()));
        if x > row.x {
            x = x.saturating_sub(gap);
        }
    }
    x
}

fn draw_media_button(
    frame: &mut Frame<'_>,
    rect: Rect,
    label: &str,
    pointer: Option<(u16, u16)>,
    on_bar: bool,
    theme: &Theme,
) {
    let base = if on_bar {
        theme.fg(theme.rose).bg(theme.bg_raised)
    } else {
        theme.fg(theme.rose)
    };
    let style = if layout::hovered(rect, pointer) {
        base.bg(theme.bg_select).add_modifier(Modifier::BOLD)
    } else {
        base
    };
    frame.render_widget(Paragraph::new(label.to_owned()).style(style), rect);
}

fn prepend_file_hits(hits: &mut Vec<(Rect, Action)>, ordered_hits: &[(Rect, Action)]) {
    if ordered_hits.is_empty() {
        return;
    }
    let mut merged = Vec::with_capacity(ordered_hits.len() + hits.len());
    merged.extend(ordered_hits.iter().rev().cloned());
    merged.extend(hits.drain(..));
    *hits = merged;
}

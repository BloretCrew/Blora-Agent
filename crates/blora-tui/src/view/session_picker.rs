// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session picker dialog rendering.

use super::*;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

fn session_relative_time(
    then: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let seconds = (now - then).num_seconds().max(0);
    let (key, fallback, count) = match seconds {
        0..=9 => ("session.time.now", "刚刚", 0),
        10..=59 => ("session.time.seconds", "{count} 秒前", seconds),
        60..=3599 => ("session.time.minutes", "{count} 分钟前", seconds / 60),
        3600..=86399 => ("session.time.hours", "{count} 小时前", seconds / 3600),
        _ => ("session.time.days", "{count} 天前", seconds / 86400),
    };
    i18n::tr(key, fallback).replace("{count}", &count.to_string())
}

pub fn render_session_picker(
    frame: &mut Frame<'_>,
    area: Rect,
    picker: &SessionPicker,
    sessions: &[SessionSummary],
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap {
        modal: true,
        ..HitMap::default()
    };
    let Some(outer) = dialog_outer(
        area,
        110,
        area.height.saturating_sub(2),
        picker.fullscreen,
        picker.minimized,
    ) else {
        return hits;
    };
    let inner = paint_dialog_frame(
        frame,
        outer,
        &i18n::tr("dialog.sessions", "会话"),
        pointer,
        theme,
        &mut hits,
    );
    if picker.minimized || inner.height < 2 {
        return hits;
    }
    let search = Rect::new(inner.x, inner.y + 1, inner.width, 1);
    hits.session_search = Some(search);
    let label = i18n::tr("session.search", "搜索会话");
    let query = if picker.query.is_empty() {
        i18n::tr("session.search.placeholder", "输入标题或内容关键词…")
    } else {
        picker.query.clone()
    };
    frame.render_widget(
        Paragraph::new(ellipsize(
            &format!("{label}: {query}"),
            search.width as usize,
        ))
        .style(theme.fg(theme.text).bg(theme.bg_select)),
        search,
    );
    let footer_height = u16::from(inner.height >= 7);
    let body = Rect::new(
        inner.x,
        search.bottom(),
        inner.width,
        inner.height.saturating_sub(2 + footer_height),
    );
    if footer_height > 0 {
        let hint = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        frame.render_widget(
            Paragraph::new(ellipsize(
                &i18n::tr(
                    "session.hint",
                    "输入搜索 · ↑/↓ 选择 · Enter 打开 · Esc 关闭",
                ),
                hint.width as usize,
            ))
            .style(theme.mute()),
            hint,
        );
    }
    if body.height == 0 || body.width == 0 {
        return hits;
    }
    let width = body.width as usize;
    let content_count = picker
        .rows
        .iter()
        .filter(|row| row.content.is_some())
        .count();
    let status = if let Some(error) = &picker.error {
        i18n::tr("session.search.error", "内容搜索失败：{error}").replace("{error}", error)
    } else if picker.searching {
        i18n::tr("session.search.searching", "正在深入搜索会话内容…")
    } else {
        i18n::tr("session.search.done", "内容匹配 · {count} 条结果")
            .replace("{count}", &content_count.to_string())
    };
    let needle = picker.query.trim().to_ascii_lowercase();
    let now = chrono::Utc::now();
    // Index sessions once instead of scanning the slice for every row.
    let sessions_by_id: std::collections::HashMap<&str, &SessionSummary> = sessions
        .iter()
        .map(|session| (session.id.as_str(), session))
        .collect();
    enum RowPart {
        MatchesHeader,
        StatusHeader,
        Title(usize),
        Preview(usize),
        EmptyList,
    }
    // Pass 1 builds only cheap row indices so offscreen rows never allocate
    // formatted strings or spans.
    let mut entries: Vec<(Option<usize>, RowPart)> = vec![(None, RowPart::MatchesHeader)];
    let mut content_started = false;
    for (index, row) in picker.rows.iter().enumerate() {
        if row.content.is_some() && !content_started {
            entries.push((None, RowPart::StatusHeader));
            content_started = true;
        }
        if !sessions_by_id.contains_key(row.id.as_str()) {
            continue;
        }
        entries.push((Some(index), RowPart::Title(index)));
        entries.push((Some(index), RowPart::Preview(index)));
    }
    if !content_started
        && (!picker.query.trim().is_empty() || picker.searching || picker.error.is_some())
    {
        entries.push((None, RowPart::StatusHeader));
    }
    if picker.rows.is_empty() {
        entries.push((None, RowPart::EmptyList));
    }
    let capacity = body.height as usize;
    let mut start = picker
        .scroll
        .get()
        .min(entries.len().saturating_sub(capacity));
    if let Some(first) = entries
        .iter()
        .position(|(index, _)| *index == Some(picker.selected))
    {
        let last = (first + 1).min(first + capacity.saturating_sub(1));
        if first < start {
            start = first;
        }
        if last >= start + capacity {
            start = last + 1 - capacity;
        }
    }
    picker.scroll.set(start);
    let make_line = |part: RowPart| -> Line<'static> {
        match part {
            RowPart::MatchesHeader => Line::styled(
                ellipsize(&i18n::tr("session.matches", "会话"), width),
                theme.mute(),
            ),
            RowPart::StatusHeader => Line::styled(
                ellipsize(&status, width),
                if picker.error.is_some() {
                    theme.fg(theme.rust)
                } else {
                    theme.mute()
                },
            ),
            RowPart::EmptyList => Line::styled(
                ellipsize(&i18n::tr("session.matches.empty", "没有匹配的会话"), width),
                theme.mute(),
            ),
            RowPart::Title(index) => {
                let row = &picker.rows[index];
                let session = sessions_by_id[row.id.as_str()];
                let preview_fallback = picker
                    .previews
                    .get(session.id.as_str())
                    .and_then(|(_, text)| crate::view::sidebar::fallback_title_from_text(text));
                let title = session
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|title| !title.is_empty() && *title != "tui")
                    .map(str::to_owned)
                    .or(preview_fallback)
                    .unwrap_or_else(|| i18n::tr("session.untitled", "未命名会话"));
                let selected = index == picker.selected;
                let project = Path::new(&session.workspace_path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| i18n::tr("session.project.none", "无项目"));
                let metadata = format!(
                    "{project} · {}",
                    session_relative_time(session.updated_at, now)
                );
                let metadata = ellipsize(&metadata, width.saturating_sub(2) / 2);
                let title_width = width.saturating_sub(2 + metadata.width() + 2);
                let title = ellipsize(&sanitize_title(&title), title_width);
                let gap = width.saturating_sub(2 + title.width() + metadata.width());
                let mut spans = vec![Span::styled(
                    if selected { "❯ " } else { "  " },
                    theme.fg(theme.rose),
                )];
                spans.extend(highlight_spans(&title, Some(&needle), theme));
                spans.push(Span::raw(" ".repeat(gap)));
                spans.push(Span::styled(metadata, theme.mute()));
                Line::from(spans)
            }
            RowPart::Preview(index) => {
                let row = &picker.rows[index];
                let session = sessions_by_id[row.id.as_str()];
                let preview = row
                    .content
                    .as_deref()
                    .or_else(|| {
                        picker
                            .previews
                            .get(row.id.as_str())
                            .filter(|(sequence, _)| *sequence == session.last_sequence)
                            .map(|(_, text)| text.as_str())
                    })
                    .filter(|text| !text.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| i18n::tr("session.preview.empty", "暂无消息预览"));
                let preview = ellipsize(&sanitize_title(&preview), width.saturating_sub(2));
                let mut spans = vec![Span::raw("  ")];
                if row.content.is_some() {
                    spans.extend(highlight_spans(&preview, Some(&needle), theme));
                } else {
                    spans.push(Span::styled(preview, theme.mute()));
                }
                Line::from(spans)
            }
        }
    };
    for (offset, (index, part)) in entries.into_iter().skip(start).take(capacity).enumerate() {
        let rect = Rect::new(body.x, body.y + offset as u16, body.width, 1);
        if let Some(index) = index {
            hits.session_picker_rows.push((rect, index));
            if index == picker.selected {
                frame.render_widget(
                    Block::default().style(Style::default().bg(theme.bg_select)),
                    rect,
                );
            }
        }
        frame.render_widget(Paragraph::new(make_line(part)), rect);
    }
    hits
}

pub(crate) fn render_project_picker(
    frame: &mut Frame<'_>,
    area: Rect,
    picker: &ProjectPicker,
    sessions: &[SessionSummary],
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap {
        modal: true,
        ..HitMap::default()
    };
    let mut projects: Vec<String> = sessions
        .iter()
        .map(|session| session.workspace_path.clone())
        .filter(|path| !path.trim().is_empty())
        .collect();
    projects.sort();
    projects.dedup();
    let visible = projects.len().min(11) as u16 + 1;
    let menu_width = 72u16.min(area.width.saturating_sub(4));
    let menu_height = (visible + 4).min(area.height.saturating_sub(2));
    let Some(menu_area) = dialog_outer(
        area,
        menu_width,
        menu_height,
        picker.fullscreen,
        picker.minimized,
    ) else {
        return hits;
    };
    let mut dialog_hits = HitMap::default();
    let inner = paint_dialog_frame(
        frame,
        menu_area,
        &i18n::tr("dialog.projects", "项目"),
        pointer,
        theme,
        &mut dialog_hits,
    );
    let [_, body, hint_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(2),
        Constraint::Length(1),
    ])
    .areas(inner);
    hits.traffic_lights = dialog_hits.traffic_lights;
    hits.modal_area = dialog_hits.modal_area;
    if picker.minimized {
        return hits;
    }
    let rows = split_n_rows(body, visible);
    for row_index in 0..visible as usize {
        if let Some(rect) = rows.get(row_index).copied() {
            hits.project_picker_rows.push((
                rect,
                if row_index == visible as usize - 1 {
                    projects.len()
                } else {
                    row_index
                },
            ));
            if row_index == picker.selected {
                frame.render_widget(
                    Block::default().style(Style::default().bg(theme.bg_select)),
                    rect,
                );
            }
            let marker = if row_index == picker.selected {
                "❯ "
            } else {
                "  "
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(marker, theme.fg(theme.rose)),
                    Span::styled(
                        if row_index == visible as usize - 1 {
                            "+ 打开新项目".to_owned()
                        } else {
                            ellipsize(&projects[row_index], 60)
                        },
                        theme.fg(if row_index == visible as usize - 1 {
                            theme.sage
                        } else {
                            theme.text
                        }),
                    ),
                ]))
                .style(theme.base()),
                rect,
            );
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            i18n::tr(
                "hint.select_confirm_close",
                "↑/↓ 选择 · Enter 确认 · Esc 关闭",
            ),
            theme.mute(),
        )))
        .style(theme.base()),
        hint_row,
    );
    hits
}

pub(crate) fn render_folder_picker(
    frame: &mut Frame<'_>,
    area: Rect,
    picker: &FolderPicker,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap {
        modal: true,
        ..HitMap::default()
    };
    let Some(modal) = dialog_outer(area, 76, 18, picker.fullscreen, picker.minimized) else {
        return hits;
    };
    let mut dialog_hits = HitMap::default();
    let inner = paint_dialog_frame(frame, modal, "打开新项目", pointer, theme, &mut dialog_hits);
    let [_, path_row, error_row, body, action, hint] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    hits.traffic_lights = dialog_hits.traffic_lights;
    hits.modal_area = dialog_hits.modal_area;
    if picker.minimized {
        return hits;
    }
    paint_folder_path_row(frame, path_row, picker, theme);
    hits.folder_picker_path = Some(path_row);
    if let Some(error) = picker.path_error.as_deref() {
        frame.render_widget(
            Paragraph::new(ellipsize(
                &format!("错误：{error}"),
                path_row.width as usize,
            ))
            .style(theme.fg(theme.rust)),
            error_row,
        );
    }
    let visible = usize::from(body.height);
    let scroll = picker
        .scroll
        .min(picker.entries.len().saturating_sub(visible));
    for (offset, entry) in picker.entries.iter().enumerate().skip(scroll).take(visible) {
        let rect = Rect::new(body.x, body.y + (offset - scroll) as u16, body.width, 1);
        hits.folder_picker_rows.push((rect, offset));
        if offset == picker.selected {
            frame.render_widget(
                Block::default().style(Style::default().bg(theme.bg_select)),
                rect,
            );
        }
        let name = if offset == 0 {
            "..".to_owned()
        } else {
            entry
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        frame.render_widget(
            Paragraph::new(format!(
                "{} {name}/",
                if offset == picker.selected {
                    "❯"
                } else {
                    " "
                }
            ))
            .style(theme.fg(theme.text)),
            rect,
        );
    }
    hits.folder_picker_open = Some(action);
    frame.render_widget(
        Paragraph::new(" + 打开此目录").style(theme.fg(theme.sage)),
        action,
    );
    frame.render_widget(
        Paragraph::new(if picker.editing_path {
            "输入路径 · Enter 跳转 · Esc 取消编辑"
        } else {
            "↑/↓ 选择 · Enter 进入目录 · / 输入路径 · O 打开项目 · Esc 返回"
        })
        .style(theme.mute()),
        hint,
    );
    hits
}

fn paint_folder_path_row(frame: &mut Frame<'_>, row: Rect, picker: &FolderPicker, theme: &Theme) {
    if row.width == 0 {
        return;
    }
    if !picker.editing_path {
        let path = format!("路径：{}  (按 / 编辑)", picker.path.display());
        frame.render_widget(
            Paragraph::new(ellipsize(&path, row.width as usize)).style(theme.fg(theme.text_dim)),
            row,
        );
        return;
    }
    let prefix = "路径：";
    let cursor = "▌";
    let budget = usize::from(row.width).saturating_sub(prefix.width() + cursor.width().max(1));
    let (body, _) = visible_input_slice(&picker.path_input, budget);
    let base = Style::default().bg(theme.bg_select).fg(theme.text);
    let line = Line::from(vec![
        Span::styled(prefix, theme.fg(theme.accent).bg(theme.bg_select)),
        Span::styled(
            body.to_owned(),
            if picker.path_input.is_empty() {
                base.fg(theme.text_mute)
            } else {
                base
            },
        ),
        Span::styled(
            cursor.to_owned(),
            base.fg(theme.rose)
                .add_modifier(ratatui::style::Modifier::BOLD),
        ),
    ]);
    frame.render_widget(Paragraph::new(line).style(base), row);
}

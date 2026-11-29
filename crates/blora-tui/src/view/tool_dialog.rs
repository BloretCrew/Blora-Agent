// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Rendering for tool-call list and detail dialogs.

use super::*;

pub fn render_tool_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &ToolDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    let height = (dialog.tools.len() as u16 * 4 + 4).clamp(8, area.height.saturating_sub(2));
    let Some(frame_area) = dialog_outer(area, 88, height, dialog.fullscreen, dialog.minimized)
    else {
        return hits;
    };
    let inner = paint_dialog_frame(frame, frame_area, "详细工具调用", pointer, theme, &mut hits);
    let [_, body, hint_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(inner);

    if dialog.minimized {
        return hits;
    }
    let mut lines = Vec::new();
    let mut row = 0usize;
    for (index, tool) in dialog.tools.iter().enumerate() {
        let row_rect = Rect::new(body.x, body.y + row as u16, body.width, 1);
        if row >= dialog.scroll && row - dialog.scroll < body.height as usize {
            hits.tool_detail_rows.push((
                Rect::new(
                    row_rect.x,
                    row_rect.y - dialog.scroll as u16,
                    row_rect.width,
                    1,
                ),
                index,
            ));
        }
        lines.push(Line::from(vec![
            Span::styled(format!("{}  ", index + 1), theme.fg(theme.rose)),
            Span::styled(
                tool_label(&tool.name),
                theme.fg(theme.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {}", status_label(&tool.status)), theme.mute()),
        ]));
        row += 1;
        lines.push(Line::default());
        row += 1;
    }
    let visible = lines
        .into_iter()
        .skip(dialog.scroll)
        .take(body.height as usize)
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(visible).style(theme.base()), body);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "↑/↓ 滚动 · Esc 关闭",
            theme.mute(),
        )))
        .style(theme.base()),
        hint_row,
    );
    hits
}

fn tool_label(name: &str) -> String {
    match name {
        "update_plan" => "更新任务计划".to_owned(),
        "read_file" => "读取文件".to_owned(),
        "write_file" => "写入文件".to_owned(),
        "apply_patch" | "edit" => "编辑文件".to_owned(),
        "search" | "grep" => "搜索内容".to_owned(),
        "glob" => "查找文件".to_owned(),
        "list_dir" => "列出目录".to_owned(),
        "git_status" => "查看 Git 状态".to_owned(),
        "git_diff" => "查看 Git 差异".to_owned(),
        "git_log" => "查看 Git 提交记录".to_owned(),
        "shell" | "bash" | "exec" => "执行命令".to_owned(),
        "todo_write" | "todo" => "更新任务清单".to_owned(),
        "delegate" => "派发子代理".to_owned(),
        _ => name.to_owned(),
    }
}

fn status_label(status: &str) -> &str {
    match status {
        "completed" => "已完成",
        "running" => "执行中",
        "requested" => "等待执行",
        "failed" | "error" => "失败",
        _ => status,
    }
}

fn tool_detail_lines(tool: &ToolCallDetail, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let content_width = width.saturating_sub(4).max(12);
    let mut lines = vec![
        Line::from(vec![
            Span::styled("工具：", theme.fg(theme.text_dim)),
            Span::styled(
                tool_label(&tool.name),
                theme.fg(theme.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  ({})", tool.name), theme.mute()),
        ]),
        Line::from(vec![
            Span::styled("状态：", theme.fg(theme.text_dim)),
            Span::styled(status_label(&tool.status).to_owned(), theme.fg(theme.sage)),
        ]),
        Line::default(),
    ];
    if let Some(arguments) = &tool.arguments {
        lines.push(Line::from(Span::styled(
            "调用参数",
            theme.fg(theme.rose).add_modifier(Modifier::BOLD),
        )));
        lines.extend(render_arguments(arguments, content_width, theme));
        lines.push(Line::default());
    }
    if let Some(output) = &tool.output {
        lines.push(Line::from(Span::styled(
            "工具输出",
            theme.fg(theme.rose).add_modifier(Modifier::BOLD),
        )));
        lines.extend(wrap_labeled_text(
            "  ",
            &output.clone(),
            content_width,
            theme.fg(theme.text_dim),
        ));
    }
    lines
}

fn render_arguments(arguments: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return wrap_labeled_text("  ", arguments, width, theme.mute());
    };
    let Some(object) = value.as_object() else {
        return wrap_labeled_text("  ", &pretty_json(&value), width, theme.mute());
    };
    let mut lines = Vec::new();
    for (key, value) in object {
        let label = argument_label(key);
        if value.is_object() || value.is_array() {
            lines.push(Line::from(vec![Span::styled(
                format!("  {label}："),
                theme.fg(theme.text_dim),
            )]));
            for line in pretty_json(value).lines() {
                lines.push(Line::from(Span::styled(
                    format!("    {line}"),
                    theme.mute(),
                )));
            }
        } else {
            lines.extend(wrap_labeled_text(
                &format!("  {label}："),
                &pretty_json(value),
                width,
                theme.mute(),
            ));
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("  （无参数）", theme.mute())));
    }
    lines
}

fn argument_label(key: &str) -> String {
    match key {
        "path" => "路径".to_owned(),
        "pattern" => "匹配模式".to_owned(),
        "include" => "包含文件".to_owned(),
        "max_results" => "最大结果数".to_owned(),
        "offset" => "起始位置".to_owned(),
        "limit" => "读取行数".to_owned(),
        "query" => "搜索内容".to_owned(),
        "command" => "命令".to_owned(),
        "note" => "备注".to_owned(),
        "steps" => "步骤".to_owned(),
        "status" => "状态".to_owned(),
        "title" => "标题".to_owned(),
        _ => key.to_owned(),
    }
}

fn pretty_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(value) => value.clone(),
        _ => serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
    }
}

fn wrap_labeled_text(prefix: &str, text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for source_line in text.lines() {
        let chunks = wrap_text(source_line, width.saturating_sub(prefix.width()).max(8));
        if chunks.is_empty() {
            lines.push(Line::from(Span::styled(prefix.to_owned(), style)));
        } else {
            for chunk in chunks {
                lines.push(Line::from(Span::styled(format!("{prefix}{chunk}"), style)));
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(prefix.to_owned(), style)));
    }
    lines
}

pub fn render_tool_detail_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &ToolDetailDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    let frame_area = dialog_outer(area, 88, 14, dialog.fullscreen, dialog.minimized);
    let Some(frame_area) = frame_area else {
        return hits;
    };
    let inner = paint_dialog_frame(frame, frame_area, "工具详细信息", pointer, theme, &mut hits);
    let [_, body, hint_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(inner);

    if dialog.minimized {
        return hits;
    }
    let lines = tool_detail_lines(&dialog.tool, body.width as usize, theme);
    let visible = lines
        .into_iter()
        .skip(dialog.scroll)
        .take(body.height as usize)
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(visible).style(theme.base()), body);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "↑/↓ 滚动 · Esc 关闭",
            theme.mute(),
        )))
        .style(theme.base()),
        hint_row,
    );
    hits
}

// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Rendering for provider, tool, source-control, and login dialogs.

use super::*;

pub fn render_passport_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &PassportDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    const DIALOG_HEIGHT: u16 = 8;
    const MIN_WIDTH: u16 = 46;
    if area.width < 20 || area.height < DIALOG_HEIGHT {
        return hits;
    }
    let uri_width = dialog.verification_uri.width() as u16;
    let dialog_width = (uri_width + 8).clamp(MIN_WIDTH, area.width.saturating_sub(4));
    let Some(frame_y) = dialog_outer(area, dialog_width, DIALOG_HEIGHT, false, false) else {
        return hits;
    };
    let inner = paint_dialog_frame(
        frame,
        frame_y,
        &i18n::tr("dialog.passport_login", "Bloret PassPort 登录"),
        pointer,
        theme,
        &mut hits,
    );

    let rows: [Rect; 5] = split_dialog_rows(inner, DIALOG_HEIGHT - 2);
    let wrap_width = inner.width.saturating_sub(2) as usize;

    // Row 1: instructions.
    let instructions = wrap_text(
        &i18n::tr(
            "passport.instructions",
            "在浏览器打开下面的链接并输入设备码，授权后这里会自动登录。",
        ),
        wrap_width,
    );
    let mut instruction_lines: Vec<Line> = instructions
        .into_iter()
        .map(|line| Line::from(Span::styled(line, theme.mute())))
        .collect();
    instruction_lines.resize(rows[1].height as usize, Line::default());
    frame.render_widget(
        Paragraph::new(instruction_lines).style(theme.base()),
        rows[1],
    );

    // Row 2: the device code, dimmed like the rest of the body.
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            ellipsize(&dialog.user_code, rows[2].width.saturating_sub(2) as usize),
            theme.dim(),
        )))
        .style(theme.base()),
        rows[2],
    );

    // Row 3: the verification link, dimmed like the rest of the body.
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            ellipsize(&dialog.verification_uri, rows[3].width as usize),
            theme.mute(),
        )))
        .style(theme.base()),
        rows[3],
    );

    // Row 4: status + key hint, everything muted.
    let waiting = if dialog.opened_browser {
        i18n::tr("passport.browser_opened", "已打开浏览器")
    } else {
        i18n::tr("passport.waiting", "等待授权")
    };
    let hint = Line::from(vec![
        Span::styled("esc", theme.mute()),
        Span::styled(
            i18n::tr("passport.hide_hint", " 隐藏对话框 · "),
            theme.mute(),
        ),
        Span::styled(waiting.to_owned(), theme.mute()),
    ]);
    frame.render_widget(Paragraph::new(hint).style(theme.base()), rows[4]);
    hits
}

/// Two-pane provider/model switch dialog.
pub fn render_provider_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &ProviderDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    let crewrouter = dialog.current().is_some_and(|o| o.id == "crewrouter");
    let teams = dialog
        .crew_library
        .as_ref()
        .map(|l| l.teams.as_slice())
        .unwrap_or(&[]);
    let generic_models = dialog.current_models();
    let row_count = (if crewrouter {
        teams.len().max(8)
    } else {
        dialog.options.len().max(generic_models.len())
    })
    .clamp(1, 8) as u16;
    let Some(frame_area) = dialog_outer(
        area,
        if crewrouter { 132 } else { 96 },
        (row_count * 2 + 6).max(12),
        dialog.fullscreen,
        dialog.minimized,
    ) else {
        return hits;
    };
    let inner = paint_dialog_frame(
        frame,
        frame_area,
        &format!(
            "{} · {}",
            i18n::tr("dialog.provider_model", "选择供应商与模型"),
            i18n::tr("harness.native_settings", "Blora 原生设置")
        ),
        pointer,
        theme,
        &mut hits,
    );
    if dialog.minimized || inner.height <= 1 {
        return hits;
    }
    let inner = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
    if crewrouter && dialog.confirmation.is_none() {
        return render_crewrouter_tree(frame, inner, dialog, theme, hits);
    }
    if let Some(confirm) = &dialog.confirmation {
        let [message, queue, choices] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(2),
            Constraint::Length(1),
        ])
        .areas(inner);
        frame.render_widget(
            Paragraph::new(format!(
                "更新 CrewRouter Key「{}」的{}模型绑定？",
                confirm.key_name,
                if confirm.harness.is_some() {
                    "DeepSeek Harness 专属"
                } else {
                    "默认"
                }
            ))
            .style(theme.rose_bold()),
            message,
        );
        frame.render_widget(
            Paragraph::new(if confirm.harness.is_some() {
                format!("模型 {} · 专属绑定不改变默认回退队列。", confirm.model_id)
            } else {
                format!(
                    "模型 {} · 生效队列：{}\n复用该 Key 的其他客户端也会受到影响。",
                    confirm.model_id,
                    confirm.queue.join(" → ")
                )
            })
            .style(theme.base()),
            queue,
        );
        frame.render_widget(
            Paragraph::new("Enter 确认更新 · Esc 取消".to_owned()).style(theme.mute()),
            choices,
        );
        return hits;
    }
    let show_filter = !dialog.search.is_empty() || dialog.loading || dialog.error.is_some();
    let [filter, body] = Layout::vertical([
        Constraint::Length(if show_filter { 1 } else { 0 }),
        Constraint::Min(1),
    ])
    .areas(inner);
    if show_filter {
        let filter_text = dialog
            .error
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "筛选：{}{}",
                    dialog.search,
                    if dialog.loading { " 读取中…" } else { "" }
                )
            });
        frame.render_widget(
            Paragraph::new(ellipsize(&filter_text, filter.width as usize)).style(theme.fg(
                if dialog.error.is_some() {
                    theme.rust
                } else {
                    theme.text_dim
                },
            )),
            filter,
        );
    }
    let (left_title, right_title, left, divider, right, hint_row) = if body.width < 60 {
        let [left_title, left, right_title, right, hint_row] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(body);
        (
            left_title,
            right_title,
            left,
            Rect::default(),
            right,
            hint_row,
        )
    } else {
        let [headings, body, hint_row] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(body);
        let columns = [
            Constraint::Percentage(42),
            Constraint::Length(1),
            Constraint::Min(0),
        ];
        let [left_title, _, right_title] = Layout::horizontal(columns).areas(headings);
        let [left, divider, right] = Layout::horizontal(columns).areas(body);
        (left_title, right_title, left, divider, right, hint_row)
    };
    for (rect, label, active) in [
        (left_title, "供应商", dialog.pane == ProviderPane::Providers),
        (right_title, "模型", dialog.pane == ProviderPane::Models),
    ] {
        frame.render_widget(
            Paragraph::new(format!(" {label}")).style(if active {
                theme.rose_bold()
            } else {
                theme.dim()
            }),
            rect,
        );
    }
    if !dialog.search.is_empty() && dialog.pane == ProviderPane::Providers {
        frame.render_widget(
            Paragraph::new(format!("筛选：{}", dialog.search)).style(theme.fg(theme.text_dim)),
            hint_row,
        );
    }
    frame.render_widget(
        Paragraph::new(vec![Line::from("│"); divider.height as usize]).style(theme.mute()),
        divider,
    );
    let models = generic_models;
    // Keep the keyboard selection visible in lists taller than the dialog.
    let capacity = usize::from(left.height / 2).max(1);
    let provider_start = dialog.selected.saturating_sub(capacity - 1);
    for (index, option) in dialog
        .options
        .iter()
        .enumerate()
        .skip(provider_start)
        .take(capacity)
    {
        let y = left.y + ((index - provider_start) * 2) as u16;
        if y >= left.bottom() {
            break;
        }
        let rect = Rect::new(left.x, y, left.width, 2.min(left.bottom() - y));
        hits.provider_rows.push((rect, index));
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        let selected = index == dialog.selected;
        let marker = if hovered || (selected && dialog.pane == ProviderPane::Providers) {
            "❯"
        } else if selected {
            "•"
        } else {
            " "
        };
        let hint = if option.available {
            option.hint.clone()
        } else {
            format!("不可用 · {}", option.hint)
        };
        let width = usize::from(rect.width.saturating_sub(3));
        let lines = vec![
            Line::from(vec![
                Span::styled(format!(" {marker} "), theme.fg(theme.rose)),
                Span::styled(
                    ellipsize(&option.display, width),
                    if selected {
                        theme.fg(theme.text)
                    } else {
                        theme.dim()
                    },
                ),
            ]),
            Line::from(Span::styled(
                format!("   {}", ellipsize(&hint, width)),
                theme.mute(),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines).style(if selected || hovered {
                theme.base().bg(theme.bg_select)
            } else {
                theme.base()
            }),
            rect,
        );
    }
    if dialog.is_add() || models.is_empty() {
        let text = if dialog.is_add() {
            "回车打开添加供应商向导".to_owned()
        } else {
            i18n::tr("provider.no_models", "没有可列出的模型")
        };
        frame.render_widget(
            Paragraph::new(ellipsize(&text, right.width as usize)).style(theme.mute()),
            right,
        );
    } else {
        let capacity = usize::from(right.height / 2).max(1);
        let start = dialog.model_selected.saturating_sub(capacity - 1);
        for (index, option) in models.iter().enumerate().skip(start).take(capacity) {
            let y = right.y + ((index - start) * 2) as u16;
            if y >= right.bottom() {
                break;
            }
            let rect = Rect::new(right.x, y, right.width, 2.min(right.bottom() - y));
            hits.provider_model_rows.push((rect, index));
            let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
            let selected = index == dialog.model_selected;
            let marker = if hovered || (selected && dialog.pane == ProviderPane::Models) {
                "❯"
            } else if selected {
                "•"
            } else {
                " "
            };
            let width = usize::from(rect.width.saturating_sub(3));
            let lines = vec![
                Line::from(vec![
                    Span::styled(format!(" {marker} "), theme.fg(theme.rose)),
                    Span::styled(
                        ellipsize(&option.display, width),
                        if selected {
                            theme.fg(theme.text)
                        } else {
                            theme.dim()
                        },
                    ),
                ]),
                Line::from(Span::styled(
                    format!("   {}", ellipsize(&option.hint, width)),
                    theme.mute(),
                )),
            ];
            frame.render_widget(
                Paragraph::new(lines).style(if selected || hovered {
                    theme.base().bg(theme.bg_select)
                } else {
                    theme.base()
                }),
                rect,
            );
        }
    }
    let hint = if hint_row.width >= 58 {
        " ↑/↓ 选择 · ←/→ 切换栏 · Enter 确认 · Esc 关闭"
    } else {
        " ↑↓ 选择 · ←→ 切换 · Enter 确认 · Esc"
    };
    frame.render_widget(
        Paragraph::new(ellipsize(hint, hint_row.width as usize)).style(theme.mute()),
        hint_row,
    );
    hits
}

fn render_crewrouter_tree(
    frame: &mut Frame<'_>,
    body: Rect,
    dialog: &ProviderDialog,
    theme: &Theme,
    mut hits: HitMap,
) -> HitMap {
    let [ta, pa, ma, h] = Layout::vertical([
        Constraint::Percentage(25),
        Constraint::Percentage(25),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(body);
    let Some(lib) = dialog.crew_library.as_ref() else {
        frame.render_widget(
            Paragraph::new("Loading CrewRouter Team directory…".to_owned()).style(theme.mute()),
            ta,
        );
        return hits;
    };
    if lib.teams.is_empty() {
        frame.render_widget(
            Paragraph::new("No available Team".to_owned()).style(theme.mute()),
            ta,
        );
        return hits;
    }
    let ti = dialog.crew_team_selected.min(lib.teams.len() - 1);
    let team = &lib.teams[ti];
    for (i, t) in lib.teams.iter().enumerate().take(ta.height as usize) {
        let r = Rect::new(ta.x, ta.y + i as u16, ta.width, 1);
        hits.crew_team_rows.push((r, i));
        let s = format!(
            "{} {}{}{}",
            if i == ti { "❯" } else { " " },
            t.name,
            if t.is_personal { " · Personal" } else { "" },
            if t.is_default { " · Default" } else { "" }
        );
        frame.render_widget(
            Paragraph::new(ellipsize(&s, r.width as usize)).style(if i == ti {
                theme.rose_bold()
            } else {
                theme.base()
            }),
            r,
        );
    }
    if team.providers.is_empty() {
        frame.render_widget(
            Paragraph::new("No providers in this Team".to_owned()).style(theme.mute()),
            pa,
        );
        return hits;
    }
    let pi = dialog.crew_provider_selected.min(team.providers.len() - 1);
    let provider = &team.providers[pi];
    for (i, p) in team.providers.iter().enumerate().take(pa.height as usize) {
        let r = Rect::new(pa.x, pa.y + i as u16, pa.width, 1);
        hits.crew_provider_rows.push((r, i));
        let s = format!(
            "{} {} · {}{}",
            if i == pi { "❯" } else { " " },
            p.name,
            p.visible_model_count,
            if !p.enabled {
                " · Disabled"
            } else if p.hidden {
                " · Hidden"
            } else {
                ""
            }
        );
        frame.render_widget(
            Paragraph::new(ellipsize(&s, r.width as usize)).style(if !p.enabled {
                theme.mute()
            } else if i == pi {
                theme.rose_bold()
            } else {
                theme.base()
            }),
            r,
        );
    }
    if !provider.models_loaded {
        frame.render_widget(
            Paragraph::new(
                if dialog.loading {
                    "Loading provider models…"
                } else {
                    "Select provider, then Enter to load models"
                }
                .to_owned(),
            )
            .style(theme.mute()),
            ma,
        );
    } else {
        let models: Vec<_> = dialog.filtered_crew_models().collect();
        if models.is_empty() {
            frame.render_widget(
                Paragraph::new("No matching models · type to filter".to_owned())
                    .style(theme.mute()),
                ma,
            );
        } else {
            let cap = usize::from(ma.height / 3).max(1);
            let start = dialog
                .crew_model_selected
                .saturating_sub(cap.saturating_sub(1));
            for (pos, m) in models.iter().enumerate().skip(start).take(cap) {
                let y = ma.y + ((pos - start) * 3) as u16;
                if y >= ma.bottom() {
                    break;
                }
                let r = Rect::new(ma.x, y, ma.width, 3.min(ma.bottom() - y));
                hits.crew_model_rows.push((r, pos));
                let selected = pos == dialog.crew_model_selected;
                let name = if m.alias.is_empty() {
                    &m.name
                } else {
                    &m.alias
                };
                let title = format!(
                    "{} {}{}",
                    if selected { "❯" } else { " " },
                    name,
                    if m.is_starred { " ★" } else { "" }
                );
                let price = format!(
                    "{} · Input {} · Output {} /1K",
                    m.series,
                    m.input_price
                        .map(|v| format!("${v}"))
                        .unwrap_or_else(|| "—".into()),
                    m.output_price
                        .map(|v| format!("${v}"))
                        .unwrap_or_else(|| "—".into())
                );
                let quality = match m.test_ok {
                    Some(ok) => format!(
                        "Test {} · {}ms · {}t/s",
                        if ok { "✓" } else { "✗" },
                        m.test_latency_ms
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "?".into()),
                        m.test_tokens_per_second
                            .map(|v| format!("{v:.1}"))
                            .unwrap_or_else(|| "?".into())
                    ),
                    None => ellipsize(&m.description, r.width as usize),
                };
                let style = if !m.provider_enabled || m.is_hidden {
                    theme.mute()
                } else if selected {
                    theme.rose_bold()
                } else {
                    theme.base()
                };
                frame.render_widget(
                    Paragraph::new(vec![
                        Line::from(Span::styled(ellipsize(&title, r.width as usize), style)),
                        Line::from(Span::styled(
                            ellipsize(&price, r.width as usize),
                            theme.fg(theme.text_dim),
                        )),
                        Line::from(Span::styled(
                            ellipsize(&quality, r.width as usize),
                            theme.mute(),
                        )),
                    ])
                    .style(if selected {
                        theme.base().bg(theme.bg_select)
                    } else {
                        theme.base()
                    }),
                    r,
                );
            }
        }
    }
    let nav = match dialog.crew_nav {
        CrewNav::Teams => "↑↓ Team · Enter Providers",
        CrewNav::Providers => "↑↓ Providers · Enter Load · ← Team",
        CrewNav::Models => "↑↓ Models · Type filter · Enter Select · Esc Back",
    };
    frame.render_widget(
        Paragraph::new(ellipsize(nav, h.width as usize)).style(theme.mute()),
        h,
    );
    hits
}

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

pub fn render_git_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &GitDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
) -> HitMap {
    let mut hits = HitMap::default();
    let Some(frame_area) = dialog_outer(area, 132, 28, dialog.fullscreen, dialog.minimized) else {
        return hits;
    };
    let inner = paint_dialog_frame(frame, frame_area, "Git", pointer, theme, &mut hits);
    let [_, tabs, body, hint_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .areas(inner);
    if dialog.minimized {
        return hits;
    }
    let labels = ["操作", "Git 图", "输出"];
    for (index, label) in labels.iter().enumerate() {
        let start = tabs.x + tabs.width * index as u16 / labels.len() as u16;
        let end = tabs.x + tabs.width * (index as u16 + 1) / labels.len() as u16;
        let rect = Rect::new(start, tabs.y, end - start, 1);
        hits.git_tabs.push((rect, index));
        let selected = dialog.page == index;
        let style = if selected {
            theme
                .fg(theme.text)
                .bg(theme.bg_select)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.mute()
        };
        frame.render_widget(
            Paragraph::new(format!(" {} {} ", if selected { "▸" } else { " " }, label))
                .style(style),
            rect,
        );
    }
    match dialog.page {
        0 => render_git_commit_page(frame, body, dialog, theme, &mut hits, tick),
        1 => {
            let lines = git_graph_lines(&dialog.info.log, theme);
            frame.render_widget(
                Paragraph::new(
                    lines
                        .into_iter()
                        .skip(
                            dialog
                                .scroll
                                .min(dialog.info.log.lines().count().saturating_sub(1)),
                        )
                        .take(body.height as usize)
                        .collect::<Vec<_>>(),
                )
                .style(theme.base()),
                body,
            );
        }
        2 => {
            let lines = git_feedback_lines(dialog.feedback.as_deref(), body.width as usize);
            let scroll = dialog
                .scroll
                .min(lines.len().saturating_sub(body.height as usize));
            frame.render_widget(
                Paragraph::new(
                    lines
                        .into_iter()
                        .skip(scroll)
                        .map(Line::from)
                        .collect::<Vec<_>>(),
                )
                .style(theme.fg(theme.amber)),
                body,
            );
        }
        _ => render_git_commit_page(frame, body, dialog, theme, &mut hits, tick),
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            if dialog.page == 0 {
                "单击选中 · 双击/空格勾选 · PgUp/Dn 差异 · Enter 提交 · Esc 关闭"
            } else if dialog.page == 1 {
                "↑/↓ 或滚轮浏览 · ←/→ 分页 · 最近 100 次提交 · Esc 关闭"
            } else {
                "↑/↓、PgUp/Dn 或滚轮浏览完整输出 · ←/→ 分页 · Esc 关闭"
            },
            theme.mute(),
        )))
        .style(theme.base()),
        hint_row,
    );
    hits
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitChangedFile {
    pub original_path: Option<String>,
    pub path: String,
    pub status: String,
    pub staged: bool,
}

pub(super) fn git_feedback_lines(feedback: Option<&str>, width: usize) -> Vec<String> {
    wrap_text(feedback.unwrap_or("暂无操作输出"), width)
}

fn decode_git_path(path: &str) -> String {
    let Some(quoted) = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else {
        return path.to_owned();
    };
    let mut bytes = quoted.bytes().peekable();
    let mut decoded = Vec::new();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            decoded.push(byte);
            continue;
        }
        let Some(escaped) = bytes.next() else { break };
        if (b'0'..=b'7').contains(&escaped) {
            let mut value = escaped - b'0';
            for _ in 0..2 {
                if let Some(next) = bytes.next_if(|next| (b'0'..=b'7').contains(next)) {
                    value = value.wrapping_mul(8).wrapping_add(next - b'0');
                } else {
                    break;
                }
            }
            decoded.push(value);
        } else {
            decoded.push(match escaped {
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                other => other,
            });
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

pub fn git_changed_files(raw: &str) -> Vec<GitChangedFile> {
    raw.lines()
        .skip(1)
        .filter_map(|line| {
            let status = line.get(..2)?.to_owned();
            let path = line.get(3..)?.to_owned();
            if path.is_empty() || status == "!!" {
                return None;
            }
            let (original_path, path) = if status.contains(['R', 'C']) {
                let mut quoted = false;
                let mut escaped = false;
                let split = path.char_indices().find_map(|(index, ch)| {
                    if escaped {
                        escaped = false;
                    } else if quoted && ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        quoted = !quoted;
                    } else if !quoted && path[index..].starts_with(" -> ") {
                        return Some(index);
                    }
                    None
                })?;
                let (old, new) = (&path[..split], &path[split + 4..]);
                (
                    status.contains('R').then(|| decode_git_path(old)),
                    decode_git_path(new),
                )
            } else {
                (None, decode_git_path(&path))
            };
            Some(GitChangedFile {
                original_path,
                staged: status.as_bytes()[0] != b' ' && status.as_bytes()[0] != b'?',
                path,
                status,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitPrimaryAction {
    Commit(usize),
    Pull,
    Push,
    None,
}

pub fn git_primary_action(
    info: &GitStatusInfo,
    excluded: &std::collections::HashSet<String>,
) -> GitPrimaryAction {
    let files = info.changed_files();
    let count = files
        .iter()
        .filter(|file| !excluded.contains(&file.path))
        .count();
    if !files.is_empty() {
        GitPrimaryAction::Commit(count)
    } else if info.behind > 0 {
        GitPrimaryAction::Pull
    } else if info.ahead > 0 {
        GitPrimaryAction::Push
    } else {
        GitPrimaryAction::None
    }
}

fn git_primary_label(info: &GitStatusInfo, excluded: &std::collections::HashSet<String>) -> String {
    let counts = format!(
        "{}{}",
        if info.ahead > 0 {
            format!(" ↑{}", info.ahead)
        } else {
            String::new()
        },
        if info.behind > 0 {
            format!(" ↓{}", info.behind)
        } else {
            String::new()
        },
    );
    match git_primary_action(info, excluded) {
        GitPrimaryAction::Commit(count) => format!("提交 {count} 个更改"),
        GitPrimaryAction::Pull => format!("拉取{counts}"),
        GitPrimaryAction::Push => format!("推送{counts}"),
        GitPrimaryAction::None => "已同步".to_owned(),
    }
}

fn render_git_commit_page(
    frame: &mut Frame<'_>,
    body: Rect,
    dialog: &GitDialog,
    theme: &Theme,
    hits: &mut HitMap,
    tick: u64,
) {
    if body.height < 5 || body.width < 20 {
        return;
    }
    let (body, diff_area) = if dialog.diff_path.is_some() && body.width >= 72 {
        let [list, diff] =
            Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
                .areas(body);
        (list, Some(diff))
    } else if dialog.diff_path.is_some() && body.height >= 14 {
        let [list, diff] =
            Layout::vertical([Constraint::Length(9), Constraint::Min(5)]).areas(body);
        (list, Some(diff))
    } else {
        (body, None)
    };
    if let Some(diff) = diff_area {
        render_git_diff(frame, diff, dialog, theme, hits);
    }
    let message = Rect::new(body.x + 1, body.y + 1, body.width.saturating_sub(2), 1);
    let left_width = message.width / 2;
    let generate = Rect::new(message.x, body.y + 2, left_width.saturating_sub(1), 1);
    let primary = Rect::new(
        message.x + left_width,
        body.y + 2,
        message.width - left_width,
        1,
    );
    hits.git_message = Some(message);
    hits.git_generate = Some(generate);
    hits.git_primary = Some(primary);
    let message_text = if dialog.message.is_empty() {
        format!(
            "提交消息（在 {} 上提交）",
            dialog
                .info
                .raw
                .lines()
                .next()
                .unwrap_or(if dialog.info.branch.is_empty() {
                    "当前分支"
                } else {
                    &dialog.info.branch
                })
                .trim_start_matches("## ")
        )
    } else {
        dialog.message.clone()
    };
    frame.render_widget(
        Paragraph::new(format!(
            " {}{}",
            message_text,
            if dialog.editing_message { "▏" } else { "" }
        ))
        .style(
            theme
                .fg(if dialog.message.is_empty() {
                    theme.text_dim
                } else {
                    theme.text
                })
                .bg(theme.bg_raised),
        ),
        message,
    );
    let generate_label = if dialog.generating_message {
        format!(" {} 正在生成提交信息…", spinner(tick))
    } else {
        " ✦ 生成提交信息".to_owned()
    };
    frame.render_widget(
        Paragraph::new(generate_label).style(theme.fg(theme.sage).bg(theme.bg_raised)),
        generate,
    );
    let primary_label = if dialog.syncing {
        format!(" {} 正在同步…", spinner(tick))
    } else {
        format!(
            " {}",
            git_primary_label(&dialog.info, &dialog.excluded_files)
        )
    };
    let primary_style = if matches!(
        git_primary_action(&dialog.info, &dialog.excluded_files),
        GitPrimaryAction::None | GitPrimaryAction::Commit(0)
    ) {
        theme.fg(theme.text_dim).bg(theme.bg_raised)
    } else {
        theme
            .fg(theme.text)
            .bg(theme.bg_select)
            .add_modifier(Modifier::BOLD)
    };
    frame.render_widget(Paragraph::new(primary_label).style(primary_style), primary);
    let files = dialog.info.changed_files();
    let selected = files
        .iter()
        .filter(|file| !dialog.excluded_files.contains(&file.path))
        .count();
    let summary = Rect::new(message.x, body.y + 3, message.width, 1);
    if summary.y >= body.bottom() {
        return;
    }
    frame.render_widget(
        Paragraph::new(format!(
            "更改 {} · 已勾选 {} · 双击/空格勾选",
            files.len(),
            selected
        ))
        .style(theme.fg(theme.text_dim).add_modifier(Modifier::BOLD)),
        summary,
    );
    if files.is_empty() {
        let row = Rect::new(message.x, summary.y + 1, message.width, 1);
        frame.render_widget(
            Paragraph::new("  工作区没有待提交的更改").style(theme.mute()),
            row,
        );
    }
    let visible = body
        .bottom()
        .saturating_sub(summary.y + if dialog.feedback.is_some() { 2 } else { 1 })
        as usize;
    let scroll = dialog.scroll.min(files.len().saturating_sub(visible));
    for (offset, file) in files.iter().enumerate().skip(scroll).take(visible) {
        let y = summary.y + 1 + (offset - scroll) as u16;
        let row = Rect::new(message.x, y, message.width, 1);
        hits.git_files.push((row, offset));
        let status = if dialog.excluded_files.contains(&file.path) {
            "○"
        } else {
            "●"
        };
        let text = format!(" {}  {}  {}", status, file.status, file.path);
        let style = if dialog.selected == offset && !dialog.editing_message {
            theme.fg(theme.text).bg(theme.bg_select)
        } else {
            theme.fg(theme.text)
        };
        frame.render_widget(Paragraph::new(text).style(style), row);
    }
    if let Some(feedback) = &dialog.feedback {
        frame.render_widget(
            Paragraph::new(format!(
                "{} · → 输出页查看完整内容",
                feedback.lines().next().unwrap_or("")
            ))
            .style(theme.fg(theme.amber)),
            Rect::new(message.x, body.bottom() - 1, message.width, 1),
        );
    }
}

pub(super) fn git_diff_style(line: &str, theme: &Theme) -> Style {
    let accent = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ")
    {
        return theme.fg(theme.text_dim);
    } else if line.starts_with('+') {
        theme.sage
    } else if line.starts_with('-') {
        theme.rust
    } else if line.starts_with("@@") {
        theme.rose
    } else {
        return theme.base();
    };
    let background = match (theme.bg, accent) {
        (Color::Rgb(r, g, b), Color::Rgb(ar, ag, ab)) => {
            let blend = |base: u8, tint: u8| ((u16::from(base) * 3 + u16::from(tint)) / 4) as u8;
            Color::Rgb(blend(r, ar), blend(g, ag), blend(b, ab))
        }
        _ => theme.bg_select,
    };
    theme.fg(accent).bg(background)
}

fn render_git_diff(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &GitDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let block = Block::default()
        .borders(ratatui::widgets::Borders::LEFT)
        .border_style(theme.fg(theme.hairline))
        .style(theme.base());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let content = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(1),
        inner.height,
    );
    if content.height < 3 || content.width == 0 {
        return;
    }
    let title = dialog.diff_path.as_deref().unwrap_or("");
    frame.render_widget(
        Paragraph::new(format!("差异 · {title}"))
            .style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
        Rect::new(content.x, content.y, content.width, 1),
    );
    let text_area = Rect::new(
        content.x,
        content.y + 2,
        content.width,
        content.height.saturating_sub(3),
    );
    hits.git_diff = Some(text_area);
    let lines: Vec<Line<'static>> = dialog
        .diff_text
        .lines()
        .skip(dialog.diff_scroll)
        .map(|line| {
            let style = git_diff_style(line, theme);
            Line::from(Span::styled(line.to_owned(), style)).style(style)
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines)
            .style(theme.base())
            .wrap(ratatui::widgets::Wrap { trim: false }),
        text_area,
    );
    frame.render_widget(
        Paragraph::new("滚轮 / PgUp PgDn 浏览完整差异").style(theme.mute()),
        Rect::new(content.x, content.bottom() - 1, content.width, 1),
    );
}

pub(super) fn git_graph_lines(log: &str, theme: &Theme) -> Vec<Line<'static>> {
    log.lines()
        .map(|line| {
            let prefix_end = line
                .char_indices()
                .find(|(_, ch)| !matches!(ch, ' ' | '*' | '|' | '/' | '\\' | '_' | '-' | '.'))
                .map_or(line.len(), |(offset, _)| offset);
            let (graph, text) = line.split_at(prefix_end);
            let colors = [theme.rose, theme.sage, theme.amber, theme.text_dim];
            let mut spans: Vec<Span<'static>> = graph
                .chars()
                .enumerate()
                .map(|(column, ch)| {
                    let glyph = match ch {
                        '*' => '●',
                        '|' => '│',
                        '_' | '-' => '─',
                        '/' => '╱',
                        '\\' => '╲',
                        ch => ch,
                    };
                    Span::styled(
                        glyph.to_string(),
                        theme.fg(colors[(column / 2) % colors.len()]),
                    )
                })
                .collect();
            if let Some((hash, subject)) = text.split_once(' ') {
                spans.push(Span::styled(hash.to_owned(), theme.mute()));
                spans.push(Span::raw(" "));
                if subject.starts_with('(')
                    && let Some(end) = subject.find(") ")
                {
                    spans.push(Span::styled(
                        subject[..end + 1].to_owned(),
                        theme.fg(theme.sage),
                    ));
                    spans.push(Span::styled(
                        subject[end + 1..].to_owned(),
                        theme.fg(theme.text),
                    ));
                } else {
                    spans.push(Span::styled(subject.to_owned(), theme.fg(theme.text)));
                }
            } else {
                spans.push(Span::styled(text.to_owned(), theme.fg(theme.text)));
            }
            Line::from(spans)
        })
        .collect()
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

pub fn render_add_provider_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &AddProviderDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
) -> HitMap {
    let mut hits = HitMap::default();
    let crewrouter_setup = dialog.custom_id.eq_ignore_ascii_case("crewrouter");
    let compact_height = if crewrouter_setup { 12 } else { 18 };
    let Some(frame_y) = dialog_outer(
        area,
        if crewrouter_setup { 58 } else { 64 },
        compact_height,
        dialog.fullscreen,
        dialog.minimized,
    ) else {
        return hits;
    };
    let title = match dialog.step {
        AddProviderStep::Catalog if crewrouter_setup => "连接 CrewRouter · 专属设置".to_owned(),
        AddProviderStep::CustomId if crewrouter_setup => "连接 CrewRouter · 连接说明".to_owned(),
        AddProviderStep::CustomBase if crewrouter_setup => "连接 CrewRouter · 实例地址".to_owned(),
        AddProviderStep::ApiKey if crewrouter_setup && dialog.auth_mode == CrewAuthMode::Choose => {
            "连接 CrewRouter · 登录方式".to_owned()
        }
        AddProviderStep::ApiKey
            if crewrouter_setup && dialog.auth_mode == CrewAuthMode::OAuthDevice =>
        {
            "连接 CrewRouter · OAuth 授权".to_owned()
        }
        AddProviderStep::ApiKey if crewrouter_setup => "连接 CrewRouter · API Key".to_owned(),
        AddProviderStep::Review if crewrouter_setup => "连接 CrewRouter · 确认".to_owned(),
        AddProviderStep::Catalog => {
            i18n::tr("dialog.add_provider.catalog", "添加供应商 · 选择来源")
        }
        AddProviderStep::CustomId => i18n::tr("dialog.add_provider.id", "添加供应商 · 标识"),
        AddProviderStep::CustomBase => {
            i18n::tr("dialog.add_provider.base", "添加供应商 · 接口地址")
        }
        AddProviderStep::ApiKey => i18n::tr("dialog.add_provider.key", "添加供应商 · API 密钥"),
        AddProviderStep::Review => i18n::tr("dialog.add_provider.review", "添加供应商 · 确认"),
    };
    let inner = paint_dialog_frame(frame, frame_y, &title, pointer, theme, &mut hits);
    if inner.height == 0 {
        return hits;
    }
    // Validation and I/O failures can be long; give them two wrapped rows
    // instead of clipping the reason the user needs to act on.
    let hint_height = if dialog.error.is_some() { 3 } else { 1 };
    let [_, body, hint_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(hint_height),
    ])
    .areas(inner);
    if dialog.minimized {
        return hits;
    }

    match dialog.step {
        AddProviderStep::Catalog => {
            let filtered = dialog.filtered_catalog();
            let total = filtered.len().saturating_add(1);
            let [filter_row, list_body] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(2)]).areas(body);
            let loading_suffix = if dialog.loading {
                format!("  {} 正在加载供应商列表…", spinner(tick))
            } else {
                String::new()
            };
            let filter_shown = if dialog.filter.is_empty() && !dialog.loading {
                "▏".to_owned()
            } else if dialog.filter.is_empty() {
                String::new()
            } else {
                format!("{}▏", dialog.filter)
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" 筛选  ", theme.mute()),
                    Span::styled(filter_shown, theme.fg(theme.text)),
                    Span::styled(loading_suffix, theme.fg(theme.sage)),
                ]))
                .style(theme.base()),
                filter_row,
            );
            let visible = list_body.height.max(1) as usize;
            let offset = catalog_window_offset(dialog.selected, visible, total);
            let rows = split_n_rows(list_body, visible.min(total.saturating_sub(offset)) as u16);
            for vis in 0..rows.len() {
                let index = offset + vis;
                if index >= total {
                    break;
                }
                let rect =
                    rows.get(vis)
                        .copied()
                        .unwrap_or(Rect::new(list_body.x, list_body.y, 0, 0));
                if rect.height == 0 {
                    continue;
                }
                hits.add_provider_rows.push((rect, index));
                let hovered = pointer
                    .map(|(col, row)| contains(rect, col, row))
                    .unwrap_or(false);
                let is_selected = index == dialog.selected;
                if is_selected || hovered {
                    frame.render_widget(
                        Block::default().style(Style::default().bg(theme.bg_select)),
                        rect,
                    );
                }
                let marker = if is_selected || hovered { "❯" } else { " " };
                let (display, hint) = if index == 0 {
                    (
                        "+ 列表中没有我想要的供应商".to_owned(),
                        "自定义 OpenAI 兼容端点".to_owned(),
                    )
                } else {
                    let entry = filtered[index - 1];
                    let count = entry.models.len();
                    let count_hint = if count == 0 {
                        "需拉取模型".to_owned()
                    } else {
                        format!("{count} 个模型")
                    };
                    (
                        entry.name.clone(),
                        format!("{} · {}", count_hint, entry.format().label()),
                    )
                };
                let line = Line::from(vec![
                    Span::styled(format!(" {marker} "), theme.fg(theme.rose)),
                    Span::styled(display, theme.fg(theme.text)),
                    Span::styled("  ", theme.mute()),
                    Span::styled(hint, theme.mute()),
                ]);
                frame.render_widget(Paragraph::new(line).style(theme.base()), rect);
            }
        }
        AddProviderStep::CustomId if dialog.custom_id.eq_ignore_ascii_case("crewrouter") => {
            frame.render_widget(Paragraph::new("CrewRouter 专属连接向导\n\n下一步填写服务实例的根地址（如 https://router.example.com），不附加 /v1。\n\n继续后会单独输入 API Key；已连接时保留字段为空即可重新验证或更新模型库。\n远程服务必须使用 HTTPS。".to_owned()).style(theme.base()), body);
        }
        AddProviderStep::CustomId => {
            paint_prompt_block(
                frame,
                body,
                "供应商 id",
                &dialog.custom_id,
                "crewrouter",
                "小写字母、数字、连字符或下划线",
                theme,
            );
        }
        AddProviderStep::CustomBase if dialog.custom_id.eq_ignore_ascii_case("crewrouter") => {
            let existing = blora_crewrouter::load_connection().ok().flatten();
            let url = if dialog.custom_base.is_empty() {
                existing
                    .as_ref()
                    .map(|connection| connection.base_url.as_str())
                    .unwrap_or("")
            } else {
                dialog.custom_base.as_str()
            };
            paint_prompt_block(
                frame,
                body,
                "CrewRouter 实例根 URL",
                url,
                "https://router.example.com",
                "只填服务根地址；不要添加 /v1。远端必须 HTTPS。",
                theme,
            );
        }
        AddProviderStep::CustomBase => {
            let preview = blora_catalog::openai_base_candidates(&dialog.custom_base)
                .into_iter()
                .find(|base| base.ends_with("/v1"));
            let hint = if dialog.custom_base.trim().is_empty() {
                "OpenAI 兼容地址，通常以 /v1 结尾，例如 https://router.bloret.net/v1".to_owned()
            } else if let Some(base) = preview {
                format!("将请求 {base}/models")
            } else {
                format!(
                    "将请求 {}/models",
                    dialog.custom_base.trim().trim_end_matches('/')
                )
            };
            paint_prompt_block(
                frame,
                body,
                "API 基址",
                &dialog.custom_base,
                "https://host/v1",
                &hint,
                theme,
            );
        }
        AddProviderStep::ApiKey if dialog.custom_id.eq_ignore_ascii_case("crewrouter") => {
            if dialog.auth_mode == CrewAuthMode::Choose {
                frame.render_widget(Paragraph::new("CrewRouter sign-in\n\nEnter: authorize with OAuth device code (recommended)\nTab: connect with your API Key".to_owned()).style(theme.base()),body);
            } else if dialog.auth_mode == CrewAuthMode::ApiKey {
                let masked = dialog.api_key.chars().map(|_| '•').collect::<String>();
                paint_prompt_block(
                    frame,
                    body,
                    "CrewRouter API Key",
                    &masked,
                    "cr-sk-…",
                    "Stored only in the local private connection file",
                    theme,
                );
            } else if let Some(device) = dialog.device_code.as_ref() {
                frame.render_widget(
                    Paragraph::new(format!(
                        "CrewRouter OAuth 设备码登录\n\n请访问：{}\n\n在浏览器输入设备码：{}\n\n{}",
                        device.verification_uri,
                        device.user_code,
                        if dialog.oauth_waiting {
                            "等待浏览器完成授权…（Esc 取消）"
                        } else {
                            "提交授权后回到此处，Enter 轮询状态"
                        }
                    ))
                    .style(theme.base()),
                    body,
                );
            } else {
                frame.render_widget(Paragraph::new("CrewRouter 连接方式\n\nEnter：使用 OAuth 设备码登录（推荐）\n\nTab：改用 API Key 直接连接".to_owned()).style(theme.base()), body);
            }
        }
        AddProviderStep::ApiKey => {
            let masked: String = dialog.api_key.chars().map(|_| '•').collect();
            paint_prompt_block(
                frame,
                body,
                "API key",
                &masked,
                "",
                if dialog.custom_id.eq_ignore_ascii_case("crewrouter") {
                    "只保存在本机 CrewRouter 配置文件（Unix 0600）"
                } else {
                    "只保存在本机 ~/.config/blora/providers.json"
                },
                theme,
            );
        }
        AddProviderStep::Review => {
            let [format_row, base_row, list_body] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(2),
            ])
            .areas(body);
            // Only the ← / → glyphs cycle the format. The whole row used to be
            // one hit target, so hovering anywhere on it cycled the format on
            // every mouse move and fired a model fetch each time.
            let label_width = dialog.format.label().width() as u16;
            let left_arrow = Rect::new(format_row.x.saturating_add(7), format_row.y, 2, 1);
            let right_arrow = Rect::new(
                format_row.x.saturating_add(9).saturating_add(label_width),
                format_row.y,
                2,
                1,
            )
            .intersection(format_row);
            hits.add_provider_formats.push((left_arrow, -1));
            hits.add_provider_formats.push((right_arrow, 1));
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" 格式  ", theme.mute()),
                    Span::styled("← ".to_owned(), theme.fg(theme.rose)),
                    Span::styled(dialog.format.label().to_owned(), theme.fg(theme.text)),
                    Span::styled(" →".to_owned(), theme.fg(theme.rose)),
                ]))
                .style(theme.base()),
                format_row,
            );
            let base = if dialog.resolved_base.is_empty() {
                dialog.custom_base.trim()
            } else {
                dialog.resolved_base.as_str()
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" 基址  ", theme.mute()),
                    Span::styled(base.to_owned(), theme.fg(theme.text)),
                ]))
                .style(theme.base()),
                base_row,
            );
            if dialog.preview_models.is_empty() {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        " 没有列出模型。可切换格式重试，或返回修改基址。",
                        theme.fg(theme.rust),
                    )))
                    .style(theme.base()),
                    list_body,
                );
            } else {
                let shown = dialog
                    .preview_models
                    .len()
                    .clamp(1, list_body.height.max(1) as usize);
                let rows = split_n_rows(list_body, shown as u16);
                for (index, model) in dialog.preview_models.iter().take(shown).enumerate() {
                    let rect = rows.get(index).copied().unwrap_or(Rect::new(
                        list_body.x,
                        list_body.y,
                        0,
                        0,
                    ));
                    let label = if model.name == model.id {
                        model.id.clone()
                    } else {
                        format!("{}  {}", model.id, model.name)
                    };
                    frame.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled("   ", theme.mute()),
                            Span::styled(label, theme.fg(theme.text)),
                        ]))
                        .style(theme.base()),
                        rect,
                    );
                }
            }
        }
    }
    if let Some(err) = &dialog.error {
        frame.render_widget(
            Paragraph::new(err.clone())
                .wrap(ratatui::widgets::Wrap { trim: true })
                .style(theme.base().fg(theme.rust)),
            hint_row,
        );
    } else {
        let footer = match dialog.step {
            AddProviderStep::Catalog => i18n::tr(
                "hint.add_provider.catalog",
                " 输入筛选  ·  enter 下一步  ·  esc 关闭",
            ),
            AddProviderStep::Review => i18n::tr(
                "hint.add_provider.review",
                " enter 保存  ·  ←→ 切换格式  ·  esc 返回",
            ),
            _ => i18n::tr("hint.add_provider.next", " enter 下一步  ·  esc 上一步"),
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(footer, theme.mute()))).style(theme.base()),
            hint_row,
        );
    }
    hits
}

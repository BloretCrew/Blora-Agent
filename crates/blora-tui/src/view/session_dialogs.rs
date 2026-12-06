// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session permission, harness, and settings dialog rendering.

use super::*;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

pub fn render_harness_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &HarnessDialog,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    let Some(modal) = dialog_outer(area, 80, 18, dialog.fullscreen, dialog.minimized) else {
        return hits;
    };
    let inner = paint_dialog_frame(
        frame,
        modal,
        &i18n::tr("harness.title", "执行内核"),
        model.pointer,
        theme,
        &mut hits,
    );
    let inner = Rect::new(
        inner.x,
        inner.y.saturating_add(1),
        inner.width,
        inner.height.saturating_sub(1),
    );
    if dialog.minimized || inner.height == 0 {
        return hits;
    }
    let kinds = blora_types::HarnessKind::all();
    let extra_rows = if inner.height as usize > kinds.len() {
        3
    } else {
        0
    };
    let capacity = (inner.height.saturating_sub(extra_rows) as usize).min(kinds.len());
    let start = dialog
        .selected
        .saturating_sub(capacity.saturating_sub(1))
        .min(kinds.len().saturating_sub(capacity));
    let current = model.projection.map(|p| p.harness).unwrap_or_default();
    for (index, kind) in kinds.iter().enumerate().skip(start).take(capacity) {
        let row = Rect::new(inner.x, inner.y + (index - start) as u16, inner.width, 1);
        let available = dialog.available.get(index).copied().unwrap_or(false);
        let state = if !available {
            i18n::tr("harness.missing", "未安装")
        } else if *kind == current {
            i18n::tr("harness.current", "当前")
        } else {
            i18n::tr("harness.installed", "已安装")
        };
        let core = format!(
            "{}{}",
            if index == dialog.selected {
                "› "
            } else {
                "  "
            },
            kind.display_name()
        );
        let full = format!("{core} · {state}");
        let text = if usize::from(row.width) >= full.width() {
            full
        } else {
            core
        };
        let style = if !available {
            theme.mute()
        } else if index == dialog.selected {
            theme.rose_bold().bg(theme.bg_select)
        } else {
            theme.base()
        };
        frame.render_widget(
            Paragraph::new(ellipsize(&text, row.width as usize)).style(style),
            row,
        );
        hits.harness_rows.push((row, index));
    }
    if inner.height as usize > capacity {
        frame.render_widget(
            Paragraph::new(i18n::tr(
                "harness.boundary",
                "仅影响当前会话前台执行；运行中不可切换。",
            ))
            .wrap(ratatui::widgets::Wrap { trim: false })
            .style(theme.dim()),
            Rect::new(
                inner.x,
                inner.y + capacity as u16,
                inner.width,
                inner.height.saturating_sub(capacity as u16 + 1),
            ),
        );
        frame.render_widget(
            Paragraph::new(i18n::tr(
                "hint.select_confirm_close",
                "↑/↓ 选择 · Enter 确认 · Esc 关闭",
            ))
            .style(theme.mute()),
            Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
        );
    }
    hits
}

pub fn render_permission_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &PermissionDialog,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    let Some(modal) = dialog_outer(area, 76, 14, dialog.fullscreen, dialog.minimized) else {
        return hits;
    };
    let inner = paint_dialog_frame(
        frame,
        modal,
        &i18n::tr("dialog.permission", "权限模式"),
        model.pointer,
        theme,
        &mut hits,
    );
    let inner = Rect::new(
        inner.x,
        inner.y.saturating_add(1),
        inner.width,
        inner.height.saturating_sub(1),
    );
    if dialog.minimized || inner.height == 0 {
        return hits;
    }
    if dialog.confirm_bypass {
        frame.render_widget(
            Paragraph::new(if model.projection.is_some_and(|p| p.harness != blora_types::HarnessKind::Blora) {
                i18n::tr("harness.bypass_warning", "将跳过外部 CLI 权限确认，仅在可信工作区启用。\n\ny 确认启用 · n / Esc 取消")
            } else {
                i18n::tr("permission.bypass.warning", "将跳过工具权限确认，仅在可信工作区启用。\n\ny 确认启用 · n / Esc 取消")
            })
                .wrap(ratatui::widgets::Wrap { trim: false })
                .style(theme.fg(theme.rust)),
            Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1)),
        );
        frame.render_widget(
            Paragraph::new(i18n::tr(
                "permission.bypass.confirm_hint",
                "y 启用 · n/Esc 取消",
            ))
            .style(theme.fg(theme.rust)),
            Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
        );
        return hits;
    }
    let compact = inner.height < 10;
    let row_height = if compact { 1 } else { 2 };
    let capacity = (inner.height.saturating_sub(2) / row_height).max(1) as usize;
    let start = dialog.selected.saturating_sub(capacity.saturating_sub(1));
    for (index, mode) in PermissionMode::ALL
        .iter()
        .enumerate()
        .skip(start)
        .take(capacity)
    {
        let rect = Rect::new(
            inner.x,
            inner.y + ((index - start) as u16 * row_height),
            inner.width,
            row_height,
        );
        if rect.bottom() > inner.bottom() {
            break;
        }
        let name = i18n::permission_name(*mode);
        let current = if *mode == model.permission_mode {
            format!(" · {}", i18n::tr("permission.current", "当前"))
        } else {
            String::new()
        };
        let title = if usize::from(inner.width) < name.width() + 2 {
            name
        } else {
            format!(
                "{} {}{}",
                if index == dialog.selected { "›" } else { " " },
                name,
                current
            )
        };
        let text = if compact {
            title
        } else {
            format!("{title}\n  {}", permission_description(*mode))
        };
        let style = if index == dialog.selected {
            theme.base().bg(theme.bg_select)
        } else {
            theme.base()
        };
        frame.render_widget(Paragraph::new(text).style(style), rect);
        hits.permission_rows.push((rect, index));
    }
    if inner.height >= 2 {
        let detail = Rect::new(inner.x, inner.bottom() - 2, inner.width, 1);
        frame.render_widget(
            Paragraph::new(if model.projection.is_some_and(|p| p.harness != blora_types::HarnessKind::Blora) {
                i18n::tr("harness.permission_scope", "外部内核使用自身权限体系，此处映射到对应模式。")
            } else {
                permission_description(PermissionMode::ALL[dialog.selected])
            })
                .style(theme.mute()),
            detail,
        );
        let hint = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        frame.render_widget(
            Paragraph::new(i18n::tr(
                "permission.select_hint",
                "↑↓ 选择 · Enter 确认 · Esc 取消",
            ))
            .style(theme.mute()),
            hint,
        );
    }
    hits
}

pub fn render_settings_page(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let inner = inset(area);
    if inner.height < 4 || inner.width < 12 {
        return;
    }
    let [header, rule, tabs, _, body, hint] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .areas(inner);

    let close_label = i18n::tr("settings.back", "[Esc 返回]");
    let close_w = (close_label.width() as u16).min(header.width / 2);
    let title_area = Rect::new(header.x, header.y, header.width.saturating_sub(close_w), 1);
    let close_area = Rect::new(title_area.right(), header.y, close_w, 1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("✦ ", theme.rose_bold()),
            Span::styled(
                i18n::tr("sidebar.settings", "设置"),
                theme.fg(theme.text).add_modifier(Modifier::BOLD),
            ),
        ]))
        .style(theme.base()),
        title_area,
    );
    let close_hovered = model
        .pointer
        .is_some_and(|(col, row)| contains(close_area, col, row));
    frame.render_widget(
        Paragraph::new(close_label).style(if close_hovered {
            theme
                .fg(theme.rose)
                .bg(theme.bg_select)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.fg(theme.rose)
        }),
        close_area,
    );
    hits.traffic_lights[0] = Some(close_area);
    render_rule(frame, rule, theme);
    render_settings_body(frame, tabs, body, hint, model, dialog, theme, hits);
}

fn render_settings_body(
    frame: &mut Frame<'_>,
    tabs: Rect,
    body: Rect,
    hint: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let native_settings = i18n::tr("harness.native_settings", "Blora 原生设置");
    let pages = ["常规", "外观", native_settings.as_str()];
    let tab_width = (tabs.width / pages.len() as u16).max(1);
    for (index, label) in pages.iter().enumerate() {
        let rect = Rect {
            x: tabs.x + tab_width * index as u16,
            y: tabs.y,
            width: if index + 1 == pages.len() {
                tabs.width.saturating_sub(tab_width * index as u16)
            } else {
                tab_width
            },
            height: tabs.height,
        };
        hits.settings_tabs.push((rect, index));
        let tab_hovered = model
            .pointer
            .is_some_and(|(col, row)| contains(rect, col, row));
        frame.render_widget(
            Paragraph::new(if index == dialog.page {
                format!("[ {label} ]")
            } else {
                format!("  {label}  ")
            })
            .style(if index == dialog.page {
                theme
                    .fg(theme.rose)
                    .bg(theme.bg_select)
                    .add_modifier(Modifier::BOLD)
            } else if tab_hovered {
                theme.fg(theme.text).bg(theme.bg_select)
            } else {
                theme.mute()
            }),
            rect,
        );
    }
    let permission_name = i18n::permission_name(model.permission_mode);
    let permission_label = i18n::tr("dialog.permission", "权限模式");
    let context_label = match blora_catalog::context_limit(model.model) {
        Some(limit) if limit > 0 => format!("{}K", limit / 1000),
        _ => "自动".to_owned(),
    };
    let rows: &[(&str, &str)] = match dialog.page {
        0 => &[
            (&permission_label, &permission_name),
            (
                "隐藏工具调用",
                if model.hide_tools { "开启" } else { "关闭" },
            ),
            ("确认提示", "始终显示"),
            ("终端标题", "启用"),
            ("首次使用引导", "打开"),
        ],
        1 => &[
            ("主题", model.theme_name()),
            ("配色模式", theme::scheme().as_str()),
            (
                "减少编辑器动画",
                if model.right_panel.is_some_and(|panel| panel.reduce_motion) {
                    "开启"
                } else {
                    "关闭"
                },
            ),
            ("界面语言", "简体中文"),
            (
                "消息角色标记",
                if model.message_roles {
                    "开启"
                } else {
                    "关闭"
                },
            ),
        ],
        _ => &[
            (
                "供应商",
                if model.provider.is_empty() {
                    "默认"
                } else {
                    model.provider
                },
            ),
            (
                "模型",
                if model.model.is_empty() {
                    "默认"
                } else {
                    model.model
                },
            ),
            ("上下文窗口", &context_label),
            ("响应方式", "流式"),
        ],
    };
    let rows_area = split_n_rows(body, rows.len() as u16);
    for (index, (label, value)) in rows.iter().enumerate() {
        let rect = rows_area[index];
        let selected = index == dialog.selected;
        let hovered = model
            .pointer
            .is_some_and(|(col, row)| contains(rect, col, row));
        let style = if selected || hovered {
            theme.base().bg(theme.bg_select)
        } else {
            theme.base()
        };
        let (val_display, val_style) = match *value {
            "开启" => (
                "● 开启".to_owned(),
                theme.fg(theme.sage).add_modifier(Modifier::BOLD),
            ),
            "关闭" => ("○ 关闭".to_owned(), theme.mute()),
            other => (other.to_owned(), theme.fg(theme.sage)),
        };
        let mut spans = vec![
            Span::styled(if selected { "❯ " } else { "  " }, theme.fg(theme.rose)),
            Span::styled(format!("{label:<14}"), theme.fg(theme.text)),
            Span::styled(val_display, val_style),
        ];
        if selected {
            let suffix = match (dialog.page, index) {
                (0, 0..=1) | (1, 0..=2 | 4) => Some("  ‹ ›"),
                (0, 4) => Some("  Enter ↗"),
                (2, 0..=1) if *value != "默认" => Some("  ← 重置"),
                _ => None,
            };
            if let Some(suffix) = suffix {
                spans.push(Span::styled(suffix, theme.mute()));
            }
        }
        frame.render_widget(Paragraph::new(Line::from(spans)).style(style), rect);
        hits.settings_rows.push((rect, index));
    }
    frame.render_widget(
        Paragraph::new("↑↓ 选择 · ←→ 修改 · Tab 切换分类 · Enter 确认 · Esc 返回对话")
            .style(theme.mute()),
        hint,
    );
}

pub fn render_settings_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    let Some(modal) = dialog_outer(area, 76, 15, dialog.fullscreen, dialog.minimized) else {
        return hits;
    };
    let inner = paint_dialog_frame(frame, modal, "设置", model.pointer, theme, &mut hits);
    if dialog.minimized {
        return hits;
    }
    let [_, tabs, body, hint] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .areas(inner);
    render_settings_body(frame, tabs, body, hint, model, dialog, theme, &mut hits);
    hits
}

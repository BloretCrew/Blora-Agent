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
    let Some(modal) = dialog_outer(area, 76, 16, dialog.fullscreen, dialog.minimized) else {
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
    let compact = inner.height < 12;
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
        let title = if *mode == blora_policy::PermissionMode::Yolo {
            format!("{title} ⚠")
        } else {
            title
        };
        let text = if compact {
            title
        } else if *mode == blora_policy::PermissionMode::Yolo {
            format!(
                "{title}\n  {}",
                i18n::tr(
                    "permission.bypass.warning",
                    "全自动会跳过工具审批；硬性拒绝、网络与沙盒限制仍生效。",
                )
            )
        } else {
            format!("{title}\n  {}", permission_description(*mode))
        };
        let mut style = if *mode == PermissionMode::Yolo {
            theme.fg(theme.rust)
        } else {
            theme.base()
        };
        if index == dialog.selected {
            style = style.bg(theme.bg_select);
        }
        frame.render_widget(Paragraph::new(text).style(style), rect);
        hits.permission_rows.push((rect, index));
    }
    if inner.height >= 2 {
        let detail = Rect::new(inner.x, inner.bottom() - 2, inner.width, 1);
        frame.render_widget(
            Paragraph::new(
                if model
                    .projection
                    .is_some_and(|p| p.harness != blora_types::HarnessKind::Blora)
                {
                    i18n::tr(
                        "harness.permission_scope",
                        "外部内核使用自身权限体系，此处映射到对应模式。",
                    )
                } else {
                    permission_description(PermissionMode::ALL[dialog.selected])
                },
            )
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

fn render_settings_body(
    frame: &mut Frame<'_>,
    tabs: Option<Rect>,
    body: Rect,
    hint: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if let Some(tabs) = tabs {
        super::settings_page::render_settings_tabs(frame, tabs, model, dialog, theme, hits);
    }
    let hint_text = match dialog.page {
        crate::settings::CHANNELS_SETTINGS_PAGE => {
            crate::view::render_channels_settings(
                frame,
                body,
                &dialog.channels,
                model.pointer,
                theme,
                model.tick,
                hits,
            );
            crate::channels_wizard::channels_hint(dialog)
        }
        crate::settings::GROUP_SETTINGS_PAGE => {
            crate::view::render_group_settings(
                frame,
                body,
                &dialog.channels,
                model.pointer,
                theme,
                model.tick,
                hits,
            );
            crate::channels_wizard::group_hint(dialog)
        }
        crate::settings::NEW_SESSION_PAGE => {
            super::settings_page::render_settings_content(frame, body, model, dialog, theme, hits);
            "↑↓ 选择 · Enter 打开模型选择 / 重置 · ←→ 修改运行模式与权限 · Tab 切页 · Esc 返回"
        }
        crate::web_settings::PAGE => {
            super::settings_page::render_settings_content(frame, body, model, dialog, theme, hits);
            web_settings_hint(dialog)
        }
        crate::network_settings::PAGE => {
            super::settings_page::render_settings_content(frame, body, model, dialog, theme, hits);
            network_settings_hint(dialog)
        }
        crate::github_settings::PAGE => {
            super::settings_page::render_settings_content(frame, body, model, dialog, theme, hits);
            "↑↓ 选择 · ←→ 修改 · Enter 保存/执行 · Tab 切页 · Esc 返回对话"
        }
        crate::settings::SETTINGS_DAEMON_PAGE => {
            super::settings_page::render_settings_content(frame, body, model, dialog, theme, hits);
            daemon_settings_hint(dialog)
        }
        2 => {
            super::settings_page::render_settings_content(frame, body, model, dialog, theme, hits);
            "↑↓ 选择 · Enter 打开模型选择 · ← 恢复跟随默认 · Tab 切页 · Esc 返回"
        }
        _ => {
            super::settings_page::render_settings_content(frame, body, model, dialog, theme, hits);
            "↑↓ 选择 · ←→ 修改 · Enter 确认 · Tab 切页 · Esc 返回对话"
        }
    };
    render_settings_hint(frame, hint, hint_text, theme);
}

fn web_settings_hint(dialog: &SettingsDialog) -> &'static str {
    if dialog.web_dirty() {
        "←→ 修改 · Enter 保存到当前工作区 · Esc 撤销"
    } else if dialog.selected == 4 {
        "自动模式允许将查询发给备用服务 · ←→ 修改"
    } else {
        "↑↓ 选择 · ←→ 修改 · Enter 保存 · Tab 切换 · Esc 返回"
    }
}

fn network_settings_hint(dialog: &SettingsDialog) -> &'static str {
    if !dialog.daemon.available {
        "网络设置仅在连接 Daemon 时可用 · Tab 切页 · Esc 返回"
    } else if dialog.network_editor.saving {
        "正在保存网络设置"
    } else if dialog.port_editing() {
        "输入端口 1024–65535（回环可 0）· Enter 确认 · Esc 取消输入"
    } else if dialog.network_dirty() {
        "←→ 修改 · Enter 保存到 Daemon · Esc 撤销"
    } else {
        "↑↓ 选择 · ←→/数字改端口 · Enter 操作 · Tab 切换 · Esc 返回"
    }
}

fn daemon_settings_hint(dialog: &SettingsDialog) -> &'static str {
    if dialog.daemon_confirm.is_some() {
        "再次 Enter 确认操作 · Esc 取消"
    } else if dialog.daemon.available {
        "↑↓ 选择 · ←→ 切换评估标签 · Enter 执行/开关 · Tab 切页 · Esc 返回"
    } else {
        "Daemon 管理仅在附着 daemon 时可用 · Tab 切页 · Esc 返回对话"
    }
}

fn render_settings_hint(frame: &mut Frame<'_>, hint: Rect, hint_text: &str, theme: &Theme) {
    if hint.width == 0 || hint.height == 0 {
        return;
    }
    let hint_width = hint_text.width();
    let hint_pad = usize::from(hint.width).saturating_sub(hint_width) / 2;
    let line = if usize::from(hint.width) < hint_width {
        let mut clipped = String::new();
        let mut used = 0usize;
        for ch in hint_text.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + cw > usize::from(hint.width) {
                break;
            }
            used += cw;
            clipped.push(ch);
        }
        clipped
    } else {
        format!("{}{hint_text}", " ".repeat(hint_pad))
    };
    frame.render_widget(Paragraph::new(line).style(theme.mute()), hint);
}

/// Settings rendered as a page in the main conversation area instead of a modal.
#[cfg(test)]
pub fn render_settings_page(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
) -> HitMap {
    render_settings_page_with_options(frame, area, model, dialog, theme, true)
}

pub(crate) fn render_settings_page_with_options(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
    show_tabs: bool,
) -> HitMap {
    let mut hits = HitMap {
        modal: true,
        modal_area: Some(area),
        ..HitMap::default()
    };
    frame.render_widget(Block::default().style(theme.base()), area);
    if area.width < 12 || area.height < 4 {
        return hits;
    }
    let inner = Rect::new(
        area.x.saturating_add(2),
        area.y.saturating_add(1),
        area.width.saturating_sub(4),
        area.height.saturating_sub(2),
    );
    if inner.width < 4 || inner.height < 2 {
        return hits;
    }
    let header = Rect::new(inner.x, inner.y, inner.width, 1);
    let compact = inner.height < 4;
    let tabs_height = u16::from(show_tabs && !compact);
    let hint_height = u16::from(!compact);
    let body_height = inner
        .height
        .saturating_sub(1 + tabs_height + hint_height)
        .max(1);
    let mut y = inner.y.saturating_add(1);
    let tabs = (tabs_height > 0).then(|| {
        let rect = Rect::new(inner.x, y, inner.width, 1);
        y = y.saturating_add(1);
        rect
    });
    let body = Rect::new(
        inner.x,
        y,
        inner.width,
        body_height.min(inner.bottom().saturating_sub(y)),
    );
    let hint = if hint_height > 0 {
        Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1)
    } else {
        Rect::default()
    };
    super::settings_page::render_page_header(frame, header, model, dialog, theme);
    render_settings_body(frame, tabs, body, hint, model, dialog, theme, &mut hits);
    hits
}

pub fn render_settings_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    let Some(modal) = dialog_outer(area, 88, 18, dialog.fullscreen, dialog.minimized) else {
        return hits;
    };
    let inner = paint_dialog_frame(frame, modal, "设置", model.pointer, theme, &mut hits);
    if dialog.minimized || inner.height == 0 {
        return hits;
    }
    let [header, tabs, body, hint] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(inner);
    let body = Rect::new(
        body.x.saturating_add(1),
        body.y,
        body.width.saturating_sub(2),
        body.height,
    );
    let hint = Rect::new(
        hint.x.saturating_add(1),
        hint.y,
        hint.width.saturating_sub(2),
        hint.height,
    );
    super::settings_page::render_page_header(frame, header, model, dialog, theme);
    render_settings_body(
        frame,
        Some(tabs),
        body,
        hint,
        model,
        dialog,
        theme,
        &mut hits,
    );
    hits
}

pub fn render_exit_confirm_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    pointer: Option<(u16, u16)>,
    selected: usize,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let Some(modal) = dialog_outer(area, 58, 11, false, false) else {
        return;
    };
    hits.modal = true;
    hits.modal_area = Some(modal);
    let inner = paint_dialog_frame(frame, modal, "退出确认", pointer, theme, hits);
    if inner.height < 5 {
        return;
    }
    let [_, prompt_row, _, options_area, hint_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(inner);
    let inset = |rect: Rect| {
        Rect::new(
            rect.x.saturating_add(1),
            rect.y,
            rect.width.saturating_sub(2),
            rect.height,
        )
    };
    frame.render_widget(
        Paragraph::new("当前仍有任务正在运行，请选择退出方式：").style(theme.base()),
        inset(prompt_row),
    );
    let options = [
        ("1", "取消当前运行并退出"),
        ("2", "保留后台运行并退出"),
        ("3", "留在当前界面"),
    ];
    let rows = split_n_rows(inset(options_area), options.len() as u16);
    for (index, (key_label, text)) in options.iter().enumerate() {
        let Some(rect) = rows.get(index).copied() else {
            break;
        };
        if rect.height == 0 {
            continue;
        }
        hits.exit_confirm_rows.push((rect, index));
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        let active = index == selected;
        let fill = if active || hovered {
            theme.base().bg(theme.bg_select)
        } else {
            theme.base()
        };
        let marker = if active || hovered { "❯ " } else { "  " };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(marker, theme.fg(theme.rose)),
                Span::styled(format!("{key_label}  "), theme.fg(theme.accent)),
                Span::styled((*text).to_owned(), theme.fg(theme.text)),
            ]))
            .style(fill),
            rect,
        );
    }
    let hint_text = "↑↓ 选择 · Enter 确认 · 1/2/3 快捷 · Esc 取消";
    let pad = usize::from(hint_row.width).saturating_sub(hint_text.width()) / 2;
    frame.render_widget(
        Paragraph::new(format!("{}{hint_text}", " ".repeat(pad))).style(theme.mute()),
        hint_row,
    );
}

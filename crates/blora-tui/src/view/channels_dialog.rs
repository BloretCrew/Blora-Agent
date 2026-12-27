// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `/channels` IM 渠道管理面板渲染（复用项目星动画 `spinner(tick)`）。

pub use crate::channels_wizard::{ChannelsDialog, ChannelsMode, ChannelsTab, FormField};
use crate::channels_wizard::{
    SUPPORTED_PLATFORMS, platform_hint, platform_label, qr_halfblock_rows,
};
use crate::theme::Theme;
use crate::view::ChannelsAction;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::{dialog_outer, ellipsize, paint_dialog_frame, spinner};

fn state_badge(state: &str, spin: char, theme: &Theme) -> (String, Style) {
    match state {
        "online" => ("● 在线".to_owned(), theme.fg(theme.sage)),
        "starting" => (format!("{spin} 启动中"), theme.fg(theme.amber)),
        "reconnecting" => (format!("{spin} 重连中"), theme.fg(theme.amber)),
        "error" => ("● 异常".to_owned(), theme.fg(theme.rose)),
        _ => ("○ 已停止".to_owned(), theme.mute()),
    }
}

fn write_button(
    frame: &mut Frame<'_>,
    area: Rect,
    label: &str,
    action: ChannelsAction,
    theme: &Theme,
    hits: &mut crate::view::HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            label.to_owned(),
            Style::default().bg(theme.bg_raised).fg(theme.text),
        ))),
        area,
    );
    hits.channels_actions.push((area, action));
}

fn button_row(
    frame: &mut Frame<'_>,
    rect: Rect,
    buttons: &[(&str, ChannelsAction)],
    theme: &Theme,
    hits: &mut crate::view::HitMap,
) {
    let mut x = rect.x.saturating_add(2);
    for (label, action) in buttons {
        let width = u16::try_from(label.width()).unwrap_or(10).saturating_add(2);
        if x.saturating_add(width) > rect.right() {
            break;
        }
        write_button(
            frame,
            Rect::new(x, rect.y, width, 1),
            &format!(" {label} "),
            *action,
            theme,
            hits,
        );
        x = x.saturating_add(width).saturating_add(1);
    }
}

pub fn render_channels_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &ChannelsDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
) -> crate::view::HitMap {
    let mut hits = crate::view::HitMap {
        modal: true,
        ..crate::view::HitMap::default()
    };
    let compact_width = 94.min(area.width.saturating_sub(2).max(40));
    let compact_height = 36.min(area.height.saturating_sub(2).max(16));
    let Some(frame_rect) = dialog_outer(
        area,
        compact_width,
        compact_height,
        dialog.fullscreen,
        dialog.minimized,
    ) else {
        return hits;
    };

    let title = match dialog.mode {
        ChannelsMode::EditForm => {
            if dialog.is_editing_new() {
                "新增 IM 渠道 · 配置"
            } else {
                "编辑 IM 渠道配置"
            }
        }
        ChannelsMode::PlatformPick => "新增渠道 · 选择平台",
        ChannelsMode::WeixinQr => "个人微信 · 扫码登录",
        ChannelsMode::FeishuQr => "飞书 / Lark · 扫码创建应用",
        ChannelsMode::ConfirmDelete(_) => "删除渠道确认",
        ChannelsMode::List => "IM 渠道管理",
    };

    frame.render_widget(Clear, frame_rect);
    let inner = paint_dialog_frame(frame, frame_rect, title, pointer, theme, &mut hits);
    if inner.height < 3 || inner.width < 10 || dialog.minimized {
        return hits;
    }

    let spin = spinner(tick);
    let max_w = usize::from(inner.width.saturating_sub(4));
    // 布局：inner.y -> Tab 栏，inner.y + 1 -> 工具按钮行，inner.y + 2 起为正文。
    let body_top = inner.y.saturating_add(2);
    let footer_y = inner.bottom().saturating_sub(1);
    let has_error = dialog.error.is_some();
    let status_rows: u16 = if has_error { 3 } else { 2 };
    let body_bottom = footer_y.saturating_sub(status_rows);
    let body_h = body_bottom.saturating_sub(body_top);

    // 1. Tab 切换条
    let tab_y = inner.y;
    let mut x = inner.x.saturating_add(2);
    let channels_label = format!(" 渠道 ({}) ", dialog.items.len());
    let pending = dialog.pairing.pending.len();
    let pairing_label = if pending > 0 {
        format!(" 配对审批 ({pending} 待批) ")
    } else {
        format!(" 配对审批 ({}) ", dialog.pairing.approved.len())
    };
    for (label, tab) in [
        (channels_label, ChannelsTab::Channels),
        (pairing_label, ChannelsTab::Pairing),
    ] {
        let w = u16::try_from(label.width()).unwrap_or(12);
        if x.saturating_add(w) > inner.right() {
            break;
        }
        let active = dialog.tab == tab;
        let style = if active {
            Style::default()
                .bg(theme.accent)
                .fg(theme.on_accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(theme.bg_raised).fg(theme.text_dim)
        };
        let rect = Rect::new(x, tab_y, w, 1);
        frame.render_widget(Paragraph::new(Line::from(Span::styled(label, style))), rect);
        hits.channels_actions
            .push((rect, ChannelsAction::SelectTab(tab)));
        x = x.saturating_add(w).saturating_add(2);
    }

    // 2. 工具按钮行
    render_toolbar(
        frame,
        Rect::new(inner.x, inner.y.saturating_add(1), inner.width, 1),
        dialog,
        theme,
        &mut hits,
    );

    render_body(
        frame,
        Rect::new(inner.x, body_top, inner.width, body_h),
        dialog,
        theme,
        tick,
        spin,
        &mut hits,
    );

    // 状态 / 错误行
    let msg_top = body_bottom;
    let msg_rect = Rect::new(
        inner.x.saturating_add(1),
        msg_top,
        inner.width.saturating_sub(2),
        status_rows,
    );
    let mut lines = Vec::new();
    if let Some(err) = &dialog.error {
        lines.push(Line::from(Span::styled(
            format!("错误: {err}"),
            theme.fg(theme.rose),
        )));
        if dialog.loading || dialog.busy {
            lines.push(Line::from(Span::styled(
                format!("{spin} 正在与后台服务通信…"),
                theme.fg(theme.amber),
            )));
        }
    } else {
        let prefix = if dialog.loading || dialog.busy {
            format!("{spin} ")
        } else {
            String::new()
        };
        lines.push(Line::from(Span::styled(
            format!("{prefix}{}", dialog.status),
            if dialog.loading || dialog.busy {
                theme.fg(theme.amber)
            } else {
                theme.fg(theme.text_dim)
            },
        )));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), msg_rect);

    // 底部快捷键提示
    let footer = match dialog.mode {
        ChannelsMode::List => match dialog.tab {
            ChannelsTab::Channels => {
                " Tab 切配对 · ↑↓ 选择 · Enter/e 编辑 · s/r 启停 · R 重启 · a 新增 · q 扫码 · d 删除 · Esc 关闭"
            }
            ChannelsTab::Pairing => {
                " Tab 切渠道 · ↑↓ 选择 · Enter/a 批准待批用户 · d/x 撤销已授权用户 · u 刷新 · Esc 关闭"
            }
        },
        ChannelsMode::EditForm => {
            " ↑↓/Tab 换字段 · ←→ 切选项 · Ctrl+Q 扫码 · Ctrl+S 保存 · 末项 Enter 保存 · Esc 返回 "
        }
        ChannelsMode::PlatformPick => " ↑↓ 选择平台 · Enter 进入 · 微信可直接扫码 · Esc 返回 ",
        ChannelsMode::WeixinQr | ChannelsMode::FeishuQr => {
            " 手机扫码并在手机端确认 · r 刷新二维码 · Esc 返回列表 "
        }
        ChannelsMode::ConfirmDelete(_) => " 按 y 确认删除 · 其他任意键取消 ",
    };
    let foot_rect = Rect::new(inner.x, footer_y, inner.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            ellipsize(footer, max_w),
            theme.mute(),
        ))),
        foot_rect,
    );

    hits
}

fn render_toolbar(
    frame: &mut Frame<'_>,
    rect: Rect,
    dialog: &ChannelsDialog,
    theme: &Theme,
    hits: &mut crate::view::HitMap,
) {
    if rect.height == 0 || rect.width < 20 {
        return;
    }
    match dialog.mode {
        ChannelsMode::List => match dialog.tab {
            ChannelsTab::Channels => button_row(
                frame,
                rect,
                &[
                    ("启停 s", ChannelsAction::StartStop),
                    ("重启 R", ChannelsAction::Restart),
                    ("新增 a", ChannelsAction::Add),
                    ("编辑 e", ChannelsAction::Edit),
                    ("扫码 q", ChannelsAction::QrLogin),
                    ("删除 d", ChannelsAction::Delete),
                ],
                theme,
                hits,
            ),
            ChannelsTab::Pairing => button_row(
                frame,
                rect,
                &[
                    ("批准选中 Enter/a", ChannelsAction::Approve),
                    ("撤销选中 d", ChannelsAction::Revoke),
                    ("刷新", ChannelsAction::Refresh),
                ],
                theme,
                hits,
            ),
        },
        ChannelsMode::EditForm => {
            let mut buttons: Vec<(&str, ChannelsAction)> = vec![
                ("保存 Ctrl+S", ChannelsAction::Save),
                ("返回 Esc", ChannelsAction::Back),
            ];
            if matches!(dialog.base_config_platform(), "weixin" | "feishu") {
                buttons.insert(1, ("扫码登录 Ctrl+Q", ChannelsAction::QrLogin));
            }
            button_row(frame, rect, &buttons, theme, hits);
        }
        ChannelsMode::PlatformPick | ChannelsMode::WeixinQr | ChannelsMode::FeishuQr => button_row(
            frame,
            rect,
            &[("返回 Esc", ChannelsAction::Back)],
            theme,
            hits,
        ),
        ChannelsMode::ConfirmDelete(_) => {}
    }
}

fn render_body(
    frame: &mut Frame<'_>,
    rect: Rect,
    dialog: &ChannelsDialog,
    theme: &Theme,
    _tick: u64,
    spin: char,
    hits: &mut crate::view::HitMap,
) {
    if rect.height == 0 || rect.width == 0 {
        return;
    }
    match dialog.mode {
        ChannelsMode::List => match dialog.tab {
            ChannelsTab::Channels => render_channel_rows(frame, rect, dialog, theme, spin, hits),
            ChannelsTab::Pairing => render_pairing_rows(frame, rect, dialog, theme, spin, hits),
        },
        ChannelsMode::PlatformPick => {
            let mut y = rect.y;
            for (idx, platform) in SUPPORTED_PLATFORMS.iter().enumerate() {
                if y >= rect.bottom() {
                    break;
                }
                let selected = idx == dialog.platform_selected();
                let row_rect = Rect::new(rect.x, y, rect.width, 1);
                if selected {
                    frame.render_widget(
                        Block::default().style(Style::default().bg(theme.bg_select)),
                        row_rect,
                    );
                }
                hits.channels_actions
                    .push((row_rect, ChannelsAction::PlatformRow(idx)));
                let marker = if selected { "❯" } else { " " };
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(format!("  {marker} "), theme.fg(theme.rose)),
                        Span::styled(
                            format!("{:<22}", platform_label(platform)),
                            theme.fg(theme.text),
                        ),
                        Span::styled(platform_hint(platform), theme.mute()),
                    ])),
                    row_rect,
                );
                y = y.saturating_add(1);
            }
        }
        ChannelsMode::EditForm => render_edit_form(frame, rect, dialog, theme, hits),
        ChannelsMode::WeixinQr | ChannelsMode::FeishuQr => {
            render_qr_view(frame, rect, dialog, theme, spin, hits)
        }
        ChannelsMode::ConfirmDelete(ref id) => {
            let lines = vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!("  确定要删除渠道「{id}」吗？"),
                    theme.fg(theme.rose).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  删除后该渠道将停止运行并移除本地配置；已配对的授权记录仍保留。",
                    theme.fg(theme.text_dim),
                )),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rect);
        }
    }
}

fn render_channel_rows(
    frame: &mut Frame<'_>,
    rect: Rect,
    dialog: &ChannelsDialog,
    theme: &Theme,
    spin: char,
    hits: &mut crate::view::HitMap,
) {
    if rect.height < 2 {
        return;
    }
    let header_rect = Rect::new(rect.x, rect.y, rect.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(
                "  {:<8} {:<18} {:<20} {:<16} {}",
                "状态", "ID", "平台", "名称", "私聊/群聊策略"
            ),
            theme.mute().add_modifier(Modifier::BOLD),
        ))),
        header_rect,
    );
    let list_h = usize::from(rect.height.saturating_sub(1));
    let start = if dialog.items.is_empty() || dialog.selected < list_h {
        0
    } else {
        (dialog.selected + 1 - list_h).min(dialog.items.len() - list_h.min(dialog.items.len()))
    };
    if dialog.items.is_empty() {
        let y = rect.y.saturating_add(2);
        if y < rect.bottom() {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "  暂无 IM 渠道。按 a 新增个人微信 / 飞书 / 企业微信 / iMessage 渠道。",
                    theme.mute(),
                ))),
                Rect::new(rect.x, y, rect.width, 1),
            );
        }
        return;
    }
    for (row_offset, idx) in (start..dialog.items.len()).take(list_h).enumerate() {
        let info = &dialog.items[idx];
        let y = rect
            .y
            .saturating_add(1)
            .saturating_add(u16::try_from(row_offset).unwrap_or(0));
        let row_rect = Rect::new(rect.x, y, rect.width, 1);
        let selected = idx == dialog.selected;
        if selected {
            frame.render_widget(
                Block::default().style(Style::default().bg(theme.bg_select)),
                row_rect,
            );
        }
        hits.channels_actions
            .push((row_rect, ChannelsAction::ChannelRow(idx)));
        let (badge, badge_style) = state_badge(&info.state, spin, theme);
        let name = info
            .config
            .name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&info.config.id)
            .to_owned();
        let marker = if selected { "❯" } else { " " };
        let id_w = 18;
        let plat_w = 20;
        let name_w = 16;
        let line = Line::from(vec![
            Span::styled(format!(" {marker} "), theme.fg(theme.rose)),
            Span::styled(format!("{badge:<8}"), badge_style),
            Span::styled(
                format!(" {:<id_w$} ", ellipsize(&info.config.id, id_w - 2)),
                theme.fg(theme.text),
            ),
            Span::styled(
                format!(
                    "{:<plat_w$}",
                    ellipsize(platform_label(&info.config.platform), plat_w - 2)
                ),
                theme.fg(theme.text_dim),
            ),
            Span::styled(
                format!("{:<name_w$}", ellipsize(&name, name_w - 2)),
                theme.fg(theme.text),
            ),
            Span::styled(
                ellipsize(
                    &format!("{}/{}", info.config.dm_policy, info.config.group_policy),
                    usize::from(rect.width.saturating_sub(68)),
                ),
                theme.mute(),
            ),
        ]);
        frame.render_widget(Paragraph::new(line), row_rect);
    }
    let _ = spin;
}

fn render_pairing_rows(
    frame: &mut Frame<'_>,
    rect: Rect,
    dialog: &ChannelsDialog,
    theme: &Theme,
    spin: char,
    hits: &mut crate::view::HitMap,
) {
    let pending = &dialog.pairing.pending;
    let approved = &dialog.pairing.approved;
    // 构造扁平条目：(虚拟下标, 是否标题行, 文本内容, 过期秒数)
    enum Entry {
        Header(String),
        Pending(usize),
        Approved(usize),
    }
    let mut entries: Vec<Entry> = Vec::new();
    entries.push(Entry::Header(format!(
        "待批准请求 ({}) · Enter/a 批准选中用户",
        pending.len()
    )));
    for (idx, item) in pending.iter().enumerate() {
        entries.push(Entry::Pending(idx));
        let _ = item;
    }
    if pending.is_empty() {
        entries.push(Entry::Header("  （暂无待批准请求）".to_owned()));
    }
    entries.push(Entry::Header(format!(
        "已授权用户 ({}) · d/x 撤销选中用户权限",
        approved.len()
    )));
    for (idx, item) in approved.iter().enumerate() {
        entries.push(Entry::Approved(idx));
        let _ = item;
    }
    if approved.is_empty() {
        entries.push(Entry::Header("  （暂无已授权用户）".to_owned()));
    }

    // 选中虚拟下标在 entries 中的位置
    let selected_virtual = dialog.pairing_cursor;
    let mut sel_entry_pos = 0usize;
    let mut virt_idx = 0usize;
    for (pos, entry) in entries.iter().enumerate() {
        match entry {
            Entry::Pending(_) | Entry::Approved(_) => {
                if virt_idx == selected_virtual {
                    sel_entry_pos = pos;
                    break;
                }
                virt_idx += 1;
            }
            Entry::Header(_) => {}
        }
    }

    let total = entries.len();
    let vis = usize::from(rect.height).max(1);
    let start = if sel_entry_pos < vis {
        0
    } else {
        (sel_entry_pos + 1 - vis).min(total.saturating_sub(vis))
    };

    let now = chrono::Utc::now().timestamp_millis();
    for (offset, entry) in entries.iter().skip(start).take(vis).enumerate() {
        let y = rect.y.saturating_add(u16::try_from(offset).unwrap_or(0));
        let row_rect = Rect::new(rect.x, y, rect.width, 1);
        match entry {
            Entry::Header(text) => {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        ellipsize(text, usize::from(rect.width)),
                        theme.fg(theme.sage).add_modifier(Modifier::BOLD),
                    ))),
                    row_rect,
                );
            }
            Entry::Pending(idx) => {
                let Some(item) = pending.get(*idx) else {
                    continue;
                };
                let virtual_index = *idx;
                let selected = virtual_index == selected_virtual;
                if selected {
                    frame.render_widget(
                        Block::default().style(Style::default().bg(theme.bg_select)),
                        row_rect,
                    );
                }
                hits.channels_actions
                    .push((row_rect, ChannelsAction::PairingRow(virtual_index)));
                let remain_secs = ((item.expires_at_ms - now).max(0)) / 1000;
                let remain = format!("{}分{}秒后过期", remain_secs / 60, remain_secs % 60);
                let name = item.user_name.as_deref().unwrap_or("-");
                let marker = if selected { "❯" } else { " " };
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            format!("  {marker} [{virt:>2}] ", virt = virtual_index + 1),
                            theme.fg(theme.rose),
                        ),
                        Span::styled(
                            format!("{:<14}", ellipsize(&item.channel_id, 14)),
                            theme.fg(theme.text),
                        ),
                        Span::styled(
                            format!("{:<12}", ellipsize(&item.platform, 12)),
                            theme.mute(),
                        ),
                        Span::styled(
                            format!("用户 {} ", ellipsize(&item.user_id, 26)),
                            theme.fg(theme.text),
                        ),
                        Span::styled(format!("({name}) "), theme.mute()),
                        Span::styled(format!("{spin} {remain}"), theme.fg(theme.amber)),
                    ])),
                    row_rect,
                );
            }
            Entry::Approved(idx) => {
                let Some(item) = approved.get(*idx) else {
                    continue;
                };
                let virtual_index = pending.len() + *idx;
                let selected = virtual_index == selected_virtual;
                if selected {
                    frame.render_widget(
                        Block::default().style(Style::default().bg(theme.bg_select)),
                        row_rect,
                    );
                }
                hits.channels_actions
                    .push((row_rect, ChannelsAction::PairingRow(virtual_index)));
                let marker = if selected { "❯" } else { " " };
                let name = item.user_name.as_deref().unwrap_or("-");
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(format!("  {marker}        "), theme.fg(theme.sage)),
                        Span::styled(
                            format!("{:<14}", ellipsize(&item.channel_id, 14)),
                            theme.fg(theme.text),
                        ),
                        Span::styled(
                            format!("{:<12}", ellipsize(&item.platform, 12)),
                            theme.mute(),
                        ),
                        Span::styled(
                            format!("用户 {} ", ellipsize(&item.user_id, 26)),
                            theme.fg(theme.text),
                        ),
                        Span::styled(format!("({name}) · 已授权"), theme.fg(theme.sage)),
                    ])),
                    row_rect,
                );
            }
        }
    }
}

fn render_edit_form(
    frame: &mut Frame<'_>,
    rect: Rect,
    dialog: &ChannelsDialog,
    theme: &Theme,
    hits: &mut crate::view::HitMap,
) {
    let mut y = rect.y;
    let hint_h: u16 = if rect.height >= 4 { 1 } else { 0 };
    if hint_h > 0 {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" 平台: ", theme.mute()),
                Span::styled(
                    format!(
                        "{} ({})  ",
                        platform_label(dialog.base_config_platform()),
                        dialog.editing_id_label()
                    ),
                    theme.fg(theme.accent),
                ),
                Span::styled("密码字段留空表示保留原密码", theme.mute()),
            ])),
            Rect::new(rect.x, y, rect.width, 1),
        );
        y = y.saturating_add(hint_h);
    }
    let avail = rect.bottom().saturating_sub(y);
    let vis = usize::from(avail).max(1);
    let total = dialog.fields.len();
    let start = if dialog.field_cursor < vis || total <= vis {
        0
    } else {
        (dialog.field_cursor + 1 - vis).min(total - vis)
    };
    for (row_offset, idx) in (start..total).take(vis).enumerate() {
        let field = &dialog.fields[idx];
        let row_y = y.saturating_add(u16::try_from(row_offset).unwrap_or(0));
        let row_rect = Rect::new(rect.x, row_y, rect.width, 1);
        let focused = idx == dialog.field_cursor;
        if focused {
            frame.render_widget(
                Block::default().style(Style::default().bg(theme.bg_select)),
                row_rect,
            );
        }
        hits.channels_actions
            .push((row_rect, ChannelsAction::FieldRow(idx)));
        let marker = if focused { "❯" } else { " " };
        let display_val = if field.secret {
            if field.value.is_empty() {
                String::new()
            } else {
                "•".repeat(field.value.chars().count())
            }
        } else {
            field.value.clone()
        };
        let label = format!("{:<14}", ellipsize(&field.label, 12));
        let value_box_w = (rect.width / 2).clamp(20, 44) as usize;
        let shown_val = ellipsize(&display_val, value_box_w.saturating_sub(3));
        let cursor_str = if focused { "▏" } else { "" };
        let hint_room = usize::from(rect.width).saturating_sub(18 + value_box_w + 2);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!(" {marker} "), theme.fg(theme.rose)),
                Span::styled(
                    label,
                    if focused {
                        theme.fg(theme.text)
                    } else {
                        theme.fg(theme.text_dim)
                    },
                ),
                Span::styled(
                    format!(
                        "{:width$}",
                        format!("{shown_val}{cursor_str}"),
                        width = value_box_w.saturating_sub(2)
                    ),
                    theme.fg(theme.text).bg(theme.bg_raised),
                ),
                Span::styled(
                    format!("  {}", ellipsize(&field.hint, hint_room)),
                    theme.mute(),
                ),
            ])),
            row_rect,
        );
    }
}

fn render_qr_view(
    frame: &mut Frame<'_>,
    rect: Rect,
    dialog: &ChannelsDialog,
    theme: &Theme,
    spin: char,
    hits: &mut crate::view::HitMap,
) {
    let _ = hits;
    let max_w = usize::from(rect.width.saturating_sub(4));
    let mut right_lines = Vec::new();
    let (state_text, state_style) = match dialog.qr_state.as_str() {
        "starting" => (
            format!("{spin} 正在生成二维码，请稍候…"),
            theme.fg(theme.amber),
        ),
        "wait" => (format!("{spin} 等待扫码…"), theme.fg(theme.amber)),
        "scanned" => (
            format!("{spin} 已扫码，请在手机端确认…"),
            theme.fg(theme.sage),
        ),
        "expired" => ("● 二维码已过期".to_owned(), theme.fg(theme.rose)),
        "confirmed" => ("✓ 已完成".to_owned(), theme.fg(theme.sage)),
        "failed" => ("● 生成/查询失败".to_owned(), theme.fg(theme.rose)),
        _ => (format!("{spin} 准备中…"), theme.fg(theme.amber)),
    };
    right_lines.push(Line::from(Span::styled(
        state_text,
        state_style.add_modifier(Modifier::BOLD),
    )));
    if let Some(msg) = &dialog.qr_message {
        right_lines.push(Line::from(""));
        right_lines.push(Line::from(Span::styled(
            ellipsize(msg, max_w),
            if dialog.qr_state == "failed" || dialog.qr_state == "expired" {
                theme.fg(theme.rose)
            } else {
                theme.fg(theme.text_dim)
            },
        )));
    }
    right_lines.push(Line::from(""));
    right_lines.push(Line::from(Span::styled(
        if matches!(dialog.mode, ChannelsMode::WeixinQr) {
            "1. 使用微信「扫一扫」扫描上方二维码"
        } else {
            "1. 使用飞书/Lark「扫一扫」扫描二维码授权建应用"
        },
        theme.fg(theme.text_dim),
    )));
    right_lines.push(Line::from(Span::styled(
        "2. 按手机提示确认后，渠道将自动创建并启动",
        theme.fg(theme.text_dim),
    )));
    right_lines.push(Line::from(Span::styled(
        "3. 若二维码过期，按 r 重新获取",
        theme.mute(),
    )));
    if let Some(url) = &dialog.qr_url {
        right_lines.push(Line::from(""));
        right_lines.push(Line::from(Span::styled(
            ellipsize(&format!("链接: {url}"), max_w),
            theme.mute(),
        )));
    }

    let qr_rows = dialog
        .qr_url
        .as_deref()
        .map(qr_halfblock_rows)
        .unwrap_or_default();
    if !qr_rows.is_empty() {
        let qr_w = qr_rows[0].chars().count();
        let qr_h = qr_rows.len();
        if qr_h + 6 <= usize::from(rect.height) {
            let pad = 2u16;
            let box_w = u16::try_from(qr_w).unwrap_or(30).saturating_add(pad * 2);
            let box_h = u16::try_from(qr_h).unwrap_or(15).saturating_add(pad * 2);
            let left = rect.x.saturating_add(2);
            let top = rect.y.saturating_add(1);
            // 白色衬底外框，保证二维码白边对比度
            frame.render_widget(
                Block::default().style(Style::default().bg(Color::White)),
                Rect::new(left, top, box_w, box_h),
            );
            let lines: Vec<Line<'static>> = qr_rows
                .into_iter()
                .map(|row| {
                    Line::from(Span::styled(
                        row,
                        Style::default().fg(Color::Black).bg(Color::White),
                    ))
                })
                .collect();
            frame.render_widget(
                Paragraph::new(lines).style(Style::default().bg(Color::White)),
                Rect::new(left + pad, top + pad, box_w - pad * 2, box_h - pad * 2),
            );
            // 右侧状态说明
            let info_x = left.saturating_add(box_w).saturating_add(3);
            if info_x < rect.right() {
                let info_w = rect.right().saturating_sub(info_x);
                frame.render_widget(
                    Paragraph::new(right_lines).wrap(Wrap { trim: false }),
                    Rect::new(info_x, top, info_w, rect.bottom().saturating_sub(top)),
                );
            }
            return;
        }
    }

    // 无法放下或二维码尚未生成时：居中显示状态文本
    let mut fallback = right_lines;
    if qr_rows.is_empty() && dialog.qr_state != "starting" {
        fallback.insert(0, Line::from(""));
        fallback.insert(
            1,
            Line::from(Span::styled(
                format!("{spin} 二维码链接尚未就绪（若失败请按 r 重试）"),
                theme.fg(theme.amber),
            )),
        );
    }
    frame.render_widget(
        Paragraph::new(fallback).wrap(Wrap { trim: false }),
        Rect::new(
            rect.x.saturating_add(2),
            rect.y.saturating_add(1),
            rect.width.saturating_sub(4),
            rect.height.saturating_sub(2),
        ),
    );
}

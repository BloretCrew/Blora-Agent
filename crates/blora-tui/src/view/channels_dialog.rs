// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `/settings` 渠道分页渲染（嵌入设置页 body，非独立弹窗）。

use crate::channels_wizard::{
    ChannelsQuick, ChannelsRow, ChannelsScreen, ChannelsState, FormRow, PairingSection, QrKind,
    dm_policy_hint, group_policy_hint, permission_mode_hint, platform_label, qr_halfblock_rows,
};
use crate::theme::Theme;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::{HitMap, catalog_window_offset, ellipsize, spinner};

const ADD_PLATFORM_LABELS: [&str; 5] = [
    "个人微信（扫码登录即可使用）",
    "飞书 / Lark（扫码一键创建，或填写应用凭证）",
    "企业微信 AI Bot（填写 Bot ID 与 Secret）",
    "iMessage / BlueBubbles（连接 BlueBubbles 服务器）",
    "QQ 官方机器人（群聊@与单聊，填 AppID 与 AppSecret）",
];

const FEISHU_MODE_LABELS: [&str; 2] = ["扫码一键创建应用（推荐）", "手动填写 App ID 与 Secret"];

fn pad_label(text: &str, width: usize) -> String {
    let w = text.width();
    if w >= width {
        return text.to_owned();
    }
    format!("{text}{}", " ".repeat(width - w))
}

fn is_running_state(state: &str) -> bool {
    matches!(state, "online" | "starting" | "reconnecting")
}

fn status_badge(
    state: &str,
    last_error: Option<&str>,
    spin: char,
    theme: &Theme,
) -> (String, Style, String) {
    match state {
        "online" => ("●".to_owned(), theme.fg(theme.sage), "在线".to_owned()),
        "starting" => (
            spin.to_string(),
            theme.fg(theme.amber),
            "启动中…".to_owned(),
        ),
        "reconnecting" => (
            spin.to_string(),
            theme.fg(theme.amber),
            "重连中…".to_owned(),
        ),
        "error" => {
            let reason = last_error
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("运行异常")
                .replace('\n', " ");
            (
                "!".to_owned(),
                theme.fg(theme.rose).add_modifier(Modifier::BOLD),
                reason,
            )
        }
        _ => ("○".to_owned(), theme.mute(), "已停止".to_owned()),
    }
}

fn row_style(selected: bool, theme: &Theme, hovered: bool) -> Style {
    if selected || hovered {
        theme.base().bg(theme.bg_select)
    } else {
        theme.base()
    }
}

fn contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x && col < rect.right() && row >= rect.y && row < rect.bottom()
}

pub(crate) fn render_channels_settings(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
    hits: &mut HitMap,
) {
    if area.width < 8 || area.height < 3 {
        return;
    }
    let (content, quick_area, status_area) = if area.height >= 6 {
        let [c, q, st] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        (c, Some(q), st)
    } else {
        let [c, st] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
        (c, None, st)
    };

    // 底部一行状态 / 错误提示（加载与保存中用项目统一星动画）。
    let spin = spinner(tick);
    let status_line = if let Some(err) = &channels.error {
        Line::from(Span::styled(
            ellipsize(&format!("! {err}"), usize::from(status_area.width)),
            theme.fg(theme.rose),
        ))
    } else {
        let busy_prefix = if channels.busy || (channels.loading && channels.status.is_empty()) {
            format!("{spin} ")
        } else {
            String::new()
        };
        let text = if channels.status.is_empty() {
            if channels.loading {
                format!("{spin} 正在加载渠道…")
            } else {
                String::new()
            }
        } else {
            format!("{busy_prefix}{}", channels.status)
        };
        Line::from(Span::styled(
            ellipsize(&text, usize::from(status_area.width)),
            if channels.status.is_empty() && !channels.loading {
                theme.mute()
            } else {
                theme.fg(theme.text_dim)
            },
        ))
    };
    frame.render_widget(Paragraph::new(status_line), status_area);

    if let Some(quick) = quick_area {
        render_quick_bar(frame, quick, channels, pointer, theme, hits);
    }

    match channels.screen {
        ChannelsScreen::List => render_list(frame, content, channels, pointer, theme, tick, hits),
        ChannelsScreen::Detail => {
            render_detail(frame, content, channels, pointer, theme, tick, hits)
        }
        ChannelsScreen::DeleteConfirm => {
            render_delete_confirm(frame, content, channels, pointer, theme, hits)
        }
        ChannelsScreen::AddPlatform => render_choices(
            frame,
            content,
            "新增渠道 · 第 1 步：选择平台",
            &ADD_PLATFORM_LABELS,
            channels.platform_cursor,
            pointer,
            theme,
            hits,
            ChannelsRow::Platform,
        ),
        ChannelsScreen::AddFeishuMode => render_choices(
            frame,
            content,
            "新增飞书渠道 · 选择接入方式",
            &FEISHU_MODE_LABELS,
            channels.feishu_mode_cursor,
            pointer,
            theme,
            hits,
            ChannelsRow::FeishuMode,
        ),
        ChannelsScreen::Edit => render_edit(frame, content, channels, pointer, theme, hits),
        ChannelsScreen::Qr => render_qr(frame, content, channels, theme, tick),
        ChannelsScreen::Pairing => render_pairing(frame, content, channels, theme, tick, hits),
        ChannelsScreen::Groups => render_groups(frame, content, channels, theme, tick, hits),
    }
}

fn quick_buttons_for(screen: ChannelsScreen) -> Vec<(&'static str, ChannelsQuick)> {
    match screen {
        ChannelsScreen::List => vec![
            ("+ 新增渠道", ChannelsQuick::Add),
            ("配对审批", ChannelsQuick::Pairing),
            ("群授权", ChannelsQuick::Groups),
            ("刷新", ChannelsQuick::Refresh),
        ],
        ChannelsScreen::Groups => vec![
            ("批准选中申请", ChannelsQuick::Approve),
            ("切换成员范围 (m)", ChannelsQuick::GroupScope),
            ("撤销选中", ChannelsQuick::Revoke),
            ("返回列表", ChannelsQuick::Back),
        ],
        ChannelsScreen::Detail => vec![("返回列表", ChannelsQuick::Back)],
        ChannelsScreen::AddPlatform
        | ChannelsScreen::AddFeishuMode
        | ChannelsScreen::DeleteConfirm => vec![("返回", ChannelsQuick::Back)],
        ChannelsScreen::Edit => vec![
            ("保存 (Ctrl+S)", ChannelsQuick::Save),
            ("取消返回", ChannelsQuick::Back),
        ],
        ChannelsScreen::Qr => vec![
            ("重新获取二维码", ChannelsQuick::QrRefresh),
            ("返回列表", ChannelsQuick::Back),
        ],
        ChannelsScreen::Pairing => vec![
            ("批准选中待批", ChannelsQuick::Approve),
            ("撤销选中授权", ChannelsQuick::Revoke),
            ("刷新", ChannelsQuick::Refresh),
            ("返回列表", ChannelsQuick::Back),
        ],
    }
}

fn render_quick_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let mut x = area.x;
    let buttons = quick_buttons_for(channels.screen);
    // Disable Approve pill visually when no pending item in that pane.
    for (label, action) in buttons {
        let is_approve_empty =
            matches!(action, ChannelsQuick::Approve) && channels.pairing.pending.is_empty();
        let is_revoke_empty =
            matches!(action, ChannelsQuick::Revoke) && channels.pairing.approved.is_empty();
        let text = format!("[ {label} ]");
        let width = text.width() as u16;
        if x.saturating_add(width) > area.right() {
            break;
        }
        let rect = Rect::new(x, area.y, width, area.height);
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        let (bg, fg) = if is_approve_empty || is_revoke_empty {
            (theme.bg_raised, theme.text_dim)
        } else if hovered {
            (
                super::liquid::mix(theme.bg_select, theme.accent, 0.22),
                theme.accent,
            )
        } else {
            (theme.bg_select, theme.text)
        };
        frame.render_widget(
            Paragraph::new(text).style(Style::default().bg(bg).fg(fg)),
            rect,
        );
        if !(is_approve_empty || is_revoke_empty) {
            hits.settings_channel_rows
                .push((rect, ChannelsRow::Quick(action)));
        }
        x = x.saturating_add(width).saturating_add(2);
    }
}

fn render_list(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
    hits: &mut HitMap,
) {
    if area.height == 0 {
        return;
    }
    let intro_rect = Rect::new(area.x, area.y, area.width, 1);
    let count_text = format!("  共 {} 个", channels.items.len());
    let intro_width = usize::from(area.width);
    let intro = "IM 消息渠道 · 在设置中统一管理";
    let gap = intro_width
        .saturating_sub(intro.width())
        .saturating_sub(count_text.width());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(intro, theme.fg(theme.text).add_modifier(Modifier::BOLD)),
            Span::raw(" ".repeat(gap)),
            Span::styled(count_text, theme.mute()),
        ])),
        intro_rect,
    );
    let rows_area = Rect::new(
        area.x,
        area.y.saturating_add(2),
        area.width,
        area.height.saturating_sub(2),
    );
    if rows_area.height == 0 {
        return;
    }
    if channels.items.is_empty() {
        let text = if channels.loading {
            format!("{} 正在加载渠道…", spinner(tick))
        } else {
            "尚未配置渠道，按 a（或点下方按钮）添加微信、飞书、企微、iMessage 或 QQ".to_owned()
        };
        frame.render_widget(
            Paragraph::new(ellipsize(&text, usize::from(rows_area.width))).style(theme.mute()),
            Rect::new(rows_area.x, rows_area.y, rows_area.width, 1),
        );
        return;
    }

    let visible = usize::from(rows_area.height);
    let total = channels.items.len();
    let offset = catalog_window_offset(channels.selected, visible, total);
    let spin = spinner(tick);
    for (pos, (index, item)) in channels
        .items
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
        .enumerate()
    {
        let rect = Rect::new(
            rows_area.x,
            rows_area.y.saturating_add(pos as u16),
            rows_area.width,
            1,
        );
        let selected = index == channels.selected;
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        let (mark, mark_style, state_text) =
            status_badge(&item.state, item.last_error.as_deref(), spin, theme);
        let name = item
            .config
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(|n| format!("{n}（{}）", item.config.id))
            .unwrap_or_else(|| item.config.id.clone());
        let name_col = ellipsize(&name, 28);
        let name_padded = format!(
            "{name_col}{}",
            " ".repeat(28usize.saturating_sub(name_col.width()))
        );
        let tail = format!("{} · {}", platform_label(&item.config.platform), state_text);
        let line = Line::from(vec![
            Span::styled(if selected { "❯ " } else { "  " }, theme.fg(theme.rose)),
            Span::styled(format!("{mark} "), mark_style),
            Span::styled(name_padded, theme.fg(theme.text)),
            Span::styled("  ", theme.base()),
            Span::styled(
                ellipsize(&tail, usize::from(rect.width).saturating_sub(36)),
                if item.state == "error" {
                    theme.fg(theme.rose)
                } else if is_running_state(&item.state) {
                    theme.fg(theme.text_dim)
                } else {
                    theme.mute()
                },
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(row_style(selected, theme, hovered)),
            rect,
        );
        hits.settings_channel_rows
            .push((rect, ChannelsRow::Item(index)));
    }
}

fn render_detail(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
    hits: &mut HitMap,
) {
    let Some(item) = channels.selected_item() else {
        frame.render_widget(
            Paragraph::new("未选中渠道，Esc 返回列表").style(theme.mute()),
            area,
        );
        return;
    };
    if area.height < 4 {
        return;
    }
    let summary_lines = 7u16.min(area.height.saturating_sub(4));
    let [summary_rect, _, menu_rect] = Layout::vertical([
        Constraint::Length(summary_lines),
        Constraint::Length(1),
        Constraint::Min(2),
    ])
    .areas(area);

    let cfg = &item.config;
    let (mark, mark_style, state_text) = status_badge(
        &item.state,
        item.last_error.as_deref(),
        spinner(tick),
        theme,
    );
    let display_name = cfg
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| format!("{n}（{}）", cfg.id))
        .unwrap_or_else(|| cfg.id.clone());
    let mut previews = Vec::new();
    if let Some(p) = &channels_previews_token(item) {
        previews.push(format!("Token {p}"));
    }
    if let Some(p) = &item.previews.app_secret_preview {
        previews.push(format!("AppSecret {p}"));
    }
    if let Some(p) = &item.previews.secret_preview {
        previews.push(format!("Secret {p}"));
    }
    if let Some(p) = &item.previews.password_preview {
        previews.push(format!("Password {p}"));
    }
    let preview_text = if previews.is_empty() {
        "扫码或凭证未预览".to_owned()
    } else {
        previews.join(" · ")
    };
    let entries = vec![
        ("渠道", display_name, theme.fg(theme.text)),
        (
            "平台",
            format!("{}（{}）", platform_label(&cfg.platform), cfg.platform),
            theme.fg(theme.text_dim),
        ),
        ("状态", format!("{mark} {state_text}"), mark_style),
        (
            "权限模式",
            format!(
                "{}（{}）",
                cfg.permission_mode,
                permission_mode_hint(&cfg.permission_mode)
            ),
            theme.fg(theme.text),
        ),
        (
            "私聊 / 群聊",
            format!("{} / {}", cfg.dm_policy, cfg.group_policy),
            theme.fg(theme.text),
        ),
        (
            "工作区",
            cfg.workspace
                .clone()
                .unwrap_or_else(|| "daemon 默认工作区".to_owned()),
            theme.fg(theme.text_dim),
        ),
        ("密钥预览", preview_text, theme.mute()),
    ];
    let summary_rows: Vec<Line<'_>> = entries
        .into_iter()
        .map(|(label, value, style)| {
            Line::from(vec![
                Span::styled(pad_label(label, 12), theme.mute()),
                Span::styled(
                    ellipsize(&value, usize::from(summary_rect.width).saturating_sub(12)),
                    style,
                ),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(summary_rows), summary_rect);

    let menu = channels.detail_menu_labels();
    let visible = usize::from(menu_rect.height).max(1).min(menu.len());
    let offset = catalog_window_offset(channels.detail_cursor, visible, menu.len());
    for (pos, (index, label)) in menu
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
        .enumerate()
    {
        let rect = Rect::new(
            menu_rect.x,
            menu_rect.y.saturating_add(pos as u16),
            menu_rect.width,
            1,
        );
        let selected = index == channels.detail_cursor;
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        let label_style = if *label == "删除渠道" {
            theme.fg(theme.rose).bg(if selected || hovered {
                theme.bg_select
            } else {
                theme.bg
            })
        } else {
            theme.fg(theme.text)
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(if selected { "❯ " } else { "  " }, theme.fg(theme.rose)),
                Span::styled((*label).to_owned(), label_style),
            ]))
            .style(row_style(selected, theme, hovered)),
            rect,
        );
        hits.settings_channel_rows
            .push((rect, ChannelsRow::Menu(index)));
    }
}

fn channels_previews_token(item: &blora_types::channels::ChannelStatusInfo) -> Option<String> {
    item.previews.token_preview.clone()
}

fn render_delete_confirm(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let id = channels
        .selected_item()
        .map(|i| i.config.id.as_str())
        .unwrap_or("");
    let lines = vec![
        Line::from(Span::styled(
            format!("确认删除渠道 {id}？"),
            theme.fg(theme.rose).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "此操作会移除该渠道的配置并停止运行，请谨慎确认。",
            theme.mute(),
        )),
        Line::from(""),
    ];
    let warn_h = lines.len() as u16;
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }),
        Rect::new(area.x, area.y, area.width, warn_h.min(area.height)),
    );
    for (index, label) in ["确认删除", "取消"].into_iter().enumerate() {
        let y = area.y.saturating_add(warn_h).saturating_add(index as u16);
        if y >= area.bottom() {
            break;
        }
        let rect = Rect::new(area.x, y, area.width, 1);
        let selected = channels.confirm_cursor == index;
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        let style = if index == 0 {
            theme.fg(theme.rose)
        } else {
            theme.fg(theme.text)
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(if selected { "❯ " } else { "  " }, theme.fg(theme.rose)),
                Span::styled(label, style),
            ]))
            .style(row_style(selected, theme, hovered)),
            rect,
        );
        hits.settings_channel_rows
            .push((rect, ChannelsRow::Confirm(index)));
    }
}

fn render_choices(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    labels: &[&str],
    cursor: usize,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut HitMap,
    make_row: impl Fn(usize) -> ChannelsRow,
) {
    frame.render_widget(
        Paragraph::new(title).style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
        Rect::new(area.x, area.y, area.width, 1.min(area.height)),
    );
    for (index, label) in labels.iter().enumerate() {
        let y = area.y.saturating_add(2).saturating_add(index as u16);
        if y >= area.bottom() {
            break;
        }
        let rect = Rect::new(area.x, y, area.width, 1);
        let selected = cursor == index;
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(if selected { "❯ " } else { "  " }, theme.fg(theme.rose)),
                Span::styled(
                    ellipsize(label, usize::from(rect.width).saturating_sub(2)),
                    theme.fg(theme.text),
                ),
            ]))
            .style(row_style(selected, theme, hovered)),
            rect,
        );
        hits.settings_channel_rows.push((rect, make_row(index)));
    }
}

fn render_edit(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let title = if channels.is_new {
        format!(
            "新增{}渠道 · 填写凭证",
            platform_label(channels.base_config_platform())
        )
    } else {
        format!("编辑渠道 {} · 常用配置", channels.base_config_platform())
    };
    let [title_rect, _, rows_area, hint_rect] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(ellipsize(&title, usize::from(area.width)))
            .style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
        title_rect,
    );

    let form_rows = channels.form_rows();
    let total = form_rows.len();
    let visible = usize::from(rows_area.height).max(1).min(total.max(1));
    let offset = catalog_window_offset(channels.field_cursor, visible, total);
    let field_hint = channels
        .form_row_hint(channels.field_cursor)
        .unwrap_or_default();

    for (pos, (row_index, row)) in form_rows
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
        .enumerate()
    {
        let rect = Rect::new(
            rows_area.x,
            rows_area.y.saturating_add(pos as u16),
            rows_area.width,
            1,
        );
        let selected = row_index == channels.field_cursor;
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        let marker = Span::styled(if selected { "❯ " } else { "  " }, theme.fg(theme.rose));
        let line = match row {
            FormRow::AdvancedToggle => {
                let icon = if channels.advanced_expanded {
                    "▾ "
                } else {
                    "▸ "
                };
                let label = format!("{icon}高级设置（访问策略与白名单）");
                Line::from(vec![
                    marker,
                    Span::styled(label, theme.fg(theme.text).add_modifier(Modifier::BOLD)),
                    Span::styled("  ←→ / Enter 展开收起", theme.mute()),
                ])
            }
            FormRow::Field(field_idx) => {
                let Some(field) = channels.fields.get(*field_idx) else {
                    continue;
                };
                let label = Span::styled(pad_label(&field.label, 16), theme.fg(theme.text));
                let editing_here = selected && channels.text_editing;
                let (value_text, value_style, suffix) = if field.secret {
                    if editing_here {
                        let bullets: String =
                            std::iter::repeat_n('•', field.value.chars().count()).collect();
                        (format!("{bullets}▏"), theme.fg(theme.text), String::new())
                    } else if !field.value.is_empty() {
                        (
                            "••••••".to_owned(),
                            theme.fg(theme.text_dim),
                            "  输入新密钥后 Ctrl+S".to_owned(),
                        )
                    } else {
                        (field.hint.clone(), theme.mute(), String::new())
                    }
                } else if matches!(
                    field.key.as_str(),
                    "permission_mode" | "dm_policy" | "domain"
                ) {
                    let desc = match field.key.as_str() {
                        "permission_mode" => permission_mode_hint(&field.value),
                        "dm_policy" => dm_policy_hint(&field.value),
                        _ => {
                            if field.value == "lark" {
                                "海外 Lark"
                            } else {
                                "国内飞书"
                            }
                        }
                    };
                    (
                        format!("{}  {}", field.value, desc),
                        theme.fg(theme.sage),
                        if selected {
                            "  ‹ ›".to_owned()
                        } else {
                            String::new()
                        },
                    )
                } else if matches!(
                    field.key.as_str(),
                    "group_policy" | "allow_all_users" | "require_mention" | "split_multiline"
                ) {
                    let desc = match field.key.as_str() {
                        "group_policy" => group_policy_hint(&field.value),
                        _ => "",
                    };
                    (
                        if desc.is_empty() {
                            field.value.clone()
                        } else {
                            format!("{}  {}", field.value, desc)
                        },
                        theme.fg(theme.sage),
                        if selected {
                            "  ‹ ›".to_owned()
                        } else {
                            String::new()
                        },
                    )
                } else if editing_here {
                    (
                        format!("{}▏", field.value),
                        theme.fg(theme.text),
                        String::new(),
                    )
                } else if field.value.is_empty() {
                    (
                        "（留空）".to_owned(),
                        theme.mute(),
                        if selected && !field.locked {
                            "  Enter 输入".to_owned()
                        } else {
                            String::new()
                        },
                    )
                } else {
                    (
                        field.value.clone(),
                        theme.fg(theme.text),
                        if field.locked {
                            "  （锁定）".to_owned()
                        } else if selected {
                            "  Enter 编辑".to_owned()
                        } else {
                            String::new()
                        },
                    )
                };
                let avail = usize::from(rect.width).saturating_sub(20);
                Line::from(vec![
                    marker,
                    label,
                    Span::styled(ellipsize(&value_text, avail / 2), value_style),
                    Span::styled(suffix, theme.mute()),
                ])
            }
        };
        frame.render_widget(
            Paragraph::new(line).style(row_style(selected, theme, hovered)),
            rect,
        );
        hits.settings_channel_rows
            .push((rect, ChannelsRow::Field(row_index)));
    }

    frame.render_widget(
        Paragraph::new(ellipsize(&field_hint, usize::from(hint_rect.width))).style(theme.mute()),
        hint_rect,
    );
}

fn render_qr(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    theme: &Theme,
    tick: u64,
) {
    let spin = spinner(tick);
    let (state_text, state_style) = match channels.qr_state.as_str() {
        "starting" => (
            format!("{spin} 正在获取二维码，请稍候…"),
            theme.fg(theme.amber),
        ),
        "wait" => (format!("{spin} 等待扫码…"), theme.fg(theme.amber)),
        "scanned" => (
            format!("{spin} 已扫码，请在手机确认…"),
            theme.fg(theme.sage),
        ),
        "expired" => (
            format!("{spin} 二维码已过期，正在自动刷新…"),
            theme.fg(theme.amber),
        ),
        "failed" => ("! 扫码流程失败".to_owned(), theme.fg(theme.rose)),
        _ => (format!("{spin} 准备中…"), theme.fg(theme.amber)),
    };
    let title = match channels.qr_kind {
        QrKind::Weixin => "个人微信 · 扫码登录",
        QrKind::Feishu => "飞书 / Lark · 扫码一键建应用",
    };
    let step1 = match channels.qr_kind {
        QrKind::Weixin => "1. 使用微信「扫一扫」扫描二维码",
        QrKind::Feishu => "1. 使用飞书 / Lark 扫描二维码授权建应用",
    };
    let mut info_lines = vec![
        Line::from(Span::styled(
            title,
            theme.fg(theme.text).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            state_text,
            state_style.add_modifier(Modifier::BOLD),
        )),
    ];
    if let Some(msg) = channels
        .qr_message
        .as_deref()
        .filter(|m| !m.trim().is_empty())
    {
        info_lines.push(Line::from(Span::styled(
            msg.to_owned(),
            if channels.qr_state == "failed" {
                theme.fg(theme.rose)
            } else {
                theme.fg(theme.text_dim)
            },
        )));
    }
    info_lines.extend([
        Line::from(""),
        Line::from(Span::styled(step1, theme.fg(theme.text_dim))),
        Line::from(Span::styled(
            "2. 手机确认后渠道将自动创建并启动",
            theme.fg(theme.text_dim),
        )),
        Line::from(Span::styled(
            "3. 二维码过期会自动刷新，也可按 r 重新获取",
            theme.mute(),
        )),
    ]);

    let qr_rows = channels
        .qr_url
        .as_deref()
        .map(qr_halfblock_rows)
        .unwrap_or_default();
    if !qr_rows.is_empty() {
        let qr_w = qr_rows[0].chars().count();
        let qr_h = qr_rows.len();
        // 已有 2 模块内建白边，再加 1 列白色衬底即可保证对比度，且避免高度浪费。
        if qr_h <= usize::from(area.height) {
            let box_w = u16::try_from(qr_w).unwrap_or(30).saturating_add(2);
            let box_h = u16::try_from(qr_h).unwrap_or(15);
            let left = area.x;
            let top = area.y;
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
                Rect::new(left + 1, top, box_w - 2, box_h),
            );
            let info_x = left.saturating_add(box_w).saturating_add(2);
            if info_x < area.right() {
                let info_w = area.right().saturating_sub(info_x);
                frame.render_widget(
                    Paragraph::new(info_lines).wrap(Wrap { trim: false }),
                    Rect::new(info_x, top, info_w, area.height),
                );
            }
            return;
        }
    }
    frame.render_widget(
        Paragraph::new(info_lines).wrap(Wrap { trim: false }),
        Rect::new(area.x, area.y, area.width, area.height),
    );
}

fn render_groups(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    theme: &Theme,
    tick: u64,
    hits: &mut HitMap,
) {
    if area.height < 2 || area.width < 10 {
        return;
    }
    let total = channels.groups.pending.len() + channels.groups.approved.len();
    let intro = format!(
        " 群聊授权（按群审批 + 成员范围） · 待批 {} / 已批准 {} · 工具审批始终仅限私聊已授权用户",
        channels.groups.pending.len(),
        channels.groups.approved.len(),
    );
    frame.render_widget(
        Paragraph::new(ellipsize(&intro, usize::from(area.width))).style(theme.mute()),
        Rect::new(area.x, area.y, area.width, 1),
    );

    let list_y = area.y.saturating_add(2);
    let list_h = area.height.saturating_sub(3).max(1);
    if total == 0 {
        frame.render_widget(
            Paragraph::new(
                "（暂无待批准或已授权群：私聊已授权用户在群里 @ 机器人即可自动提交群授权申请）",
            )
            .style(theme.mute()),
            Rect::new(area.x, list_y, area.width, 1),
        );
        return;
    }
    let offset = catalog_window_offset(channels.groups_cursor, usize::from(list_h), total);
    for (pos, idx) in (offset..total).take(usize::from(list_h)).enumerate() {
        let (text, row_hit) = if idx < channels.groups.pending.len() {
            let g = &channels.groups.pending[idx];
            (
                format!(
                    "{} [待批准] {} · 群 {} · 申请人 {} ({})",
                    spinner(tick),
                    g.channel_id,
                    g.group_id,
                    g.requester_name.as_deref().unwrap_or("-"),
                    g.requester_id
                ),
                ChannelsRow::GroupPending(idx),
            )
        } else {
            let g = &channels.groups.approved[idx - channels.groups.pending.len()];
            let scope = if g.member_scope == "all" {
                "所有人可用"
            } else {
                "仅已授权成员"
            };
            (
                format!("✅ [已授权·{}] {} · 群 {}", scope, g.channel_id, g.group_id),
                ChannelsRow::GroupApproved(idx - channels.groups.pending.len()),
            )
        };
        let selected = idx == channels.groups_cursor;
        let line = format!(
            "{}{}",
            if selected { "❯ " } else { "  " },
            ellipsize(&text, usize::from(area.width.saturating_sub(2)))
        );
        let style = if selected {
            theme.base().bg(theme.bg_select)
        } else {
            theme.base()
        };
        let rect = Rect::new(area.x, list_y.saturating_add(pos as u16), area.width, 1);
        frame.render_widget(Paragraph::new(line).style(style), rect);
        hits.settings_channel_rows.push((rect, row_hit));
    }
    if area.height >= 4 {
        let footer_y = area.y.saturating_add(area.height.saturating_sub(1));
        frame.render_widget(
            Paragraph::new(ellipsize(" 说明：QQ 的「群 ID」显示为 group_openid；默认仅私聊已授权成员可用，按 m 可切为群内所有人可用。", usize::from(area.width))).style(theme.mute()),
            Rect::new(area.x, footer_y, area.width, 1),
        );
    }
}

fn render_pairing(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    _theme: &Theme,
    _tick: u64,
    hits: &mut HitMap,
) {
    let theme = _theme;
    if area.width >= 72 {
        let left_w = (area.width.saturating_sub(2)) / 2;
        let left = Rect::new(area.x, area.y, left_w, area.height);
        let right = Rect::new(
            area.x.saturating_add(left_w).saturating_add(2),
            area.y,
            area.width.saturating_sub(left_w).saturating_sub(2),
            area.height,
        );
        draw_pairing_section(
            frame,
            left,
            "待批准",
            &channels
                .pairing
                .pending
                .iter()
                .map(|p| format!("{} · {}", p.channel_id, p.user_id))
                .collect::<Vec<_>>(),
            channels.pairing_section == PairingSection::Pending,
            channels.pairing_cursor,
            theme,
            true,
            hits,
        );
        draw_pairing_section(
            frame,
            right,
            "已授权",
            &channels
                .pairing
                .approved
                .iter()
                .map(|p| format!("{} · {}", p.channel_id, p.user_id))
                .collect::<Vec<_>>(),
            channels.pairing_section == PairingSection::Approved,
            channels.pairing_cursor,
            theme,
            false,
            hits,
        );
    } else {
        let half = area.height / 2;
        draw_pairing_section(
            frame,
            Rect::new(area.x, area.y, area.width, half),
            "待批准",
            &channels
                .pairing
                .pending
                .iter()
                .map(|p| format!("{} · {}", p.channel_id, p.user_id))
                .collect::<Vec<_>>(),
            channels.pairing_section == PairingSection::Pending,
            channels.pairing_cursor,
            theme,
            true,
            hits,
        );
        draw_pairing_section(
            frame,
            Rect::new(
                area.x,
                area.y.saturating_add(half),
                area.width,
                area.height - half,
            ),
            "已授权",
            &channels
                .pairing
                .approved
                .iter()
                .map(|p| format!("{} · {}", p.channel_id, p.user_id))
                .collect::<Vec<_>>(),
            channels.pairing_section == PairingSection::Approved,
            channels.pairing_cursor,
            theme,
            false,
            hits,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pairing_section(
    frame: &mut Frame<'_>,
    rect: Rect,
    title: &str,
    rows: &[String],
    focused: bool,
    cursor: usize,
    theme: &Theme,
    pending: bool,
    hits: &mut HitMap,
) {
    if rect.height == 0 || rect.width < 4 {
        return;
    }
    let header = format!(
        "{} {title}（{}）",
        if focused { "▸" } else { " " },
        rows.len()
    );
    let header_style = if focused {
        theme
            .fg(theme.accent)
            .bg(theme.bg_select)
            .add_modifier(Modifier::BOLD)
    } else {
        theme.mute()
    };
    frame.render_widget(
        Paragraph::new(header).style(header_style),
        Rect::new(rect.x, rect.y, rect.width, 1),
    );
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(if pending {
                "（暂无待批准请求）"
            } else {
                "（暂无已授权用户）"
            })
            .style(theme.mute()),
            Rect::new(rect.x, rect.y.saturating_add(1), rect.width, 1),
        );
        return;
    }
    let list_rect = Rect::new(
        rect.x,
        rect.y.saturating_add(1),
        rect.width,
        rect.height.saturating_sub(1),
    );
    if list_rect.height == 0 {
        return;
    }
    let visible = usize::from(list_rect.height);
    let offset = if focused {
        catalog_window_offset(cursor, visible, rows.len())
    } else {
        0
    };
    for (pos, (index, text)) in rows
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
        .enumerate()
    {
        let y = list_rect.y.saturating_add(pos as u16);
        let row_rect = Rect::new(list_rect.x, y, list_rect.width, 1);
        let selected = focused && cursor == index;
        let marker = if selected { "❯ " } else { "  " };
        let style = if selected {
            theme.base().bg(theme.bg_select)
        } else if focused {
            theme.base()
        } else {
            theme.mute().bg(theme.bg)
        };
        frame.render_widget(
            Paragraph::new(format!(
                "{marker}{}",
                ellipsize(text, usize::from(rect.width).saturating_sub(2))
            ))
            .style(style),
            row_rect,
        );
        if pending {
            hits.settings_channel_rows
                .push((row_rect, ChannelsRow::PairingPending(index)));
        } else {
            hits.settings_channel_rows
                .push((row_rect, ChannelsRow::PairingApproved(index)));
        }
    }
}

#[cfg(test)]
mod quick_bar_tests {
    use super::*;
    use crate::channels_wizard::ChannelsState;

    #[test]
    fn quick_bar_renders_clickable_actions_for_each_screen() {
        use crate::channels_wizard::ChannelsQuick;
        use crate::dialogs::DialogStack;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let _ = DialogStack::default();

        for (screen, expected) in [
            (ChannelsScreen::List, ChannelsQuick::Add),
            (ChannelsScreen::Edit, ChannelsQuick::Save),
            (ChannelsScreen::Qr, ChannelsQuick::QrRefresh),
            (ChannelsScreen::Pairing, ChannelsQuick::Approve),
        ] {
            let mut channels = ChannelsState::default();
            if screen == ChannelsScreen::Pairing {
                channels
                    .pairing
                    .pending
                    .push(blora_types::channels::PendingPairingView {
                        channel_id: "c1".into(),
                        platform: "qq".into(),
                        user_id: "u1".into(),
                        user_name: None,
                        created_at_ms: 1,
                        expires_at_ms: 10_000,
                    });
                channels
                    .pairing
                    .approved
                    .push(blora_types::channels::ApprovedUser {
                        channel_id: "c1".into(),
                        platform: "qq".into(),
                        user_id: "u2".into(),
                        user_name: None,
                        approved_at_ms: 1,
                    });
            }
            channels.screen = screen;
            channels.initialized = true;
            channels.loading = false;
            let mut hits = HitMap::default();
            let backend = TestBackend::new(96, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let theme = Theme::dark();
                    render_channels_settings(
                        frame,
                        Rect::new(0, 0, 96, area.height),
                        &channels,
                        None,
                        &theme,
                        0,
                        &mut hits,
                    );
                })
                .unwrap();
            assert!(
                hits.settings_channel_rows
                    .iter()
                    .any(|(_, row)| *row == ChannelsRow::Quick(expected)),
                "screen {:?} should expose quick button {:?}",
                screen,
                expected
            );
        }
    }
}

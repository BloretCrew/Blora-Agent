// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `/settings` 渠道分页渲染（嵌入设置页 body，非独立弹窗）。

use crate::channels_wizard::{
    ChannelsQuick, ChannelsRow, ChannelsScreen, ChannelsState, FormRow, PairingSection, QrKind,
    dm_policy_hint, group_policy_hint, permission_mode_hint, platform_label, qr_halfblock_rows,
    scope_label, short_group_id,
};
use crate::theme::Theme;
use blora_types::channels::{ChannelPermissionInfo, ChannelPermissionStatus};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::{HitMap, catalog_window_offset, ellipsize, spinner};

const ADD_PLATFORM_LABELS: [&str; 6] = [
    "个人微信（扫码登录即可使用）",
    "飞书 / Lark（扫码一键创建，或填写应用凭证）",
    "企业微信 AI Bot（填写 Bot ID 与 Secret）",
    "iMessage / BlueBubbles（连接 BlueBubbles 服务器）",
    "QQ 官方机器人（群聊@与单聊，填 AppID 与 AppSecret）",
    "SnowLuma / QQ OneBot（可一键部署并管理）",
];

const SNOWLUMA_MODE_LABELS: [&str; 3] = [
    "一键部署 SnowLuma 完整版（推荐，自动下载配置并启动）",
    "一键部署 SnowLuma Lite 版（需本机 Node 24.22.1+ / 26.12.1+）",
    "手动填写已有 SnowLuma 实例连接信息",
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
        "online" => {
            let warning = last_error
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.replace('\n', " "));
            match warning {
                Some(warning) => (
                    "●".to_owned(),
                    theme.fg(theme.sage),
                    format!("在线 · {warning}"),
                ),
                None => ("●".to_owned(), theme.fg(theme.sage), "在线".to_owned()),
            }
        }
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

fn permission_badge(
    status: ChannelPermissionStatus,
    theme: &Theme,
) -> (&'static str, Style, &'static str) {
    match status {
        ChannelPermissionStatus::Available => ("✓", theme.fg(theme.sage), "可用"),
        ChannelPermissionStatus::Unavailable => ("✕", theme.fg(theme.rose), "不可用"),
        ChannelPermissionStatus::Unknown => ("?", theme.fg(theme.amber), "未检测"),
        ChannelPermissionStatus::Disabled => ("—", theme.mute(), "已关闭"),
    }
}

fn permission_summary(perms: &[ChannelPermissionInfo]) -> String {
    if perms.is_empty() {
        return "未检测".to_owned();
    }
    let mut available = 0usize;
    let mut unavailable = 0usize;
    let mut unknown = 0usize;
    let mut disabled = 0usize;
    for perm in perms {
        match perm.status {
            ChannelPermissionStatus::Available => available += 1,
            ChannelPermissionStatus::Unavailable => unavailable += 1,
            ChannelPermissionStatus::Unknown => unknown += 1,
            ChannelPermissionStatus::Disabled => disabled += 1,
        }
    }
    let mut parts = vec![format!("{available} 可用")];
    if unavailable > 0 {
        parts.push(format!("{unavailable} 不可用"));
    }
    if unknown > 0 {
        parts.push(format!("{unknown} 未检测"));
    }
    if disabled > 0 {
        parts.push(format!("{disabled} 已关闭"));
    }
    parts.join(" · ")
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
        ChannelsScreen::Permissions => {
            render_permissions(frame, content, channels, pointer, theme, hits)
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
        ChannelsScreen::SnowlumaMode => {
            render_snowluma_mode(frame, content, channels, pointer, theme, tick, hits)
        }
        ChannelsScreen::Deploy => {
            render_deploy(frame, content, channels, pointer, theme, tick, hits)
        }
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
        ChannelsScreen::Groups => render_groups(frame, content, channels, theme, hits),
        ChannelsScreen::Group => {
            render_group_settings(frame, content, channels, pointer, theme, tick, hits)
        }
    }
}

fn render_snowluma_mode(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    _tick: u64,
    hits: &mut HitMap,
) {
    render_choices(
        frame,
        area,
        "SnowLuma（QQ OneBot v11）· 选择接入方式（c 切换同意协议，m 切换部署模式）",
        &SNOWLUMA_MODE_LABELS,
        channels.platform_cursor,
        pointer,
        theme,
        hits,
        ChannelsRow::SnowlumaMode,
    );
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            format!("  部署连接模式：{}  （按 m 切换）", channels.deploy_mode),
            theme.fg(theme.sage),
        )),
        Line::from(Span::styled(
            format!(
                "  EULA 与隐私政策：{}  （按 c 切换；SnowLuma 为非商业许可第三方项目）",
                if channels.deploy_consent {
                    "已同意"
                } else {
                    "未同意"
                }
            ),
            if channels.deploy_consent {
                theme.fg(theme.sage)
            } else {
                theme.fg(theme.amber)
            },
        )),
    ];
    let mut bottom = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height.min(3),
    };
    bottom.y = area.bottom().saturating_sub(3);
    frame.render_widget(Paragraph::new(lines), bottom);
}

fn render_deploy(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    _pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
    _hits: &mut HitMap,
) {
    let status = &channels.deploy_status;
    let str_field = |key: &str| {
        status
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("-")
            .to_owned()
    };
    let bool_field = |key: &str| {
        status
            .get(key)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    let spin = spinner(tick);
    let running = bool_field("running");
    let installed = bool_field("installed");
    let mut lines = vec![
        Line::from(Span::styled(
            "SnowLuma 一键部署与托管（Enter/按键操作，Esc 返回）",
            theme.fg(theme.sage).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!(
            "  状态：{} {}    已安装：{}",
            spin,
            if running { "运行中" } else { "未运行" },
            if installed { "是" } else { "否" }
        )),
        Line::from(format!(
            "  版本：{}    部署方式：{}    连接模式：{}",
            str_field("version"),
            str_field("method"),
            str_field("mode")
        )),
        Line::from(format!("  WebUI 地址：{}", str_field("webuiUrl"))),
    ];
    if let Some(pwd) = status
        .get("webuiPassword")
        .and_then(serde_json::Value::as_str)
    {
        lines.push(Line::from(format!("  WebUI 初始密码：{pwd}")));
    }
    lines.push(Line::from(format!(
        "  关联 Blora 渠道：{}",
        str_field("channelId")
    )));
    if let Some(err) = &channels.error {
        lines.push(Line::from(Span::styled(
            format!("  错误：{err}"),
            theme.fg(theme.rose),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  [d] 一键部署    [s] 启动    [t] 停止    [r] 刷新    [Esc] 返回",
        theme.fg(theme.text_dim),
    )));
    lines.push(Line::from(Span::styled(
        "  完整图形化分步向导请打开 Web 设置 → SnowLuma 部署",
        theme.mute(),
    )));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn quick_buttons_for(channels: &ChannelsState) -> Vec<(&'static str, ChannelsQuick)> {
    match channels.screen {
        ChannelsScreen::List => {
            let mut buttons = vec![
                ("+ 新增渠道", ChannelsQuick::Add),
                ("私聊用户", ChannelsQuick::Pairing),
                ("群权限", ChannelsQuick::Groups),
                ("刷新", ChannelsQuick::Refresh),
            ];
            if channels.qq_online() {
                buttons.insert(3, ("Group 群聊", ChannelsQuick::Group));
            }
            buttons
        }
        ChannelsScreen::Groups => vec![
            ("批准为所有人可用", ChannelsQuick::Approve),
            ("批准为仅授权用户", ChannelsQuick::ApproveAll),
            ("移除选中", ChannelsQuick::Revoke),
            ("返回", ChannelsQuick::Back),
        ],
        ChannelsScreen::Group => vec![
            ("刷新", ChannelsQuick::Refresh),
            ("清空时间线", ChannelsQuick::Revoke),
            ("返回", ChannelsQuick::Back),
        ],
        ChannelsScreen::Detail => vec![("返回列表", ChannelsQuick::Back)],
        ChannelsScreen::Permissions => vec![
            ("刷新", ChannelsQuick::Refresh),
            ("返回详情", ChannelsQuick::Back),
        ],
        ChannelsScreen::SnowlumaMode => vec![("返回平台选择", ChannelsQuick::Back)],
        ChannelsScreen::Deploy => vec![("返回列表", ChannelsQuick::Back)],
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
            ("批准选中", ChannelsQuick::Approve),
            ("撤销授权", ChannelsQuick::Revoke),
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
    let buttons = quick_buttons_for(channels);
    let groups_screen = channels.screen == ChannelsScreen::Groups;
    for (label, action) in buttons {
        let is_approve_empty = matches!(action, ChannelsQuick::Approve | ChannelsQuick::ApproveAll)
            && if groups_screen {
                channels.groups.pending.is_empty()
            } else {
                channels.pairing.pending.is_empty()
            };
        let is_revoke_empty = if groups_screen {
            channels.groups.pending.is_empty() && channels.groups.approved.is_empty()
        } else {
            matches!(action, ChannelsQuick::Revoke) && channels.pairing.approved.is_empty()
        };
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
        let tail = format!(
            "{0} · {1}{2}",
            platform_label(&item.config.platform),
            state_text,
            if !item.platform_permissions.is_empty() {
                format!(" · 权限 {}", permission_summary(&item.platform_permissions))
            } else if item.config.platform == "qq" {
                " · 权限 未检测".to_owned()
            } else {
                String::new()
            }
        );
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
    let summary_lines = 8u16.min(area.height.saturating_sub(4));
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
    let permission_summary_text = permission_summary(&item.platform_permissions);
    let permission_style = if item
        .platform_permissions
        .iter()
        .any(|p| p.status == ChannelPermissionStatus::Unavailable)
    {
        theme.fg(theme.rose)
    } else if item
        .platform_permissions
        .iter()
        .any(|p| p.status == ChannelPermissionStatus::Unknown)
        || item.platform_permissions.is_empty()
    {
        theme.fg(theme.amber)
    } else {
        theme.fg(theme.sage)
    };
    let entries = vec![
        ("渠道", display_name, theme.fg(theme.text)),
        (
            "平台",
            format!("{}（{}）", platform_label(&cfg.platform), cfg.platform),
            theme.fg(theme.text_dim),
        ),
        ("状态", format!("{mark} {state_text}"), mark_style),
        ("平台权限", permission_summary_text, permission_style),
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

fn render_permissions(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if area.height < 3 || area.width < 10 {
        return;
    }
    let Some(item) = channels.selected_item() else {
        frame.render_widget(
            Paragraph::new("未选中渠道，Esc 返回列表").style(theme.mute()),
            area,
        );
        return;
    };
    let perms = &item.platform_permissions;
    let display_name = item
        .config
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| format!("{n}（{}）", item.config.id))
        .unwrap_or_else(|| item.config.id.clone());
    let [title_rect, summary_rect, list_rect, detail_rect] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(ellipsize(
            &format!("平台权限 · {display_name}"),
            usize::from(title_rect.width),
        ))
        .style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
        title_rect,
    );
    frame.render_widget(
        Paragraph::new(ellipsize(
            &format!(
                "{} · 共 {} 项 · ↑↓ 浏览 · r 刷新 · Esc 返回详情",
                permission_summary(perms),
                perms.len()
            ),
            usize::from(summary_rect.width),
        ))
        .style(theme.mute()),
        summary_rect,
    );
    if perms.is_empty() {
        frame.render_widget(
            Paragraph::new(ellipsize(
                "暂无平台权限数据（渠道尚未连接或该平台暂不支持）",
                usize::from(list_rect.width),
            ))
            .style(theme.mute()),
            list_rect,
        );
        return;
    }
    let visible = usize::from(list_rect.height).max(1).min(perms.len());
    let offset = catalog_window_offset(channels.permissions_cursor, visible, perms.len());
    for (pos, (index, perm)) in perms
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
        .enumerate()
    {
        let rect = Rect::new(
            list_rect.x,
            list_rect.y.saturating_add(pos as u16),
            list_rect.width,
            1,
        );
        let selected = index == channels.permissions_cursor;
        let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
        let (icon, icon_style, status_text) = permission_badge(perm.status, theme);
        let code = perm.code.as_deref().unwrap_or("");
        let label_col = ellipsize(&perm.label, 34);
        let label_padded = format!(
            "{label_col}{}",
            " ".repeat(34usize.saturating_sub(label_col.width()))
        );
        let line = Line::from(vec![
            Span::styled(if selected { "❯ " } else { "  " }, theme.fg(theme.rose)),
            Span::styled(format!("{icon} "), icon_style),
            Span::styled(label_padded, theme.fg(theme.text)),
            Span::styled(format!("  [{status_text}] "), icon_style),
            Span::styled(code.to_owned(), theme.mute()),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(row_style(selected, theme, hovered)),
            rect,
        );
        hits.settings_channel_rows
            .push((rect, ChannelsRow::Permission(index)));
    }
    if let Some(perm) = perms.get(channels.permissions_cursor) {
        let (icon, _, status_text) = permission_badge(perm.status, theme);
        let fallback;
        let detail = match perm.detail.as_deref() {
            Some(detail) if !detail.trim().is_empty() => detail,
            _ => {
                fallback = match perm.status {
                    ChannelPermissionStatus::Available => "网关或平台已确认可用",
                    ChannelPermissionStatus::Unavailable => {
                        "网关或平台拒绝该权限，请到 q.qq.com 或群设置中开启"
                    }
                    ChannelPermissionStatus::Unknown => "尚未检测到权限状态",
                    ChannelPermissionStatus::Disabled => "已通过配置关闭",
                };
                fallback
            }
        };
        frame.render_widget(
            Paragraph::new(ellipsize(
                &format!("{icon} {} · {status_text}：{detail}", perm.label),
                usize::from(detail_rect.width),
            ))
            .style(theme.fg(theme.text_dim)),
            detail_rect,
        );
    }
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
                let label = format!("{icon}高级设置（白名单与兼容选项，一般不用改）");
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
                        _ => {
                            if field.value == "true" {
                                "是（开启）"
                            } else {
                                "否（关闭）"
                            }
                        }
                    };
                    (
                        desc.to_owned(),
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

fn short_user_id(uid: &str) -> String {
    let chars: Vec<char> = uid.chars().collect();
    if chars.len() <= 14 {
        return uid.to_owned();
    }
    format!("{}…", chars[..10].iter().collect::<String>())
}

fn draw_choice_pill(
    frame: &mut Frame<'_>,
    x: &mut u16,
    y: u16,
    right: u16,
    label: &str,
    active: bool,
    theme: &Theme,
    hit_row: ChannelsRow,
    hits: &mut HitMap,
) {
    let text = format!(" {} {} ", if active { "●" } else { "○" }, label);
    let width = text.width() as u16;
    if x.saturating_add(width) > right {
        return;
    }
    let rect = Rect::new(*x, y, width, 1);
    let style = if active {
        theme
            .fg(theme.on_accent)
            .bg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        theme.fg(theme.text_dim).bg(theme.bg_select)
    };
    frame.render_widget(Paragraph::new(text).style(style), rect);
    hits.settings_channel_rows.insert(0, (rect, hit_row));
    *x = x.saturating_add(width).saturating_add(1);
}

fn draw_text_button(
    frame: &mut Frame<'_>,
    x: &mut u16,
    y: u16,
    right: u16,
    label: &str,
    accent: bool,
    theme: &Theme,
    hit_row: ChannelsRow,
    hits: &mut HitMap,
) {
    let text = format!("[ {label} ]");
    let width = text.width() as u16;
    if x.saturating_add(width) > right {
        return;
    }
    let rect = Rect::new(*x, y, width, 1);
    let style = if accent {
        theme.fg(theme.accent).bg(theme.bg_select)
    } else {
        theme.fg(theme.text_dim).bg(theme.bg_raised)
    };
    frame.render_widget(Paragraph::new(text).style(style), rect);
    hits.settings_channel_rows.insert(0, (rect, hit_row));
    *x = x.saturating_add(width).saturating_add(1);
}

fn render_groups(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if area.height < 2 || area.width < 10 {
        return;
    }
    let pending_n = channels.groups.pending.len();
    let approved_n = channels.groups.approved.len();
    let intro = format!(
        "谁能在群里用机器人 · {} 个已开启 / {} 个待批准",
        approved_n, pending_n
    );
    frame.render_widget(
        Paragraph::new(ellipsize(&intro, usize::from(area.width)))
            .style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    if area.height >= 3 {
        frame.render_widget(
            Paragraph::new(ellipsize(
                "提示：群成员报「尚未完成私聊授权」时，选「所有人可用」即可；改工具审批仍需私聊授权。",
                usize::from(area.width),
            ))
            .style(theme.mute()),
            Rect::new(area.x, area.y.saturating_add(1), area.width, 1),
        );
    }

    let list_y = area.y.saturating_add(3);
    let footer_reserve = if area.height >= 5 { 2u16 } else { 0 };
    let list_h = area.height.saturating_sub(3).saturating_sub(footer_reserve);
    if pending_n + approved_n == 0 {
        if list_h > 0 {
            frame.render_widget(
                Paragraph::new(
                    "还没有群记录。在群里 @ 机器人并说一句话，或等群成员提交申请后会出现在这里。",
                )
                .style(theme.mute()),
                Rect::new(area.x, list_y, area.width, 1),
            );
        }
    } else {
        // Each group takes 2 visual rows: info line + scope toggle line.
        let card_rows = (list_h / 2).max(1) as usize;
        let total = pending_n + approved_n;
        let offset = catalog_window_offset(channels.groups_cursor, card_rows, total);
        for (pos, idx) in (offset..total).take(card_rows).enumerate() {
            let y0 = list_y.saturating_add((pos as u16).saturating_mul(2));
            if y0 >= area.bottom() {
                break;
            }
            let selected = idx == channels.groups_cursor;
            let bg = if selected { theme.bg_select } else { theme.bg };
            let row_rect = Rect::new(
                area.x,
                y0,
                area.width,
                2.min(area.bottom().saturating_sub(y0)),
            );
            frame.render_widget(Block::default().style(Style::default().bg(bg)), row_rect);
            let marker = if selected { "❯ " } else { "  " };
            if idx < pending_n {
                let g = &channels.groups.pending[idx];
                let requester = g
                    .requester_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| short_user_id(&g.requester_id));
                let line1 = format!(
                    "{marker}⏳ {} · 群 {}  · 申请人：{}",
                    g.channel_id,
                    short_group_id(&g.group_id),
                    requester
                );
                frame.render_widget(
                    Paragraph::new(ellipsize(&line1, usize::from(area.width)))
                        .style(theme.fg(theme.amber).bg(bg)),
                    Rect::new(area.x, y0, area.width, 1),
                );
                if y0 + 1 < area.bottom() {
                    let mut x = area.x.saturating_add(2);
                    draw_text_button(
                        frame,
                        &mut x,
                        y0 + 1,
                        area.right(),
                        "批准：所有人可用",
                        true,
                        theme,
                        ChannelsRow::GroupApproveWith {
                            index: idx,
                            scope: "all",
                        },
                        hits,
                    );
                    draw_text_button(
                        frame,
                        &mut x,
                        y0 + 1,
                        area.right(),
                        "批准：仅私聊授权成员",
                        false,
                        theme,
                        ChannelsRow::GroupApproveWith {
                            index: idx,
                            scope: "authorized",
                        },
                        hits,
                    );
                    draw_text_button(
                        frame,
                        &mut x,
                        y0 + 1,
                        area.right(),
                        "忽略",
                        false,
                        theme,
                        ChannelsRow::GroupRevokeBtn(idx),
                        hits,
                    );
                }
                hits.settings_channel_rows.push((
                    Rect::new(area.x, y0, area.width, 1),
                    ChannelsRow::GroupPending(idx),
                ));
            } else {
                let local = idx - pending_n;
                let g = &channels.groups.approved[local];
                let is_all = g.member_scope == "all";
                let line1 = format!(
                    "{marker}✅ {} · 群 {}{}",
                    g.channel_id,
                    short_group_id(&g.group_id),
                    if is_all {
                        ""
                    } else {
                        "  （未私聊授权的成员会被拦下）"
                    }
                );
                frame.render_widget(
                    Paragraph::new(ellipsize(&line1, usize::from(area.width))).style(if is_all {
                        theme.fg(theme.sage).bg(bg)
                    } else {
                        theme.fg(theme.text).bg(bg)
                    }),
                    Rect::new(area.x, y0, area.width, 1),
                );
                if y0 + 1 < area.bottom() {
                    let mut x = area.x.saturating_add(2);
                    draw_choice_pill(
                        frame,
                        &mut x,
                        y0 + 1,
                        area.right(),
                        "所有人可用",
                        is_all,
                        theme,
                        ChannelsRow::GroupScopePick {
                            index: local,
                            scope: "all",
                        },
                        hits,
                    );
                    draw_choice_pill(
                        frame,
                        &mut x,
                        y0 + 1,
                        area.right(),
                        "仅私聊授权成员",
                        !is_all,
                        theme,
                        ChannelsRow::GroupScopePick {
                            index: local,
                            scope: "authorized",
                        },
                        hits,
                    );
                    x = x.saturating_add(1);
                    draw_text_button(
                        frame,
                        &mut x,
                        y0 + 1,
                        area.right(),
                        "移除",
                        false,
                        theme,
                        ChannelsRow::GroupRevokeBtn(idx),
                        hits,
                    );
                }
                hits.settings_channel_rows.push((
                    Rect::new(area.x, y0, area.width, 1),
                    ChannelsRow::GroupApproved(local),
                ));
            }
        }
    }

    if footer_reserve > 0 {
        let footer_y = area.y.saturating_add(area.height.saturating_sub(2));
        frame.render_widget(
            Paragraph::new(ellipsize(
                &format!(
                    "「{}」= 群里任何人 @ 都能用；「{}」= 需先在「私聊用户」里授权。",
                    scope_label("all"),
                    scope_label("authorized")
                ),
                usize::from(area.width),
            ))
            .style(theme.mute()),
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
    if area.height < 2 {
        return;
    }
    frame.render_widget(
        Paragraph::new(ellipsize(
            "私聊授权用户（完成授权的成员，才能在设为「仅私聊授权成员」的群里使用）",
            usize::from(area.width),
        ))
        .style(theme.mute()),
        Rect::new(area.x, area.y, area.width, 1),
    );
    let body = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height - 1,
    );
    if body.width >= 76 {
        let left_w = body.width.saturating_sub(2) / 2;
        let left = Rect::new(body.x, body.y, left_w, body.height);
        let right = Rect::new(
            body.x.saturating_add(left_w).saturating_add(2),
            body.y,
            body.width.saturating_sub(left_w).saturating_sub(2),
            body.height,
        );
        draw_pairing_section(
            frame,
            left,
            "待批准私聊请求",
            &channels
                .pairing
                .pending
                .iter()
                .map(|p| {
                    let name = p
                        .user_name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| short_user_id(&p.user_id));
                    format!("{name}（{} · {}）", p.channel_id, short_user_id(&p.user_id))
                })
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
            "已授权用户",
            &channels
                .pairing
                .approved
                .iter()
                .map(|p| {
                    let name = p
                        .user_name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| short_user_id(&p.user_id));
                    format!("{name}（{} · {}）", p.channel_id, short_user_id(&p.user_id))
                })
                .collect::<Vec<_>>(),
            channels.pairing_section == PairingSection::Approved,
            channels.pairing_cursor,
            theme,
            false,
            hits,
        );
    } else {
        let half = body.height / 2;
        draw_pairing_section(
            frame,
            Rect::new(body.x, body.y, body.width, half),
            "待批准私聊请求",
            &channels
                .pairing
                .pending
                .iter()
                .map(|p| {
                    let name = p
                        .user_name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| short_user_id(&p.user_id));
                    format!("{name}（{} · {}）", p.channel_id, short_user_id(&p.user_id))
                })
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
                body.x,
                body.y.saturating_add(half),
                body.width,
                body.height - half,
            ),
            "已授权用户",
            &channels
                .pairing
                .approved
                .iter()
                .map(|p| {
                    let name = p
                        .user_name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| short_user_id(&p.user_id));
                    format!("{name}（{} · {}）", p.channel_id, short_user_id(&p.user_id))
                })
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
        if focused { "▾" } else { "▸" },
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
                "暂无待批准用户（成员私聊机器人即可发起配对）"
            } else {
                "暂无已授权用户"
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
        let btn_space = 14usize;
        let text_w = usize::from(rect.width).saturating_sub(2 + btn_space);
        frame.render_widget(
            Paragraph::new(format!("{marker}{}", ellipsize(text, text_w))).style(style),
            row_rect,
        );
        if pending {
            hits.settings_channel_rows
                .push((row_rect, ChannelsRow::PairingPending(index)));
        } else {
            hits.settings_channel_rows
                .push((row_rect, ChannelsRow::PairingApproved(index)));
        }
        let mut bx = row_rect
            .x
            .saturating_add(row_rect.width)
            .saturating_sub(btn_space as u16);
        draw_text_button(
            frame,
            &mut bx,
            y,
            row_rect.right(),
            if pending { "批准" } else { "撤销" },
            pending,
            theme,
            if pending {
                ChannelsRow::PairingApproveBtn(index)
            } else {
                ChannelsRow::PairingRevokeBtn(index)
            },
            hits,
        );
    }
}

pub(crate) fn render_group_settings(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
    hits: &mut HitMap,
) {
    if area.height < 2 || area.width < 10 {
        return;
    }
    let online = channels.group_online || channels.qq_online();
    let mut y = area.y;
    let title = if online {
        let busy = if channels.busy {
            format!(" · {}", spinner(tick))
        } else {
            String::new()
        };
        format!("Group 群聊 · QQ 在线{busy}")
    } else {
        "Group 群聊 · QQ 未在线".to_owned()
    };
    frame.render_widget(
        Paragraph::new(ellipsize(&title, usize::from(area.width)))
            .style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
        Rect::new(area.x, y, area.width, 1),
    );
    y += 1;
    if !online {
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(ellipsize(
                    "QQ 渠道未在线：请先在「渠道」分页连接 QQ 机器人；在线后此处显示群聊监控与配置。",
                    usize::from(area.width),
                ))
                .style(theme.mute()),
                Rect::new(area.x, y, area.width, 1),
            );
        }
        return;
    }
    if y < area.bottom() {
        frame.render_widget(
            Paragraph::new(ellipsize(
                "诊断：若群内非 @ 消息未出现在时间线，请在 QQ 开放平台开通群聊全量消息权限（GROUP_MESSAGE_CREATE）。",
                usize::from(area.width),
            ))
            .style(theme.mute()),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }
    let approved = &channels.groups.approved;
    if approved.is_empty() {
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(ellipsize(
                    &format!(
                        "暂无已批准群聊（待批准 {} 个）；请先在「群权限」中批准群。",
                        channels.groups.pending.len()
                    ),
                    usize::from(area.width),
                ))
                .style(theme.mute()),
                Rect::new(area.x, y, area.width, 1),
            );
        }
        return;
    }
    if y < area.bottom() {
        let intro = format!(
            "已批准群聊 {} 个（待批准 {} 个）· ←→ 切换群 · ↑↓ 选字段 · Enter 编辑/切换 · r 刷新 · c 清空时间线",
            approved.len(),
            channels.groups.pending.len()
        );
        frame.render_widget(
            Paragraph::new(ellipsize(&intro, usize::from(area.width))).style(theme.mute()),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }
    let group_rows = approved.len().min(4) as u16;
    let offset = catalog_window_offset(channels.group_cursor, group_rows as usize, approved.len());
    for idx in offset..approved.len().min(offset + group_rows as usize) {
        if y >= area.bottom() {
            break;
        }
        let g = &approved[idx];
        let selected = idx == channels.group_cursor;
        let rect = Rect::new(area.x, y, area.width, 1);
        if selected {
            frame.render_widget(
                Block::default().style(Style::default().bg(theme.bg_select)),
                rect,
            );
        }
        let line = format!(
            "{} {}（{}） · {} · {}",
            if selected { "▸" } else { " " },
            g.group_id,
            g.channel_id,
            g.group_mode_label(),
            g.mode_label()
        );
        frame.render_widget(
            Paragraph::new(ellipsize(&line, usize::from(area.width))).style(theme.base()),
            rect,
        );
        hits.settings_channel_rows
            .push((rect, ChannelsRow::GroupItem(idx)));
        y += 1;
    }
    let Some(group) = channels.selected_group() else {
        return;
    };
    let group_perms = channels.group_permissions_for(&group.channel_id, &group.group_id);
    if !group_perms.is_empty() && y < area.bottom() {
        frame.render_widget(
            Paragraph::new(ellipsize("平台权限（QQ 群内）", usize::from(area.width)))
                .style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
        let admin_prefix = "qq.group.admin.";
        for perm in group_perms
            .iter()
            .filter(|perm| !perm.id.starts_with(admin_prefix))
        {
            if y >= area.bottom() {
                break;
            }
            let (icon, style, status_text) = permission_badge(perm.status, theme);
            let detail = perm.detail.as_deref().unwrap_or("");
            let text = if detail.is_empty() {
                format!("  {icon} {}（{status_text}）", perm.label)
            } else {
                format!("  {icon} {}：{detail}（{status_text}）", perm.label)
            };
            frame.render_widget(
                Paragraph::new(ellipsize(&text, usize::from(area.width))).style(style),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
        let admin_perms: Vec<&ChannelPermissionInfo> = group_perms
            .iter()
            .filter(|perm| perm.id.starts_with(admin_prefix))
            .collect();
        if !admin_perms.is_empty() && y < area.bottom() {
            let mut text = String::from("  管理员权限：");
            for (idx, perm) in admin_perms.iter().enumerate() {
                if idx > 0 {
                    text.push_str(" · ");
                }
                let (icon, _, status_text) = permission_badge(perm.status, theme);
                text.push_str(&format!("{} {}({status_text})", perm.label, icon));
            }
            frame.render_widget(
                Paragraph::new(ellipsize(&text, usize::from(area.width))).style(theme.base()),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
        if y < area.bottom() {
            y += 1;
        }
    }
    let labels = [
        "群模式",
        "主动发言最小间隔（秒）",
        "每小时最多主动发言",
        "免打扰时段",
        "唤醒关键词",
        "唤醒别名",
        "允许 @全体成员",
        "判定模型供应商",
        "判定模型名称",
        "定时巡场间隔（秒）",
        "随机抽样概率（0-1）",
    ];
    for (field, label) in labels.iter().enumerate() {
        if y >= area.bottom() {
            break;
        }
        let selected = field == channels.group_field;
        let rect = Rect::new(area.x, y, area.width, 1);
        if selected {
            frame.render_widget(
                Block::default().style(Style::default().bg(theme.bg_select)),
                rect,
            );
        }
        let value = if let Some((edit_field, buffer)) = &channels.group_edit
            && *edit_field == field
        {
            format!("{buffer}▏")
        } else if field == 0 {
            format!("{}（{}）", group.group_mode_label(), group.group_mode)
        } else if field == 6 {
            if group.allow_at_all {
                "允许".to_owned()
            } else {
                "禁止".to_owned()
            }
        } else {
            let raw = crate::channels_wizard::group_field_value(group, field);
            if raw.trim().is_empty() {
                "（空）".to_owned()
            } else {
                raw
            }
        };
        let line = format!(
            "{} {:<22} {}",
            if selected { "▸" } else { " " },
            label,
            value
        );
        frame.render_widget(
            Paragraph::new(ellipsize(&line, usize::from(area.width))).style(theme.base()),
            rect,
        );
        hits.settings_channel_rows
            .push((rect, ChannelsRow::GroupField(field)));
        y += 1;
    }
    if y < area.bottom() {
        y += 1;
    }
    if y < area.bottom() {
        let header = format!(
            "持久化时间线（{} 条，显示最近）",
            channels.group_timeline.len()
        );
        frame.render_widget(
            Paragraph::new(ellipsize(&header, usize::from(area.width)))
                .style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }
    let logs_space = area.bottom().saturating_sub(y).min(4);
    let timeline_space = area.bottom().saturating_sub(y).saturating_sub(logs_space);
    let timeline = &channels.group_timeline;
    if timeline.is_empty() {
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(ellipsize(
                    "暂无时间线消息（observe/proactive 模式会记录群消息）。",
                    usize::from(area.width),
                ))
                .style(theme.mute()),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
    } else {
        let start = timeline.len().saturating_sub(timeline_space as usize);
        for msg in timeline.iter().skip(start) {
            if y >= area.bottom() {
                break;
            }
            let name = msg
                .sender_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&msg.sender_id);
            let unread = if msg.consumed_at.is_none() {
                "[未读] "
            } else {
                ""
            };
            let content = msg.content.replace('\n', " ");
            let line = format!(
                "  {} {}: {}{}",
                msg.timestamp.format("%H:%M:%S"),
                name,
                unread,
                content
            );
            frame.render_widget(
                Paragraph::new(ellipsize(&line, usize::from(area.width))).style(theme.base()),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
    }
    if y < area.bottom() {
        let header = format!("唤醒日志（{} 条，显示最近）", channels.group_logs.len());
        frame.render_widget(
            Paragraph::new(ellipsize(&header, usize::from(area.width)))
                .style(theme.fg(theme.text).add_modifier(Modifier::BOLD)),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }
    if channels.group_logs.is_empty() {
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(ellipsize("暂无唤醒日志。", usize::from(area.width)))
                    .style(theme.mute()),
                Rect::new(area.x, y, area.width, 1),
            );
        }
    } else {
        let start = channels
            .group_logs
            .len()
            .saturating_sub(area.bottom().saturating_sub(y) as usize);
        for log in channels.group_logs.iter().skip(start) {
            if y >= area.bottom() {
                break;
            }
            let line = format!(
                "  {} {} {} {} {}",
                log.timestamp.format("%H:%M:%S"),
                log.trigger,
                log.decision,
                log.reason,
                log.run_id.as_deref().unwrap_or("")
            );
            frame.render_widget(
                Paragraph::new(ellipsize(&line, usize::from(area.width))).style(theme.mute()),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
    }
    let _ = (pointer, tick);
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

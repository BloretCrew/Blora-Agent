// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `/settings` 渠道分页渲染（嵌入设置页 body，非独立弹窗）。

use crate::channels_wizard::{
    ChannelsQuick, ChannelsRow, ChannelsScreen, ChannelsState, FormRow, PairingSection, QrKind,
    dm_policy_hint, dm_policy_label, group_policy_hint, group_policy_label, permission_mode_hint,
    permission_mode_label, platform_label, qr_halfblock_rows, scope_label, short_group_id,
};
use crate::snowluma_wizard::{
    LAST_STEP, STEP_TITLES, SlAction, SlRow, action_label, rows as sl_rows, sl_channel_online,
};
use crate::theme::Theme;
use blora_types::channels::{ChannelPermissionInfo, ChannelPermissionStatus};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::settings_page::{Control, Item, RowModel, StatusTone, render_settings_items};
use super::{HitMap, catalog_window_offset, ellipsize, spinner};

const ADD_PLATFORM_LABELS: [&str; 6] = [
    "个人微信（扫码登录即可使用）",
    "飞书 / Lark（扫码创建，或填应用凭证）",
    "企业微信 AI Bot（填写 Bot ID 与 Secret）",
    "iMessage / BlueBubbles（连接 BlueBubbles 服务器）",
    "QQ 官方机器人（群聊@与单聊，填 AppID 与 AppSecret）",
    "SnowLuma / QQ OneBot（内置部署）",
];

const SNOWLUMA_MODE_LABELS: [&str; 4] = [
    "一键部署 SnowLuma（推荐：自动下载安装并接入）",
    "部署 Lite 轻量版（需本机 Node 24.22.1+ / 26.12.1+）",
    "连接已有 SnowLuma 实例（手动填写地址与 Token）",
    "管理已部署的 SnowLuma（启停 / 升级 / 卸载）",
];

const FEISHU_MODE_LABELS: [&str; 2] = ["扫码创建应用（推荐）", "手动填写 App ID 与 Secret"];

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
            render_snowluma_wizard(frame, content, channels, pointer, theme, tick, hits)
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
        "SnowLuma（QQ OneBot v11）· 选择接入方式",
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

fn sl_stepper_line(current: u8, theme: &Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (idx, title) in STEP_TITLES.iter().enumerate() {
        let n = (idx + 1) as u8;
        let (fg, prefix) = if n == current {
            (theme.accent, "●")
        } else if n < current {
            (theme.sage, "✓")
        } else {
            (theme.text_dim, "○")
        };
        let sep = if n as usize == STEP_TITLES.len() {
            ""
        } else {
            " › "
        };
        spans.push(Span::styled(
            format!("{prefix}{n} {title}{sep}"),
            theme.fg(fg).add_modifier(if n == current {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        ));
    }
    Line::from(spans)
}

fn sl_choice_label<'a>(key: &str, value: &'a str) -> &'a str {
    match (key, value) {
        ("method", "native") => "原生发行包 native（推荐）",
        ("method", "docker") => "Docker 容器",
        ("flavor", "full") => "完整版 full（推荐）",
        ("flavor", "lite") => "轻量版 lite",
        ("snowluma_mode", "websocket") => "正向 WebSocket（推荐）",
        ("snowluma_mode", "websocket-reverse") => "反向 WebSocket",
        ("snowluma_mode", "http-sse") => "HTTP + SSE",
        ("snowluma_mode", "http-webhook") => "HTTP + 事件上报",
        _ => value,
    }
}

fn sl_field_line(
    field: &crate::channels_wizard::FormField,
    selected: bool,
    text_editing: bool,
    theme: &Theme,
    width: usize,
) -> Line<'static> {
    let marker = if selected { "❯ " } else { "  " };
    let label = pad_label(&field.label, 16);
    let choices = !matches!(
        field.key.as_str(),
        "webui_port"
            | "http_port"
            | "ws_port"
            | "version"
            | "mirror"
            | "local_package"
            | "channel_id"
            | "channel_name"
            | "webhook_base_url"
            | "workspace"
            | "token"
            | "webui_password"
    );
    let (val_text, val_style) = if field.key == "accept_consent" {
        if field.value == "true" {
            (
                "☑ 已同意（EULA 与隐私政策）".to_owned(),
                theme.fg(theme.sage),
            )
        } else {
            (
                "☐ 未同意 · Enter 切换为同意".to_owned(),
                theme.fg(theme.amber),
            )
        }
    } else if matches!(field.key.as_str(), "auto_start" | "allow_all_users") {
        let on = field.value == "true";
        (
            format!("◀ {} ▶", if on { "开启" } else { "关闭" }),
            theme.fg(theme.sage),
        )
    } else if field.secret {
        if text_editing {
            let bullets: String = std::iter::repeat_n('•', field.value.chars().count()).collect();
            (format!("{bullets}▏"), theme.fg(theme.text))
        } else if field.value.is_empty() {
            (field.hint.clone(), theme.mute())
        } else {
            (
                format!("{} （已输入新值）", "•".repeat(8)),
                theme.fg(theme.sage),
            )
        }
    } else if choices {
        let v = sl_choice_label(&field.key, field.value.trim());
        (
            format!("◀ {} ▶", if v.is_empty() { "-" } else { v }),
            theme.fg(theme.sage),
        )
    } else if field.value.is_empty() {
        (format!("{}（Enter 输入）", field.hint), theme.mute())
    } else {
        let suffix = if selected && text_editing { "▏" } else { "" };
        (
            format!("{val}{suffix}", val = field.value),
            theme.fg(theme.text),
        )
    };
    Line::from(vec![
        Span::styled(marker, theme.fg(theme.rose)),
        Span::styled(label, theme.fg(theme.text)),
        Span::styled(ellipsize(&val_text, width.saturating_sub(20)), val_style),
    ])
}

fn render_sl_notice(lines: &mut Vec<Line<'static>>, channels: &ChannelsState, theme: &Theme) {
    // Suppress stale "QQ not logged in" test hints once the SnowLuma channel is
    // already connected online (notices persist across polls until replaced).
    if sl_channel_online(channels)
        && let Some((text, _)) = &channels.sl_wizard.notice
        && text.contains("尚未登录")
    {
        return;
    }
    if let Some((text, is_err)) = &channels.sl_wizard.notice {
        let style = if *is_err {
            theme.fg(theme.rose)
        } else {
            theme.fg(theme.sage)
        };
        for part in text.lines().take(3) {
            lines.push(Line::from(Span::styled(format!("  {part}"), style)));
        }
    }
}

fn render_sl_progress(
    lines: &mut Vec<Line<'static>>,
    channels: &ChannelsState,
    theme: &Theme,
    tick: u64,
) {
    let job = &channels.sl_wizard.job;
    let pct = job
        .get("progress")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
        .min(100);
    let state = job
        .get("state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let stage = job
        .get("stage")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let msg = job
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let filled = (pct * 30 / 100) as usize;
    let bar = format!("{}{}", "█".repeat(filled), "░".repeat(30 - filled));
    let badge = match state {
        "running" => format!("{} 进行中", spinner(tick)),
        "completed" => "✓ 已完成".to_owned(),
        "failed" => "✗ 失败".to_owned(),
        _ => "未开始".to_owned(),
    };
    lines.push(Line::from(Span::styled(
        format!("  {bar}  {pct:>3}%  {badge}"),
        theme.fg(theme.accent),
    )));
    if !msg.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("  {msg}"),
            theme.fg(theme.text),
        )));
    }
    if !stage.is_empty() {
        let stage_zh = match stage {
            "prepare" => "准备环境",
            "downloading_meta" => "获取版本信息",
            "downloading" => "下载发行包",
            "verifying" => "SHA-256 校验安装包",
            "extracting" => "解压安装",
            "configuring" => "写入配置并创建渠道",
            "starting" => "启动服务",
            "done" | "completed" => "完成",
            other => other,
        };
        lines.push(Line::from(Span::styled(
            format!("  阶段：{stage_zh}"),
            theme.mute(),
        )));
    }
}

fn is_sl_log_noise(line: &str) -> bool {
    const NOISE: &[&str] = &[
        "[Hook] account watch root failed:",
        "[Hook] account detection failed:",
        "[Hook] auto-load skip:",
        "[Hook] awaiting login:",
        "[Hook] pipe connected:",
        "[QQHook.Runtime] Client private-message reporting is available:",
        "[QQHook.Runtime] Client private-message reporting is unavailable:",
    ];
    if NOISE.iter().any(|needle| line.contains(needle)) {
        return true;
    }
    line.contains("[Hook] load failed:") && line.contains("COMPONENT_LOAD_FAILED")
}

fn render_sl_logs(
    lines: &mut Vec<Line<'static>>,
    channels: &ChannelsState,
    theme: &Theme,
    max_lines: usize,
) {
    let mut filtered: Vec<&String> = Vec::new();
    for line in &channels.sl_wizard.logs {
        if is_sl_log_noise(line) {
            continue;
        }
        if filtered.last().is_some_and(|last| *last == line) {
            continue;
        }
        filtered.push(line);
    }
    if filtered.is_empty() {
        return;
    }
    lines.push(Line::from(Span::styled("  ── 运行日志 ──", theme.mute())));
    let start = filtered.len().saturating_sub(max_lines);
    for line in &filtered[start..] {
        lines.push(Line::from(Span::styled(
            format!("  {}", ellipsize(line, 110)),
            theme.mute(),
        )));
    }
}

fn pwd_hint_empty(st: &serde_json::Value) -> bool {
    st.get("webuiPassword")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .is_empty()
}

fn render_snowluma_wizard(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
    hits: &mut HitMap,
) {
    if area.width < 8 || area.height < 4 {
        return;
    }
    let w = &channels.sl_wizard;
    if w.panel_mode && w.show_full_qr {
        render_sl_full_qq_qr(frame, area, channels, theme, tick);
        return;
    }
    let step = w.step.clamp(1, LAST_STEP);
    let header_rect = Rect::new(area.x, area.y, area.width, 1.min(area.height));
    if w.panel_mode {
        let status = &channels.deploy_status;
        let running = status
            .get("running")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let installed = status
            .get("installed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let marker: char = if channels.loading {
            spinner(tick)
        } else if running {
            '●'
        } else {
            '○'
        };
        let title = format!(
            "SnowLuma 部署管理面板 · {marker} {}  {}",
            if running { "运行中" } else { "未运行" },
            if installed {
                "（已安装）"
            } else {
                "（未安装）"
            }
        );
        frame.render_widget(
            Paragraph::new(title).style(theme.fg(theme.sage).add_modifier(Modifier::BOLD)),
            header_rect,
        );
    } else {
        frame.render_widget(Paragraph::new(sl_stepper_line(step, theme)), header_rect);
    }

    let body_y = area.y.saturating_add(2);
    let max_y = area.bottom();
    if body_y >= max_y {
        return;
    }

    let qr_login_url = channels
        .deploy_status
        .pointer("/qqRuntime/qrLoginUrl")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let qr_rows: Vec<String> = qr_login_url.map(qr_halfblock_rows).unwrap_or_default();
    let inline_qr_box_w = if qr_rows.is_empty() {
        0
    } else {
        (qr_rows[0].chars().count() as u16).saturating_add(2)
    };
    let inline_qr_box_h = (qr_rows.len() as u16).saturating_add(1);
    // Only draw the inline side QR when the complete code fits unclipped and still
    // leaves room for the text column; otherwise direct users to the full view.
    let draw_qq_qr = w.panel_mode
        && qr_login_url.is_some()
        && qr_rows.len() >= 8
        && area.width >= inline_qr_box_w.saturating_add(34)
        && area.height >= inline_qr_box_h.saturating_add(3);

    let mut info_lines: Vec<Line<'static>> = Vec::new();
    let selected_field_hint: Option<String> = (!w.panel_mode && !w.text_editing)
        .then(|| {
            sl_rows(channels)
                .get(w.cursor)
                .and_then(|r| match r {
                    SlRow::Field(fi) => w.fields.get(*fi),
                    SlRow::Action(_) => None,
                })
                .map(|f| format!("  {}", f.hint))
        })
        .flatten();

    if w.panel_mode {
        let st = &channels.deploy_status;
        let running = st
            .get("running")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let s = |k: &str| {
            st.get(k)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("-")
                .to_owned()
        };
        info_lines.push(Line::from(format!(
            "  版本：{}  ·  方式：{}  ·  模式：{}",
            s("version"),
            s("method"),
            s("mode")
        )));
        info_lines.push(Line::from(format!("  WebUI 地址：{}", s("webuiUrl"))));
        if running {
            info_lines.push(Line::from(Span::styled(
                "  登录方法：按 Enter 或 o「打开 SnowLuma 后台」，浏览器自动登录免输密码。",
                theme.fg(theme.sage).add_modifier(Modifier::BOLD),
            )));
        } else {
            info_lines.push(Line::from(Span::styled(
                "  服务未运行：展开「更多管理」启动 SnowLuma，再打开 WebUI。",
                theme.fg(theme.amber),
            )));
        }
        let has_qr = st
            .pointer("/qqRuntime/qrLoginUrl")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if sl_channel_online(channels) {
            info_lines.push(Line::from(Span::styled(
                "  QQ 已登录在线：Blora 已通过 OneBot WebSocket 连接，可直接在 QQ 私聊或群内 @ 机器人对话。",
                theme.fg(theme.sage).add_modifier(Modifier::BOLD),
            )));
        } else if has_qr {
            let msg = if draw_qq_qr {
                "  QQ 已自动拉起并注入：请用手机 QQ 扫描右侧二维码登录，扫码后渠道自动上线。"
            } else {
                "  QQ 已自动拉起：请按 q（或选首行「显示 QQ 登录二维码」）打开全屏二维码扫码。"
            };
            info_lines.push(Line::from(Span::styled(
                msg,
                theme.fg(theme.sage).add_modifier(Modifier::BOLD),
            )));
        } else if running {
            let msg = st
                .get("diagnosis")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(
                    "SnowLuma 正在启动 QQ 客户端，请稍候：稍候会自动显示二维码，也可按 q 查看全屏二维码页或按 o 打开 WebUI 扫码。",
                );
            info_lines.push(Line::from(Span::styled(
                format!("  {msg}"),
                theme.fg(theme.text),
            )));
            if let Some(err) = st
                .pointer("/qqRuntime/lastError")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                info_lines.push(Line::from(Span::styled(
                    format!("  ! QQ 托管提示：{err}"),
                    theme.fg(theme.rose),
                )));
            }
        }
        if w.manage_open {
            if let Some(pwd) = st.get("webuiPassword").and_then(serde_json::Value::as_str) {
                let shown = if w.show_password {
                    pwd.to_owned()
                } else {
                    "••••••••（按 p 显示并复制）".to_owned()
                };
                info_lines.push(Line::from(format!("  WebUI 备用密码：{shown}")));
            }
            info_lines.push(Line::from(format!("  关联 Blora 渠道：{}", s("channelId"))));
        }
        if w.uninstall_open {
            info_lines.push(Line::from(Span::styled(
                "  卸载选项：保留 data 数据目录，删除运行时并删除关联渠道（选中下方【确认执行卸载】执行）",
                theme.fg(theme.amber),
            )));
        }
        render_sl_notice(&mut info_lines, channels, theme);
        render_sl_logs(
            &mut info_lines,
            channels,
            theme,
            if w.manage_open { 4 } else { 3 },
        );
    } else {
        match step {
            1 => {
                let st = &channels.deploy_status;
                let plat = st.get("platform").cloned().unwrap_or_default();
                let os = plat
                    .get("os")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?");
                let arch = plat
                    .get("arch")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?");
                let native_ok = plat
                    .get("nativeSupported")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                let docker_ok = st
                    .pointer("/docker/available")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                info_lines.push(Line::from(Span::styled(
                    "  一键部署 SnowLuma · 保持默认即可，同意协议后一键安装",
                    theme.fg(theme.text).add_modifier(Modifier::BOLD),
                )));
                info_lines.push(Line::from(Span::styled(
                    format!(
                        "  环境：{os}/{arch} · 原生包{}支持 · Docker {}",
                        if native_ok { "" } else { "暂不" },
                        if docker_ok { "可用" } else { "未检测到" }
                    ),
                    theme.mute(),
                )));
                if st
                    .get("installed")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
                {
                    info_lines.push(Line::from(Span::styled(
                        format!(
                            "  提示：已安装 SnowLuma（版本 {}），继续将覆盖安装并备份配置",
                            st.get("version")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("未知")
                        ),
                        theme.fg(theme.amber),
                    )));
                }
                render_sl_notice(&mut info_lines, channels, theme);
            }
            2 => {
                let running =
                    w.job.get("state").and_then(serde_json::Value::as_str) == Some("running");
                info_lines.push(Line::from(Span::styled(
                    if running {
                        "  第 2/3 步 · 正在下载与安装 SnowLuma".to_owned()
                    } else {
                        "  第 2/3 步 · 部署未在进行（可重试或返回修改配置）".to_owned()
                    },
                    theme.fg(theme.text).add_modifier(Modifier::BOLD),
                )));
                render_sl_progress(&mut info_lines, channels, theme, tick);
                render_sl_notice(&mut info_lines, channels, theme);
                render_sl_logs(&mut info_lines, channels, theme, 8);
            }
            _ => {
                let st = &channels.deploy_status;
                let running = st
                    .get("running")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let webui_url = st
                    .get("webuiUrl")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("-");
                info_lines.push(Line::from(Span::styled(
                    format!(
                        "  ✓ 安装完成 · 服务{}",
                        if running {
                            "运行中"
                        } else {
                            "未运行（可在管理面板启动）"
                        }
                    ),
                    theme
                        .fg(if running { theme.sage } else { theme.amber })
                        .add_modifier(Modifier::BOLD),
                )));
                info_lines.push(Line::from(format!("  WebUI 地址：{webui_url}")));
                info_lines.push(Line::from(Span::styled(
                    "  第 1 步：点击首行「打开 SnowLuma 后台」（或按 o），浏览器自动登录，无需输密码。",
                    theme.fg(theme.sage).add_modifier(Modifier::BOLD),
                )));
                info_lines.push(Line::from(Span::styled(
                    "  第 2 步：确保电脑上的 QQ 客户端已登录；在 WebUI「QQ 进程」页确认该 QQ 已变为已接入。",
                    theme.fg(theme.text),
                )));
                info_lines.push(Line::from(Span::styled(
                    "  第 3 步：回到这里点「测试 OneBot 连接」（或按 t），显示在线后即可私聊或群 @ 使用。",
                    theme.fg(theme.text),
                )));
                if !pwd_hint_empty(&st) {
                    info_lines.push(Line::from(Span::styled(
                        "  备用密码已保存在本机（更多管理里可查看复制），自动登录失败时才需要用。",
                        theme.mute(),
                    )));
                }
                render_sl_notice(&mut info_lines, channels, theme);
            }
        }
    }

    // 布局：上方信息区 → 可选项列表（字段/按钮按 rows() 顺序连续排布）→ 底部提示行
    if draw_qq_qr {
        let left = area.right().saturating_sub(inline_qr_box_w + 1);
        let top = area.y;
        frame.render_widget(
            Paragraph::new("用手机 QQ 扫码登录")
                .style(theme.fg(theme.sage).add_modifier(Modifier::BOLD)),
            Rect::new(left, top, inline_qr_box_w, 1),
        );
        frame.render_widget(
            Block::default().style(Style::default().bg(Color::White)),
            Rect::new(left, top + 1, inline_qr_box_w, inline_qr_box_h - 1),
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
            Rect::new(
                left + 1,
                top + 1,
                inline_qr_box_w.saturating_sub(2),
                inline_qr_box_h.saturating_sub(1),
            ),
        );
    }

    let content_width = if draw_qq_qr {
        area.width
            .saturating_sub(inline_qr_box_w)
            .saturating_sub(3)
            .max(20)
    } else {
        area.width
    };
    let footer_hint_h: u16 = 2;
    let list_bottom = area.bottom().saturating_sub(footer_hint_h);
    let max_info_budget = usize::from(list_bottom.saturating_sub(body_y)).saturating_sub(3);
    // 第 2/3 步信息较多且行少，优先完整显示进度与指引；第 1 步信息少，给高级字段留足空间
    let info_cap = if !w.panel_mode && step == 1 {
        info_lines.len().min(6).min(max_info_budget.max(3))
    } else {
        info_lines.len().min(max_info_budget)
    };
    let mut y = body_y;
    for line in info_lines.iter().take(info_cap) {
        if y >= list_bottom {
            break;
        }
        frame.render_widget(
            Paragraph::new(line.clone()),
            Rect::new(area.x, y, content_width, 1),
        );
        y += 1;
    }

    let rows_list = sl_rows(channels);
    let capacity = list_bottom.saturating_sub(y) as usize;
    if capacity > 0 && !rows_list.is_empty() {
        let total = rows_list.len();
        let vis = capacity.min(total);
        let cursor = w.cursor.min(total - 1);
        let offset = catalog_window_offset(cursor, vis, total);
        for pos in 0..vis {
            let row_idx = offset + pos;
            let selected = w.cursor == row_idx;
            let hovered = pointer.is_some_and(|(_, row)| row == y);
            let style = row_style(selected, theme, hovered);
            let line = match &rows_list[row_idx] {
                SlRow::Field(fi) => {
                    let Some(f) = w.fields.get(*fi) else { continue };
                    sl_field_line(
                        f,
                        selected,
                        selected && w.text_editing,
                        theme,
                        content_width as usize,
                    )
                }
                SlRow::Action(SlAction::ToggleAdvanced) => {
                    let icon = if w.advanced_expanded { "▾" } else { "▸" };
                    Line::from(vec![
                        Span::styled(if selected { "❯ " } else { "  " }, theme.fg(theme.rose)),
                        Span::styled(
                            format!(
                                "{icon} {}",
                                action_label(SlAction::ToggleAdvanced, channels)
                            ),
                            theme.fg(theme.text).add_modifier(Modifier::BOLD),
                        ),
                    ])
                }
                SlRow::Action(action) => {
                    let label = if *action == SlAction::TestConnection && w.testing {
                        format!("{} 正在测试 OneBot 连接…", spinner(tick))
                    } else {
                        action_label(*action, channels)
                    };
                    let line_style = if matches!(
                        *action,
                        SlAction::Next | SlAction::OpenWebui | SlAction::ShowQqQr
                    ) {
                        style.add_modifier(Modifier::BOLD).fg(theme.sage)
                    } else {
                        style
                    };
                    frame.render_widget(
                        Paragraph::new(ellipsize(
                            &format!("  [ {label} ]"),
                            usize::from(content_width),
                        ))
                        .style(line_style),
                        Rect::new(area.x, y, content_width, 1),
                    );
                    hits.settings_channel_rows.push((
                        Rect::new(area.x, y, content_width, 1),
                        crate::channels_wizard::ChannelsRow::SnowlumaWizardRow(row_idx),
                    ));
                    y += 1;
                    continue;
                }
            };
            frame.render_widget(
                Paragraph::new(line).style(style),
                Rect::new(area.x, y, content_width, 1),
            );
            hits.settings_channel_rows.push((
                Rect::new(area.x, y, content_width, 1),
                crate::channels_wizard::ChannelsRow::SnowlumaWizardRow(row_idx),
            ));
            y += 1;
        }
    }

    if let Some(hint) = selected_field_hint
        && area.bottom().saturating_sub(2) >= body_y
    {
        frame.render_widget(
            Paragraph::new(ellipsize(&hint, usize::from(content_width))).style(theme.mute()),
            Rect::new(area.x, area.bottom().saturating_sub(2), content_width, 1),
        );
    }
    let hint_rect = Rect::new(area.x, area.bottom().saturating_sub(1), content_width, 1);
    if hint_rect.y < max_y && hint_rect.y >= body_y {
        frame.render_widget(
            Paragraph::new(if w.panel_mode {
                "Enter/o 打开后台 · q 全屏扫码二维码 · t 测试连接 · m 更多管理 · r 刷新 · Esc 返回"
                    .to_owned()
            } else if w.text_editing {
                "输入中 · Enter/Esc 确认输入 · Ctrl+V 粘贴 · Ctrl+S 确认并一键部署".to_owned()
            } else {
                match step {
                    1 => "↑↓ 选择 · Enter/←→/空格 修改 · Tab 跳到部署按钮 · Ctrl+S 一键部署 · Esc 返回"
                        .to_owned(),
                    2 => {
                        if w.job.get("state").and_then(serde_json::Value::as_str)
                            == Some("running")
                        {
                            "安装进行中，完成后自动进入「3 接入完成」 · Enter 可取消任务".to_owned()
                        } else {
                            "Enter 执行选中操作 · Esc 返回修改配置".to_owned()
                        }
                    }
                    _ => "Enter 或 o 打开 WebUI 自动登录 · t 测试连接 · r 刷新 · Esc 返回渠道列表"
                        .to_owned(),
                }
            })
            .style(theme.mute()),
            hint_rect,
        );
    }
}

fn render_sl_full_qq_qr(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    theme: &Theme,
    tick: u64,
) {
    let st = &channels.deploy_status;
    let online = channels
        .items
        .iter()
        .any(|i| i.config.platform == "snowluma" && i.state == "online");
    let qr_url = st
        .pointer("/qqRuntime/qrLoginUrl")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let qr_rows: Vec<String> = qr_url.map(qr_halfblock_rows).unwrap_or_default();
    let spin = spinner(tick);

    frame.render_widget(
        Paragraph::new("SnowLuma · QQ 扫码登录")
            .style(theme.fg(theme.sage).add_modifier(Modifier::BOLD)),
        Rect::new(area.x, area.y, area.width, 1),
    );

    let mut info: Vec<Line<'static>> = Vec::new();
    if online {
        info.push(Line::from(Span::styled(
            "● 渠道已在线：QQ 登录成功，Blora 已连接 OneBot",
            theme.fg(theme.sage).add_modifier(Modifier::BOLD),
        )));
    } else if qr_url.is_some() {
        info.push(Line::from(Span::styled(
            format!("{spin} 等待手机 QQ 扫码并确认登录…"),
            theme.fg(theme.amber).add_modifier(Modifier::BOLD),
        )));
    } else {
        let managed = st
            .pointer("/qqRuntime/managed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let msg = if let Some(diagnosis) = st
            .get("diagnosis")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            format!("{spin} {diagnosis}")
        } else if managed {
            format!("{spin} 二维码暂未显示（QQ 启动中，或已记住账号可一键登录）")
        } else {
            format!("{spin} 正在等待 QQ 生成登录二维码…")
        };
        info.push(Line::from(Span::styled(
            msg,
            theme.fg(theme.amber).add_modifier(Modifier::BOLD),
        )));
    }
    if let Some(msg) = channels
        .sl_wizard
        .test_result
        .get("message")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let ok = channels
            .sl_wizard
            .test_result
            .get("oneBotOnline")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        info.push(Line::from(Span::styled(
            format!("连接测试：{msg}"),
            theme.fg(if ok { theme.sage } else { theme.text_dim }),
        )));
    }
    if let Some(err) = st
        .pointer("/qqRuntime/lastError")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        info.push(Line::from(Span::styled(
            format!("! QQ 托管提示：{err}"),
            theme.fg(theme.rose),
        )));
    }
    info.push(Line::from(""));
    if online && qr_url.is_none() {
        info.push(Line::from(Span::styled(
            "QQ 已完成扫码登录，无需再次扫码；可直接在 QQ 私聊或群内 @ 机器人对话。",
            theme.fg(theme.sage),
        )));
    } else {
        info.push(Line::from("1. 用手机 QQ「扫一扫」扫描二维码"));
        info.push(Line::from("2. 在手机上确认登录（必要时按提示做设备验证）"));
        info.push(Line::from("3. 登录后 OneBot 自动监听，渠道自动上线"));
    }
    if !online && qr_url.is_none() {
        info.push(Line::from(Span::styled(
            "提示：也可按 o 打开 SnowLuma WebUI 后台查看 QQ 窗口扫码",
            theme.fg(theme.text_dim),
        )));
    }

    let footer = Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1);
    frame.render_widget(
        Paragraph::new(ellipsize(
            "q / Esc 返回面板 · r 刷新二维码 · t 测试连接 · o 打开 WebUI",
            usize::from(footer.width),
        ))
        .style(theme.mute()),
        footer,
    );

    if qr_rows.is_empty() {
        let body_top = area.y.saturating_add(2);
        let budget = footer.y.saturating_sub(body_top) as usize;
        for (i, line) in info.into_iter().take(budget).enumerate() {
            frame.render_widget(
                Paragraph::new(line),
                Rect::new(area.x, body_top + i as u16, area.width, 1),
            );
        }
        return;
    }

    // White background keeps the quiet zone scannable; rows already embed 2-module quiet zone.
    let box_w = (qr_rows[0].chars().count() as u16).saturating_add(2);
    let box_h = qr_rows.len() as u16;
    let avail_bottom = footer.y.saturating_sub(area.y);

    if area.width >= box_w.saturating_add(28) && avail_bottom >= box_h.saturating_add(2) {
        // Side-by-side: QR on the left, instructions on the right.
        let top = area.y + 2;
        frame.render_widget(
            Block::default().style(Style::default().bg(Color::White)),
            Rect::new(area.x, top, box_w, box_h),
        );
        frame.render_widget(
            Paragraph::new(qr_lines(qr_rows)).style(Style::default().bg(Color::White)),
            Rect::new(area.x + 1, top, box_w - 2, box_h),
        );
        let info_x = area.x.saturating_add(box_w).saturating_add(2);
        let info_w = area.right().saturating_sub(info_x);
        for (i, line) in info.into_iter().enumerate() {
            if top + i as u16 >= footer.y {
                break;
            }
            frame.render_widget(
                Paragraph::new(line).wrap(Wrap { trim: true }),
                Rect::new(info_x, top + i as u16, info_w, 1),
            );
        }
    } else {
        // Stacked: compact info on top, full QR below (never clip the QR if it fits).
        let info_lines: Vec<Line<'static>> = info.into_iter().take(3).collect();
        let need = box_h
            .saturating_add(info_lines.len() as u16)
            .saturating_add(3);
        let top = if avail_bottom >= need {
            area.y + 1 + info_lines.len() as u16
        } else {
            area.y + 1
        };
        for (i, line) in info_lines.into_iter().enumerate() {
            let y_row = area.y + 1 + (i as u16);
            if y_row < top && y_row < footer.y {
                frame.render_widget(
                    Paragraph::new(line),
                    Rect::new(area.x, y_row, area.width, 1),
                );
            }
        }
        let draw_h = box_h.min(footer.y.saturating_sub(top));
        frame.render_widget(
            Block::default().style(Style::default().bg(Color::White)),
            Rect::new(area.x, top, box_w.min(area.width), draw_h),
        );
        frame.render_widget(
            Paragraph::new(qr_lines(qr_rows)).style(Style::default().bg(Color::White)),
            Rect::new(
                area.x + 1,
                top,
                box_w.saturating_sub(2).min(area.width.saturating_sub(1)),
                draw_h,
            ),
        );
    }
}

fn qr_lines(qr_rows: Vec<String>) -> Vec<Line<'static>> {
    qr_rows
        .into_iter()
        .map(|row| {
            Line::from(Span::styled(
                row,
                Style::default().fg(Color::Black).bg(Color::White),
            ))
        })
        .collect()
}

fn quick_buttons_for(channels: &ChannelsState) -> Vec<(&'static str, ChannelsQuick)> {
    match channels.screen {
        ChannelsScreen::List => {
            let mut buttons = vec![
                ("+ 添加渠道", ChannelsQuick::Add),
                ("私聊授权", ChannelsQuick::Pairing),
                ("群聊授权", ChannelsQuick::Groups),
                ("刷新", ChannelsQuick::Refresh),
            ];
            if channels.qq_online() {
                buttons.insert(3, ("群聊监控", ChannelsQuick::Group));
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
        ChannelsScreen::Deploy => {
            if channels.sl_wizard.panel_mode {
                vec![
                    ("进入部署向导", ChannelsQuick::Save),
                    ("刷新", ChannelsQuick::Refresh),
                    ("返回列表", ChannelsQuick::Back),
                ]
            } else if channels.sl_wizard.text_editing {
                vec![
                    ("确认输入", ChannelsQuick::Save),
                    ("取消编辑", ChannelsQuick::Back),
                ]
            } else if channels.sl_wizard.step == 1 {
                vec![
                    ("一键部署", ChannelsQuick::Save),
                    ("返回", ChannelsQuick::Back),
                    ("刷新", ChannelsQuick::Refresh),
                ]
            } else if channels.sl_wizard.step == 2 {
                let running = channels
                    .sl_wizard
                    .job
                    .get("state")
                    .and_then(serde_json::Value::as_str)
                    == Some("running");
                if running {
                    vec![
                        ("管理面板", ChannelsQuick::Back),
                        ("刷新", ChannelsQuick::Refresh),
                    ]
                } else {
                    vec![
                        ("重试部署", ChannelsQuick::Save),
                        ("返回修改", ChannelsQuick::Back),
                        ("刷新", ChannelsQuick::Refresh),
                    ]
                }
            } else {
                vec![
                    ("完成返回列表", ChannelsQuick::Save),
                    ("管理面板", ChannelsQuick::Back),
                    ("刷新", ChannelsQuick::Refresh),
                ]
            }
        }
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
    let count_text = format!(" 共 {} 个渠道", channels.items.len());
    let intro_width = usize::from(area.width);
    let intro = "消息渠道";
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
            "还没有渠道。按 a 或点下方「+ 添加渠道」接入微信、飞书、企微、iMessage 或 QQ".to_owned()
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
        let policy = format!(
            "{} · {}",
            dm_policy_label(&item.config.dm_policy),
            permission_mode_label(&item.config.permission_mode)
        );
        let tail = format!(
            "{} · {} · {}{}",
            platform_label(&item.config.platform),
            state_text,
            policy,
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
    let cfg = &item.config;
    // Managed SnowLuma may already have a QR login URL ready on the virtual display;
    // surface it right on the channel detail page so users do not get stuck on a
    // bare "重连中 / 3001 Connection refused" message.
    let qr_rows: Vec<String> =
        if cfg.platform == "snowluma" && cfg.enabled && item.state != "online" {
            channels
                .deploy_status
                .pointer("/qqRuntime/qrLoginUrl")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(qr_halfblock_rows)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
    let mut draw_qq_qr = false;
    let mut qr_left = area.right();
    let mut qr_box_w = 0u16;
    let mut qr_box_h = 0u16;
    if qr_rows.len() >= 8 && area.width >= 80 {
        let box_w = (qr_rows[0].chars().count() as u16).saturating_add(2);
        let box_h = (qr_rows.len() as u16).saturating_add(2);
        if area.y.saturating_add(box_h).saturating_add(2) < area.bottom() {
            draw_qq_qr = true;
            qr_box_w = box_w;
            qr_box_h = box_h;
            qr_left = area.right().saturating_sub(box_w + 1);
        }
    }
    let content_width = if draw_qq_qr {
        area.width.saturating_sub(qr_box_w + 2).max(24)
    } else {
        area.width
    };
    let content_rect = Rect::new(area.x, area.y, content_width, area.height);

    let diag_text = if draw_qq_qr {
        Some((
            "  请用手机 QQ 扫描右侧二维码登录，登录成功后渠道自动上线".to_owned(),
            theme.fg(theme.sage).add_modifier(Modifier::BOLD),
        ))
    } else {
        item.last_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|err| {
                if cfg.platform == "snowluma" {
                    let port = item
                        .config
                        .websocket_url
                        .as_deref()
                        .and_then(|u| u.rsplit_once(':').map(|(_, p)| p.trim_end_matches('/')))
                        .filter(|s| s.chars().all(|c| c.is_ascii_digit()) && !s.is_empty())
                        .unwrap_or("3001");
                    format!(
                        "  原因：{} · 可点击下方「QQ 扫码登录 / SnowLuma 管理面板」扫码或检查 QQ 加载（OneBot {port}）",
                        ellipsize(&err.replace('\n', " "), content_width as usize / 3)
                    )
                } else {
                    format!("  原因：{}", err.replace('\n', " "))
                }
            })
            .map(|text| (text, theme.fg(theme.amber)))
    };
    let diag_h = u16::from(diag_text.is_some() && content_rect.height >= 10);
    let summary_lines = 8u16.min(content_rect.height.saturating_sub(diag_h + 4));
    let gap_h = u16::from(content_rect.height > summary_lines + diag_h + 2);
    let [summary_rect, diag_rect, _, menu_rect] = Layout::vertical([
        Constraint::Length(summary_lines),
        Constraint::Length(diag_h),
        Constraint::Length(gap_h),
        Constraint::Min(2),
    ])
    .areas(content_rect);
    if let Some((text, style)) = diag_text {
        frame.render_widget(
            Paragraph::new(ellipsize(&text, usize::from(diag_rect.width))).style(style),
            diag_rect,
        );
    }

    if draw_qq_qr {
        frame.render_widget(
            Paragraph::new("用手机 QQ 扫码登录")
                .style(theme.fg(theme.sage).add_modifier(Modifier::BOLD)),
            Rect::new(qr_left, area.y, qr_box_w, 1),
        );
        let top = area.y.saturating_add(1);
        frame.render_widget(
            Block::default().style(Style::default().bg(Color::White)),
            Rect::new(qr_left, top, qr_box_w, qr_box_h.saturating_sub(1)),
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
            Rect::new(
                qr_left + 1,
                top,
                qr_box_w.saturating_sub(2),
                qr_box_h.saturating_sub(1),
            ),
        );
    }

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
                permission_mode_label(&cfg.permission_mode),
                permission_mode_hint(&cfg.permission_mode)
            ),
            theme.fg(theme.text),
        ),
        (
            "私聊 / 群聊",
            format!(
                "{} / {}",
                dm_policy_label(&cfg.dm_policy),
                group_policy_label(&cfg.group_policy)
            ),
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
            "添加 {} 渠道",
            platform_label(channels.base_config_platform())
        )
    } else {
        format!(
            "编辑 {} 渠道",
            platform_label(channels.base_config_platform())
        )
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
                let label = format!("{icon}高级设置（白名单等，一般不用改）");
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
                    let (name, desc) = match field.key.as_str() {
                        "permission_mode" => (
                            permission_mode_label(&field.value),
                            permission_mode_hint(&field.value),
                        ),
                        "dm_policy" => {
                            (dm_policy_label(&field.value), dm_policy_hint(&field.value))
                        }
                        _ => (
                            if field.value == "lark" {
                                "Lark 国际版"
                            } else {
                                "飞书中国版"
                            },
                            "",
                        ),
                    };
                    (
                        if desc.is_empty() {
                            name.to_owned()
                        } else {
                            format!("{name} · {desc}")
                        },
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
        QrKind::Feishu => "飞书 / Lark · 扫码建应用",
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
                    "「{}」= 群里任何人 @ 都能用；「{}」= 需先在「私聊授权」里批准。",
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
    if area.height == 0 || area.width < 8 {
        return;
    }
    let online = channels.group_online || channels.qq_online();
    if !online {
        let items = vec![Item::Note(
            "QQ 渠道未在线：请先在「渠道」分页连接 QQ 机器人；在线后此处显示群聊监控与配置。"
                .to_owned(),
        )];
        render_settings_items(frame, area, &items, None, pointer, theme, |_, _| {});
        return;
    }
    let approved = &channels.groups.approved;
    if approved.is_empty() {
        let items = vec![Item::Note(format!(
            "暂无已批准群聊（待批准 {} 个）；请先在「群聊授权」中批准群。",
            channels.groups.pending.len()
        ))];
        render_settings_items(frame, area, &items, None, pointer, theme, |_, _| {});
        return;
    }
    let Some(group) = channels.selected_group() else {
        return;
    };
    let selected_row = channels
        .group_field
        .min(crate::channels_wizard::GROUP_ROW_COUNT - 1);
    let editing_field = channels.group_edit.as_ref().map(|(field, _)| *field);
    let edit_buffer = channels
        .group_edit
        .as_ref()
        .map(|(_, buffer)| buffer.clone())
        .unwrap_or_default();
    let row_for = |field: usize, label: &str, display: String| -> Item {
        let row_index = crate::channels_wizard::group_row_for_field(field);
        let (value, control) = if editing_field == Some(field) {
            (
                format!("{edit_buffer}▏"),
                Control::Action {
                    label: "保存".to_owned(),
                    danger: false,
                    armed: false,
                },
            )
        } else {
            (
                display,
                Control::Action {
                    label: "修改".to_owned(),
                    danger: false,
                    armed: false,
                },
            )
        };
        Item::Row(RowModel::new(row_index, label, value, control))
    };

    let mut items: Vec<Item> = Vec::new();
    items.push(Item::Section("群聊"));
    items.push(Item::Row(RowModel::new(
        0,
        "当前群聊",
        format!(
            "{} · 群 {}",
            group.channel_id,
            short_group_id(&group.group_id)
        ),
        Control::Cycle {
            swatches: Vec::new(),
        },
    )));
    let mode_index = match group.group_mode.as_str() {
        "mention" => 0usize,
        "observe" => 1,
        "proactive" => 2,
        _ => 0,
    };
    items.push(Item::Row(RowModel::new(
        crate::channels_wizard::group_row_for_field(0),
        "群模式",
        group.group_mode_label(),
        Control::Segmented {
            options: vec![
                "仅 @ 模式".to_owned(),
                "观察模式".to_owned(),
                "主动模式".to_owned(),
            ],
            selected: Some(mode_index),
        },
    )));
    items.push(Item::Row(RowModel::new(
        crate::channels_wizard::group_row_for_field(6),
        "允许 @全体成员",
        if group.allow_at_all {
            "允许"
        } else {
            "禁止"
        }
        .to_owned(),
        Control::Toggle {
            on: group.allow_at_all,
        },
    )));
    let mode_note = if channels.busy || channels.loading {
        format!("{} 正在同步群聊数据…", spinner(tick))
    } else {
        let mut note = match group.group_mode.as_str() {
            "observe" => "观察模式：记录群消息到时间线，不主动发言".to_owned(),
            "proactive" => "主动模式：记录时间线，并可按唤醒规则主动发言".to_owned(),
            _ => "仅 @ 模式：只有 @机器人 的消息会触发回复".to_owned(),
        };
        if !channels.groups.pending.is_empty() {
            note.push_str(&format!(
                " · 待批准 {} 个（在「群聊授权」处理）",
                channels.groups.pending.len()
            ));
        }
        note
    };
    items.push(Item::Note(mode_note));

    items.push(Item::Section("主动发言"));
    items.push(row_for(
        1,
        "最小发言间隔",
        format!("{} 秒", group.proactive_min_interval_secs),
    ));
    items.push(row_for(
        2,
        "每小时最多发言",
        format!("{} 次", group.proactive_max_per_hour),
    ));
    let quiet = group
        .quiet_hours
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "未设置".to_owned());
    items.push(row_for(3, "免打扰时段", quiet));
    let patrol = if group.patrol_interval_secs == 0 {
        "关闭".to_owned()
    } else {
        format!("{} 秒", group.patrol_interval_secs)
    };
    items.push(row_for(9, "定时巡场间隔", patrol));
    let sample = if group.wake_sample_probability > 0.0 {
        format!("{:.2}", group.wake_sample_probability)
    } else {
        "0.00（关闭）".to_owned()
    };
    items.push(row_for(10, "随机抽样概率", sample));
    items.push(Item::Note(if group.group_mode == "proactive" {
        "主动发言受最小间隔、每小时上限与免打扰时段约束".to_owned()
    } else {
        format!(
            "以上设置仅在「主动」模式下生效（当前为{}）",
            group.group_mode_label()
        )
    }));

    items.push(Item::Section("唤醒与判定"));
    let join_list = |list: &[String]| {
        let joined = list
            .iter()
            .map(|item| item.trim())
            .filter(|item| !item.is_empty())
            .collect::<Vec<_>>()
            .join("、");
        if joined.is_empty() {
            "未设置".to_owned()
        } else {
            joined
        }
    };
    items.push(row_for(4, "唤醒关键词", join_list(&group.wake_keywords)));
    items.push(row_for(5, "唤醒别名", join_list(&group.wake_aliases)));
    let classifier_default = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "渠道默认".to_owned())
    };
    items.push(row_for(
        7,
        "判定模型供应商",
        classifier_default(&group.wake_classifier_provider),
    ));
    items.push(row_for(
        8,
        "判定模型名称",
        classifier_default(&group.wake_classifier_model),
    ));
    items.push(Item::Note(
        "命中关键词/别名、抽样或巡场后，由判定模型决定是否发言；留空时沿用渠道默认配置".to_owned(),
    ));

    let group_perms = channels.group_permissions_for(&group.channel_id, &group.group_id);
    if !group_perms.is_empty() {
        items.push(Item::Section("平台权限"));
        let admin_prefix = "qq.group.admin.";
        for (index, perm) in group_perms
            .iter()
            .filter(|perm| !perm.id.starts_with(admin_prefix))
            .enumerate()
        {
            let (_, _, status_text) = permission_badge(perm.status, theme);
            let tone = match perm.status {
                ChannelPermissionStatus::Available => StatusTone::Good,
                ChannelPermissionStatus::Unavailable => StatusTone::Bad,
                ChannelPermissionStatus::Unknown => StatusTone::Warn,
                ChannelPermissionStatus::Disabled => StatusTone::Mute,
            };
            let detail = perm.detail.as_deref().unwrap_or("");
            let label = if detail.is_empty() {
                perm.label.clone()
            } else {
                format!("{}（{}）", perm.label, detail)
            };
            items.push(Item::Row(RowModel::new(
                100 + index,
                label,
                status_text,
                Control::Status { tone },
            )));
        }
        let admin_perms: Vec<&ChannelPermissionInfo> = group_perms
            .iter()
            .filter(|perm| perm.id.starts_with(admin_prefix))
            .collect();
        if !admin_perms.is_empty() {
            let summary = admin_perms
                .iter()
                .map(|perm| {
                    let (icon, _, status_text) = permission_badge(perm.status, theme);
                    format!("{} {}（{status_text}）", perm.label, icon)
                })
                .collect::<Vec<_>>()
                .join(" · ");
            items.push(Item::Note(format!("管理员权限：{summary}")));
        }
    }
    if group.platform == blora_types::channels::PLATFORM_QQ {
        items.push(Item::Note(
            "官方 QQ 机器人需在 QQ 开放平台开通群聊全量消息权限（GROUP_MESSAGE_CREATE），否则非 @ 消息不会进入时间线"
                .to_owned(),
        ));
    }

    let timeline = &channels.group_timeline;
    let logs = &channels.group_logs;
    let timeline_slots = if timeline.is_empty() {
        1usize
    } else {
        timeline.len().min(2)
    };
    let log_slots = if logs.is_empty() {
        1usize
    } else {
        logs.len().min(2)
    };
    let footer_height = if area.height >= 14 {
        ((2 + timeline_slots + log_slots).min(6) as u16).min(area.height.saturating_sub(8))
    } else {
        0
    };
    let config_area = Rect::new(
        area.x,
        area.y,
        area.width,
        area.height.saturating_sub(footer_height),
    );
    render_settings_items(
        frame,
        config_area,
        &items,
        Some(selected_row),
        pointer,
        theme,
        |rect, row| {
            if row < crate::channels_wizard::GROUP_ROW_COUNT {
                hits.settings_channel_rows
                    .push((rect, ChannelsRow::GroupField(row)));
            }
        },
    );
    if footer_height > 0 {
        let footer = Rect::new(area.x, config_area.bottom(), area.width, footer_height);
        render_group_activity_panel(frame, footer, channels, timeline_slots, log_slots, theme);
    }
}

fn render_group_activity_panel(
    frame: &mut Frame<'_>,
    area: Rect,
    channels: &ChannelsState,
    timeline_slots: usize,
    log_slots: usize,
    theme: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let title_style = if theme.painted() {
        theme.fg(theme.accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    };
    let width = usize::from(area.width);
    let mut y = area.y;
    let timeline = &channels.group_timeline;
    frame.render_widget(
        Paragraph::new(ellipsize(
            &format!("持久化时间线（{} 条）· 按 c 清空", timeline.len()),
            width,
        ))
        .style(title_style),
        Rect::new(area.x, y, area.width, 1),
    );
    y += 1;
    if timeline.is_empty() {
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(ellipsize(
                    "暂无时间线消息（已批准群的消息会记录在这里）",
                    width,
                ))
                .style(theme.mute()),
                Rect::new(area.x, y, area.width, 1),
            );
        }
        y += 1;
    } else {
        let start = timeline.len().saturating_sub(timeline_slots);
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
                msg.timestamp
                    .with_timezone(&chrono::Local)
                    .format("%H:%M:%S"),
                name,
                unread,
                content
            );
            frame.render_widget(
                Paragraph::new(ellipsize(&line, width)).style(theme.base()),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
    }
    if y >= area.bottom() {
        return;
    }
    let logs = &channels.group_logs;
    frame.render_widget(
        Paragraph::new(ellipsize(&format!("唤醒日志（{} 条）", logs.len()), width))
            .style(title_style),
        Rect::new(area.x, y, area.width, 1),
    );
    y += 1;
    if logs.is_empty() {
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(ellipsize(
                    "暂无唤醒日志（主动模式命中唤醒规则时会记录）",
                    width,
                ))
                .style(theme.mute()),
                Rect::new(area.x, y, area.width, 1),
            );
        }
    } else {
        let start = logs.len().saturating_sub(log_slots);
        for log in logs.iter().skip(start) {
            if y >= area.bottom() {
                break;
            }
            let line = format!(
                "  {} {} {} {} {}",
                log.timestamp
                    .with_timezone(&chrono::Local)
                    .format("%H:%M:%S"),
                log.trigger,
                log.decision,
                log.reason,
                log.run_id.as_deref().unwrap_or("")
            );
            frame.render_widget(
                Paragraph::new(ellipsize(&line, width)).style(theme.mute()),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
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

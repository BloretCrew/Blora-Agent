// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! MCP server manager dialog state and rendering.

use super::dialog_outer;
use super::*;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

pub const MCP_CONFIG_PATH: &str = ".blora/mcp.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpServerState {
    Connected,
    Disabled,
    Error,
    Disconnected,
}

impl McpServerState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connected => "已连接",
            Self::Disabled => "禁用",
            Self::Error => "错误",
            Self::Disconnected => "未连接",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerView {
    pub name: String,
    pub transport: String,
    pub enabled: bool,
    pub read_only: bool,
    pub connected: bool,
    pub state: McpServerState,
    pub tool_count: usize,
    pub resource_count: usize,
    pub prompt_count: usize,
    pub tools: Vec<String>,
    pub resources: Vec<String>,
    pub prompts: Vec<String>,
    pub error: Option<String>,
    pub diagnostic: Option<String>,
}

impl McpServerView {
    fn from_parts(
        name: String,
        transport: String,
        enabled: bool,
        read_only: bool,
        connected: bool,
        tool_count: usize,
        resource_count: usize,
        prompt_count: usize,
        tools: Vec<String>,
        resources: Vec<String>,
        prompts: Vec<String>,
        error: Option<String>,
        diagnostic: Option<String>,
    ) -> Self {
        let state = if !enabled {
            McpServerState::Disabled
        } else if connected {
            McpServerState::Connected
        } else if error.is_some() {
            McpServerState::Error
        } else {
            McpServerState::Disconnected
        };
        Self {
            name,
            transport,
            enabled,
            read_only,
            connected,
            state,
            tool_count,
            resource_count,
            prompt_count,
            tools,
            resources,
            prompts,
            error,
            diagnostic,
        }
    }

    pub(crate) fn from_local(status: &blora_runtime::McpServerStatus) -> Self {
        Self::from_parts(
            status.name.clone(),
            status.transport.clone(),
            status.enabled,
            status.read_only,
            status.connected,
            status.tool_count,
            status.resource_count,
            status.prompt_count,
            status.tools.clone(),
            status.resources.clone(),
            status.prompts.clone(),
            non_empty(status.error.clone()),
            non_empty(status.diagnostic.clone()),
        )
    }

    pub(crate) fn from_daemon_json(value: &serde_json::Value) -> Self {
        let string_list = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let count = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|count| usize::try_from(count).ok())
                .unwrap_or(0)
        };
        let enabled = value
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        Self::from_parts(
            value
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or("unnamed")
                .to_owned(),
            value
                .get("transport")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|transport| !transport.is_empty())
                .unwrap_or("unknown")
                .to_owned(),
            enabled,
            value
                .get("read_only")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            value
                .get("connected")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            count("tool_count"),
            count("resource_count"),
            count("prompt_count"),
            string_list("tools"),
            string_list("resources"),
            string_list("prompts"),
            json_non_empty_string(value.get("error")),
            json_non_empty_string(value.get("diagnostic")),
        )
    }

    pub fn summary(&self) -> String {
        format!(
            "{} · {} · {} · 工具 {}",
            self.name,
            self.state.label(),
            self.transport,
            self.tool_count
        )
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

fn json_non_empty_string(value: Option<&serde_json::Value>) -> Option<String> {
    non_empty(
        value
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpMetricsView {
    pub calls: u64,
    pub failures: u64,
    pub tool_result_failures: u64,
    pub rpc_failures: u64,
    pub transport_failures: u64,
    pub duration_total_ms: u64,
    pub sse_reconnects: u64,
    pub sse_messages: u64,
    pub sse_dropped_messages: u64,
    pub sse_session_expirations: u64,
    pub sse_transport_failures: u64,
    pub sse_invalid_messages: u64,
    pub sse_oversized_messages: u64,
}

impl McpMetricsView {
    pub(crate) fn from_local(metrics: blora_runtime::McpMetricsSnapshot) -> Self {
        Self {
            calls: metrics.calls,
            failures: metrics.failures,
            tool_result_failures: metrics.tool_result_failures,
            rpc_failures: metrics.rpc_failures,
            transport_failures: metrics.transport_failures,
            duration_total_ms: metrics.duration_total_ms,
            sse_reconnects: metrics.sse_reconnects,
            sse_messages: metrics.sse_messages,
            sse_dropped_messages: metrics.sse_dropped_messages,
            sse_session_expirations: metrics.sse_session_expirations,
            sse_transport_failures: metrics.sse_transport_failures,
            sse_invalid_messages: metrics.sse_invalid_messages,
            sse_oversized_messages: metrics.sse_oversized_messages,
        }
    }

    pub(crate) fn from_daemon_json(value: &serde_json::Value) -> Self {
        let metrics = value.get("mcp").unwrap_or(value);
        let count = |key: &str| {
            metrics
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        Self {
            calls: count("calls"),
            failures: count("failures"),
            tool_result_failures: count("tool_result_failures"),
            rpc_failures: count("rpc_failures"),
            transport_failures: count("transport_failures"),
            duration_total_ms: count("duration_total_ms"),
            sse_reconnects: count("sse_reconnects"),
            sse_messages: count("sse_messages"),
            sse_dropped_messages: count("sse_dropped_messages"),
            sse_session_expirations: count("sse_session_expirations"),
            sse_transport_failures: count("sse_transport_failures"),
            sse_invalid_messages: count("sse_invalid_messages"),
            sse_oversized_messages: count("sse_oversized_messages"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpDialog {
    pub servers: Vec<McpServerView>,
    pub selected: usize,
    pub scroll: usize,
    pub detail_scroll: usize,
    pub metrics: Option<McpMetricsView>,
    pub loading: bool,
    pub fetch_error: Option<String>,
    pub refresh_requested: bool,
    pub open_config_requested: bool,
    pub fullscreen: bool,
    pub minimized: bool,
}

impl McpDialog {
    pub fn new() -> Self {
        Self {
            servers: Vec::new(),
            selected: 0,
            scroll: 0,
            detail_scroll: 0,
            metrics: None,
            loading: true,
            fetch_error: None,
            refresh_requested: false,
            open_config_requested: false,
            fullscreen: false,
            minimized: false,
        }
    }

    pub fn selected_server(&self) -> Option<&McpServerView> {
        self.servers.get(self.selected)
    }

    pub fn select_index(&mut self, index: usize) -> bool {
        if index >= self.servers.len() {
            return false;
        }
        if self.selected != index {
            self.selected = index;
            self.detail_scroll = 0;
        }
        true
    }

    pub fn move_selection(&mut self, down: bool) {
        let last = self.servers.len().saturating_sub(1);
        self.selected = if down {
            self.selected.saturating_add(1).min(last)
        } else {
            self.selected.min(last).saturating_sub(1)
        };
        self.scroll = self.scroll.min(self.selected);
        self.detail_scroll = 0;
    }

    pub fn first(&mut self) {
        self.selected = 0;
        self.scroll = 0;
        self.detail_scroll = 0;
    }

    pub fn last(&mut self) {
        self.selected = self.servers.len().saturating_sub(1);
        self.detail_scroll = 0;
    }

    pub fn scroll_detail(&mut self, down: bool, amount: usize) {
        self.detail_scroll = if down {
            self.detail_scroll.saturating_add(amount)
        } else {
            self.detail_scroll.saturating_sub(amount)
        };
    }

    pub fn begin_refresh(&mut self) {
        self.loading = true;
        self.fetch_error = None;
    }

    pub fn finish_refresh(&mut self, servers: Vec<McpServerView>, metrics: Option<McpMetricsView>) {
        let selected_name = self.selected_server().map(|server| server.name.clone());
        self.servers = servers;
        self.metrics = metrics;
        self.selected = selected_name
            .and_then(|name| self.servers.iter().position(|server| server.name == name))
            .unwrap_or(0)
            .min(self.servers.len().saturating_sub(1));
        self.detail_scroll = 0;
        self.loading = false;
        self.fetch_error = None;
    }

    pub fn finish_refresh_error(&mut self, error: String) {
        self.loading = false;
        self.fetch_error = Some(error);
    }
}

impl Default for McpDialog {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn render_mcp_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &McpDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
) -> HitMap {
    let mut hits = HitMap::default();
    let Some(modal) = dialog_outer(area, 92, 24, dialog.fullscreen, dialog.minimized) else {
        return hits;
    };
    let inner = paint_dialog_frame(frame, modal, "MCP 管理器", pointer, theme, &mut hits);
    if dialog.minimized || inner.height <= 1 {
        return hits;
    }
    let content = Rect::new(
        inner.x,
        inner.y.saturating_add(1),
        inner.width,
        inner.height.saturating_sub(1),
    );
    if content.height == 0 || content.width == 0 {
        return hits;
    }
    if content.width < 64 || content.height < 10 {
        render_compact(frame, content, dialog, pointer, theme, tick, &mut hits);
        return hits;
    }

    let footer_height = 1u16;
    let metrics_height = if content.height >= 14 { 2u16 } else { 1u16 };
    let body_height = content
        .height
        .saturating_sub(footer_height)
        .saturating_sub(metrics_height);
    let footer_rect = Rect::new(
        content.x,
        content.bottom().saturating_sub(footer_height),
        content.width,
        footer_height,
    );
    let metrics_rect = Rect::new(
        content.x,
        content.y,
        content.width,
        metrics_height.min(content.height.saturating_sub(footer_height)),
    );
    let body_rect = Rect::new(
        content.x,
        metrics_rect.bottom(),
        content.width,
        body_height.min(
            content
                .bottom()
                .saturating_sub(metrics_rect.bottom() + footer_height),
        ),
    );
    let left_width = (body_rect.width.saturating_mul(38) / 100)
        .clamp(24, body_rect.width.saturating_sub(24).max(24));
    let left = Rect::new(body_rect.x, body_rect.y, left_width, body_rect.height);
    let right = Rect::new(
        body_rect.x.saturating_add(left_width).saturating_add(1),
        body_rect.y,
        body_rect.width.saturating_sub(left_width).saturating_sub(1),
        body_rect.height,
    );

    render_metrics(frame, metrics_rect, dialog, theme, tick);
    render_server_list(frame, left, dialog, pointer, theme, tick, &mut hits);
    render_server_detail(frame, right, dialog, theme, tick);
    render_footer(frame, footer_rect, false, theme);
    hits
}

fn render_compact(
    frame: &mut Frame<'_>,
    content: Rect,
    dialog: &McpDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
    hits: &mut HitMap,
) {
    if content.height == 0 {
        return;
    }
    let summary_rect = Rect::new(content.x, content.y, content.width, 1);
    let summary = if dialog.loading && dialog.servers.is_empty() {
        format!("{} 正在刷新 MCP 状态…", super::spinner(tick))
    } else if let Some(error) = dialog.fetch_error.as_ref() {
        format!("加载失败：{error}")
    } else if let Some(server) = dialog.selected_server() {
        server.summary()
    } else {
        "未配置 MCP 服务器".to_owned()
    };
    frame.render_widget(
        Paragraph::new(ellipsize(&summary, usize::from(content.width))).style(theme.base()),
        summary_rect,
    );
    if dialog.servers.len() > 1 {
        hits.mcp_rows.push((summary_rect, dialog.selected));
    }
    let _ = pointer;
    if content.height >= 2 {
        render_footer(
            frame,
            Rect::new(content.x, content.bottom() - 1, content.width, 1),
            true,
            theme,
        );
    }
}

fn render_metrics(frame: &mut Frame<'_>, rect: Rect, dialog: &McpDialog, theme: &Theme, tick: u64) {
    if rect.height == 0 {
        return;
    }
    let text = if let Some(metrics) = dialog.metrics.as_ref() {
        format!(
            "指标 · 调用 {} · 失败 {} · RPC 失败 {} · 传输失败 {} · SSE 重连 {}",
            metrics.calls,
            metrics.failures,
            metrics.rpc_failures,
            metrics.transport_failures,
            metrics.sse_reconnects
        )
    } else if dialog.loading {
        format!("指标 · {} 加载中…", super::spinner(tick))
    } else {
        "指标 · 暂不可用".to_owned()
    };
    frame.render_widget(
        Paragraph::new(ellipsize(&text, usize::from(rect.width))).style(theme.mute()),
        rect,
    );
    if rect.height >= 2 {
        let detail = dialog.metrics.as_ref().map_or_else(
            || "指标明细 · 暂不可用".to_owned(),
            |metrics| {
                format!(
                    "工具结果失败 {} · 总耗时 {} ms · SSE 消息 {} · 丢弃 {} · 会话过期 {}",
                    metrics.tool_result_failures,
                    metrics.duration_total_ms,
                    metrics.sse_messages,
                    metrics.sse_dropped_messages,
                    metrics.sse_session_expirations
                )
            },
        );
        frame.render_widget(
            Paragraph::new(ellipsize(&detail, usize::from(rect.width))).style(theme.mute()),
            Rect::new(rect.x, rect.y + 1, rect.width, 1),
        );
    }
}

fn render_server_list(
    frame: &mut Frame<'_>,
    rect: Rect,
    dialog: &McpDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    tick: u64,
    hits: &mut HitMap,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let header = Rect::new(rect.x, rect.y, rect.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("服务器", theme.dim().add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {}", dialog.servers.len()), theme.mute()),
        ])),
        header,
    );
    let list = Rect::new(
        rect.x,
        rect.y.saturating_add(1),
        rect.width,
        rect.height.saturating_sub(1),
    );
    if list.height == 0 {
        return;
    }
    if dialog.loading && dialog.servers.is_empty() {
        frame.render_widget(
            Paragraph::new(format!("{} 正在读取 MCP 服务器…", super::spinner(tick)))
                .wrap(Wrap { trim: false })
                .style(theme.mute()),
            list,
        );
        return;
    }
    if let Some(error) = dialog.fetch_error.as_ref() {
        frame.render_widget(
            Paragraph::new(format!("加载失败：{error}"))
                .wrap(Wrap { trim: false })
                .style(theme.fg(theme.rust)),
            list,
        );
        return;
    }
    if dialog.servers.is_empty() {
        frame.render_widget(
            Paragraph::new("未配置 MCP 服务器\n\n按 e 编辑 .blora/mcp.json，保存后按 r 刷新。")
                .wrap(Wrap { trim: false })
                .style(theme.mute()),
            list,
        );
        return;
    }
    let capacity = usize::from(list.height);
    let selected = dialog.selected.min(dialog.servers.len().saturating_sub(1));
    let start = dialog
        .scroll
        .min(selected)
        .max(selected.saturating_sub(capacity.saturating_sub(1)));
    for (index, server) in dialog.servers.iter().enumerate().skip(start).take(capacity) {
        let row = Rect::new(
            list.x,
            list.y.saturating_add((index - start) as u16),
            list.width,
            1,
        );
        hits.mcp_rows.push((row, index));
        let is_selected = index == selected;
        let hovered = pointer.is_some_and(|(col, row_y)| contains(row, col, row_y));
        if is_selected || hovered {
            frame.render_widget(
                Block::default().style(Style::default().bg(theme.bg_select)),
                row,
            );
        }
        let marker = if is_selected { "❯ " } else { "  " };
        let state_style = state_style(server.state, theme);
        let mut spans = vec![
            Span::styled(marker, theme.fg(theme.rose)),
            Span::styled(server.name.clone(), theme.fg(theme.text)),
            Span::styled("  ", theme.mute()),
            Span::styled(server.state.label(), state_style),
        ];
        let tail = format!(
            " · {} · {}{}",
            server.transport,
            server.tool_count,
            if server.read_only { " · 只读" } else { "" }
        );
        if row.width as usize
            > (marker.width() + server.name.width() + 2 + server.state.label().width())
        {
            spans.push(Span::styled(tail, theme.mute()));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)).style(theme.base()), row);
    }
}

fn state_style(state: McpServerState, theme: &Theme) -> Style {
    match state {
        McpServerState::Connected => theme.sage_bold(),
        McpServerState::Disabled => theme.mute(),
        McpServerState::Error => theme.fg(theme.rust).add_modifier(Modifier::BOLD),
        McpServerState::Disconnected => theme.fg(theme.amber),
    }
}

fn render_server_detail(
    frame: &mut Frame<'_>,
    rect: Rect,
    dialog: &McpDialog,
    theme: &Theme,
    tick: u64,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let header = Rect::new(rect.x, rect.y, rect.width, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(
            "服务器详情",
            theme.dim().add_modifier(Modifier::BOLD),
        )),
        header,
    );
    let body = Rect::new(
        rect.x,
        rect.y.saturating_add(1),
        rect.width,
        rect.height.saturating_sub(1),
    );
    if body.height == 0 {
        return;
    }
    if let Some(error) = dialog.fetch_error.as_ref() {
        frame.render_widget(
            Paragraph::new(format!("无法加载 MCP 状态：\n{error}"))
                .wrap(Wrap { trim: false })
                .style(theme.fg(theme.rust)),
            body,
        );
        return;
    }
    let Some(server) = dialog.selected_server() else {
        frame.render_widget(
            Paragraph::new(if dialog.loading {
                format!("{} 正在刷新 MCP 状态…", super::spinner(tick))
            } else {
                "选择左侧服务器查看详情。".to_owned()
            })
            .wrap(Wrap { trim: false })
            .style(theme.mute()),
            body,
        );
        return;
    };
    let lines = detail_lines(server, usize::from(body.width));
    let max_scroll = lines.len().saturating_sub(usize::from(body.height));
    let scroll = dialog.detail_scroll.min(max_scroll);
    let visible = lines
        .into_iter()
        .skip(scroll)
        .take(usize::from(body.height))
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(visible)
            .wrap(Wrap { trim: false })
            .style(theme.base()),
        body,
    );
}

fn detail_lines(server: &McpServerView, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    lines.push(Line::from(vec![Span::styled(
        server.name.clone(),
        Style::default().add_modifier(Modifier::BOLD),
    )]));
    lines.push(Line::from(format!(
        "状态：{} · 传输：{}",
        server.state.label(),
        server.transport
    )));
    lines.push(Line::from(format!(
        "启用：{} · 已连接：{} · 只读：{}",
        yes_no(server.enabled),
        yes_no(server.connected),
        yes_no(server.read_only)
    )));
    lines.push(Line::from(format!(
        "工具 {} · 资源 {} · Prompt {}",
        server.tool_count, server.resource_count, server.prompt_count
    )));
    lines.push(Line::from(""));
    push_catalog(&mut lines, "工具", &server.tools, width);
    push_catalog(&mut lines, "资源", &server.resources, width);
    push_catalog(&mut lines, "Prompt", &server.prompts, width);
    if let Some(error) = server.error.as_ref() {
        lines.push(Line::from(""));
        lines.push(Line::from("错误："));
        lines.extend(wrap_text(error, width).into_iter().map(Line::from));
    }
    if let Some(diagnostic) = server.diagnostic.as_ref() {
        lines.push(Line::from(""));
        lines.push(Line::from("诊断："));
        lines.extend(wrap_text(diagnostic, width).into_iter().map(Line::from));
    }
    if lines.last().is_some_and(|line| line.width() == 0) {
        lines.pop();
    }
    lines
}

fn push_catalog(lines: &mut Vec<Line<'static>>, label: &str, items: &[String], width: usize) {
    if items.is_empty() {
        return;
    }
    lines.push(Line::from(format!("{label}（{}）：", items.len())));
    for item in items {
        let text = format!("  · {item}");
        lines.extend(wrap_text(&text, width).into_iter().map(Line::from));
    }
}

fn render_footer(frame: &mut Frame<'_>, rect: Rect, compact: bool, theme: &Theme) {
    let hint = if compact {
        "r 刷新 e 编辑 Esc 关闭"
    } else {
        "↑/↓ 选择 · PgUp/PgDn 详情 · r 刷新 · e 编辑 .blora/mcp.json · Esc 关闭"
    };
    frame.render_widget(
        Paragraph::new(ellipsize(hint, usize::from(rect.width))).style(theme.mute()),
        rect,
    );
}

fn yes_no(value: bool) -> &'static str {
    if value { "是" } else { "否" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn sample_dialog() -> McpDialog {
        let server = McpServerView::from_parts(
            "filesystem".to_owned(),
            "stdio".to_owned(),
            true,
            true,
            true,
            2,
            1,
            1,
            vec!["read_file".to_owned(), "write_file".to_owned()],
            vec!["file:///tmp".to_owned()],
            vec!["summarize".to_owned()],
            None,
            Some("sandboxed".to_owned()),
        );
        let mut dialog = McpDialog::new();
        dialog.finish_refresh(
            vec![server],
            Some(McpMetricsView {
                calls: 7,
                failures: 1,
                rpc_failures: 1,
                transport_failures: 2,
                sse_reconnects: 3,
                ..McpMetricsView::default()
            }),
        );
        dialog
    }

    fn render_lines(area: Rect, dialog: &McpDialog) -> (Vec<String>, HitMap) {
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|frame| {
                hits = render_mcp_dialog(frame, area, dialog, None, &Theme::current(), 0);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let lines = (0..area.height)
            .map(|row| {
                let mut line = String::new();
                let mut skip = 0usize;
                for col in 0..area.width {
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    let symbol = buffer[(col, row)].symbol();
                    skip = symbol.width().saturating_sub(1);
                    line.push_str(symbol);
                }
                line
            })
            .collect();
        (lines, hits)
    }

    #[test]
    fn renders_server_list_details_metrics_and_rows() {
        let dialog = sample_dialog();
        let area = Rect::new(0, 0, 110, 32);
        let (lines, hits) = render_lines(area, &dialog);
        let text = lines.join("\n");
        assert!(text.contains("MCP 管理器"), "{text}");
        assert!(text.contains("filesystem"), "{text}");
        assert!(text.contains("已连接"), "{text}");
        assert!(text.contains("read_file"), "{text}");
        assert!(text.contains("file:///tmp"), "{text}");
        assert!(text.contains("sandboxed"), "{text}");
        assert!(text.contains("调用 7"), "{text}");
        assert_eq!(hits.mcp_rows.len(), 1);
        let (row, index) = hits.mcp_rows[0];
        assert_eq!(index, 0);
        assert!(hits.hit(row.x, row.y).is_some());
    }

    #[test]
    fn error_and_disabled_states_are_distinct_and_do_not_panic_on_missing_json() {
        let disabled = McpServerView::from_daemon_json(&serde_json::json!({
            "name": "off",
            "enabled": false,
            "connected": false
        }));
        assert_eq!(disabled.state, McpServerState::Disabled);

        let missing = McpServerView::from_daemon_json(&serde_json::json!({}));
        assert_eq!(missing.name, "unnamed");
        assert_eq!(missing.state, McpServerState::Disconnected);

        let errored = McpServerView::from_daemon_json(&serde_json::json!({
            "name": "broken",
            "error": "connection refused"
        }));
        assert_eq!(errored.state, McpServerState::Error);
        assert_eq!(errored.error.as_deref(), Some("connection refused"));
    }

    #[test]
    fn selection_navigation_clamps_and_scrolls_detail() {
        let mut dialog = sample_dialog();
        dialog
            .servers
            .push(McpServerView::from_daemon_json(&serde_json::json!({
                "name": "second"
            })));
        dialog.move_selection(true);
        assert_eq!(dialog.selected, 1);
        dialog.move_selection(true);
        assert_eq!(dialog.selected, 1);
        dialog.first();
        assert_eq!(dialog.selected, 0);
        dialog.last();
        assert_eq!(dialog.selected, 1);
        dialog.scroll_detail(true, 4);
        assert_eq!(dialog.detail_scroll, 4);
        dialog.scroll_detail(false, 10);
        assert_eq!(dialog.detail_scroll, 0);
    }

    #[test]
    fn empty_and_small_terminals_keep_title_summary_and_hint() {
        let dialog = McpDialog::new();
        let (lines, _) = render_lines(Rect::new(0, 0, 30, 8), &dialog);
        let text = lines.join("\n");
        assert!(text.contains("MCP 管理器"), "{text}");
        assert!(
            text.contains("正在刷新") || text.contains("未配置"),
            "{text}"
        );
        assert!(text.contains("Esc 关闭"), "{text}");

        let mut populated = sample_dialog();
        populated.minimized = true;
        let (lines, _) = render_lines(Rect::new(0, 0, 30, 8), &populated);
        let text = lines.join("\n");
        assert!(text.contains("MCP 管理器"), "{text}");
    }

    #[test]
    fn parsing_metrics_accepts_direct_and_nested_payloads() {
        let direct = McpMetricsView::from_daemon_json(&serde_json::json!({
            "calls": 3,
            "failures": 2,
            "sse_reconnects": 1
        }));
        assert_eq!(
            (direct.calls, direct.failures, direct.sse_reconnects),
            (3, 2, 1)
        );
        let nested = McpMetricsView::from_daemon_json(&serde_json::json!({
            "mcp": {"calls": 9, "transport_failures": 4}
        }));
        assert_eq!(nested.calls, 9);
        assert_eq!(nested.transport_failures, 4);
    }
}

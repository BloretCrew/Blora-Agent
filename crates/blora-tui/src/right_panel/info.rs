pub(super) struct UsageMetrics {
    pub(super) input_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) cached_tokens: u64,
    pub(super) total_tokens: u64,
    pub(super) cache_percent: Option<u64>,
    pub(super) context_percent: Option<u64>,
}

pub(super) fn draw_tabs(
    frame: &mut ratatui::Frame<'_>,
    row: ratatui::layout::Rect,
    body_width: u16,
    active: super::Tab,
    pointer: Option<(u16, u16)>,
    theme: &crate::theme::Theme,
) -> Vec<(ratatui::layout::Rect, super::Action)> {
    let tabs = [
        (
            super::Tab::Files,
            "▤",
            crate::i18n::tr("right.files", "文件"),
        ),
        (
            super::Tab::Terminal,
            ">_",
            crate::i18n::tr("right.terminal", "终端"),
        ),
        (
            super::Tab::Chat,
            "◉",
            crate::i18n::tr("right.session_title", "侧聊"),
        ),
    ];
    let mut hits = Vec::with_capacity(tabs.len() * 2);
    for (index, (tab, icon, label)) in tabs.iter().enumerate() {
        let left = row.x + row.width * index as u16 / tabs.len() as u16;
        let right = row.x + row.width * (index as u16 + 1) / tabs.len() as u16;
        let rect = ratatui::layout::Rect::new(left, row.y, right.saturating_sub(left), 1);
        if rect.width == 0 {
            continue;
        }
        let selected = active == *tab;
        let style = if super::layout::hovered(rect, pointer) || selected {
            theme
                .fg(theme.rose)
                .bg(theme.bg_select)
                .add_modifier(ratatui::style::Modifier::BOLD)
        } else {
            theme.fg(theme.text_dim)
        };
        let selected_mark = if selected { "›" } else { " " };
        let text = format!("{selected_mark}{icon} {label}");
        frame.render_widget(
            ratatui::widgets::Paragraph::new(super::layout::clip(&text, rect.width as usize))
                .alignment(ratatui::layout::Alignment::Center)
                .style(style),
            rect,
        );
        hits.push((rect, super::Action::Tab(*tab)));
    }
    if body_width < 28 {
        let tight_row = ratatui::layout::Rect::new(row.x, row.y.saturating_sub(1), body_width, 1);
        for (index, (tab, icon, _label)) in tabs.iter().enumerate() {
            let left = tight_row.x + tight_row.width * index as u16 / tabs.len() as u16;
            let right = tight_row.x + tight_row.width * (index as u16 + 1) / tabs.len() as u16;
            let rect = ratatui::layout::Rect::new(left, tight_row.y, right.saturating_sub(left), 1);
            let label = match tab {
                super::Tab::Files => crate::i18n::tr("right.files", "文件"),
                super::Tab::Terminal => crate::i18n::tr("right.terminal", "终端"),
                _ => crate::i18n::tr("right.session_title", "侧聊"),
            };
            let icon_text = format!("{icon} {label}");
            frame.render_widget(
                ratatui::widgets::Paragraph::new(super::layout::clip(
                    &icon_text,
                    rect.width as usize,
                ))
                .alignment(ratatui::layout::Alignment::Center)
                .style(theme.fg(theme.text_dim)),
                rect,
            );
            hits.push((rect, super::Action::Tab(*tab)));
        }
    }
    hits.reverse();
    hits
}

pub(super) struct FieldSection {
    pub(super) title: String,
    pub(super) fields: Vec<(String, String)>,
}

pub(super) struct Lines {
    pub(super) lines: Vec<ratatui::text::Line<'static>>,
    pub(super) id_rows: (usize, usize),
    pub(super) gauge_rows: Vec<(usize, u64)>,
}

pub(super) struct RenderResult {
    pub(super) hits: Vec<(ratatui::layout::Rect, super::Action)>,
}

pub(super) fn render(
    frame: &mut ratatui::Frame<'_>,
    body: ratatui::layout::Rect,
    model: &crate::view::FrameModel<'_>,
    state: &State,
    active: super::Tab,
    theme: &crate::theme::Theme,
) -> RenderResult {
    let expanded_id = state.id_is_expanded();
    let show_bars = crate::settings::info_panel_bars();
    let line_count =
        state.cached_content(model, expanded_id, body.width as usize, theme, show_bars);
    let action_height = body.height.min(1);
    let content_area = ratatui::layout::Rect::new(
        body.x,
        body.y,
        body.width,
        body.height.saturating_sub(action_height),
    );
    let offset = state.set_content_height(line_count, content_area.height as usize);
    let visible_end = offset
        .saturating_add(content_area.height as usize)
        .min(line_count);
    state.render_visible_lines(frame, content_area, offset, visible_end);
    let mut hits = Vec::with_capacity(visible_end.saturating_sub(offset) + 8);
    for logical in (offset..visible_end).rev() {
        hits.push((
            ratatui::layout::Rect::new(
                content_area.x,
                content_area.y + (logical - offset) as u16,
                content_area.width,
                1,
            ),
            super::Action::Focus,
        ));
    }
    if show_bars {
        state.render_visible_gauges(frame, content_area, offset, theme);
    }
    let (id_start, id_end) = state.id_rows();
    for row in (id_start..id_end).rev() {
        if row >= offset && row - offset < content_area.height as usize {
            hits.push((
                ratatui::layout::Rect::new(
                    content_area.x,
                    content_area.y + (row - offset) as u16,
                    content_area.width,
                    1,
                ),
                super::Action::ExpandId,
            ));
        }
    }
    if action_height > 0 {
        let row = ratatui::layout::Rect::new(body.x, content_area.bottom(), body.width, 1);
        let mut tab_hits = draw_tabs(frame, row, body.width, active, model.pointer, theme);
        tab_hits.extend(hits);
        hits = tab_hits;
    }
    RenderResult { hits }
}

pub(super) fn build(
    model: &crate::view::FrameModel<'_>,
    expanded_id: bool,
    width: usize,
    theme: &crate::theme::Theme,
) -> Lines {
    build_with_bars(
        model,
        expanded_id,
        width,
        theme,
        crate::settings::info_panel_bars(),
    )
}

fn build_with_bars(
    model: &crate::view::FrameModel<'_>,
    expanded_id: bool,
    width: usize,
    theme: &crate::theme::Theme,
    show_bars: bool,
) -> Lines {
    let unknown = crate::i18n::tr("right.unknown", "未知");
    let session = model.sessions.get(model.index);
    let projection = model.projection;
    let harness = projection
        .map(|projection| projection.harness)
        .unwrap_or_default();
    let external = harness != blora_types::HarnessKind::Blora;
    let title = projection
        .and_then(|projection| projection.session.as_ref())
        .and_then(|session| session.title.as_deref())
        .or_else(|| session.and_then(|session| session.title.as_deref()))
        .map(str::trim)
        .filter(|title| !title.is_empty() && *title != "tui")
        .map(str::to_owned)
        .unwrap_or_else(|| crate::i18n::tr("session.untitled", "未命名会话"));
    let id = session
        .map(|session| session.id.to_string())
        .unwrap_or_else(|| unknown.clone());
    let shown_id = if expanded_id {
        id
    } else {
        format!("{}… [↔]", super::layout::clip(&id, 8))
    };
    let provider = if external {
        crate::i18n::tr("right.external_provider", "由外部内核管理")
    } else if !model.provider.is_empty() {
        model.provider.to_owned()
    } else {
        projection
            .and_then(|projection| projection.provider.clone())
            .unwrap_or_else(|| unknown.clone())
    };
    let raw_model = if external {
        projection.and_then(|projection| projection.external_model.clone())
    } else if !model.model.is_empty() {
        Some(model.model.to_owned())
    } else {
        projection.and_then(|projection| projection.model.clone())
    };
    let model_name = raw_model
        .as_deref()
        .map(|raw| {
            if external {
                raw.to_owned()
            } else {
                crate::view::display_model_name(raw, &provider)
            }
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| unknown.clone());
    let context_window =
        blora_context::context_window_for(blora_catalog::context_limit(&model_name)).max(1);
    let usage = UsageMetrics::new(
        projection
            .map(|projection| projection.input_tokens)
            .unwrap_or(0),
        projection
            .map(|projection| projection.output_tokens)
            .unwrap_or(0),
        projection
            .map(|projection| projection.cached_tokens)
            .unwrap_or(0),
        context_window,
        projection.is_some(),
    );
    let cache = usage.cache_percent;
    let context = usage
        .context_percent
        .map(|percent| {
            format!(
                "{percent}% · {}",
                crate::i18n::tr("right.estimated", "估算")
            )
        })
        .unwrap_or_else(|| unknown.clone());
    let run_count = projection
        .map(|projection| projection.runs.len().to_string())
        .unwrap_or_else(|| unknown.clone());
    let sections = vec![
        FieldSection {
            title: crate::i18n::tr("right.section_session", "会话"),
            fields: vec![
                (crate::i18n::tr("right.title", "会话"), title),
                ("ID".into(), shown_id),
                (
                    crate::i18n::tr("right.project", "项目"),
                    model.workspace.display().to_string(),
                ),
                (
                    crate::i18n::tr("right.state", "状态"),
                    format!(
                        "{} {}",
                        if model.running { "●" } else { "○" },
                        if model.running {
                            crate::i18n::tr("right.running", "运行中…")
                        } else {
                            crate::i18n::tr("right.idle", "空闲")
                        }
                    ),
                ),
            ],
        },
        FieldSection {
            title: crate::i18n::tr("right.section_config", "运行配置"),
            fields: vec![
                (
                    crate::i18n::tr("right.kernel", "内核"),
                    if external || provider == unknown {
                        harness.display_name().to_owned()
                    } else {
                        format!("{} · {provider}", harness.display_name())
                    },
                ),
                (crate::i18n::tr("right.model", "模型"), model_name),
                (
                    crate::i18n::tr("right.permission", "权限"),
                    if external {
                        crate::i18n::tr(
                            "right.external_permission",
                            "由外部内核执行；主窗口控制授权",
                        )
                    } else {
                        crate::i18n::permission_name(model.permission_mode)
                    },
                ),
            ],
        },
        FieldSection {
            title: crate::i18n::tr("right.section_usage", "累计用量"),
            fields: vec![
                (
                    crate::i18n::tr("right.input_tokens", "累计输入 Token"),
                    super::format::format_tokens(usage.input_tokens),
                ),
                (
                    crate::i18n::tr("right.output_tokens", "累计输出 Token"),
                    super::format::format_tokens(usage.output_tokens),
                ),
                (
                    crate::i18n::tr("right.cache", "缓存命中"),
                    cache
                        .map(|percent| {
                            format!(
                                "{} Token · {percent}%",
                                super::format::format_tokens(usage.cached_tokens)
                            )
                        })
                        .unwrap_or_else(|| {
                            format!(
                                "{} Token · {}",
                                super::format::format_tokens(usage.cached_tokens),
                                unknown
                            )
                        }),
                ),
                (crate::i18n::tr("right.context", "上下文估算"), context),
                (
                    crate::i18n::tr("right.context_window", "上下文窗口"),
                    super::format::format_tokens(context_window),
                ),
            ],
        },
        FieldSection {
            title: crate::i18n::tr("right.section_runtime", "运行状态"),
            fields: vec![
                (crate::i18n::tr("right.runs", "运行次数"), run_count),
                (
                    crate::i18n::tr("right.total_tokens", "累计 Token"),
                    super::format::format_tokens(usage.total_tokens),
                ),
                (crate::i18n::tr("right.steps", "工具步骤"), "—".into()),
                (crate::i18n::tr("right.speed", "生成速度"), unknown),
            ],
        },
    ];
    build_lines_with_bars(sections, width, &usage, theme, show_bars)
}

pub(super) fn build_lines(
    sections: Vec<FieldSection>,
    width: usize,
    usage: &UsageMetrics,
    theme: &crate::theme::Theme,
) -> Lines {
    build_lines_with_bars(
        sections,
        width,
        usage,
        theme,
        crate::settings::info_panel_bars(),
    )
}

fn build_lines_with_bars(
    sections: Vec<FieldSection>,
    width: usize,
    usage: &UsageMetrics,
    theme: &crate::theme::Theme,
    show_bars: bool,
) -> Lines {
    let context_percent = usage.context_percent;
    let cache_percent = usage.cache_percent;
    let mut lines = Vec::new();
    let mut id_rows = (0, 0);
    let mut gauge_rows = Vec::new();
    for (section_index, section) in sections.into_iter().enumerate() {
        if section_index > 0 {
            lines.push(ratatui::text::Line::styled(
                "─".repeat(width),
                theme.fg(theme.hairline),
            ));
        }
        lines.push(ratatui::text::Line::styled(
            super::layout::clip(&section.title, width),
            theme
                .fg(theme.rose)
                .add_modifier(ratatui::style::Modifier::BOLD),
        ));
        for (label, value) in section.fields {
            let begin = lines.len();
            let bar_value = if label == crate::i18n::tr("right.context", "上下文估算") {
                context_percent.map(|percent| (percent, usage.total_tokens))
            } else if label == crate::i18n::tr("right.cache", "缓存命中") {
                cache_percent.map(|percent| (percent, usage.cached_tokens))
            } else {
                None
            };
            if let Some((percent, amount)) = bar_value {
                if show_bars {
                    let caption = format!(
                        "{label} · {percent}% · {} Token",
                        super::format::format_tokens(amount)
                    );
                    lines.push(ratatui::text::Line::styled(
                        super::layout::clip(&caption, width),
                        theme.fg(theme.text_dim),
                    ));
                    gauge_rows.push((lines.len(), percent));
                    lines.push(ratatui::text::Line::styled(
                        " ".repeat(width),
                        theme.fg(theme.sage),
                    ));
                } else {
                    let text = format!(
                        "{percent}% · {} Token",
                        super::format::format_tokens(amount)
                    );
                    let content = format!("{label} · {text}");
                    let (wrapped, _) =
                        super::chat::draft_lines(&content, content.len(), width.max(1));
                    for (line_idx, line) in wrapped.into_iter().enumerate() {
                        let clipped = super::layout::clip(&line, width);
                        if line_idx == 0 {
                            if let Some((head, tail)) = clipped.split_once(" · ") {
                                lines.push(ratatui::text::Line::from(vec![
                                    ratatui::text::Span::styled(
                                        format!("{head} · "),
                                        theme.fg(theme.text_dim),
                                    ),
                                    ratatui::text::Span::styled(
                                        tail.to_owned(),
                                        theme.fg(theme.text),
                                    ),
                                ]));
                                continue;
                            }
                        }
                        lines.push(ratatui::text::Line::styled(clipped, theme.fg(theme.text)));
                    }
                }
            } else {
                let content = format!("{label} · {value}");
                let (wrapped, _) = super::chat::draft_lines(&content, content.len(), width.max(1));
                for (line_idx, line) in wrapped.into_iter().enumerate() {
                    let clipped = super::layout::clip(&line, width);
                    if line_idx == 0 {
                        if let Some((head, tail)) = clipped.split_once(" · ") {
                            lines.push(ratatui::text::Line::from(vec![
                                ratatui::text::Span::styled(
                                    format!("{head} · "),
                                    theme.fg(theme.text_dim),
                                ),
                                ratatui::text::Span::styled(tail.to_owned(), theme.fg(theme.text)),
                            ]));
                            continue;
                        }
                    }
                    lines.push(ratatui::text::Line::styled(clipped, theme.fg(theme.text)));
                }
            }
            if label == "ID" {
                id_rows = (begin, lines.len());
            }
        }
    }
    Lines {
        lines,
        id_rows,
        gauge_rows,
    }
}

struct InfoCache {
    session_id: Option<String>,
    title: String,
    workspace: String,
    provider_override: String,
    provider: Option<String>,
    model_override: String,
    model: Option<String>,
    external_model: Option<String>,
    harness: blora_types::HarnessKind,
    projection_sequence: Option<u64>,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    run_count: usize,
    has_projection: bool,
    running: bool,
    permission_mode: blora_policy::PermissionMode,
    expanded_id: bool,
    width: usize,
    theme: crate::theme::Theme,
    show_bars: bool,
    content: Lines,
}

#[derive(Default)]
pub(super) struct State {
    scroll: std::cell::Cell<usize>,
    max_scroll: std::cell::Cell<usize>,
    expanded_id: std::cell::Cell<bool>,
    cache: std::cell::RefCell<Option<InfoCache>>,
}

impl State {
    pub(super) fn scroll_by(&self, delta: isize) {
        self.scroll.set(
            self.scroll
                .get()
                .saturating_add_signed(delta)
                .min(self.max_scroll.get()),
        );
    }

    pub(super) fn set_content_height(&self, line_count: usize, viewport_height: usize) -> usize {
        let max = line_count.saturating_sub(viewport_height);
        self.max_scroll.set(max);
        let offset = self.scroll.get().min(max);
        self.scroll.set(offset);
        offset
    }

    pub(super) fn scroll(&self) -> usize {
        self.scroll.get()
    }

    pub(super) fn toggle_id(&self) {
        self.expanded_id.set(!self.expanded_id.get());
    }

    pub(super) fn id_is_expanded(&self) -> bool {
        self.expanded_id.get()
    }

    fn cached_content(
        &self,
        model: &crate::view::FrameModel<'_>,
        expanded_id: bool,
        width: usize,
        theme: &crate::theme::Theme,
        show_bars: bool,
    ) -> usize {
        let session = model.sessions.get(model.index);
        let projection = model.projection;
        let harness = projection
            .map(|projection| projection.harness)
            .unwrap_or_default();
        let external = harness != blora_types::HarnessKind::Blora;
        let title = projection
            .and_then(|projection| projection.session.as_ref())
            .and_then(|session| session.title.as_deref())
            .or_else(|| session.and_then(|session| session.title.as_deref()))
            .map(str::trim)
            .filter(|title| !title.is_empty() && *title != "tui")
            .unwrap_or("");
        let session_id = session.map(|session| session.id.as_str());
        let workspace = model.workspace.to_string_lossy();
        let provider = if external {
            None
        } else if !model.provider.is_empty() {
            Some(model.provider)
        } else {
            projection.and_then(|projection| projection.provider.as_deref())
        };
        let raw_model = if external {
            projection.and_then(|projection| projection.external_model.as_deref())
        } else if !model.model.is_empty() {
            Some(model.model)
        } else {
            projection.and_then(|projection| projection.model.as_deref())
        };
        let display_name = raw_model.map(|raw| {
            if external {
                raw.to_owned()
            } else {
                crate::view::display_model_name(raw, provider.unwrap_or_default())
            }
        });
        let model_name = display_name.as_deref();
        let projection_sequence = projection.map(|projection| projection.last_sequence);
        let input_tokens = projection.map_or(0, |projection| projection.input_tokens);
        let output_tokens = projection.map_or(0, |projection| projection.output_tokens);
        let cached_tokens = projection.map_or(0, |projection| projection.cached_tokens);
        let run_count = projection.map_or(0, |projection| projection.runs.len());
        let has_projection = projection.is_some();

        let mut cache = self.cache.borrow_mut();
        let hit = cache.as_ref().is_some_and(|cached| {
            cached.session_id.as_deref() == session_id
                && cached.title == title
                && cached.workspace == workspace
                && cached.provider_override == model.provider
                && cached.provider.as_deref() == provider
                && cached.model_override == model.model
                && cached.model.as_deref() == model_name
                && cached.external_model.as_deref()
                    == projection.and_then(|projection| projection.external_model.as_deref())
                && cached.harness == harness
                && cached.projection_sequence == projection_sequence
                && cached.input_tokens == input_tokens
                && cached.output_tokens == output_tokens
                && cached.cached_tokens == cached_tokens
                && cached.run_count == run_count
                && cached.has_projection == has_projection
                && cached.running == model.running
                && cached.permission_mode == model.permission_mode
                && cached.expanded_id == expanded_id
                && cached.width == width
                && cached.theme == *theme
                && cached.show_bars == show_bars
        });
        if hit {
            return cache.as_ref().expect("cache hit").content.lines.len();
        }

        let content = build_with_bars(model, expanded_id, width, theme, show_bars);
        *cache = Some(InfoCache {
            session_id: session_id.map(str::to_owned),
            title: title.to_owned(),
            workspace: workspace.into_owned(),
            provider_override: model.provider.to_owned(),
            provider: provider.map(str::to_owned),
            model_override: model.model.to_owned(),
            model: model_name.map(str::to_owned),
            external_model: projection
                .and_then(|projection| projection.external_model.as_deref())
                .map(str::to_owned),
            harness,
            projection_sequence,
            input_tokens,
            output_tokens,
            cached_tokens,
            run_count,
            has_projection,
            running: model.running,
            permission_mode: model.permission_mode,
            expanded_id,
            width,
            theme: *theme,
            show_bars,
            content,
        });
        cache.as_ref().expect("cache populated").content.lines.len()
    }

    fn render_visible_lines(
        &self,
        frame: &mut ratatui::Frame<'_>,
        area: ratatui::layout::Rect,
        offset: usize,
        visible_end: usize,
    ) {
        let cache = self.cache.borrow();
        let Some(cached) = cache.as_ref() else {
            return;
        };
        struct LineSlice<'a> {
            lines: &'a [ratatui::text::Line<'static>],
        }
        impl ratatui::widgets::Widget for LineSlice<'_> {
            fn render(self, area: ratatui::layout::Rect, buffer: &mut ratatui::buffer::Buffer) {
                for (row, line) in self.lines.iter().enumerate() {
                    if row >= area.height as usize {
                        break;
                    }
                    let row_area =
                        ratatui::layout::Rect::new(area.x, area.y + row as u16, area.width, 1);
                    ratatui::widgets::Paragraph::new(line.clone()).render(row_area, buffer);
                }
            }
        }
        frame.render_widget(
            LineSlice {
                lines: &cached.content.lines[offset..visible_end],
            },
            area,
        );
    }

    fn render_visible_gauges(
        &self,
        frame: &mut ratatui::Frame<'_>,
        area: ratatui::layout::Rect,
        offset: usize,
        theme: &crate::theme::Theme,
    ) {
        let cache = self.cache.borrow();
        let Some(cached) = cache.as_ref() else {
            return;
        };
        for &(logical, percent) in &cached.content.gauge_rows {
            if logical >= offset && logical - offset < area.height as usize {
                frame.render_widget(
                    ratatui::widgets::Gauge::default()
                        .ratio(percent as f64 / 100.0)
                        .gauge_style(theme.fg(theme.sage).bg(theme.hairline))
                        .style(theme.base()),
                    ratatui::layout::Rect::new(
                        area.x,
                        area.y + (logical - offset) as u16,
                        area.width,
                        1,
                    ),
                );
            }
        }
    }

    fn id_rows(&self) -> (usize, usize) {
        self.cache
            .borrow()
            .as_ref()
            .map_or((0, 0), |cached| cached.content.id_rows)
    }
}

impl UsageMetrics {
    pub(super) fn new(
        input_tokens: u64,
        output_tokens: u64,
        cached_tokens: u64,
        context_window: u64,
        has_projection: bool,
    ) -> Self {
        let total_tokens = input_tokens.saturating_add(output_tokens);
        let cache_percent = (input_tokens > 0 && cached_tokens <= input_tokens)
            .then(|| (cached_tokens.saturating_mul(100) / input_tokens).min(100));
        let context_percent = has_projection.then(|| {
            total_tokens
                .saturating_mul(100)
                .checked_div(context_window.max(1))
                .unwrap_or(0)
                .min(100)
        });
        Self {
            input_tokens,
            output_tokens,
            cached_tokens,
            total_tokens,
            cache_percent,
            context_percent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FieldSection, UsageMetrics, build, build_lines};
    use crate::theme::Theme;
    use crate::view::{FrameModel, MobileDrawer, SidebarState};
    use std::path::Path;

    #[test]
    fn usage_metrics_preserve_bounds_and_missing_projection() {
        let metrics = UsageMetrics::new(80, 40, 20, 100, true);
        assert_eq!(metrics.total_tokens, 120);
        assert_eq!(metrics.cache_percent, Some(25));
        assert_eq!(metrics.context_percent, Some(100));

        let missing = UsageMetrics::new(0, 0, 0, 0, false);
        assert_eq!(missing.cache_percent, None);
        assert_eq!(missing.context_percent, None);
    }

    #[test]
    fn usage_metrics_avoid_overflow() {
        let metrics = UsageMetrics::new(u64::MAX, 1, 0, 1, true);
        assert_eq!(metrics.total_tokens, u64::MAX);
        assert_eq!(metrics.context_percent, Some(100));
    }

    #[test]
    fn state_clamps_scroll_and_toggles_id() {
        let state = super::State::default();
        state.set_content_height(20, 5);
        state.scroll_by(30);
        assert_eq!(state.scroll(), 15);
        assert_eq!(state.set_content_height(8, 5), 3);
        state.scroll_by(-20);
        assert_eq!(state.scroll(), 0);
        assert!(!state.id_is_expanded());
        state.toggle_id();
        assert!(state.id_is_expanded());
    }

    #[test]
    fn line_builder_reports_gauge_and_wrapped_id_rows() {
        let usage = UsageMetrics::new(40, 10, 20, 100, true);
        let theme = Theme::current();
        let built = build_lines(
            vec![FieldSection {
                title: "Session".to_owned(),
                fields: vec![
                    ("ID".to_owned(), "session-identifier-that-wraps".to_owned()),
                    ("上下文估算".to_owned(), "50% · 估算".to_owned()),
                ],
            }],
            8,
            &usage,
            &theme,
        );
        assert!(built.id_rows.1 > built.id_rows.0);
        assert_eq!(built.gauge_rows.len(), 1);
        assert_eq!(built.gauge_rows[0].1, 50);
        assert!(built.lines.iter().all(|line| line.width() <= 8));
    }

    #[test]
    fn pane_builder_uses_frame_model_values_and_safe_unknown_fallbacks() {
        let sidebar = SidebarState::default();
        let sessions = Vec::new();
        let model = FrameModel {
            suppress_cursor: false,
            dialog_stack: &[],
            workspace: Path::new("/workspace/project"),
            sessions: &sessions,
            index: 0,
            sidebar: &sidebar,
            right_panel: None,
            mobile_drawer: MobileDrawer::None,
            drawer_progress: 0.0,
            projection: None,
            pending: &[],
            input: "",
            status: "",
            notice: None,
            paste_preview: None,
            image_attachments: &[],
            image_zoom: None,
            passport_dialog: None,
            provider_dialog: None,
            add_provider_dialog: None,
            theme_dialog: None,
            connect_dialog: None,
            context_dialog: None,
            harness_dialog: None,
            mcp_dialog: None,
            permission_dialog: None,
            settings_dialog: None,
            tool_dialog: None,
            tool_detail_dialog: None,
            slash_hits: &[],
            slash_selected: 0,
            mentions: None,
            search: None,
            hide_tools: false,
            message_roles: false,
            scroll: 0,
            permission_mode: blora_policy::PermissionMode::Ask,
            model: "",
            provider: "",
            mode_menu: None,
            project_picker: None,
            folder_picker: None,
            question_dialog: None,
            session_picker: None,
            git_dialog: None,
            git_status: None,
            user_label: "",
            running: false,
            tick: 0,
            pointer: None,
            reduce_motion: false,
            text_selection: None,
        };
        let content = build(&model, false, 40, &Theme::current());
        let rendered = content
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("project"));
        assert!(rendered.contains("未命名会话"));
        assert!(rendered.contains("未知"));
    }
}

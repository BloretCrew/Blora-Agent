// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Graphical settings page renderer: grouped sections, visual controls, and
//! a scrollable viewport shared by every non-custom settings page.

use super::*;
use crate::github_settings;
use crate::network_settings;
use crate::settings::{self, SettingsPageMeta};
use crate::theme::Scheme;
use crate::web_settings;
use blora_policy::PermissionMode;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusTone {
    Good,
    Warn,
    Bad,
    Mute,
}

impl StatusTone {
    fn style(self, theme: &Theme) -> Style {
        match self {
            Self::Good => theme.fg(theme.sage).add_modifier(Modifier::BOLD),
            Self::Warn => theme.fg(theme.amber).add_modifier(Modifier::BOLD),
            Self::Bad => theme.fg(theme.rose).add_modifier(Modifier::BOLD),
            Self::Mute => theme.dim(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Control {
    Toggle {
        on: bool,
    },
    Segmented {
        options: Vec<String>,
        selected: Option<usize>,
    },
    Cycle {
        swatches: Vec<Color>,
    },
    Status {
        tone: StatusTone,
    },
    Metric,
    Reset,
    Action {
        label: String,
        danger: bool,
        armed: bool,
    },
    Info,
    Picker,
}

#[derive(Clone, Debug)]
pub(crate) struct RowModel {
    pub(crate) index: usize,
    pub(crate) label: String,
    pub(crate) value: String,
    pub(crate) control: Control,
}

impl RowModel {
    pub(crate) fn new(
        index: usize,
        label: impl Into<String>,
        value: impl Into<String>,
        control: Control,
    ) -> Self {
        Self {
            index,
            label: label.into(),
            value: value.into(),
            control,
        }
    }
}

pub(crate) enum Item {
    Section(&'static str),
    Row(RowModel),
    Note(String),
}

struct PageContent {
    hero: Option<String>,
    items: Vec<Item>,
}

impl PageContent {
    fn new(hero: Option<String>, items: Vec<Item>) -> Self {
        Self { hero, items }
    }
}

fn contrast_fg_on_accent(theme: &Theme) -> Color {
    fn luminance(color: Color) -> f64 {
        let Color::Rgb(r, g, b) = color else {
            return 0.0;
        };
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    }
    fn ratio(a: f64, b: f64) -> f64 {
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    let accent = luminance(theme.accent);
    let mut best = (Color::Rgb(255, 255, 255), ratio(accent, 1.0));
    for candidate in [theme.text, theme.bg] {
        let value = ratio(accent, luminance(candidate));
        if value > best.1 {
            best = (candidate, value);
        }
    }
    best.0
}

fn accent_fill(theme: &Theme, bold: bool) -> Style {
    let mut style = Style::default()
        .fg(contrast_fg_on_accent(theme))
        .bg(theme.accent);
    if bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    style
}

fn bool_label(enabled: bool) -> &'static str {
    if enabled { "开启" } else { "关闭" }
}

fn scheme_label(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Auto => "自动",
        Scheme::Light => "浅色",
        Scheme::Dark => "深色",
        Scheme::Plain => "纯色",
    }
}

fn scheme_index(scheme: Scheme) -> usize {
    match scheme {
        Scheme::Auto => 0,
        Scheme::Light => 1,
        Scheme::Dark => 2,
        Scheme::Plain => 3,
    }
}

const SCHEME_LABELS: [&str; 4] = ["自动", "浅色", "深色", "纯色"];
const WEB_PERMISSION_LABELS: [&str; 4] = ["继承策略", "禁止", "启用 · 先询问", "启用 · 免询问"];
const WEB_BACKEND_LABELS: [&str; 8] = [
    "自动选择",
    "托管搜索",
    "SearXNG",
    "Tavily",
    "Exa",
    "Brave",
    "Anthropic",
    "Responses",
];
const NETWORK_SCOPE_LABELS: [&str; 2] = ["仅本机 (127.0.0.1)", "局域网 (所有网卡)"];
const NETWORK_AUTH_LABELS: [&str; 2] = ["开启（必需）", "关闭（仅回环）"];
const NEW_SESSION_MODE_LABELS: [&str; 6] =
    ["跟随默认", "Code", "Work", "Agent", "Imagine", "Group"];
const NEW_SESSION_MODE_IDS: [&str; 6] = ["", "code", "work", "agent", "imagine", "group"];
const NEW_SESSION_PERMISSION_LABELS: [&str; 6] = [
    "跟随默认",
    "自动模式",
    "允许编辑",
    "默认确认",
    "计划（只读）",
    "全自动",
];
const NEW_SESSION_PERMISSION_IDS: [&str; 6] = [
    "",
    "auto",
    "acceptEdits",
    "default",
    "plan",
    "bypassPermissions",
];

fn segmented_from_value(options: &[&str], value: &str) -> Control {
    let options: Vec<String> = options.iter().map(|option| (*option).to_owned()).collect();
    let selected = options.iter().position(|option| option == value);
    if selected.is_some() {
        Control::Segmented { options, selected }
    } else {
        Control::Cycle {
            swatches: Vec::new(),
        }
    }
}

fn build_page(model: &FrameModel<'_>, dialog: &SettingsDialog) -> PageContent {
    match dialog.page {
        0 => general_page(model),
        1 => appearance_page(model),
        2 => model_page(model, dialog),
        settings::SETTINGS_DAEMON_PAGE => daemon_page(model, dialog),
        web_settings::PAGE => web_page(model, dialog),
        network_settings::PAGE => network_page(model, dialog),
        crate::update_settings::PAGE => update_page(model, dialog),
        crate::github_settings::PAGE => github_page(model, dialog),
        settings::NEW_SESSION_PAGE => new_session_page(dialog),
        _ => PageContent::new(None, Vec::new()),
    }
}

fn github_page(model: &FrameModel<'_>, dialog: &SettingsDialog) -> PageContent {
    let mut items = vec![Item::Section("GitHub Actions 工作流")];
    for (row, (label, value)) in dialog.github_rows(model.tick).into_iter().enumerate() {
        use github_settings::{
            BASE_URL, MENTIONS, MODE, MODEL, PERMISSION, PREVIEW, PROVIDER, RELOAD, WRITE,
        };
        let control = match row {
            MODE | PERMISSION => Control::Cycle {
                swatches: Vec::new(),
            },
            PREVIEW => Control::Action {
                label: "生成预览".to_owned(),
                danger: false,
                armed: false,
            },
            WRITE => Control::Action {
                label: "写入工作流".to_owned(),
                danger: false,
                armed: dialog.github_editor.overwrite_armed,
            },
            BASE_URL | PROVIDER | MODEL | MENTIONS => Control::Action {
                label: "编辑".to_owned(),
                danger: false,
                armed: false,
            },
            RELOAD => Control::Action {
                label: "重新读取".to_owned(),
                danger: false,
                armed: false,
            },
            _ => Control::Info,
        };
        items.push(Item::Row(RowModel::new(row, label, value, control)));
    }
    PageContent::new(None, items)
}

fn update_page(model: &FrameModel<'_>, dialog: &SettingsDialog) -> PageContent {
    let state = &dialog.update_page;
    let status = state.status.as_ref();
    let busy_label = format!("{} 处理中…", crate::view::spinner(model.tick));
    let loading = if state.busy {
        busy_label.clone()
    } else {
        String::new()
    };

    let mode_text = if state.busy {
        loading.clone()
    } else {
        match status.map(|s| s.config.mode) {
            Some(blora_types::update::UpdateMode::Staged) => "自动更新并在空闲生效",
            Some(blora_types::update::UpdateMode::Notify) => "仅检查并提示",
            Some(blora_types::update::UpdateMode::Off) => "关闭自动更新",
            None => "读取中…",
        }
        .to_owned()
    };
    let channel_text = status
        .map(|s| match s.config.channel {
            blora_types::update::UpdateChannel::Stable => "稳定版（stable）",
            blora_types::update::UpdateChannel::Beta => "测试版（beta）",
        })
        .unwrap_or("—")
        .to_owned();
    let channel_selected = status.map(|s| match s.config.channel {
        blora_types::update::UpdateChannel::Stable => 0,
        blora_types::update::UpdateChannel::Beta => 1,
    });
    let interval_text = status
        .map(|s| format!("每 {} 小时", s.config.check_interval_hours))
        .unwrap_or_else(|| "—".to_owned());

    let summary = if let Some(err) = &state.error {
        Some(format!("错误：{err}"))
    } else if let Some(note) = &state.notice {
        Some(note.clone())
    } else if let Some(s) = status {
        if let Some(staged) = &s.runtime.staged_version {
            Some(format!(
                "当前 {} · 已下载 {staged}，将在空闲时切换",
                s.current_version
            ))
        } else if let Some(av) = &s.runtime.available_version {
            Some(format!("当前 {} · 可用新版本 {av}", s.current_version))
        } else {
            None
        }
    } else {
        None
    };

    let check_value = if state.busy {
        loading.clone()
    } else {
        String::new()
    };
    let apply_value = if state.busy {
        loading.clone()
    } else {
        String::new()
    };
    let rollback_value = if state.busy {
        loading.clone()
    } else {
        String::new()
    };

    let channel_options = vec!["稳定版（stable）".to_owned(), "测试版（beta）".to_owned()];
    let mut items = Vec::new();
    if let Some(summary) = summary {
        items.push(Item::Note(summary));
    }
    items.extend([
        Item::Section("版本与更新"),
        Item::Row(RowModel::new(
            crate::update_settings::ROW_MODE,
            "自动更新策略",
            mode_text,
            Control::Cycle {
                swatches: Vec::new(),
            },
        )),
        Item::Row(RowModel::new(
            crate::update_settings::ROW_CHANNEL,
            "发布频道",
            channel_text,
            Control::Segmented {
                options: channel_options,
                selected: channel_selected,
            },
        )),
        Item::Row(RowModel::new(
            crate::update_settings::ROW_INTERVAL,
            "检查间隔",
            interval_text,
            Control::Cycle {
                swatches: Vec::new(),
            },
        )),
        Item::Section("版本操作"),
        Item::Row(RowModel::new(
            crate::update_settings::ROW_CHECK,
            "检查更新",
            check_value,
            Control::Action {
                label: "检查更新".to_owned(),
                danger: false,
                armed: false,
            },
        )),
        Item::Row(RowModel::new(
            crate::update_settings::ROW_APPLY,
            "立即更新并重启",
            apply_value,
            Control::Action {
                label: "更新并重启".to_owned(),
                danger: false,
                armed: dialog.daemon_confirm == Some(crate::update_settings::ROW_APPLY),
            },
        )),
        Item::Row(RowModel::new(
            crate::update_settings::ROW_ROLLBACK,
            "回滚上一版本",
            rollback_value,
            Control::Action {
                label: "回滚上一版本".to_owned(),
                danger: true,
                armed: dialog.daemon_confirm == Some(crate::update_settings::ROW_ROLLBACK),
            },
        )),
    ]);
    PageContent::new(None, items)
}

fn general_page(model: &FrameModel<'_>) -> PageContent {
    let permission_options: Vec<String> = PermissionMode::ALL
        .iter()
        .map(|mode| i18n::permission_name(*mode))
        .collect();
    let permission_selected = PermissionMode::ALL
        .iter()
        .position(|mode| *mode == model.permission_mode);
    PageContent::new(
        None,
        vec![
            Item::Section("常用"),
            Item::Row(RowModel::new(
                0,
                "权限模式",
                i18n::permission_name(model.permission_mode),
                Control::Segmented {
                    options: permission_options,
                    selected: permission_selected,
                },
            )),
            Item::Row(RowModel::new(
                1,
                "隐藏工具调用",
                bool_label(model.hide_tools),
                Control::Toggle {
                    on: model.hide_tools,
                },
            )),
            Item::Row(RowModel::new(
                2,
                "首次使用引导",
                "",
                Control::Action {
                    label: "打开".to_owned(),
                    danger: false,
                    armed: false,
                },
            )),
        ],
    )
}

fn appearance_page(model: &FrameModel<'_>) -> PageContent {
    let palette = crate::theme::palette();
    let scheme = crate::theme::scheme();
    let scheme_options: Vec<String> = SCHEME_LABELS
        .iter()
        .map(|label| (*label).to_owned())
        .collect();
    let reduce_motion = model.right_panel.is_some_and(|panel| panel.reduce_motion);
    PageContent::new(
        None,
        vec![
            Item::Section("主题"),
            Item::Row(RowModel::new(
                0,
                "主题",
                palette.name_zh(),
                Control::Cycle {
                    swatches: palette.swatches().to_vec(),
                },
            )),
            Item::Row(RowModel::new(
                1,
                "配色模式",
                scheme_label(scheme),
                Control::Segmented {
                    options: scheme_options,
                    selected: Some(scheme_index(scheme)),
                },
            )),
            Item::Section("界面"),
            Item::Row(RowModel::new(
                2,
                "消息角色标记",
                bool_label(model.message_roles),
                Control::Toggle {
                    on: model.message_roles,
                },
            )),
            Item::Row(RowModel::new(
                3,
                "专注模式",
                bool_label(settings::focus_mode()),
                Control::Toggle {
                    on: settings::focus_mode(),
                },
            )),
            Item::Row(RowModel::new(
                4,
                "隐藏空会话",
                bool_label(settings::hide_empty_sessions()),
                Control::Toggle {
                    on: settings::hide_empty_sessions(),
                },
            )),
            Item::Row(RowModel::new(
                5,
                "减少编辑器动画",
                bool_label(reduce_motion),
                Control::Toggle { on: reduce_motion },
            )),
            Item::Row(RowModel::new(
                6,
                "终端图片协议",
                settings::image_protocol_label(),
                Control::Cycle {
                    swatches: Vec::new(),
                },
            )),
            Item::Row(RowModel::new(
                7,
                "终端视频",
                settings::inline_video_label(),
                Control::Cycle {
                    swatches: Vec::new(),
                },
            )),
        ],
    )
}

fn model_page(model: &FrameModel<'_>, dialog: &SettingsDialog) -> PageContent {
    let context_label = match blora_catalog::context_limit(model.model) {
        Some(limit) if limit > 0 => format!("{}K", limit / 1000),
        _ => "自动".to_owned(),
    };
    let provider = if model.provider.is_empty() {
        "默认".to_owned()
    } else {
        pretty_route_id(model.provider)
    };
    let model_name = if model.model.is_empty() {
        "默认".to_owned()
    } else {
        display_model_name(model.model, model.provider)
    };
    let provider_control = if provider == "默认" {
        Control::Info
    } else {
        Control::Reset
    };
    let model_control = if model_name == "默认" {
        Control::Info
    } else {
        Control::Reset
    };
    let mut items = vec![
        Item::Section("当前会话"),
        Item::Row(RowModel::new(0, "供应商", provider, provider_control)),
        Item::Row(RowModel::new(1, "模型", model_name, model_control)),
        Item::Row(RowModel::new(2, "上下文窗口", context_label, Control::Info)),
        Item::Section("功能模型"),
    ];
    for (offset, purpose) in blora_runtime::ModelPurpose::ALL.into_iter().enumerate() {
        let row = settings::MODEL_CURRENT_ROWS + offset;
        let label = if purpose == blora_runtime::ModelPurpose::Suggest {
            format!("{}（待实现）", purpose.label())
        } else {
            purpose.label().to_owned()
        };
        let control = if purpose == blora_runtime::ModelPurpose::Suggest {
            Control::Info
        } else {
            Control::Picker
        };
        items.push(Item::Row(RowModel::new(
            row,
            label,
            dialog.model_routes.route_display(purpose),
            control,
        )));
    }
    let any_configured = !dialog.model_routes.routes.is_empty();
    items.push(Item::Row(RowModel::new(
        settings::MODEL_RESET_ALL_ROW,
        "全部恢复跟随默认",
        if any_configured {
            "Enter 清除".to_owned()
        } else {
            "无自定义".to_owned()
        },
        if any_configured {
            Control::Action {
                label: "清除".to_owned(),
                danger: false,
                armed: false,
            }
        } else {
            Control::Info
        },
    )));
    items.push(Item::Note(
        "未配置的功能跟随当前会话默认模型；群聊唤醒判定仍优先使用群/渠道级配置。".to_owned(),
    ));
    PageContent::new(None, items)
}

fn daemon_page(_model: &FrameModel<'_>, dialog: &SettingsDialog) -> PageContent {
    let daemon = &dialog.daemon;
    let (status, tone) = if let Some(error) = &daemon.error {
        (format!("错误：{error}"), StatusTone::Bad)
    } else if daemon.loading {
        ("读取中…".to_owned(), StatusTone::Warn)
    } else if daemon.available {
        ("运行中".to_owned(), StatusTone::Good)
    } else {
        ("未连接（本地模式）".to_owned(), StatusTone::Mute)
    };
    let endpoint = if daemon.endpoint.is_empty() {
        "-".to_owned()
    } else {
        daemon.endpoint.clone()
    };
    let listen_value = if daemon.bind_address.is_empty() {
        endpoint
    } else {
        let scope = if daemon.listen_scope == "lan" {
            if daemon.auth_required {
                "局域网 · 鉴权"
            } else {
                "局域网"
            }
        } else {
            "仅本机"
        };
        format!("{} · {scope}", daemon.bind_address)
    };
    let action_value = |row: usize| {
        if !daemon.available {
            "不可用".to_owned()
        } else if daemon.loading {
            "处理中…".to_owned()
        } else if dialog.daemon_confirm == Some(row) {
            "再次 Enter 确认".to_owned()
        } else {
            "Enter 执行".to_owned()
        }
    };
    let shadow = if daemon.permission_shadow_evaluation {
        "开启"
    } else {
        "关闭"
    };
    let ready = daemon.available && !daemon.loading;
    let action_control = |label: &str, danger: bool, armed: bool| {
        if ready {
            Control::Action {
                label: label.to_owned(),
                danger,
                armed,
            }
        } else {
            Control::Info
        }
    };
    let mut items = vec![
        Item::Section("运行状态"),
        Item::Row(RowModel::new(
            0,
            "连接状态",
            status,
            Control::Status { tone },
        )),
        Item::Row(RowModel::new(1, "监听地址", listen_value, Control::Info)),
        Item::Row(RowModel::new(
            2,
            "正在运行",
            daemon.active_runs.to_string(),
            Control::Metric,
        )),
        Item::Row(RowModel::new(
            3,
            "等待处理",
            daemon.waiting_sessions.to_string(),
            Control::Metric,
        )),
        Item::Row(RowModel::new(
            4,
            "中断请求",
            daemon.interrupted_requests.to_string(),
            Control::Metric,
        )),
        Item::Section("控制"),
        Item::Row(RowModel::new(
            5,
            "影子评估",
            shadow,
            if daemon.available {
                Control::Toggle {
                    on: daemon.permission_shadow_evaluation,
                }
            } else {
                Control::Info
            },
        )),
        Item::Row(RowModel::new(
            6,
            "刷新状态",
            action_value(6),
            action_control("刷新", false, false),
        )),
        Item::Row(RowModel::new(
            7,
            "重启 Daemon",
            action_value(7),
            action_control("重启", true, dialog.daemon_confirm == Some(7)),
        )),
        Item::Row(RowModel::new(
            8,
            "停止 Daemon",
            action_value(8),
            action_control("停止", true, dialog.daemon_confirm == Some(8)),
        )),
        Item::Row(RowModel::new(
            9,
            "强制停止",
            action_value(9),
            action_control("强制停止", true, dialog.daemon_confirm == Some(9)),
        )),
        Item::Section("影子评估记录"),
    ];
    if daemon.shadow_evaluations.is_empty() {
        items.push(Item::Note("暂无影子评估记录".to_owned()));
    } else {
        for (offset, record) in daemon.shadow_evaluations.iter().take(3).enumerate() {
            let label = record.human_verdict.as_deref().unwrap_or("未标注");
            items.push(Item::Row(RowModel::new(
                10 + offset,
                format!(
                    "{} · 影子 {} · 人工 {}",
                    record.capability, record.shadow_verdict, label
                ),
                format!(
                    "{} · {}ms · v{}",
                    record.model, record.elapsed_ms, record.policy_version
                ),
                Control::Cycle {
                    swatches: Vec::new(),
                },
            )));
        }
    }
    PageContent::new(None, items)
}

fn web_page(model: &FrameModel<'_>, dialog: &SettingsDialog) -> PageContent {
    let rows = dialog.web_rows(model.tick);
    let interactive = matches!(dialog.web_status, Some(Ok(_)));
    let mut items = vec![Item::Section("访问策略")];
    for (index, (label, value)) in rows.iter().enumerate() {
        let control = match index {
            0 | 1 => {
                if interactive {
                    segmented_from_value(&WEB_PERMISSION_LABELS, value)
                } else {
                    Control::Info
                }
            }
            2 => {
                if interactive {
                    segmented_from_value(&WEB_BACKEND_LABELS, value)
                } else {
                    Control::Info
                }
            }
            3 | 4 => {
                if interactive {
                    Control::Toggle {
                        on: value == "开启",
                    }
                } else {
                    Control::Info
                }
            }
            5 => {
                if interactive {
                    Control::Action {
                        label: "保存".to_owned(),
                        danger: false,
                        armed: false,
                    }
                } else {
                    Control::Info
                }
            }
            6 => {
                if interactive {
                    Control::Action {
                        label: "重新读取".to_owned(),
                        danger: false,
                        armed: false,
                    }
                } else {
                    Control::Info
                }
            }
            _ => Control::Info,
        };
        if index == 5 {
            items.push(Item::Section("保存与同步"));
        } else if index == 7 {
            items.push(Item::Section("运行诊断"));
        }
        items.push(Item::Row(RowModel::new(
            index,
            label.clone(),
            value.clone(),
            control,
        )));
    }
    PageContent::new(None, items)
}

fn network_page(model: &FrameModel<'_>, dialog: &SettingsDialog) -> PageContent {
    let rows = dialog.network_rows(model.tick);
    let ready = dialog.daemon.available && matches!(dialog.network_status, Some(Ok(_)));
    let address = rows
        .get(network_settings::ADDRESS)
        .map(|row| row.1.clone())
        .unwrap_or_default();
    let action = |label: &str, danger: bool, armed: bool| {
        if ready {
            Control::Action {
                label: label.to_owned(),
                danger,
                armed,
            }
        } else {
            Control::Info
        }
    };
    let mut items = Vec::new();
    for (index, (label, value)) in rows.iter().enumerate() {
        let section = match index {
            0 => Some("暴露与监听"),
            4 => Some("访问令牌"),
            6 => Some("保存与生效"),
            9 => Some("远程登录"),
            _ => None,
        };
        if let Some(section) = section {
            items.push(Item::Section(section));
        }
        let row = match index {
            0 => {
                if ready {
                    RowModel::new(
                        index,
                        label.clone(),
                        value.clone(),
                        segmented_from_value(&NETWORK_SCOPE_LABELS, value),
                    )
                } else {
                    RowModel::new(index, label.clone(), value.clone(), Control::Info)
                }
            }
            1 => {
                if ready {
                    RowModel::new(
                        index,
                        label.clone(),
                        value.clone(),
                        Control::Cycle {
                            swatches: Vec::new(),
                        },
                    )
                } else {
                    RowModel::new(index, label.clone(), value.clone(), Control::Info)
                }
            }
            2 => {
                if ready {
                    RowModel::new(
                        index,
                        label.clone(),
                        value.clone(),
                        segmented_from_value(&NETWORK_AUTH_LABELS, value),
                    )
                } else {
                    RowModel::new(index, label.clone(), value.clone(), Control::Info)
                }
            }
            3 => {
                if ready {
                    RowModel::new(
                        index,
                        label.clone(),
                        value.clone(),
                        Control::Toggle {
                            on: value == "开启",
                        },
                    )
                } else {
                    RowModel::new(index, label.clone(), value.clone(), Control::Info)
                }
            }
            4 | 9 | 13 | 14 => RowModel::new(index, label.clone(), value.clone(), Control::Info),
            5 => {
                if ready {
                    RowModel::new(
                        index,
                        label.clone(),
                        value.clone(),
                        Control::Toggle {
                            on: value == "保存时轮换",
                        },
                    )
                } else {
                    RowModel::new(index, label.clone(), value.clone(), Control::Info)
                }
            }
            6 => RowModel::new(
                index,
                label.clone(),
                value.clone(),
                action("保存", false, false),
            ),
            7 => RowModel::new(
                index,
                label.clone(),
                value.clone(),
                action("重新读取", false, false),
            ),
            8 => RowModel::new(
                index,
                label.clone(),
                value.clone(),
                action(
                    "重启 Daemon",
                    true,
                    dialog.daemon_confirm == Some(network_settings::RESTART),
                ),
            ),
            10 => RowModel::new(
                index,
                label.clone(),
                value.clone(),
                action("生成配对码", false, false),
            ),
            11 => RowModel::new(
                index,
                label.clone(),
                value.clone(),
                action(
                    "撤销全部会话",
                    true,
                    dialog.daemon_confirm == Some(network_settings::LAN_SESSIONS),
                ),
            ),
            12 => RowModel::new(
                index,
                label.clone(),
                value.clone(),
                action(
                    "清除限速",
                    false,
                    dialog.daemon_confirm == Some(network_settings::RATE_STATUS),
                ),
            ),
            _ => RowModel::new(index, label.clone(), value.clone(), Control::Info),
        };
        items.push(Item::Row(row));
    }
    let hero = (!address.trim().is_empty()).then_some(address);
    PageContent::new(hero, items)
}

fn new_session_page(dialog: &SettingsDialog) -> PageContent {
    let ns = &dialog.new_session;
    let mode_selected = NEW_SESSION_MODE_IDS
        .iter()
        .position(|id| *id == ns.mode.as_str());
    let permission_selected = NEW_SESSION_PERMISSION_IDS
        .iter()
        .position(|id| *id == ns.permission.as_str());
    let mode_options: Vec<String> = NEW_SESSION_MODE_LABELS
        .iter()
        .map(|label| (*label).to_owned())
        .collect();
    let permission_options: Vec<String> = NEW_SESSION_PERMISSION_LABELS
        .iter()
        .map(|label| (*label).to_owned())
        .collect();
    PageContent::new(
        None,
        vec![
            Item::Section("新对话默认"),
            Item::Row(RowModel::new(
                0,
                "默认模型",
                ns.model_display(),
                Control::Action {
                    label: "选择模型".to_owned(),
                    danger: false,
                    armed: false,
                },
            )),
            Item::Row(RowModel::new(
                1,
                "运行模式",
                ns.mode_display(),
                Control::Segmented {
                    options: mode_options,
                    selected: mode_selected,
                },
            )),
            Item::Row(RowModel::new(
                2,
                "权限模式",
                ns.permission_display(),
                Control::Segmented {
                    options: permission_options,
                    selected: permission_selected,
                },
            )),
            Item::Row(RowModel::new(
                3,
                "恢复跟随默认",
                "",
                Control::Action {
                    label: "重置".to_owned(),
                    danger: false,
                    armed: false,
                },
            )),
        ],
    )
}

/// Render the settings page header: icon, title, subtitle, and status pill.
pub(crate) fn render_page_header(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let meta = settings::page_meta(dialog.page);
    let pill = header_pill(model, dialog);
    let pill_width = pill
        .as_ref()
        .map(|(text, _)| text.width() as u16 + 2)
        .unwrap_or(0);
    let title_width = meta.icon.width() + 1 + meta.title.width();
    let show_pill =
        pill.is_some() && usize::from(area.width) >= title_width + usize::from(pill_width) + 6;
    let left_width = if show_pill {
        area.width.saturating_sub(pill_width + 2)
    } else {
        area.width
    };
    let spans = vec![
        Span::styled(
            format!("{} ", meta.icon),
            theme.fg(theme.accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            meta.title.to_owned(),
            theme.fg(theme.text).add_modifier(Modifier::BOLD),
        ),
    ];
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(theme.base()),
        Rect::new(area.x, area.y, left_width, 1),
    );
    if let Some((text, tone)) = pill
        && show_pill
    {
        let width = text.width() as u16 + 2;
        let rect = Rect::new(area.right().saturating_sub(width), area.y, width, 1);
        let style = match tone {
            StatusTone::Good => theme
                .fg(theme.sage)
                .bg(theme.bg_raised)
                .add_modifier(Modifier::BOLD),
            StatusTone::Warn => theme
                .fg(theme.amber)
                .bg(theme.bg_raised)
                .add_modifier(Modifier::BOLD),
            StatusTone::Bad => theme
                .fg(theme.rose)
                .bg(theme.bg_raised)
                .add_modifier(Modifier::BOLD),
            StatusTone::Mute => theme.fg(theme.text_dim).bg(theme.bg_raised),
        };
        frame.render_widget(
            Paragraph::new(Span::styled(format!(" {text} "), style)),
            rect,
        );
    }
}

fn header_pill(_model: &FrameModel<'_>, dialog: &SettingsDialog) -> Option<(String, StatusTone)> {
    Some(match dialog.page {
        settings::SETTINGS_DAEMON_PAGE => {
            let daemon = &dialog.daemon;
            if let Some(error) = &daemon.error {
                (format!("! {error}"), StatusTone::Bad)
            } else if daemon.loading {
                ("读取中…".to_owned(), StatusTone::Warn)
            } else if daemon.available {
                ("运行中".to_owned(), StatusTone::Good)
            } else {
                ("未连接（本地模式）".to_owned(), StatusTone::Mute)
            }
        }
        web_settings::PAGE => {
            if dialog.web_dirty() {
                ("有未保存更改".to_owned(), StatusTone::Warn)
            } else {
                match &dialog.web_status {
                    Some(Err(error)) => (format!("错误：{error}"), StatusTone::Bad),
                    Some(Ok(_)) if dialog.web_editor.saved => {
                        ("已保存".to_owned(), StatusTone::Good)
                    }
                    Some(Ok(_)) => ("已同步".to_owned(), StatusTone::Good),
                    None => ("读取中…".to_owned(), StatusTone::Warn),
                }
            }
        }
        network_settings::PAGE => {
            if !dialog.daemon.available {
                ("仅 Daemon 模式".to_owned(), StatusTone::Mute)
            } else if dialog.network_dirty() {
                ("有未保存更改".to_owned(), StatusTone::Warn)
            } else {
                match &dialog.network_status {
                    Some(Err(error)) => (format!("错误：{error}"), StatusTone::Bad),
                    Some(Ok(view)) => {
                        let restart_required = view["restart_required"].as_bool().unwrap_or(false);
                        if restart_required {
                            ("已保存 · 需重启".to_owned(), StatusTone::Warn)
                        } else if dialog.network_editor.saved {
                            ("已保存".to_owned(), StatusTone::Good)
                        } else {
                            ("已同步".to_owned(), StatusTone::Good)
                        }
                    }
                    None => ("读取中…".to_owned(), StatusTone::Warn),
                }
            }
        }
        settings::CHANNELS_SETTINGS_PAGE => {
            if dialog.channels.error.is_some() {
                ("运行异常".to_owned(), StatusTone::Bad)
            } else if dialog.channels.busy || dialog.channels.loading {
                ("同步中…".to_owned(), StatusTone::Warn)
            } else {
                (
                    format!("{} 个渠道", dialog.channels.items.len()),
                    StatusTone::Good,
                )
            }
        }
        crate::update_settings::PAGE => {
            if dialog.update_page.busy {
                (
                    format!("{} 更新中", crate::view::spinner(0)),
                    StatusTone::Warn,
                )
            } else if dialog.update_page.status.is_none() {
                ("读取中…".to_owned(), StatusTone::Warn)
            } else if let Some(staged) = dialog
                .update_page
                .status
                .as_ref()
                .and_then(|s| s.runtime.staged_version.as_ref())
            {
                (format!("待生效 {staged}"), StatusTone::Good)
            } else {
                ("版本正常".to_owned(), StatusTone::Good)
            }
        }
        settings::GROUP_SETTINGS_PAGE => {
            if dialog.channels.group_online || dialog.channels.qq_online() {
                ("QQ 在线".to_owned(), StatusTone::Good)
            } else {
                ("QQ 未在线".to_owned(), StatusTone::Mute)
            }
        }
        _ => return None,
    })
}

/// Narrow-screen horizontal page switcher, windowed around the current page.
pub(crate) fn render_settings_tabs(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let group_visible = dialog.channels.qq_online() || dialog.channels.group_online;
    let pages: Vec<&'static SettingsPageMeta> = settings::SETTINGS_PAGES
        .iter()
        .filter(|meta| meta.index != settings::GROUP_SETTINGS_PAGE || group_visible)
        .collect();
    if pages.is_empty() {
        return;
    }
    let hint = format!("↑↓ 页面 · Tab 切页 · Esc 返回 · {} 页", pages.len());
    let hint_width = hint.width() as u16;
    if area.width > hint_width + 4 {
        let hint_area = Rect::new(
            area.right().saturating_sub(hint_width),
            area.y,
            hint_width,
            1,
        );
        let tab_area = Rect::new(area.x, area.y, area.width.saturating_sub(hint_width + 2), 1);
        frame.render_widget(
            Paragraph::new(Span::styled(hint, theme.dim())).style(theme.base()),
            hint_area,
        );
        render_settings_tab_bar(frame, tab_area, model, dialog, &pages, theme, hits);
        return;
    }
    render_settings_tab_bar(frame, area, model, dialog, &pages, theme, hits);
}

fn render_settings_tab_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    pages: &[&'static SettingsPageMeta],
    theme: &Theme,
    hits: &mut HitMap,
) {
    let labels: Vec<String> = pages
        .iter()
        .map(|meta| format!(" {} {} ", meta.icon, meta.short_title))
        .collect();
    let widths: Vec<u16> = labels.iter().map(|label| label.width() as u16).collect();
    let gap = 1u16;
    let total: u16 = widths.iter().sum::<u16>() + gap * (pages.len().saturating_sub(1) as u16);
    let current = pages
        .iter()
        .position(|meta| meta.index == dialog.page)
        .unwrap_or(0);
    let (start, end) = if total <= area.width {
        (0, pages.len())
    } else {
        let mut start = current;
        let mut used = widths[current];
        while start > 0 && used + gap + widths[start - 1] <= area.width {
            start -= 1;
            used += gap + widths[start];
        }
        let mut end = current + 1;
        while end < pages.len() && used + gap + widths[end] <= area.width {
            used += gap + widths[end];
            end += 1;
        }
        (start, end)
    };
    let mut x = area.x;
    for index in start..end {
        let available = area.right().saturating_sub(x);
        let width = widths[index].min(available);
        if width == 0 {
            break;
        }
        let rect = Rect::new(x, area.y, width, 1);
        hits.settings_tabs.push((rect, pages[index].index));
        let selected = pages[index].index == dialog.page;
        let hovered = model
            .pointer
            .is_some_and(|(col, row)| contains(rect, col, row));
        let fill = if selected {
            theme.accent
        } else if hovered {
            theme.bg_select
        } else {
            theme.bg_raised
        };
        let style = if selected {
            if theme.painted() {
                accent_fill(theme, true)
            } else {
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            }
        } else if hovered {
            theme.fg(theme.text).bg(fill)
        } else {
            theme.fg(theme.text_dim).bg(fill)
        };
        frame.render_widget(
            Paragraph::new(Span::styled(labels[index].clone(), style)),
            rect,
        );
        x = x.saturating_add(widths[index]).saturating_add(gap);
    }
}

/// Render the scrollable body for standard settings pages.
pub(crate) fn render_settings_content(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if area.width < 8 || area.height == 0 {
        return;
    }
    let content = build_page(model, dialog);
    let mut list_area = area;
    if let Some(address) = &content.hero
        && area.height >= 8
    {
        let hero_rect = Rect::new(area.x, area.y, area.width, 1);
        render_hero(frame, hero_rect, address, theme);
        list_area = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    }
    render_items(frame, list_area, model, dialog, &content.items, theme, hits);
}

fn render_hero(frame: &mut Frame<'_>, area: Rect, address: &str, theme: &Theme) {
    let line = Line::from(vec![
        Span::styled("⇄ 访问地址  ", theme.dim()),
        Span::styled(
            format!(" {address} "),
            if theme.painted() {
                accent_fill(theme, true)
            } else {
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            },
        ),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn render_items(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    dialog: &SettingsDialog,
    items: &[Item],
    theme: &Theme,
    hits: &mut HitMap,
) {
    render_settings_items(
        frame,
        area,
        items,
        Some(dialog.selected),
        model.pointer,
        theme,
        |rect, row| hits.settings_rows.push((rect, row)),
    );
}

/// 渲染一组设置页风格的条目（分区卡片 / 行控件 / 说明），供自有选择状态的页面复用。
///
/// `on_row` 会对每个可见行回调 `(行矩形, 行号)`，由调用方自行登记点击命中。
pub(crate) fn render_settings_items(
    frame: &mut Frame<'_>,
    area: Rect,
    items: &[Item],
    selected_row: Option<usize>,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    mut on_row: impl FnMut(Rect, usize),
) {
    if area.width == 0 || area.height == 0 || items.is_empty() {
        return;
    }
    if area.width >= 28 && area.height >= 4 {
        render_items_cards(
            frame,
            area,
            items,
            selected_row,
            pointer,
            theme,
            &mut on_row,
        );
        return;
    }
    render_items_plain(
        frame,
        area,
        items,
        selected_row,
        pointer,
        theme,
        &mut on_row,
    );
}

struct CardBlock<'a> {
    title: Option<&'static str>,
    rows: Vec<&'a RowModel>,
    note: Option<String>,
}

fn build_blocks<'a>(items: &'a [Item]) -> Vec<CardBlock<'a>> {
    let mut blocks: Vec<CardBlock<'a>> = Vec::new();
    for item in items {
        match item {
            Item::Section(title) => {
                blocks.push(CardBlock {
                    title: Some(title),
                    rows: Vec::new(),
                    note: None,
                });
            }
            Item::Row(row) => {
                if let Some(last) = blocks.last_mut()
                    && last.note.is_none()
                {
                    last.rows.push(row);
                } else {
                    blocks.push(CardBlock {
                        title: None,
                        rows: vec![row],
                        note: None,
                    });
                }
            }
            Item::Note(text) => blocks.push(CardBlock {
                title: None,
                rows: Vec::new(),
                note: Some(text.clone()),
            }),
        }
    }
    blocks
}

fn block_height(block: &CardBlock<'_>) -> usize {
    if block.note.is_some() {
        1
    } else {
        block.rows.len() + 2
    }
}

fn render_items_cards(
    frame: &mut Frame<'_>,
    area: Rect,
    items: &[Item],
    selected_row: Option<usize>,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    on_row: &mut dyn FnMut(Rect, usize),
) {
    let blocks = build_blocks(items);
    if blocks.is_empty() {
        return;
    }
    let gap = 1usize;
    let visible = usize::from(area.height);
    let mut starts = Vec::with_capacity(blocks.len());
    let mut cursor = 0usize;
    for (index, block) in blocks.iter().enumerate() {
        starts.push(cursor);
        cursor += block_height(block);
        if index + 1 < blocks.len() {
            cursor += gap;
        }
    }
    let total = cursor;
    let mut target_line: Option<usize> = None;
    if let Some(selected_row) = selected_row {
        for (block_index, block) in blocks.iter().enumerate() {
            if let Some(row_index) = block.rows.iter().position(|row| row.index == selected_row) {
                target_line = Some(starts[block_index] + 1 + row_index);
                break;
            }
        }
    }
    let offset = match target_line {
        Some(line) => {
            let max_offset = total.saturating_sub(visible);
            if line >= visible {
                (line + 1).saturating_sub(visible).min(max_offset)
            } else {
                0
            }
        }
        None => 0,
    };
    let label_width = blocks
        .iter()
        .flat_map(|block| block.rows.iter())
        .map(|row| row.label.width())
        .max()
        .unwrap_or(14)
        .clamp(12, 24);
    let border_style = theme.fg(theme.hairline);
    let title_style = if theme.painted() {
        theme.fg(theme.accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    };
    let inner_width = usize::from(area.width).saturating_sub(4);
    for (block_index, block) in blocks.iter().enumerate() {
        let start = starts[block_index];
        let height = block_height(block);
        if let Some(text) = &block.note {
            let abs = start;
            if abs >= offset && abs < offset + visible {
                let y = area.y + (abs - offset) as u16;
                let style = if text.trim_start().starts_with("错误") {
                    theme.fg(theme.rose).add_modifier(Modifier::BOLD)
                } else {
                    theme.dim()
                };
                frame.render_widget(
                    Paragraph::new(ellipsize(text, usize::from(area.width))).style(style),
                    Rect::new(area.x, y, area.width, 1),
                );
            }
            continue;
        }
        for line_index in 0..height {
            let abs = start + line_index;
            if abs < offset || abs >= offset + visible {
                continue;
            }
            let y = area.y + (abs - offset) as u16;
            let rect = Rect::new(area.x, y, area.width, 1);
            if line_index == 0 {
                let mut spans = vec![Span::styled("╭─", border_style)];
                if let Some(title) = block.title {
                    spans.push(Span::styled(format!(" {title} "), title_style));
                    let used = 3 + 1 + title.width() + 1;
                    let remaining = usize::from(area.width).saturating_sub(used + 1);
                    spans.push(Span::styled("─".repeat(remaining), border_style));
                } else {
                    let remaining = usize::from(area.width).saturating_sub(3);
                    spans.push(Span::styled("─".repeat(remaining), border_style));
                }
                spans.push(Span::styled("╮", border_style));
                frame.render_widget(Paragraph::new(Line::from(spans)).style(theme.base()), rect);
            } else if line_index == height - 1 {
                let spans = vec![
                    Span::styled("╰", border_style),
                    Span::styled(
                        "─".repeat(usize::from(area.width).saturating_sub(2)),
                        border_style,
                    ),
                    Span::styled("╯", border_style),
                ];
                frame.render_widget(Paragraph::new(Line::from(spans)).style(theme.base()), rect);
            } else {
                let row = block.rows[line_index - 1];
                let selected = selected_row == Some(row.index);
                let hovered =
                    pointer.is_some_and(|(col, r)| r == y && col >= area.x && col < area.right());
                let inner_rect = Rect::new(area.x + 2, y, area.width.saturating_sub(4), 1);
                let row_line =
                    build_row_line(row, label_width, inner_rect.width, hovered, selected, theme);
                let row_width: usize = row_line.spans.iter().map(|span| span.content.width()).sum();
                let mut spans = vec![Span::styled("│ ", border_style)];
                if selected {
                    spans.push(Span::styled(
                        " ".repeat(0),
                        theme.base().bg(theme.bg_select),
                    ));
                }
                spans.extend(row_line.spans);
                if row_width < inner_width {
                    spans.push(Span::styled(
                        " ".repeat(inner_width - row_width),
                        if selected {
                            theme.base().bg(theme.bg_select)
                        } else {
                            theme.base()
                        },
                    ));
                }
                spans.push(Span::styled(" │", border_style));
                let style = if selected {
                    theme.base().bg(theme.bg_select)
                } else if hovered {
                    theme.base().bg(theme.bg_raised)
                } else {
                    theme.base()
                };
                frame.render_widget(Paragraph::new(Line::from(spans)).style(style), rect);
                on_row(inner_rect, row.index);
            }
        }
    }
}

fn render_items_plain(
    frame: &mut Frame<'_>,
    area: Rect,
    items: &[Item],
    selected_row: Option<usize>,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    on_row: &mut dyn FnMut(Rect, usize),
) {
    let visible = usize::from(area.height);
    let total = items.len();
    let selected_pos = selected_row.and_then(|selected_row| {
        items
            .iter()
            .position(|item| matches!(item, Item::Row(row) if row.index == selected_row))
    });
    let offset = selected_pos
        .map(|position| catalog_window_offset(position, visible, total))
        .unwrap_or(0);
    let label_width = items
        .iter()
        .filter_map(|item| match item {
            Item::Row(row) => Some(row.label.width()),
            _ => None,
        })
        .max()
        .unwrap_or(14)
        .clamp(12, 24);
    for (position, item) in items.iter().enumerate().skip(offset).take(visible) {
        let y = area.y + (position - offset) as u16;
        let rect = Rect::new(area.x, y, area.width, 1);
        match item {
            Item::Section(title) => render_section(frame, rect, title, theme),
            Item::Note(text) => frame.render_widget(
                Paragraph::new(ellipsize(text, usize::from(rect.width))).style(theme.dim()),
                rect,
            ),
            Item::Row(row) => {
                let selected = selected_row == Some(row.index);
                let hovered =
                    pointer.is_some_and(|(col, r)| r == y && col >= area.x && col < area.right());
                let line = build_row_line(row, label_width, rect.width, hovered, selected, theme);
                let style = if selected {
                    theme.base().bg(theme.bg_select)
                } else if hovered {
                    theme.base().bg(theme.bg_raised)
                } else {
                    theme.base()
                };
                frame.render_widget(Paragraph::new(line).style(style), rect);
                on_row(rect, row.index);
            }
        }
    }
}

fn render_section(frame: &mut Frame<'_>, rect: Rect, title: &str, theme: &Theme) {
    let title_style = if theme.painted() {
        theme.fg(theme.accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    };
    let mut spans = vec![
        Span::styled("  ", theme.base()),
        Span::styled(title.to_owned(), title_style),
    ];
    let remaining = usize::from(rect.width).saturating_sub(2 + title.width());
    if remaining > 0 {
        spans.push(Span::styled(" ".repeat(remaining), theme.base()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(theme.base()), rect);
}

fn build_row_line(
    row: &RowModel,
    label_width: usize,
    width: u16,
    active: bool,
    selected: bool,
    theme: &Theme,
) -> Line<'static> {
    let marker = if selected {
        Span::styled("▌ ", theme.fg(theme.accent).add_modifier(Modifier::BOLD))
    } else if active {
        Span::styled("▏ ", theme.dim())
    } else {
        Span::styled("  ", theme.base())
    };
    let label_style = if selected {
        theme.fg(theme.text).add_modifier(Modifier::BOLD)
    } else {
        theme.fg(theme.text)
    };
    let mut left = vec![marker.clone(), Span::styled(row.label.clone(), label_style)];
    let left_width: usize = left.iter().map(|span| span.content.width()).sum();
    let control_spans = build_control_spans(row, width, theme);
    let control_width: usize = control_spans.iter().map(|span| span.content.width()).sum();
    let gap = usize::from(width).saturating_sub(left_width + control_width);
    if gap >= 2 {
        left.push(Span::styled(" ".repeat(gap), theme.base()));
        left.extend(control_spans);
        return Line::from(left);
    }
    // Narrow terminal: fall back to label column + control on the same row.
    let available = usize::from(width).saturating_sub(2 + label_width + 1);
    let mut spans = vec![
        marker,
        Span::styled(pad_right(&row.label, label_width), label_style),
        Span::styled(" ", theme.base()),
    ];
    spans.extend(build_control_spans(row, available as u16 + 1, theme));
    Line::from(spans)
}

fn build_control_spans(row: &RowModel, width: u16, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    match &row.control {
        Control::Toggle { on } => {
            if *on {
                spans.push(Span::styled(
                    " ●━ ",
                    if theme.painted() {
                        theme
                            .fg(theme.on_accent)
                            .bg(theme.sage)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                    },
                ));
            } else {
                spans.push(Span::styled(
                    " ━○ ",
                    if theme.painted() {
                        theme.fg(theme.text_dim).bg(theme.bg_raised)
                    } else {
                        theme.dim()
                    },
                ));
            }
        }
        Control::Segmented {
            options,
            selected: current,
        } => {
            let total: usize = options
                .iter()
                .map(|option| option.width() + 2)
                .sum::<usize>()
                + options.len().saturating_sub(1);
            if !options.is_empty() && total <= usize::from(width) {
                for (index, option) in options.iter().enumerate() {
                    if index > 0 {
                        spans.push(Span::styled(" ", theme.base()));
                    }
                    let active_segment = *current == Some(index);
                    let style = if active_segment {
                        if theme.painted() {
                            accent_fill(theme, true)
                        } else {
                            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                        }
                    } else if theme.painted() {
                        theme.fg(theme.text_dim).bg(theme.bg_raised)
                    } else {
                        theme.dim()
                    };
                    spans.push(Span::styled(format!(" {option} "), style));
                }
            } else {
                spans.extend(cycle_spans(&row.value, &[], usize::from(width), theme));
            }
        }
        Control::Cycle { swatches } => {
            spans.extend(cycle_spans(&row.value, swatches, usize::from(width), theme));
        }
        Control::Status { tone } => {
            spans.push(Span::styled(format!("● {}", row.value), tone.style(theme)));
        }
        Control::Metric => {
            spans.push(Span::styled(
                format!(" {} ", row.value),
                theme
                    .fg(theme.text)
                    .bg(theme.bg_raised)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        Control::Reset => {
            spans.push(Span::styled(row.value.clone(), theme.fg(theme.text_dim)));
            spans.push(Span::styled(
                "  [ 重置 ]",
                if theme.painted() {
                    accent_fill(theme, true)
                } else {
                    Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                },
            ));
        }
        Control::Action {
            label,
            danger,
            armed,
        } => {
            let shown = label.strip_prefix("Enter ").unwrap_or(label);
            let (text, style) = if *armed {
                (
                    "再次确认".to_owned(),
                    if theme.painted() {
                        let fg = if theme.is_dark() {
                            theme.bg
                        } else {
                            Color::Rgb(255, 255, 255)
                        };
                        theme.fg(fg).bg(theme.rose).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                    },
                )
            } else if *danger {
                (
                    shown.to_owned(),
                    if theme.painted() {
                        theme.fg(theme.rose).add_modifier(Modifier::BOLD)
                    } else {
                        theme.fg(theme.rose).add_modifier(Modifier::BOLD)
                    },
                )
            } else {
                (
                    shown.to_owned(),
                    if theme.painted() {
                        accent_fill(theme, true)
                    } else {
                        Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                    },
                )
            };
            spans.push(Span::styled(format!("[ {text} ]"), style));
            let value = row.value.trim();
            if !value.is_empty()
                && !value.starts_with("Enter ")
                && !value.starts_with("按 Enter")
                && !*armed
            {
                let remaining = usize::from(width).saturating_sub(text.width() + 5 + 2);
                if remaining > 1 {
                    spans.push(Span::styled(
                        format!("  {}", ellipsize(value, remaining)),
                        value_style(value, theme),
                    ));
                }
            }
        }
        Control::Info => {
            let shown = ellipsize(&row.value, usize::from(width));
            spans.push(Span::styled(shown, value_style(&row.value, theme)));
        }
        Control::Picker => {
            let arrow = theme.fg(theme.accent);
            let remaining = usize::from(width).saturating_sub(4);
            spans.push(Span::styled(
                ellipsize(&row.value, remaining.max(1)),
                value_style(&row.value, theme),
            ));
            spans.push(Span::styled("  ›", arrow));
        }
    }
    spans
}

fn cycle_spans(value: &str, swatches: &[Color], width: usize, theme: &Theme) -> Vec<Span<'static>> {
    let arrow = theme.fg(theme.accent);
    let mut spans = vec![Span::styled("‹ ", arrow)];
    for color in swatches {
        spans.push(Span::styled("●", Style::default().fg(*color)));
    }
    if !swatches.is_empty() {
        spans.push(Span::styled("  ", theme.base()));
    }
    let used = if swatches.is_empty() {
        4
    } else {
        4 + swatches.len() * 2
    };
    let remaining = width.saturating_sub(used + 1);
    spans.push(Span::styled(
        ellipsize(value, remaining.max(1)),
        theme.fg(theme.text).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(" ›", arrow));
    spans
}

fn value_style(value: &str, theme: &Theme) -> Style {
    let value = value.trim();
    if value.starts_with("错误") || value.contains("失败") || value.contains("异常") {
        theme.fg(theme.rose)
    } else if value.contains("明文 HTTP")
        || value.contains("需令牌")
        || value.contains("需重启")
        || value.contains("未保存")
        || value.contains("不可用")
        || value.contains("未连接")
    {
        theme.fg(theme.amber)
    } else if value == "开启"
        || value == "启用"
        || value == "运行中"
        || value == "已保存"
        || value == "已同步"
        || value.contains("在线")
    {
        theme.fg(theme.sage).add_modifier(Modifier::BOLD)
    } else {
        theme.fg(theme.text_dim)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::DialogId;
    use crate::view::SidebarState;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use unicode_width::UnicodeWidthStr;

    fn test_model<'a>(dialog: &'a SettingsDialog, sidebar: &'a SidebarState) -> FrameModel<'a> {
        FrameModel {
            suppress_cursor: false,
            dialog_stack: &[DialogId::Settings],
            workspace: std::path::Path::new("."),
            sessions: &[],
            index: 0,
            sidebar,
            right_panel: None,
            mobile_drawer: Default::default(),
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
            settings_dialog: Some(dialog),
            tool_dialog: None,
            tool_detail_dialog: None,
            slash_hits: &[],
            slash_selected: 0,
            mentions: None,
            search: None,
            hide_tools: false,
            message_roles: true,
            reduce_motion: true,
            scroll: 0,
            permission_mode: PermissionMode::Auto,
            model: "scripted",
            provider: "scripted",
            mode_menu: None,
            project_picker: None,
            folder_picker: None,
            question_dialog: None,
            session_picker: None,
            git_dialog: None,
            git_status: None,
            user_label: "you",
            running: false,
            tick: 0,
            pointer: None,
            text_selection: None,
        }
    }

    fn frame_text(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let area = buffer.area;
        (0..area.height)
            .map(|y| {
                let mut line = String::new();
                let mut skip = 0usize;
                for x in 0..area.width {
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    let symbol = buffer[(x, y)].symbol();
                    skip = symbol.width().saturating_sub(1);
                    line.push_str(symbol);
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_page(
        dialog: &SettingsDialog,
        width: u16,
        height: u16,
        show_tabs: bool,
    ) -> (String, HitMap) {
        let theme = Theme::dark();
        let sidebar = SidebarState::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut out_hits = HitMap::default();
        terminal
            .draw(|frame| {
                let model = test_model(dialog, &sidebar);
                out_hits = crate::view::render_settings_page_with_options(
                    frame,
                    Rect::new(0, 0, width, height),
                    &model,
                    dialog,
                    &theme,
                    show_tabs,
                );
            })
            .unwrap();
        (frame_text(&terminal), out_hits)
    }

    #[test]
    fn settings_general_page_renders_grouped_controls() {
        let dialog = SettingsDialog::new(0);
        let (text, hits) = render_page(&dialog, 100, 30, true);
        for needle in [
            "通用",
            "常用",
            "权限模式",
            "自动模式",
            "允许编辑",
            "计划（只读）",
            "隐藏工具调用",
            "首次使用引导",
        ] {
            assert!(text.contains(needle), "missing {needle}: {text}");
        }
        assert!(text.contains("●━") || text.contains("━○"), "{text}");
        assert_eq!(hits.settings_rows.len(), 3);
        assert_eq!(
            hits.hit(hits.settings_rows[0].0.x, hits.settings_rows[0].0.y),
            Some(Hit::SettingsRow(0))
        );
    }

    #[test]
    fn settings_network_page_renders_summary_and_scrolling_viewport() {
        let mut dialog =
            SettingsDialog::with_daemon(network_settings::PAGE, "127.0.0.1:8787".to_owned());
        dialog.finish_network(Ok(serde_json::json!({
            "version": 2,
            "listen_scope": "lan",
            "port": 8787,
            "auth_required": true,
            "rate_limit": true,
            "token": "bld_secret_token",
            "token_preview": "bld_…oken",
            "active_bind": "0.0.0.0:8787",
            "restart_required": false,
            "lan_urls": ["http://192.168.1.5:8787"]
        })));
        let (text, _) = render_page(&dialog, 100, 26, false);
        assert!(text.contains("远程访问"), "{text}");
        assert!(text.contains("访问地址"), "{text}");
        assert!(text.contains("http://192.168.1.5:8787"), "{text}");
        dialog.selected = network_settings::RATE_STATUS;
        let (scrolled_text, hits) = render_page(&dialog, 100, 18, false);
        assert!(scrolled_text.contains("失败限速状态"), "{scrolled_text}");
        assert!(
            hits.settings_rows
                .iter()
                .any(|(_, row)| *row == network_settings::RATE_STATUS),
            "selected row stays visible in the viewport"
        );
        assert!(
            !hits.settings_rows.iter().any(|(_, row)| *row == 0),
            "scrolled-away rows are not rendered"
        );
    }

    #[test]
    fn settings_sidebar_groups_pages_with_icons() {
        let dialog = SettingsDialog::new(0);
        let sidebar = SidebarState::default();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|frame| {
                let model = super::tests::test_model(&dialog, &sidebar);
                hits = crate::view::frame_renderer::draw(
                    frame,
                    &model,
                    &mut crate::view::TranscriptCache::default(),
                );
            })
            .unwrap();
        let text = frame_text(&terminal);
        for needle in [
            "偏好",
            "模型与能力",
            "服务与连接",
            "◈ 通用",
            "◐ 外观",
            "✦ 新对话默认",
            "◇ 模型",
            "⌁ 联网访问",
            "⚙ Daemon",
            "⇄ 远程访问",
            "✉ 消息渠道",
        ] {
            assert!(text.contains(needle), "missing {needle}: {text}");
        }
        assert!(hits.settings_tabs.len() >= 8);
    }

    #[test]
    fn settings_appearance_page_is_trimmed_and_graphical() {
        let dialog = SettingsDialog::new(1);
        let (text, hits) = render_page(&dialog, 100, 30, true);
        assert_eq!(hits.settings_rows.len(), 8, "{text}");
        for needle in [
            "主题",
            "配色模式",
            "消息角色标记",
            "专注模式",
            "隐藏空会话",
            "减少编辑器动画",
            "终端图片协议",
            "终端视频",
        ] {
            assert!(text.contains(needle), "missing {needle}: {text}");
        }
        for removed in ["用户消息底色", "Markdown 块间距", "信息栏进度条"] {
            assert!(!text.contains(removed), "unexpected {removed}: {text}");
        }
        assert!(text.contains("●━") || text.contains("━○"), "{text}");
    }

    #[test]
    fn model_page_renders_current_session_and_purpose_routes() {
        let mut dialog = SettingsDialog::new(2);
        dialog.model_routes.loaded = true;
        dialog.model_routes.routes.insert(
            blora_runtime::ModelPurpose::Subagent,
            blora_runtime::ModelRoute {
                provider: "crewrouter".to_owned(),
                model: "anthropic/claude-sonnet-4".to_owned(),
            },
        );
        let (text, hits) = render_page(&dialog, 110, 40, false);
        for needle in [
            "模型",
            "当前会话",
            "功能模型",
            "子代理",
            "自动标题",
            "上下文压缩",
            "完成度复查",
            "权限复核",
            "轮次上限审查",
            "Git 提交信息",
            "群聊唤醒判定",
            "输入建议",
            "跟随默认",
            "CrewRouter",
            "全部恢复跟随默认",
        ] {
            assert!(text.contains(needle), "missing {needle}: {text}");
        }
        assert_eq!(hits.settings_rows.len(), settings::MODEL_PAGE_ROWS);
        let subagent_row = settings::MODEL_CURRENT_ROWS;
        assert_eq!(
            hits.hit(
                hits.settings_rows[subagent_row].0.x,
                hits.settings_rows[subagent_row].0.y
            ),
            Some(Hit::SettingsRow(subagent_row))
        );
    }

    #[test]
    fn settings_pages_survive_tiny_terminals() {
        for page in 0..settings::SETTINGS_PAGE_COUNT {
            let dialog = SettingsDialog::new(page);
            let (text, _) = render_page(&dialog, 40, 12, true);
            assert!(!text.trim().is_empty(), "page {page} rendered");
        }
    }
}

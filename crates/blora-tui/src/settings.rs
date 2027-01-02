// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Settings dialog and command operations.

use super::*;

use std::sync::atomic::{AtomicBool, Ordering};

static FOCUS_MODE: AtomicBool = AtomicBool::new(false);
static USER_MESSAGE_TINT: AtomicBool = AtomicBool::new(true);
static MARKDOWN_BLOCK_SPACING: AtomicBool = AtomicBool::new(true);
static HIDE_EMPTY_SESSIONS: AtomicBool = AtomicBool::new(true);
static INFO_PANEL_BARS: AtomicBool = AtomicBool::new(true);
pub(crate) static IMAGE_PROTOCOL_MODE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);
pub(crate) static INLINE_VIDEO_MODE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

pub(crate) const SETTINGS_PAGE_COUNT: usize = 11;
pub(crate) const SETTINGS_DAEMON_PAGE: usize = 3;
pub(crate) const MODEL_SETTINGS_PAGE: usize = 2;
pub(crate) const CHANNELS_SETTINGS_PAGE: usize = 6;
pub(crate) const NEW_SESSION_PAGE: usize = 7;
pub(crate) const GROUP_SETTINGS_PAGE: usize = 8;
pub(crate) const NEW_SESSION_ROWS: usize = 4;
/// Rows on the model page: 3 current-conversation rows, one per purpose row, one reset-all row.
pub(crate) const MODEL_CURRENT_ROWS: usize = 3;
pub(crate) const MODEL_RESET_ALL_ROW: usize =
    MODEL_CURRENT_ROWS + blora_runtime::ModelPurpose::ALL.len();
pub(crate) const MODEL_PAGE_ROWS: usize = MODEL_RESET_ALL_ROW + 1;

/// Map a model-page row to its purpose, if it is a purpose row.
pub(crate) fn model_row_purpose(row: usize) -> Option<blora_runtime::ModelPurpose> {
    if row < MODEL_CURRENT_ROWS || row >= MODEL_RESET_ALL_ROW {
        return None;
    }
    blora_runtime::ModelPurpose::ALL
        .get(row - MODEL_CURRENT_ROWS)
        .copied()
}

/// Visual grouping used by the settings sidebar and narrow-screen tab strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsGroup {
    Preferences,
    Model,
    Services,
}

impl SettingsGroup {
    pub(crate) const ALL: [Self; 3] = [Self::Preferences, Self::Model, Self::Services];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Preferences => "偏好",
            Self::Model => "模型与能力",
            Self::Services => "服务与连接",
        }
    }
}

/// Single source of truth for settings page navigation and page headers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SettingsPageMeta {
    pub index: usize,
    pub group: SettingsGroup,
    pub icon: &'static str,
    pub title: &'static str,
    pub short_title: &'static str,
    pub subtitle: &'static str,
}

pub(crate) const SETTINGS_PAGES: [SettingsPageMeta; SETTINGS_PAGE_COUNT] = [
    SettingsPageMeta {
        index: 0,
        group: SettingsGroup::Preferences,
        icon: "◈",
        title: "通用",
        short_title: "通用",
        subtitle: "权限、工具显示与首次引导",
    },
    SettingsPageMeta {
        index: 1,
        group: SettingsGroup::Preferences,
        icon: "◐",
        title: "外观",
        short_title: "外观",
        subtitle: "主题配色、动效与界面布局",
    },
    SettingsPageMeta {
        index: 2,
        group: SettingsGroup::Model,
        icon: "◇",
        title: "模型",
        short_title: "模型",
        subtitle: "当前会话与各功能的模型分配",
    },
    SettingsPageMeta {
        index: 3,
        group: SettingsGroup::Services,
        icon: "⚙",
        title: "Daemon",
        short_title: "Daemon",
        subtitle: "守护进程状态、控制与影子评估",
    },
    SettingsPageMeta {
        index: 4,
        group: SettingsGroup::Model,
        icon: "⌁",
        title: "联网访问",
        short_title: "联网",
        subtitle: "当前会话的网页搜索、读取与诊断",
    },
    SettingsPageMeta {
        index: 5,
        group: SettingsGroup::Services,
        icon: "⇄",
        title: "远程访问",
        short_title: "网络",
        subtitle: "Daemon 监听范围、鉴权与局域网登录",
    },
    SettingsPageMeta {
        index: 6,
        group: SettingsGroup::Services,
        icon: "✉",
        title: "消息渠道",
        short_title: "渠道",
        subtitle: "微信、飞书、企微、iMessage 与 QQ 渠道",
    },
    SettingsPageMeta {
        index: 7,
        group: SettingsGroup::Preferences,
        icon: "✦",
        title: "新对话默认",
        short_title: "新对话",
        subtitle: "新建对话时自动应用的模型、模式与权限",
    },
    SettingsPageMeta {
        index: 8,
        group: SettingsGroup::Services,
        icon: "☰",
        title: "群聊",
        short_title: "群聊",
        subtitle: "QQ 群聊监控、群配置与唤醒日志",
    },
    SettingsPageMeta {
        index: crate::update_settings::PAGE,
        group: SettingsGroup::Services,
        icon: "↻",
        title: "自动更新",
        short_title: "更新",
        subtitle: "版本检查、后台暂存与切换回滚",
    },
    SettingsPageMeta {
        index: crate::github_settings::PAGE,
        group: SettingsGroup::Services,
        icon: "⌘",
        title: "GitHub",
        short_title: "GitHub",
        subtitle: "GitHub Actions 工作流与 OIDC 配置",
    },
];

pub(crate) fn page_meta(page: usize) -> &'static SettingsPageMeta {
    SETTINGS_PAGES.get(page).unwrap_or(&SETTINGS_PAGES[0])
}

pub(crate) fn group_pages(group: SettingsGroup) -> impl Iterator<Item = &'static SettingsPageMeta> {
    SETTINGS_PAGES
        .iter()
        .filter(move |meta| meta.group == group)
}

const NEW_SESSION_MODES: [&str; 6] = ["", "code", "work", "agent", "imagine", "group"];
const NEW_SESSION_PERMISSIONS: [&str; 6] = [
    "",
    "auto",
    "acceptEdits",
    "default",
    "plan",
    "bypassPermissions",
];

/// Target of the settings-embedded model picker: either the new-conversation default or a
/// per-purpose model row on the model page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelPickTarget {
    NewSession,
    Purpose(blora_runtime::ModelPurpose),
}

#[derive(Default, Debug, Clone)]
pub(crate) struct ModelRoutesEditor {
    pub loaded: bool,
    pub routes: blora_runtime::ModelRoutes,
    pub picking: Option<blora_runtime::ModelPurpose>,
}

impl ModelRoutesEditor {
    pub(crate) fn route_for(
        &self,
        purpose: blora_runtime::ModelPurpose,
    ) -> Option<&blora_runtime::ModelRoute> {
        self.routes.get(&purpose)
    }

    pub(crate) fn route_display(&self, purpose: blora_runtime::ModelPurpose) -> String {
        match self.routes.get(&purpose) {
            Some(route) => format!(
                "{} / {}",
                crate::view::pretty_route_id(&route.provider),
                crate::view::display_model_name(&route.model, &route.provider)
            ),
            None => "跟随默认".to_owned(),
        }
    }
}

#[derive(Default, Debug, Clone)]
pub(crate) struct NewSessionEditor {
    pub loaded: bool,
    pub mode: String,
    pub permission: String,
    pub provider: String,
    pub model: String,
    /// True while the provider/model picker dialog is open on top of the settings page to choose
    /// the default model for new conversations.
    pub picking_model: bool,
}

impl NewSessionEditor {
    pub(crate) fn apply_defaults(&mut self, defaults: &blora_storage::NewSessionDefaults) {
        self.mode = defaults.mode.clone();
        self.permission = defaults.permission_mode.clone();
        self.provider = defaults.provider.clone();
        self.model = defaults.model.clone();
    }

    pub(crate) fn model_display(&self) -> String {
        if self.model.trim().is_empty() {
            "跟随默认模型".to_owned()
        } else {
            display_model_text(&self.provider, &self.model)
        }
    }

    pub(crate) fn mode_display(&self) -> String {
        match self.mode.as_str() {
            "code" => "Code",
            "work" => "Work",
            "agent" => "Agent",
            "imagine" => "Imagine",
            "group" => "Group",
            _ => "跟随默认（Code）",
        }
        .to_owned()
    }

    pub(crate) fn permission_display(&self) -> String {
        match self.permission.as_str() {
            "auto" => "自动模式".to_owned(),
            "acceptEdits" => "允许编辑".to_owned(),
            "default" => "默认确认".to_owned(),
            "plan" => "计划（只读）".to_owned(),
            "bypassPermissions" => "全自动".to_owned(),
            _ => "跟随默认（自动模式）".to_owned(),
        }
    }

    fn as_defaults(&self) -> blora_storage::NewSessionDefaults {
        blora_storage::NewSessionDefaults {
            mode: self.mode.clone(),
            permission_mode: self.permission.clone(),
            provider: self.provider.trim().to_owned(),
            model: self.model.trim().to_owned(),
        }
    }
}

/// Save a model picked from the provider/model dialog as the default for new conversations.
pub(crate) fn apply_picked_new_session_model(
    settings: &mut view::SettingsDialog,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    provider: &str,
    model: &str,
    status: &mut String,
) {
    settings.new_session.picking_model = false;
    settings.new_session.provider = provider.trim().to_owned();
    settings.new_session.model = model.trim().to_owned();
    match preferences.save_new_session_defaults(&settings.new_session.as_defaults()) {
        Ok(saved) => {
            settings.new_session.apply_defaults(&saved);
            settings.new_session.loaded = true;
            *status = format!(
                "默认模型已设为 {}，新建对话时生效",
                settings.new_session.model_display()
            );
        }
        Err(error) => {
            *status = format!("保存默认模型失败：{error}");
            if let Ok(current) = preferences.new_session_defaults() {
                settings.new_session.apply_defaults(&current);
            }
        }
    }
}

/// Save a model picked from the provider/model dialog into whichever settings target is
/// waiting for it (the new-conversation default or a model-page purpose row).
pub(crate) fn apply_picked_settings_model(
    settings: &mut view::SettingsDialog,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    provider: &str,
    model: &str,
    status: &mut String,
) {
    match settings.picking_model_target() {
        Some(ModelPickTarget::NewSession) => {
            apply_picked_new_session_model(settings, preferences, provider, model, status)
        }
        Some(ModelPickTarget::Purpose(purpose)) => {
            apply_picked_model_route(settings, preferences, purpose, provider, model, status)
        }
        None => {}
    }
}

/// Initial provider/model shown when the embedded model picker opens for the pending target.
pub(crate) fn settings_model_pick_initial(settings: &view::SettingsDialog) -> (String, String) {
    match settings.picking_model_target() {
        Some(ModelPickTarget::NewSession) => (
            settings.new_session.provider.clone(),
            settings.new_session.model.clone(),
        ),
        Some(ModelPickTarget::Purpose(purpose)) => settings
            .model_routes
            .route_for(purpose)
            .map(|route| (route.provider.clone(), route.model.clone()))
            .unwrap_or_default(),
        None => (String::new(), String::new()),
    }
}

/// Clear the pending model-pick target (e.g. the picker was closed with Esc).
pub(crate) fn cancel_settings_model_pick(settings: &mut view::SettingsDialog) {
    settings.model_routes.picking = None;
    settings.new_session.picking_model = false;
}

fn route_display(route: &blora_runtime::ModelRoute) -> String {
    format!(
        "{} / {}",
        crate::view::pretty_route_id(&route.provider),
        crate::view::display_model_name(&route.model, &route.provider)
    )
}

/// Save a model picked from the provider/model dialog for a model-page purpose row.
pub(crate) fn apply_picked_model_route(
    settings: &mut view::SettingsDialog,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    purpose: blora_runtime::ModelPurpose,
    provider: &str,
    model: &str,
    status: &mut String,
) {
    settings.model_routes.picking = None;
    match preferences.set_model_route(purpose, provider.trim(), model.trim()) {
        Ok(()) => match preferences.model_routes() {
            Ok(routes) => {
                settings.model_routes.routes = routes;
                settings.model_routes.loaded = true;
            }
            Err(error) => {
                *status = format!("保存「{}」模型失败：{error}", purpose.label());
                return;
            }
        },
        Err(error) => {
            *status = format!("保存「{}」模型失败：{error}", purpose.label());
            if let Ok(routes) = preferences.model_routes() {
                settings.model_routes.routes = routes;
            }
            return;
        }
    }
    let saved = settings.model_routes.routes.get(&purpose);
    *status = match saved {
        Some(route) => format!(
            "已为「{}」设置模型：{}",
            purpose.label(),
            route_display(route)
        ),
        None => format!("「{}」已恢复跟随默认", purpose.label()),
    };
}

fn clear_model_route(
    settings: &mut view::SettingsDialog,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    purpose: blora_runtime::ModelPurpose,
    status: &mut String,
) {
    match preferences.set_model_route(purpose, "", "") {
        Ok(()) => {
            settings.model_routes.routes.remove(&purpose);
            settings.model_routes.loaded = true;
            *status = format!("「{}」已恢复跟随默认", purpose.label());
        }
        Err(error) => {
            *status = format!("恢复「{}」默认模型失败：{error}", purpose.label());
            if let Ok(routes) = preferences.model_routes() {
                settings.model_routes.routes = routes;
            }
        }
    }
}

fn clear_all_model_routes(
    settings: &mut view::SettingsDialog,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    status: &mut String,
) {
    match preferences.clear_model_routes() {
        Ok(()) => {
            settings.model_routes.routes.clear();
            settings.model_routes.loaded = true;
            *status = "全部功能已恢复跟随默认模型".to_owned();
        }
        Err(error) => {
            *status = format!("恢复全部默认模型失败：{error}");
            if let Ok(routes) = preferences.model_routes() {
                settings.model_routes.routes = routes;
            }
        }
    }
}

fn display_model_text(provider: &str, model: &str) -> String {
    if model.trim().is_empty() {
        String::new()
    } else {
        crate::view::pretty_model_label(model, provider)
    }
}

pub(crate) fn apply_new_session_ui_defaults(
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    permission: &mut PermissionMode,
    confirmed: &mut PermissionMode,
    provider: &mut String,
    model: &mut String,
) -> Option<blora_types::Mode> {
    let defaults = preferences.new_session_defaults().ok()?;
    let mode = blora_types::Mode::parse(defaults.mode.trim()).ok();
    if let Some(perm) = blora_policy::PermissionMode::parse(defaults.permission_mode.trim()) {
        *permission = perm;
        *confirmed = perm;
    }
    if !defaults.model.trim().is_empty() && !defaults.provider.trim().is_empty() {
        *provider = defaults.provider.trim().to_owned();
        *model = defaults.model.trim().to_owned();
    }
    mode
}

fn cycle_new_session_value(options: &[&str], current: &str, increase: bool) -> String {
    let index = options.iter().position(|v| *v == current).unwrap_or(0);
    let next = if increase {
        (index + 1) % options.len()
    } else {
        (index + options.len() - 1) % options.len()
    };
    options[next].to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DaemonAction {
    Refresh,
    SetShadowEvaluation(bool),
    LabelShadowEvaluation {
        candidate_id: String,
        verdict: String,
    },
    Restart,
    Stop {
        stop_running: bool,
    },
}

pub(crate) fn focus_mode() -> bool {
    FOCUS_MODE.load(Ordering::Relaxed)
}

pub(crate) fn image_protocol_label() -> &'static str {
    match IMAGE_PROTOCOL_MODE.load(Ordering::Relaxed) {
        1 => "kitty",
        2 => "unicode",
        3 => "off",
        _ => "auto",
    }
}

pub(crate) fn image_protocol_index(value: &str) -> Option<u8> {
    match value.trim() {
        "auto" => Some(0),
        "kitty" => Some(1),
        "unicode" => Some(2),
        "off" => Some(3),
        _ => None,
    }
}

pub(crate) fn set_image_protocol_index(index: u8) {
    IMAGE_PROTOCOL_MODE.store(index.min(3), Ordering::Relaxed);
}

pub(crate) fn set_inline_video_index(index: u8) {
    INLINE_VIDEO_MODE.store(index.clamp(1, 3), Ordering::Relaxed);
}

pub(crate) fn set_focus_mode(enabled: bool) {
    FOCUS_MODE.store(enabled, Ordering::Relaxed);
}

pub(crate) fn set_hide_empty_sessions(enabled: bool) {
    HIDE_EMPTY_SESSIONS.store(enabled, Ordering::Relaxed);
}

pub(crate) fn inline_video_pref_value() -> &'static str {
    match inline_video_mode() {
        crate::video::InlineVideoMode::Poster => "poster",
        crate::video::InlineVideoMode::Play => "play",
        crate::video::InlineVideoMode::Off => "off",
    }
}

pub(crate) fn image_protocol() -> crate::terminal_image::ImageProtocol {
    match image_protocol_label() {
        "kitty" => crate::terminal_image::ImageProtocol::Kitty,
        "unicode" => crate::terminal_image::ImageProtocol::Unicode,
        "off" => crate::terminal_image::ImageProtocol::Off,
        _ => crate::terminal_image::resolve_protocol(),
    }
}

pub(crate) fn inline_video_mode() -> crate::video::InlineVideoMode {
    match INLINE_VIDEO_MODE.load(Ordering::Relaxed) {
        1 => crate::video::InlineVideoMode::Poster,
        2 => crate::video::InlineVideoMode::Play,
        3 => crate::video::InlineVideoMode::Off,
        _ => match std::env::var("BLORA_INLINE_VIDEO")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "play" => crate::video::InlineVideoMode::Play,
            "off" => crate::video::InlineVideoMode::Off,
            _ => crate::video::InlineVideoMode::Poster,
        },
    }
}

pub(crate) fn inline_video_label() -> &'static str {
    match inline_video_mode() {
        crate::video::InlineVideoMode::Poster => "封面",
        crate::video::InlineVideoMode::Play => "内嵌播放",
        crate::video::InlineVideoMode::Off => "关闭",
    }
}

pub(crate) fn cycle_inline_video_mode() {
    let next = match inline_video_mode() {
        crate::video::InlineVideoMode::Poster => 2,
        crate::video::InlineVideoMode::Play => 3,
        crate::video::InlineVideoMode::Off => 1,
    };
    INLINE_VIDEO_MODE.store(next, Ordering::Relaxed);
}

pub(crate) fn user_message_tint() -> bool {
    USER_MESSAGE_TINT.load(Ordering::Relaxed)
}

pub(crate) fn markdown_block_spacing() -> bool {
    MARKDOWN_BLOCK_SPACING.load(Ordering::Relaxed)
}

pub(crate) fn hide_empty_sessions() -> bool {
    HIDE_EMPTY_SESSIONS.load(Ordering::Relaxed)
}

pub(crate) fn info_panel_bars() -> bool {
    INFO_PANEL_BARS.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputAction {
    Move(bool),
    NextPage,
    SelectPage(usize),
    Adjust(bool),
    SelectRow(usize),
    Confirm,
    Cancel,
    Back,
    Char(char),
    Backspace,
}

pub(super) fn open_from_pointer(
    hit: Option<&view::Hit>,
    stack: &mut crate::dialogs::DialogStack,
    dialog: &mut Option<view::SettingsDialog>,
) -> bool {
    if !matches!(hit, Some(view::Hit::SidebarSettings)) {
        return false;
    }
    *dialog = Some(view::SettingsDialog::new(0));
    stack.activate(crate::dialogs::DialogId::Settings);
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelRowAction {
    Select,
    Confirm,
    Clear,
}

pub(super) enum InputOutcome {
    Stay,
    Close,
    OpenOnboarding,
    Adjust { increase: bool },
    SaveNewSession,
    ClearModelRoute(blora_runtime::ModelPurpose),
    ClearModelRoutes,
    Daemon(DaemonAction),
}

impl InputAction {
    pub(super) fn key(key: KeyCode) -> Option<Self> {
        Some(match key {
            KeyCode::Up | KeyCode::Down => Self::Move(key == KeyCode::Down),
            KeyCode::Tab => Self::NextPage,
            KeyCode::Left | KeyCode::Right => Self::Adjust(key == KeyCode::Right),
            KeyCode::Enter => Self::Confirm,
            KeyCode::Esc => Self::Cancel,
            _ => return None,
        })
    }

    pub(super) fn key_for(key: KeyCode, network_page: bool, github_page: bool) -> Option<Self> {
        if network_page {
            match key {
                KeyCode::Char(ch) if ch.is_ascii_digit() => return Some(Self::Char(ch)),
                KeyCode::Backspace => return Some(Self::Backspace),
                _ => {}
            }
        } else if github_page {
            match key {
                KeyCode::Char(ch) => return Some(Self::Char(ch)),
                KeyCode::Backspace => return Some(Self::Backspace),
                _ => {}
            }
        }
        Self::key(key)
    }

    pub(super) fn key_for_dialog(
        key: KeyCode,
        dialog: Option<&view::SettingsDialog>,
    ) -> Option<Self> {
        Self::key_for(
            key,
            dialog.is_some_and(|d| d.page == crate::network_settings::PAGE),
            dialog.is_some_and(|d| d.page == crate::github_settings::PAGE),
        )
    }

    pub(super) fn hit(hit: Option<&view::Hit>) -> Option<Self> {
        Some(match hit? {
            view::Hit::SettingsTab(index) => Self::SelectPage(*index),
            view::Hit::SettingsRow(index) => Self::SelectRow(*index),
            view::Hit::SettingsBack => Self::Back,
            _ => return None,
        })
    }

    fn apply(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        if matches!(self, Self::Back) {
            return InputOutcome::Close;
        }
        if dialog.page == SETTINGS_DAEMON_PAGE {
            return self.apply_daemon(dialog);
        }
        if dialog.page == crate::web_settings::PAGE {
            return self.apply_web(dialog);
        }
        if dialog.page == crate::network_settings::PAGE {
            return self.apply_network(dialog);
        }
        if dialog.page == crate::update_settings::PAGE {
            return self.apply_update(dialog);
        }
        if dialog.page == NEW_SESSION_PAGE {
            return self.apply_new_session(dialog);
        }
        if dialog.page == MODEL_SETTINGS_PAGE {
            return self.apply_model_page(dialog);
        }
        if dialog.page == CHANNELS_SETTINGS_PAGE || dialog.page == GROUP_SETTINGS_PAGE {
            return match self {
                Self::NextPage => {
                    dialog.next_page(SETTINGS_PAGE_COUNT);
                    InputOutcome::Stay
                }
                Self::SelectPage(page) => {
                    dialog.select_page(page, SETTINGS_PAGE_COUNT);
                    InputOutcome::Stay
                }
                Self::Cancel => InputOutcome::Close,
                _ => InputOutcome::Stay,
            };
        }
        if dialog.page == crate::github_settings::PAGE {
            return self.apply_github(dialog);
        }
        let onboarding_row = |row| dialog.page == 0 && row == 2;
        match self {
            Self::Move(down) => dialog.move_selection(down, settings_page_len(dialog.page)),
            Self::NextPage => dialog.next_page(SETTINGS_PAGE_COUNT),
            Self::SelectPage(page) => dialog.select_page(page, SETTINGS_PAGE_COUNT),
            Self::Adjust(_) | Self::Confirm if onboarding_row(dialog.selected) => {
                return InputOutcome::OpenOnboarding;
            }
            Self::SelectRow(row) if onboarding_row(row) => return InputOutcome::OpenOnboarding,
            Self::SelectRow(row) => {
                dialog.select_row(row, settings_page_len(dialog.page));
                return InputOutcome::Adjust { increase: true };
            }
            Self::Adjust(increase) => return InputOutcome::Adjust { increase },
            Self::Confirm => return InputOutcome::Adjust { increase: true },
            Self::Cancel | Self::Back => return InputOutcome::Close,
            Self::Char(_) | Self::Backspace => (),
        }
        InputOutcome::Stay
    }

    fn apply_new_session(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        match self {
            Self::Move(down) => {
                dialog.move_selection(down, NEW_SESSION_ROWS);
                InputOutcome::Stay
            }
            Self::NextPage => {
                dialog.next_page(SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::SelectPage(page) => {
                dialog.select_page(page, SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::Cancel | Self::Back => InputOutcome::Close,
            Self::SelectRow(row) if row >= NEW_SESSION_ROWS => InputOutcome::Stay,
            Self::SelectRow(row) => {
                dialog.select_row(row, NEW_SESSION_ROWS);
                self.activate_new_session_row(dialog)
            }
            Self::Char(_) | Self::Backspace => InputOutcome::Stay,
            Self::Adjust(_) | Self::Confirm => self.activate_new_session_row(dialog),
        }
    }

    fn apply_model_page(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        match self {
            Self::Move(down) => {
                dialog.move_selection(down, MODEL_PAGE_ROWS);
                InputOutcome::Stay
            }
            Self::NextPage => {
                dialog.next_page(SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::SelectPage(page) => {
                dialog.select_page(page, SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::Cancel | Self::Back => InputOutcome::Close,
            Self::Char(_) | Self::Backspace => InputOutcome::Stay,
            Self::SelectRow(row) if row >= MODEL_PAGE_ROWS => InputOutcome::Stay,
            Self::SelectRow(row) => {
                dialog.select_row(row, MODEL_PAGE_ROWS);
                self.activate_model_row(dialog, ModelRowAction::Select)
            }
            Self::Adjust(false) => self.activate_model_row(dialog, ModelRowAction::Clear),
            Self::Adjust(true) | Self::Confirm => {
                self.activate_model_row(dialog, ModelRowAction::Confirm)
            }
        }
    }

    fn activate_model_row(
        self,
        dialog: &mut view::SettingsDialog,
        action: ModelRowAction,
    ) -> InputOutcome {
        let row = dialog.selected;
        if row < MODEL_CURRENT_ROWS {
            return match action {
                ModelRowAction::Clear => InputOutcome::Adjust { increase: false },
                ModelRowAction::Confirm | ModelRowAction::Select => {
                    InputOutcome::Adjust { increase: true }
                }
            };
        }
        if row == MODEL_RESET_ALL_ROW {
            return match action {
                ModelRowAction::Confirm => InputOutcome::ClearModelRoutes,
                ModelRowAction::Clear | ModelRowAction::Select => InputOutcome::Stay,
            };
        }
        let Some(purpose) = model_row_purpose(row) else {
            return InputOutcome::Stay;
        };
        match action {
            ModelRowAction::Clear => InputOutcome::ClearModelRoute(purpose),
            ModelRowAction::Confirm | ModelRowAction::Select => {
                // Open the provider/model picker dialog on top of the settings page; the chosen
                // model is written back via `apply_picked_model_route`.
                dialog.model_routes.picking = Some(purpose);
                InputOutcome::Stay
            }
        }
    }

    fn activate_new_session_row(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        let increase = !matches!(self, Self::Adjust(false));
        match dialog.selected {
            0 => {
                // Open the provider/model picker dialog on top of the settings page; the chosen
                // model is written back via `apply_picked_new_session_model`.
                dialog.new_session.picking_model = true;
                InputOutcome::Stay
            }
            1 => {
                dialog.new_session.mode =
                    cycle_new_session_value(&NEW_SESSION_MODES, &dialog.new_session.mode, increase);
                InputOutcome::SaveNewSession
            }
            2 => {
                dialog.new_session.permission = cycle_new_session_value(
                    &NEW_SESSION_PERMISSIONS,
                    &dialog.new_session.permission,
                    increase,
                );
                InputOutcome::SaveNewSession
            }
            3 => {
                dialog.new_session.mode.clear();
                dialog.new_session.permission.clear();
                dialog.new_session.provider.clear();
                dialog.new_session.model.clear();
                dialog.new_session.picking_model = false;
                InputOutcome::SaveNewSession
            }
            _ => InputOutcome::Stay,
        }
    }

    fn apply_web(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        use crate::web_settings::{RELOAD, SAVE};
        if dialog.web_editor.saving || dialog.web_editor.submit {
            return InputOutcome::Stay;
        }
        match self {
            Self::Move(down) => dialog.move_selection(down, RELOAD + 1),
            Self::Cancel if dialog.web_dirty() => dialog.web_editor = Default::default(),
            Self::Cancel | Self::Back => return InputOutcome::Close,
            Self::NextPage | Self::SelectPage(_) if dialog.web_dirty() => (),
            Self::NextPage => dialog.next_page(SETTINGS_PAGE_COUNT),
            Self::SelectPage(page) => dialog.select_page(page, SETTINGS_PAGE_COUNT),
            Self::Adjust(forward) => dialog.adjust_web(forward),
            Self::SelectRow(row) if row > RELOAD => (),
            Self::Char(_) | Self::Backspace => (),
            Self::SelectRow(_) | Self::Confirm => {
                if let Self::SelectRow(row) = self {
                    dialog.selected = row;
                }
                if dialog.selected == RELOAD && dialog.web_status.is_some() {
                    dialog.web_session = None;
                    dialog.web_status = None;
                    dialog.web_editor = Default::default();
                } else if dialog.web_dirty() && (self == Self::Confirm || dialog.selected == SAVE) {
                    dialog.web_editor.submit = true;
                } else if dialog.selected < SAVE && self != Self::Confirm {
                    dialog.adjust_web(true);
                }
            }
        }
        InputOutcome::Stay
    }

    fn apply_update(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        use crate::update_settings::{
            ROW_APPLY, ROW_CHANNEL, ROW_CHECK, ROW_INTERVAL, ROW_MODE, ROW_ROLLBACK, ROWS,
        };
        match self {
            Self::Move(down) => {
                dialog.daemon_confirm = None;
                dialog.move_selection(down, ROWS);
                InputOutcome::Stay
            }
            Self::NextPage => {
                dialog.daemon_confirm = None;
                dialog.next_page(SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::SelectPage(page) => {
                dialog.daemon_confirm = None;
                dialog.select_page(page, SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::Adjust(forward)
                if matches!(dialog.selected, ROW_MODE | ROW_CHANNEL | ROW_INTERVAL) =>
            {
                dialog.daemon_confirm = None;
                if let Some(req) = dialog.apply_update_page_action(dialog.selected, forward, false)
                {
                    let _ = dialog.update_page.pending_request.replace(req);
                    dialog.update_page.busy = true;
                }
                InputOutcome::Stay
            }
            Self::Adjust(_) | Self::Char(_) | Self::Backspace => InputOutcome::Stay,
            Self::Cancel => {
                if dialog.daemon_confirm.take().is_some() {
                    InputOutcome::Stay
                } else {
                    InputOutcome::Close
                }
            }
            Self::Back => InputOutcome::Close,
            Self::SelectRow(row) if row < ROWS => {
                dialog.selected = row;
                if matches!(row, ROW_MODE | ROW_CHANNEL | ROW_INTERVAL) {
                    if let Some(req) = dialog.apply_update_page_action(row, true, true) {
                        dialog.update_page.pending_request = Some(req);
                    }
                } else if row == ROW_CHECK {
                    dialog.update_page.busy = true;
                    dialog.update_page.error = None;
                    dialog.update_page.pending_request =
                        Some(crate::update_settings::UpdateRequest::Check);
                } else if (row == ROW_APPLY || row == ROW_ROLLBACK)
                    && dialog.daemon_confirm == Some(row)
                {
                    dialog.daemon_confirm = None;
                    dialog.update_page.busy = true;
                    dialog.update_page.pending_request = Some(if row == ROW_APPLY {
                        crate::update_settings::UpdateRequest::Apply { force: false }
                    } else {
                        crate::update_settings::UpdateRequest::Rollback
                    });
                } else if row == ROW_APPLY || row == ROW_ROLLBACK {
                    dialog.daemon_confirm = Some(row);
                }
                InputOutcome::Stay
            }
            Self::Confirm | Self::SelectRow(_) => {
                let row = dialog.selected.min(ROWS - 1);
                if dialog.update_page.busy {
                    return InputOutcome::Stay;
                }
                if row == ROW_APPLY || row == ROW_ROLLBACK {
                    if dialog.daemon_confirm != Some(row) {
                        dialog.daemon_confirm = Some(row);
                        return InputOutcome::Stay;
                    }
                }
                dialog.daemon_confirm = None;
                match row {
                    ROW_MODE | ROW_CHANNEL | ROW_INTERVAL => {
                        if let Some(req) = dialog.apply_update_page_action(row, true, false) {
                            dialog.update_page.pending_request = Some(req);
                        }
                    }
                    ROW_CHECK => {
                        dialog.update_page.busy = true;
                        dialog.update_page.error = None;
                        dialog.update_page.pending_request =
                            Some(crate::update_settings::UpdateRequest::Check);
                    }
                    ROW_APPLY => {
                        dialog.update_page.busy = true;
                        dialog.update_page.error = None;
                        dialog.update_page.pending_request =
                            Some(crate::update_settings::UpdateRequest::Apply { force: false });
                    }
                    ROW_ROLLBACK => {
                        dialog.update_page.busy = true;
                        dialog.update_page.error = None;
                        dialog.update_page.pending_request =
                            Some(crate::update_settings::UpdateRequest::Rollback);
                    }
                    _ => {}
                }
                InputOutcome::Stay
            }
        }
    }

    fn apply_github(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        use crate::github_settings::ROWS;
        if dialog.github_editor.busy {
            if let Self::Move(down) = self {
                dialog.github_stop_input(false);
                dialog.move_selection(down, ROWS);
            }
            return InputOutcome::Stay;
        }
        match self {
            Self::Char(ch) => dialog.github_type_char(ch),
            Self::Backspace => dialog.github_backspace(),
            Self::Move(down) => {
                dialog.github_stop_input(false);
                dialog.move_selection(down, ROWS);
            }
            Self::Cancel if dialog.github_editor.input_editing() => {
                dialog.github_stop_input(false);
            }
            Self::Cancel | Self::Back => return InputOutcome::Close,
            Self::NextPage => {
                dialog.github_stop_input(false);
                dialog.next_page(SETTINGS_PAGE_COUNT);
            }
            Self::SelectPage(page) => {
                dialog.github_stop_input(false);
                dialog.select_page(page, SETTINGS_PAGE_COUNT);
            }
            Self::Adjust(forward) => dialog.github_adjust(forward),
            Self::SelectRow(row) => {
                dialog.github_stop_input(false);
                dialog.select_row(row, ROWS);
            }
            Self::Confirm => dialog.github_confirm(),
        }
        InputOutcome::Stay
    }

    fn apply_network(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        use crate::network_settings::{
            LAN_SESSIONS, NetworkAction, PAIRING, PORT, RATE_STATUS, RELOAD, RESTART, ROTATE, SAVE,
            TOKEN,
        };
        if dialog.network_editor.saving
            || dialog.network_editor.submit
            || dialog.network_editor.action_running
        {
            return InputOutcome::Stay;
        }
        match self {
            Self::Char(ch) => {
                dialog.daemon_confirm = None;
                dialog.type_network_port_char(ch);
                InputOutcome::Stay
            }
            Self::Backspace => {
                dialog.backspace_network_port();
                InputOutcome::Stay
            }
            Self::Move(down) => {
                dialog.daemon_confirm = None;
                dialog.stop_network_port_input(false);
                dialog.move_selection(down, crate::network_settings::ROWS);
                InputOutcome::Stay
            }
            Self::Cancel if dialog.port_editing() => {
                dialog.stop_network_port_input(false);
                InputOutcome::Stay
            }
            Self::Cancel if dialog.network_dirty() => {
                dialog.network_editor.draft = None;
                dialog.network_editor.saved = false;
                dialog.daemon_confirm = None;
                InputOutcome::Stay
            }
            Self::Cancel => {
                dialog.daemon_confirm = None;
                return InputOutcome::Close;
            }
            Self::Back => return InputOutcome::Close,
            Self::NextPage | Self::SelectPage(_)
                if dialog.network_dirty() || dialog.port_editing() =>
            {
                dialog.stop_network_port_input(false);
                InputOutcome::Stay
            }
            Self::NextPage => {
                dialog.daemon_confirm = None;
                dialog.next_page(SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::SelectPage(page) => {
                dialog.daemon_confirm = None;
                dialog.select_page(page, SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::Adjust(forward) => {
                dialog.daemon_confirm = None;
                if dialog.selected < crate::network_settings::FIELDS.len() {
                    dialog.adjust_network(forward);
                } else if dialog.selected == TOKEN && dialog.daemon.available {
                    dialog.network_editor.reveal_token = !dialog.network_editor.reveal_token;
                } else if dialog.selected == ROTATE && dialog.daemon.available {
                    dialog.toggle_network_rotate();
                }
                InputOutcome::Stay
            }
            Self::SelectRow(row) if row > RATE_STATUS => InputOutcome::Stay,
            action @ (Self::SelectRow(_) | Self::Confirm) => {
                if let Self::SelectRow(row) = action {
                    dialog.selected = row;
                }
                if !dialog.daemon.available {
                    return InputOutcome::Stay;
                }
                if dialog.port_editing() && dialog.selected != PORT {
                    dialog.stop_network_port_input(false);
                }
                match dialog.selected {
                    PORT => {
                        dialog.daemon_confirm = None;
                        dialog.begin_or_confirm_network_port();
                    }
                    row if row < crate::network_settings::FIELDS.len() => {
                        dialog.daemon_confirm = None;
                        dialog.adjust_network(true);
                    }
                    TOKEN => {
                        dialog.daemon_confirm = None;
                        dialog.network_editor.reveal_token = !dialog.network_editor.reveal_token;
                    }
                    ROTATE => {
                        dialog.daemon_confirm = None;
                        dialog.toggle_network_rotate();
                    }
                    SAVE => {
                        dialog.daemon_confirm = None;
                        dialog.stop_network_port_input(true);
                        if dialog.network_dirty() {
                            dialog.network_editor.submit = true;
                        }
                    }
                    RELOAD => {
                        dialog.daemon_confirm = None;
                        dialog.stop_network_port_input(false);
                        if dialog.network_status.is_some() {
                            dialog.network_editor.draft = None;
                            dialog.network_editor.reveal_token = false;
                            dialog.network_editor.saved = false;
                            dialog.network_editor.reload_requested = true;
                        }
                    }
                    RESTART => {
                        dialog.stop_network_port_input(false);
                        if dialog.network_dirty() {
                            dialog.daemon_confirm = None;
                        } else if dialog.daemon_confirm == Some(RESTART) {
                            dialog.daemon_confirm = None;
                            return InputOutcome::Daemon(DaemonAction::Restart);
                        } else {
                            dialog.daemon_confirm = Some(RESTART);
                        }
                    }
                    PAIRING => {
                        dialog.daemon_confirm = None;
                        dialog.request_network_action(NetworkAction::Pairing);
                    }
                    LAN_SESSIONS => {
                        if dialog.network_dirty() {
                            dialog.daemon_confirm = None;
                        } else if dialog.daemon_confirm == Some(LAN_SESSIONS) {
                            dialog.daemon_confirm = None;
                            dialog.request_network_action(NetworkAction::RevokeSessions);
                        } else {
                            dialog.daemon_confirm = Some(LAN_SESSIONS);
                        }
                    }
                    RATE_STATUS => {
                        if dialog.network_dirty() {
                            dialog.daemon_confirm = None;
                        } else if dialog.daemon_confirm == Some(RATE_STATUS) {
                            dialog.daemon_confirm = None;
                            dialog.request_network_action(NetworkAction::ClearFailures);
                        } else {
                            dialog.daemon_confirm = Some(RATE_STATUS);
                        }
                    }
                    _ => dialog.daemon_confirm = None,
                }
                InputOutcome::Stay
            }
        }
    }

    fn apply_daemon(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        let count = settings_page_len(SETTINGS_DAEMON_PAGE);
        match self {
            Self::Move(down) => {
                dialog.daemon_confirm = None;
                dialog.move_selection(down, count);
                InputOutcome::Stay
            }
            Self::NextPage => {
                dialog.daemon_confirm = None;
                dialog.next_page(SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::SelectPage(page) => {
                dialog.daemon_confirm = None;
                dialog.select_page(page, SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::SelectRow(row) => {
                let armed = dialog.daemon_confirm == Some(row);
                dialog.daemon_confirm = None;
                dialog.select_row(row, count);
                if row >= 10 {
                    let offset = row - 10;
                    if let Some(record) = dialog.daemon.shadow_evaluations.get(offset) {
                        return InputOutcome::Daemon(DaemonAction::LabelShadowEvaluation {
                            candidate_id: record.candidate_id.clone(),
                            verdict: cycle_shadow_verdict(record.human_verdict.as_deref(), true),
                        });
                    }
                    return InputOutcome::Stay;
                }
                if !dialog.daemon.available || dialog.daemon.loading {
                    return InputOutcome::Stay;
                }
                if row == 5 {
                    let enabled = !dialog.daemon.permission_shadow_evaluation;
                    return InputOutcome::Daemon(DaemonAction::SetShadowEvaluation(enabled));
                }
                match row {
                    6 => InputOutcome::Daemon(DaemonAction::Refresh),
                    7..=9 if armed => InputOutcome::Daemon(daemon_action_for_row(row)),
                    7..=9 => {
                        dialog.daemon_confirm = Some(row);
                        InputOutcome::Stay
                    }
                    _ => InputOutcome::Stay,
                }
            }
            Self::Adjust(forward) if dialog.selected >= 10 => {
                let offset = dialog.selected - 10;
                dialog
                    .daemon
                    .shadow_evaluations
                    .get(offset)
                    .map_or(InputOutcome::Stay, |record| {
                        InputOutcome::Daemon(DaemonAction::LabelShadowEvaluation {
                            candidate_id: record.candidate_id.clone(),
                            verdict: cycle_shadow_verdict(record.human_verdict.as_deref(), forward),
                        })
                    })
            }
            Self::Adjust(_) => InputOutcome::Stay,
            Self::Confirm if dialog.selected == 5 => InputOutcome::Daemon(
                DaemonAction::SetShadowEvaluation(!dialog.daemon.permission_shadow_evaluation),
            ),
            Self::Confirm if dialog.daemon.available && !dialog.daemon.loading => {
                let row = dialog.selected;
                match row {
                    5 => InputOutcome::Daemon(DaemonAction::SetShadowEvaluation(
                        !dialog.daemon.permission_shadow_evaluation,
                    )),
                    6 => InputOutcome::Daemon(DaemonAction::Refresh),
                    7..=9 => confirm_daemon_action(dialog, row, daemon_action_for_row(row)),
                    _ => InputOutcome::Stay,
                }
            }
            Self::Cancel => {
                if dialog.daemon_confirm.take().is_some() {
                    InputOutcome::Stay
                } else {
                    InputOutcome::Close
                }
            }
            Self::Back => InputOutcome::Close,
            Self::Confirm | Self::Char(_) | Self::Backspace => InputOutcome::Stay,
        }
    }
}

fn cycle_shadow_verdict(current: Option<&str>, forward: bool) -> String {
    let verdicts = ["allow", "deny", "ask"];
    let index = current.and_then(|value| verdicts.iter().position(|item| *item == value));
    let next = match (index, forward) {
        (Some(index), true) => (index + 1) % verdicts.len(),
        (Some(index), false) => (index + verdicts.len() - 1) % verdicts.len(),
        (None, true) => 0,
        (None, false) => verdicts.len() - 1,
    };
    verdicts[next].to_owned()
}

fn daemon_action_for_row(row: usize) -> DaemonAction {
    match row {
        7 => DaemonAction::Restart,
        9 => DaemonAction::Stop { stop_running: true },
        _ => DaemonAction::Stop {
            stop_running: false,
        },
    }
}

fn confirm_daemon_action(
    dialog: &mut view::SettingsDialog,
    row: usize,
    action: DaemonAction,
) -> InputOutcome {
    if dialog.daemon_confirm == Some(row) {
        dialog.daemon_confirm = None;
        InputOutcome::Daemon(action)
    } else {
        dialog.daemon_confirm = Some(row);
        InputOutcome::Stay
    }
}

pub(super) struct Values<'a> {
    pub reduce_motion: &'a mut bool,
    pub message_roles: &'a mut bool,
    pub permission: &'a mut PermissionMode,
    pub hide_tools: &'a mut bool,
    pub model: &'a mut String,
    pub provider: &'a mut String,
}

pub(super) fn handle_input(
    action: InputAction,
    slot: &mut Option<view::SettingsDialog>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: Values<'_>,
    status: &mut String,
    daemon_action: &mut Option<DaemonAction>,
) -> bool {
    let Some(dialog) = slot.as_mut() else {
        return false;
    };
    match action.apply(dialog) {
        InputOutcome::Stay => {}
        InputOutcome::Close => *slot = None,
        InputOutcome::OpenOnboarding => return true,
        InputOutcome::Daemon(DaemonAction::SetShadowEvaluation(enabled)) => {
            match preferences.set_permission_shadow_evaluation(enabled) {
                Ok(()) => {
                    dialog.daemon.permission_shadow_evaluation = enabled;
                    *status = format!(
                        "影子评估已{}，仅记录，不影响权限决定",
                        if enabled { "开启" } else { "关闭" }
                    );
                }
                Err(error) => *status = format!("保存设置失败：{error}"),
            }
        }
        InputOutcome::Daemon(DaemonAction::LabelShadowEvaluation {
            candidate_id,
            verdict,
        }) => match preferences.label_permission_shadow_evaluation(&candidate_id, &verdict) {
            Ok(()) => {
                if let Ok(records) = preferences.permission_shadow_evaluations() {
                    dialog.daemon.shadow_evaluations = records;
                }
                *status = format!("人工影子标签已记为 {verdict}");
            }
            Err(error) => *status = format!("标注失败：{error}"),
        },
        InputOutcome::Daemon(action) => *daemon_action = Some(action),
        InputOutcome::SaveNewSession => {
            save_new_session_editor(dialog, preferences, status);
        }
        InputOutcome::ClearModelRoute(purpose) => {
            clear_model_route(dialog, preferences, purpose, status);
        }
        InputOutcome::ClearModelRoutes => {
            clear_all_model_routes(dialog, preferences, status);
        }
        InputOutcome::Adjust { increase } => {
            if let Err(error) = apply_settings_row(
                preferences,
                values.reduce_motion,
                values.message_roles,
                dialog.page,
                dialog.selected,
                increase,
                values.permission,
                values.hide_tools,
                values.model,
                values.provider,
            ) {
                *status = format!("保存设置失败：{error}");
            }
        }
    }
    false
}

pub(super) fn dispatch_input(
    action: InputAction,
    top: Option<crate::dialogs::DialogId>,
    slot: &mut Option<view::SettingsDialog>,
    stack: &mut crate::dialogs::DialogStack,
    onboarding: &mut Option<crate::onboarding::Onboarding>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: Values<'_>,
    status: &mut String,
    _persist_permission: bool,
    _display_preferences: &dyn display_preferences::DisplayPreferencesBackend,
) -> bool {
    let mut daemon_action = None;
    dispatch_input_with(
        action,
        top,
        slot,
        stack,
        onboarding,
        preferences,
        &mut Values {
            reduce_motion: values.reduce_motion,
            message_roles: values.message_roles,
            permission: values.permission,
            hide_tools: values.hide_tools,
            model: values.model,
            provider: values.provider,
        },
        status,
        &mut daemon_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_input_with(
    action: InputAction,
    top: Option<crate::dialogs::DialogId>,
    slot: &mut Option<view::SettingsDialog>,
    stack: &mut crate::dialogs::DialogStack,
    onboarding: &mut Option<crate::onboarding::Onboarding>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: &mut Values<'_>,
    status: &mut String,
    daemon_action: &mut Option<DaemonAction>,
) -> bool {
    if top != Some(crate::dialogs::DialogId::Settings) || slot.is_none() {
        return false;
    }
    if let Some(dialog) = slot.as_mut()
        && dialog.page == SETTINGS_DAEMON_PAGE
        && let Ok(enabled) = preferences.permission_shadow_evaluation()
    {
        dialog.daemon.permission_shadow_evaluation = enabled;
        if let Ok(records) = preferences.permission_shadow_evaluations() {
            dialog.daemon.shadow_evaluations = records;
        }
    }
    if handle_input(
        action,
        slot,
        preferences,
        Values {
            reduce_motion: values.reduce_motion,
            message_roles: values.message_roles,
            permission: values.permission,
            hide_tools: values.hide_tools,
            model: values.model,
            provider: values.provider,
        },
        status,
        daemon_action,
    ) {
        stack.activate(crate::dialogs::DialogId::Onboarding);
        *onboarding = Some(crate::onboarding::Onboarding::new(false));
    } else if let Some(dialog) = slot.as_mut()
        && dialog.page == NEW_SESSION_PAGE
        && !dialog.new_session.loaded
    {
        dialog.new_session.loaded = true;
        if let Ok(defaults) = preferences.new_session_defaults() {
            dialog.new_session.apply_defaults(&defaults);
        }
    }
    if let Some(dialog) = slot.as_mut()
        && dialog.page == MODEL_SETTINGS_PAGE
        && !dialog.model_routes.loaded
    {
        dialog.model_routes.loaded = true;
        if let Ok(routes) = preferences.model_routes() {
            dialog.model_routes.routes = routes;
        }
    }
    true
}

pub(super) fn dispatch_pointer(
    hit: Option<&view::Hit>,
    top: Option<crate::dialogs::DialogId>,
    slot: &mut Option<view::SettingsDialog>,
    stack: &mut crate::dialogs::DialogStack,
    onboarding: &mut Option<crate::onboarding::Onboarding>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: Values<'_>,
    status: &mut String,
    _persist_permission: bool,
    _display_preferences: &dyn display_preferences::DisplayPreferencesBackend,
) -> bool {
    let mut daemon_action = None;
    dispatch_pointer_with(
        hit,
        top,
        slot,
        stack,
        onboarding,
        preferences,
        &mut Values {
            reduce_motion: values.reduce_motion,
            message_roles: values.message_roles,
            permission: values.permission,
            hide_tools: values.hide_tools,
            model: values.model,
            provider: values.provider,
        },
        status,
        &mut daemon_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_pointer_with(
    hit: Option<&view::Hit>,
    top: Option<crate::dialogs::DialogId>,
    slot: &mut Option<view::SettingsDialog>,
    stack: &mut crate::dialogs::DialogStack,
    onboarding: &mut Option<crate::onboarding::Onboarding>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: &mut Values<'_>,
    status: &mut String,
    daemon_action: &mut Option<DaemonAction>,
) -> bool {
    let Some(action) = InputAction::hit(hit) else {
        return false;
    };
    dispatch_input_with(
        action,
        top,
        slot,
        stack,
        onboarding,
        preferences,
        values,
        status,
        daemon_action,
    )
}

pub(crate) fn settings_page_len(page: usize) -> usize {
    match page {
        0 => 3,
        1 => 8,
        MODEL_SETTINGS_PAGE => MODEL_PAGE_ROWS,
        crate::web_settings::PAGE => crate::web_settings::ROWS,
        crate::network_settings::PAGE => crate::network_settings::ROWS,
        crate::github_settings::PAGE => crate::github_settings::ROWS,
        SETTINGS_DAEMON_PAGE => 13,
        crate::update_settings::PAGE => crate::update_settings::ROWS,
        CHANNELS_SETTINGS_PAGE => 24,
        NEW_SESSION_PAGE => NEW_SESSION_ROWS,
        GROUP_SETTINGS_PAGE => 24,
        _ => 4,
    }
}

fn save_new_session_editor(
    dialog: &mut view::SettingsDialog,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    status: &mut String,
) {
    match preferences.save_new_session_defaults(&dialog.new_session.as_defaults()) {
        Ok(saved) => {
            dialog.new_session.apply_defaults(&saved);
            dialog.new_session.loaded = true;
            *status = "新对话默认值已保存".to_owned();
        }
        Err(error) => {
            *status = format!("保存新对话默认设置失败：{error}");
            if let Ok(current) = preferences.new_session_defaults() {
                dialog.new_session.apply_defaults(&current);
            }
        }
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn web_settings_are_explicit_versioned_and_workspace_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let create = |path: &std::path::Path| {
            crate::create_session(&runtime, path, blora_types::Mode::Code, None).unwrap()
        };
        let session = create(dir.path());
        let mut dialog = view::SettingsDialog::new(crate::web_settings::PAGE);
        dialog.web_session = Some(session.clone());
        dialog.finish_web(Ok(runtime.web_access_status(&session).unwrap()));
        assert_eq!(dialog.web_rows(0).len(), settings_page_len(dialog.page));
        InputAction::Adjust(false).apply(&mut dialog);
        assert!(dialog.web_dirty());
        assert!(dialog.take_web_update().is_none());
        InputAction::Cancel.apply(&mut dialog);
        assert!(!dialog.web_dirty());
        for row in 0..=1 {
            dialog.selected = row;
            if dialog.web_rows(0)[row].1 == "继承策略" {
                InputAction::Adjust(true).apply(&mut dialog);
            } else {
                assert_eq!(dialog.web_rows(0)[row].1, "启用 · 先询问");
                InputAction::Adjust(false).apply(&mut dialog);
            }
        }
        for row in 2..=crate::web_settings::SAVE {
            InputAction::SelectRow(row).apply(&mut dialog);
        }
        let update = dialog.take_web_update().unwrap();
        assert_eq!(
            update,
            serde_json::json!({"version":0,"search":"deny","fetch":"deny","backend":"hosted","background":true,"fallback":true})
        );
        InputAction::Confirm.apply(&mut dialog);
        assert!(dialog.take_web_update().is_none());
        dialog.finish_web(Ok(runtime.set_web_access(&session, &update).unwrap()));
        assert!(dialog.web_editor.saved);
        assert_eq!(
            runtime.web_access_status(&create(dir.path())).unwrap()["backend"],
            "hosted"
        );
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            runtime.web_access_status(&create(other.path())).unwrap()["backend"],
            "auto"
        );
        InputAction::Move(false).apply(&mut dialog);
        InputAction::Adjust(false).apply(&mut dialog);
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(dialog.take_web_update().unwrap()["version"], 1);
        dialog.finish_web(Err("conflict".into()));
        assert!(!dialog.web_editor.saved);
        InputAction::SelectRow(crate::web_settings::RELOAD).apply(&mut dialog);
        assert!(dialog.web_session.is_none());
    }

    #[test]
    fn sidebar_pointer_open_commits_settings_and_stack_atomically() {
        let mut stack = crate::dialogs::DialogStack::default();
        let mut dialog = None;
        assert!(!open_from_pointer(
            Some(&view::Hit::ProviderTarget),
            &mut stack,
            &mut dialog,
        ));
        assert!(dialog.is_none());
        assert_eq!(stack.top(), None);
        assert!(open_from_pointer(
            Some(&view::Hit::SidebarSettings),
            &mut stack,
            &mut dialog,
        ));
        assert_eq!(stack.top(), Some(crate::dialogs::DialogId::Settings));
        assert_eq!(dialog.unwrap().selected, 0);
    }

    #[test]
    fn settings_back_hit_closes_settings_page() {
        let mut dialog = view::SettingsDialog::new(crate::settings::CHANNELS_SETTINGS_PAGE);
        let action = InputAction::hit(Some(&view::Hit::SettingsBack));
        assert!(matches!(action, Some(InputAction::Back)));
        assert!(matches!(
            action.unwrap().apply(&mut dialog),
            InputOutcome::Close
        ));
    }

    #[test]
    fn onboarding_activation_does_not_change_settings_selection() {
        let mut dialog = view::SettingsDialog {
            selected: 1,
            ..view::SettingsDialog::new(0)
        };
        let action = InputAction::hit(Some(&view::Hit::SettingsRow(2))).unwrap();
        assert!(matches!(
            action.apply(&mut dialog),
            InputOutcome::OpenOnboarding
        ));
        assert_eq!(dialog.selected, 1);
        InputAction::SelectRow(1).apply(&mut dialog);
        assert_eq!(dialog.selected, 1);
        InputAction::Move(true).apply(&mut dialog);
        assert_eq!(dialog.selected, 2);
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::OpenOnboarding
        ));
        assert!(matches!(
            InputAction::Adjust(false).apply(&mut dialog),
            InputOutcome::OpenOnboarding
        ));
        InputAction::NextPage.apply(&mut dialog);
        assert_eq!((dialog.page, dialog.selected), (1, 0));
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Adjust { increase: true }
        ));
    }

    #[test]
    fn settings_dispatch_gates_modal_and_commits_onboarding_transition() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut settings = Some(view::SettingsDialog::new(0));
        let mut stack = crate::dialogs::DialogStack::default();
        stack.activate(crate::dialogs::DialogId::Settings);
        let mut onboarding = None;
        let mut status = String::new();
        let mut reduce_motion = false;
        let mut message_roles = true;
        let mut permission = PermissionMode::Ask;
        let mut hide_tools = false;
        let mut model = String::new();
        let mut provider = String::new();
        assert!(!dispatch_input(
            InputAction::SelectRow(2),
            Some(crate::dialogs::DialogId::Git),
            &mut settings,
            &mut stack,
            &mut onboarding,
            &runtime,
            Values {
                reduce_motion: &mut reduce_motion,
                message_roles: &mut message_roles,
                permission: &mut permission,
                hide_tools: &mut hide_tools,
                model: &mut model,
                provider: &mut provider,
            },
            &mut status,
            true,
            &runtime,
        ));
        assert!(onboarding.is_none());
        assert!(dispatch_input(
            InputAction::SelectRow(2),
            Some(crate::dialogs::DialogId::Settings),
            &mut settings,
            &mut stack,
            &mut onboarding,
            &runtime,
            Values {
                reduce_motion: &mut reduce_motion,
                message_roles: &mut message_roles,
                permission: &mut permission,
                hide_tools: &mut hide_tools,
                model: &mut model,
                provider: &mut provider,
            },
            &mut status,
            true,
            &runtime,
        ));
        assert_eq!(stack.top(), Some(crate::dialogs::DialogId::Onboarding));
        assert!(onboarding.is_some());
        assert_eq!(settings.as_ref().unwrap().selected, 0);
    }

    #[test]
    fn daemon_stop_requires_a_second_enter_and_escape_cancels_it() {
        let mut dialog = view::SettingsDialog::with_daemon(3, "127.0.0.1:8787".to_owned());
        dialog.selected = 8;
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Stay
        ));
        assert_eq!(dialog.daemon_confirm, Some(8));
        assert!(matches!(
            InputAction::Cancel.apply(&mut dialog),
            InputOutcome::Stay
        ));
        assert_eq!(dialog.daemon_confirm, None);
        assert!(matches!(
            InputAction::Cancel.apply(&mut dialog),
            InputOutcome::Close
        ));
        InputAction::Confirm.apply(&mut dialog);
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Daemon(DaemonAction::Stop {
                stop_running: false
            })
        ));
        assert_eq!(dialog.daemon_confirm, None);
    }

    #[test]
    fn daemon_actions_are_ignored_when_the_tui_has_no_client() {
        let mut dialog = view::SettingsDialog::new(SETTINGS_DAEMON_PAGE);
        dialog.selected = 7;
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Stay
        ));
        assert_eq!(dialog.daemon_confirm, None);
    }

    #[test]
    fn daemon_page_refresh_and_restart_dispatch_actions() {
        let mut dialog = view::SettingsDialog::with_daemon(SETTINGS_DAEMON_PAGE, "x".to_owned());
        dialog.selected = 6;
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Daemon(DaemonAction::Refresh)
        ));
        dialog.selected = 7;
        InputAction::Confirm.apply(&mut dialog);
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Daemon(DaemonAction::Restart)
        ));
        assert_eq!(settings_page_len(SETTINGS_DAEMON_PAGE), 13);
    }

    #[test]
    fn shadow_settings_toggle_and_label_rows_dispatch_without_approval() {
        let mut dialog = view::SettingsDialog::with_daemon(SETTINGS_DAEMON_PAGE, "x".to_owned());
        dialog.selected = 5;
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Daemon(DaemonAction::SetShadowEvaluation(true))
        ));
        dialog
            .daemon
            .shadow_evaluations
            .push(crate::daemon_client::PermissionShadowEvaluation {
                candidate_id: "0123456789abcdef".to_owned(),
                capability: "shell".to_owned(),
                shadow_verdict: "ask".to_owned(),
                human_verdict: None,
                provider: "p".to_owned(),
                model: "m".to_owned(),
                elapsed_ms: 1,
                policy_version: 1,
                created_at: "now".to_owned(),
            });
        dialog.selected = 10;
        assert!(
            matches!(InputAction::Adjust(true).apply(&mut dialog), InputOutcome::Daemon(DaemonAction::LabelShadowEvaluation { verdict, .. }) if verdict == "allow")
        );
    }

    #[test]
    fn moving_selection_clears_pending_daemon_confirmation() {
        let mut dialog = view::SettingsDialog::with_daemon(SETTINGS_DAEMON_PAGE, "x".to_owned());
        dialog.selected = 8;
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(dialog.daemon_confirm, Some(8));
        InputAction::Move(false).apply(&mut dialog);
        assert_eq!(dialog.daemon_confirm, None);
        assert_eq!(dialog.selected, 7);
    }

    #[test]
    fn network_settings_editor_enforces_invariants_and_builds_versioned_update() {
        use crate::network_settings::{PAGE, RELOAD, RESTART, ROTATE, ROWS, SAVE, TOKEN};
        let mut dialog = view::SettingsDialog::with_daemon(PAGE, "127.0.0.1:8787".to_owned());
        dialog.finish_network(Ok(serde_json::json!({
            "version": 0,
            "listen_scope": "loopback",
            "port": 0,
            "auth_required": true,
            "rate_limit": true,
            "token": null,
            "token_preview": null,
            "active_bind": "127.0.0.1:43210",
            "restart_required": false,
            "lan_urls": []
        })));
        assert_eq!(dialog.network_rows(0).len(), ROWS);
        dialog.selected = 1;
        InputAction::Adjust(true).apply(&mut dialog);
        assert_eq!(dialog.network_rows(0)[1].1, "8787");
        assert!(dialog.network_dirty());
        dialog.selected = 0;
        InputAction::Adjust(true).apply(&mut dialog);
        assert_eq!(dialog.network_rows(0)[0].1, "局域网 (所有网卡)");
        assert_eq!(dialog.network_rows(0)[2].1, "开启（必需）");
        dialog.selected = 2;
        InputAction::Adjust(true).apply(&mut dialog);
        assert_eq!(dialog.network_rows(0)[0].1, "仅本机 (127.0.0.1)");
        assert_eq!(dialog.network_rows(0)[2].1, "关闭（仅回环）");
        dialog.selected = TOKEN;
        InputAction::Confirm.apply(&mut dialog);
        assert!(dialog.network_editor.reveal_token);
        dialog.selected = ROTATE;
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(dialog.network_rows(0)[TOKEN].1, "保存后重新生成");
        dialog.selected = SAVE;
        InputAction::Confirm.apply(&mut dialog);
        let update = dialog.take_network_update().unwrap();
        assert_eq!(update["version"], 0);
        assert_eq!(update["rotate_token"], true);
        assert_eq!(update["listen_scope"], "loopback");
        assert_eq!(update["auth_required"], false);
        assert_eq!(update["port"], 8787);
        assert!(dialog.network_editor.saving);
        assert!(
            dialog.network_rows(0)[SAVE]
                .1
                .contains(crate::view::spinner(0))
        );
        dialog.finish_network(Ok(serde_json::json!({
            "version": 1,
            "listen_scope": "loopback",
            "port": 8787,
            "auth_required": false,
            "rate_limit": true,
            "token": "bld_new",
            "token_preview": "bld_…new",
            "restart_required": false,
            "lan_urls": []
        })));
        assert!(dialog.network_editor.saved);
        dialog.selected = RELOAD;
        InputAction::Confirm.apply(&mut dialog);
        assert!(dialog.take_network_reload());
        assert!(dialog.network_status.is_none());
        dialog.finish_network(Ok(serde_json::json!({
            "version": 1,
            "listen_scope": "lan",
            "port": 8787,
            "auth_required": true,
            "rate_limit": true,
            "token": "bld_new",
            "token_preview": "bld_…new",
            "restart_required": true,
            "lan_urls": ["http://192.0.2.1:8787"]
        })));
        dialog.selected = RESTART;
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Stay
        ));
        assert_eq!(dialog.daemon_confirm, Some(RESTART));
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Daemon(DaemonAction::Restart)
        ));
    }

    #[test]
    fn new_session_page_persists_model_mode_and_permission() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut slot = Some(view::SettingsDialog::new(NEW_SESSION_PAGE));
        let mut stack = crate::dialogs::DialogStack::default();
        stack.activate(crate::dialogs::DialogId::Settings);
        let mut onboarding = None;
        let mut status = String::new();
        let mut reduce_motion = false;
        let mut message_roles = true;
        let mut permission = PermissionMode::Auto;
        let mut hide_tools = false;
        let mut model = String::new();
        let mut provider = String::new();
        macro_rules! step {
            ($action:expr) => {{
                assert!(dispatch_input_with(
                    $action,
                    Some(crate::dialogs::DialogId::Settings),
                    &mut slot,
                    &mut stack,
                    &mut onboarding,
                    &runtime,
                    &mut Values {
                        reduce_motion: &mut reduce_motion,
                        message_roles: &mut message_roles,
                        permission: &mut permission,
                        hide_tools: &mut hide_tools,
                        model: &mut model,
                        provider: &mut provider,
                    },
                    &mut status,
                    &mut None,
                ));
            }};
        }
        // Lazy load triggers on first interaction with page 7.
        step!(InputAction::Move(true));
        assert!(slot.as_ref().unwrap().new_session.loaded);
        // Select mode row and cycle forward once: "" -> "code" -> "work".
        step!(InputAction::SelectRow(1));
        step!(InputAction::Adjust(true));
        assert_eq!(runtime.new_session_defaults().unwrap().mode, "work");
        // Select permission row and cycle forward once: "" -> "auto" -> "acceptEdits".
        step!(InputAction::SelectRow(2));
        step!(InputAction::Adjust(true));
        assert_eq!(
            runtime.new_session_defaults().unwrap().permission_mode,
            "acceptEdits"
        );
        // Model row: Enter opens the model picker dialog instead of typing a name.
        step!(InputAction::SelectRow(0));
        assert!(slot.as_ref().unwrap().new_session.picking_model);
        assert_eq!(
            InputAction::key_for_dialog(KeyCode::Char('x'), slot.as_ref()),
            None,
            "new-session page must not capture raw characters for model text input"
        );
        apply_picked_new_session_model(
            slot.as_mut().unwrap(),
            &runtime,
            "crewrouter",
            "gpt-5",
            &mut status,
        );
        assert!(!slot.as_ref().unwrap().new_session.picking_model);
        let saved = runtime.new_session_defaults().unwrap();
        assert_eq!(saved.provider, "crewrouter");
        assert_eq!(saved.model, "gpt-5");
        assert_eq!(
            slot.as_ref().unwrap().new_session.model_display(),
            "CrewRouter/gpt-5"
        );
        assert!(
            status.contains("默认模型已设为 CrewRouter/gpt-5"),
            "{status}"
        );
        // A model id containing a slash (CrewRouter style) round-trips intact.
        apply_picked_new_session_model(
            slot.as_mut().unwrap(),
            &runtime,
            "crewrouter",
            "anthropic/claude-sonnet-4",
            &mut status,
        );
        let slashed = runtime.new_session_defaults().unwrap();
        assert_eq!(slashed.provider, "crewrouter");
        assert_eq!(slashed.model, "anthropic/claude-sonnet-4");
        assert_eq!(
            slot.as_ref().unwrap().new_session.model_display(),
            "CrewRouter/anthropic/claude-sonnet-4"
        );
        // Picking a model from a saved provider is stored with its provider.
        apply_picked_new_session_model(
            slot.as_mut().unwrap(),
            &runtime,
            "openai",
            "gpt-4o",
            &mut status,
        );
        let saved = runtime.new_session_defaults().unwrap();
        assert_eq!(saved.provider, "openai");
        assert_eq!(saved.model, "gpt-4o");
        // Reset row clears all overrides.
        step!(InputAction::SelectRow(3));
        assert_eq!(
            runtime.new_session_defaults().unwrap(),
            blora_storage::NewSessionDefaults::default()
        );
        assert_eq!(settings_page_len(NEW_SESSION_PAGE), 4);
    }

    #[test]
    fn model_page_sets_clears_and_clears_all_purpose_routes() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut slot = Some(view::SettingsDialog::new(MODEL_SETTINGS_PAGE));
        let mut stack = crate::dialogs::DialogStack::default();
        stack.activate(crate::dialogs::DialogId::Settings);
        let mut onboarding = None;
        let mut status = String::new();
        let mut reduce_motion = false;
        let mut message_roles = true;
        let mut permission = PermissionMode::Auto;
        let mut hide_tools = false;
        let mut model = String::new();
        let mut provider = String::new();
        macro_rules! step {
            ($action:expr) => {{
                assert!(dispatch_input_with(
                    $action,
                    Some(crate::dialogs::DialogId::Settings),
                    &mut slot,
                    &mut stack,
                    &mut onboarding,
                    &runtime,
                    &mut Values {
                        reduce_motion: &mut reduce_motion,
                        message_roles: &mut message_roles,
                        permission: &mut permission,
                        hide_tools: &mut hide_tools,
                        model: &mut model,
                        provider: &mut provider,
                    },
                    &mut status,
                    &mut None,
                ));
            }};
        }
        let subagent_row = MODEL_CURRENT_ROWS;
        let status_row = MODEL_RESET_ALL_ROW + 1;
        assert_eq!(settings_page_len(MODEL_SETTINGS_PAGE), MODEL_PAGE_ROWS);
        assert_eq!(status_row, MODEL_PAGE_ROWS);

        // First interaction lazily loads routes from the backend.
        step!(InputAction::Move(true));
        assert!(slot.as_ref().unwrap().model_routes.loaded);

        // Enter on a purpose row requests the model picker for that purpose.
        step!(InputAction::SelectRow(subagent_row));
        assert_eq!(
            slot.as_ref().unwrap().picking_model_target(),
            Some(ModelPickTarget::Purpose(
                blora_runtime::ModelPurpose::Subagent
            ))
        );
        apply_picked_settings_model(
            slot.as_mut().unwrap(),
            &runtime,
            "crewrouter",
            "anthropic/claude-sonnet-4",
            &mut status,
        );
        assert_eq!(slot.as_ref().unwrap().picking_model_target(), None);
        let saved = runtime
            .model_route(blora_runtime::ModelPurpose::Subagent)
            .unwrap()
            .unwrap();
        assert_eq!(saved.provider, "crewrouter");
        assert_eq!(saved.model, "anthropic/claude-sonnet-4");
        assert!(status.contains("子代理"), "{status}");
        assert_eq!(
            slot.as_ref()
                .unwrap()
                .model_routes
                .route_display(blora_runtime::ModelPurpose::Subagent),
            "CrewRouter / anthropic/claude-sonnet-4"
        );

        // A second purpose row can be configured independently.
        let title_row = MODEL_CURRENT_ROWS + 1;
        step!(InputAction::SelectRow(title_row));
        step!(InputAction::Confirm);
        assert_eq!(
            slot.as_ref().unwrap().picking_model_target(),
            Some(ModelPickTarget::Purpose(blora_runtime::ModelPurpose::Title))
        );
        apply_picked_settings_model(
            slot.as_mut().unwrap(),
            &runtime,
            "openai",
            "gpt-4.1-mini",
            &mut status,
        );
        assert_eq!(runtime.model_routes().unwrap().len(), 2);

        // Left arrow clears the selected purpose back to following the default.
        step!(InputAction::SelectRow(subagent_row));
        step!(InputAction::Adjust(false));
        assert!(
            runtime
                .model_route(blora_runtime::ModelPurpose::Subagent)
                .unwrap()
                .is_none()
        );
        assert_eq!(runtime.model_routes().unwrap().len(), 1);
        assert_eq!(
            slot.as_ref()
                .unwrap()
                .model_routes
                .route_display(blora_runtime::ModelPurpose::Subagent),
            "跟随默认"
        );

        // The reset-all row clears every remaining route.
        step!(InputAction::SelectRow(MODEL_RESET_ALL_ROW));
        step!(InputAction::Confirm);
        assert!(runtime.model_routes().unwrap().is_empty());
        assert!(slot.as_ref().unwrap().model_routes.routes.is_empty());

        // Esc cancels a pending pick without touching the stored route.
        step!(InputAction::SelectRow(subagent_row));
        assert!(slot.as_ref().unwrap().picking_model_target().is_some());
        cancel_settings_model_pick(slot.as_mut().unwrap());
        assert_eq!(slot.as_ref().unwrap().picking_model_target(), None);
    }

    #[test]
    fn local_tui_network_page_is_unavailable_without_daemon() {
        let mut dialog = view::SettingsDialog::new(crate::network_settings::PAGE);
        assert!(!dialog.daemon.available);
        dialog.selected = 0;
        assert!(matches!(
            InputAction::Adjust(true).apply(&mut dialog),
            InputOutcome::Stay
        ));
        assert!(!dialog.network_dirty());
        assert!(
            dialog.network_rows(0)[crate::network_settings::SAVE]
                .1
                .contains("仅 Daemon 模式")
        );
        assert_eq!(
            settings_page_len(crate::network_settings::PAGE),
            crate::network_settings::ROWS
        );
    }
}

pub(super) fn apply_settings_row(
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    reduce_motion: &mut bool,
    message_roles: &mut bool,
    page: usize,
    selected: usize,
    increase: bool,
    permission_mode: &mut PermissionMode,
    hide_tools: &mut bool,
    model: &mut String,
    provider: &mut String,
) -> Result<()> {
    use crate::appearance_prefs;
    match (page, selected) {
        (1, 0) => {
            let palettes = theme::Palette::ALL;
            let current = palettes
                .iter()
                .position(|item| *item == theme::palette())
                .unwrap_or(0);
            let next = if increase {
                (current + 1) % palettes.len()
            } else {
                (current + palettes.len() - 1) % palettes.len()
            };
            let pref = theme::ThemePref {
                palette: palettes[next],
                scheme: theme::scheme(),
            };
            crate::appearance_prefs::save_theme(preferences, pref)
                .map_err(blora_types::BloraError::Other)?;
            theme::set_pref(pref);
        }
        (1, 1) => {
            let schemes = [
                theme::Scheme::Auto,
                theme::Scheme::Light,
                theme::Scheme::Dark,
                theme::Scheme::Plain,
            ];
            let current = schemes
                .iter()
                .position(|item| *item == theme::scheme())
                .unwrap_or(0);
            let next = if increase {
                (current + 1) % schemes.len()
            } else {
                (current + schemes.len() - 1) % schemes.len()
            };
            let pref = theme::ThemePref {
                palette: theme::palette(),
                scheme: schemes[next],
            };
            crate::appearance_prefs::save_theme(preferences, pref)
                .map_err(blora_types::BloraError::Other)?;
            theme::set_pref(pref);
        }
        (1, 2) => {
            let enabled = !*message_roles;
            preferences
                .set_message_roles(enabled)
                .map_err(blora_types::BloraError::Other)?;
            *message_roles = enabled;
        }
        (1, 3) => {
            let next = !focus_mode();
            appearance_prefs::save_kv(
                preferences,
                "focus_mode",
                if next { "true" } else { "false" },
            )
            .map_err(blora_types::BloraError::Other)?;
            FOCUS_MODE.store(next, Ordering::Relaxed);
        }
        (1, 4) => {
            let next = !hide_empty_sessions();
            appearance_prefs::save_kv(
                preferences,
                "hide_empty_sessions",
                if next { "true" } else { "false" },
            )
            .map_err(blora_types::BloraError::Other)?;
            HIDE_EMPTY_SESSIONS.store(next, Ordering::Relaxed);
        }
        (1, 5) => {
            let enabled = !*reduce_motion;
            preferences
                .set_reduce_motion(enabled)
                .map_err(blora_types::BloraError::Other)?;
            *reduce_motion = enabled;
        }
        (1, 6) => {
            let next = (IMAGE_PROTOCOL_MODE.load(Ordering::Relaxed) + 1) % 4;
            appearance_prefs::save_kv(
                preferences,
                "image_protocol",
                match next {
                    1 => "kitty",
                    2 => "unicode",
                    3 => "off",
                    _ => "auto",
                },
            )
            .map_err(blora_types::BloraError::Other)?;
            IMAGE_PROTOCOL_MODE.store(next, Ordering::Relaxed);
        }
        (1, 7) => {
            let next = match inline_video_mode() {
                crate::video::InlineVideoMode::Poster => 2,
                crate::video::InlineVideoMode::Play => 3,
                crate::video::InlineVideoMode::Off => 1,
            };
            appearance_prefs::save_kv(
                preferences,
                "inline_video",
                match next {
                    2 => "play",
                    3 => "off",
                    _ => "poster",
                },
            )
            .map_err(blora_types::BloraError::Other)?;
            cycle_inline_video_mode();
        }
        (0, 0) => {
            *permission_mode = if increase {
                permission_mode.cycle()
            } else {
                match *permission_mode {
                    PermissionMode::Auto => PermissionMode::Yolo,
                    PermissionMode::AutoEdit => PermissionMode::Auto,
                    PermissionMode::Ask => PermissionMode::AutoEdit,
                    PermissionMode::Plan => PermissionMode::Ask,
                    PermissionMode::Yolo => PermissionMode::Plan,
                }
            };
        }
        (0, 1) => {
            let next = !*hide_tools;
            appearance_prefs::save_kv(
                preferences,
                "hide_tools",
                if next { "true" } else { "false" },
            )
            .map_err(blora_types::BloraError::Other)?;
            *hide_tools = next;
        }
        (2, 0) => provider.clear(),
        (2, 1) => model.clear(),
        _ => {}
    }
    Ok(())
}

pub(super) fn apply_settings(
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    reduce_motion: &mut bool,
    message_roles: &mut bool,
    args: &str,
    permission_mode: &mut PermissionMode,
    hide_tools: &mut bool,
    model: &mut String,
    provider: &mut String,
) -> SlashOutcome {
    let args = args.trim();
    if args.is_empty() {
        return panel(
            "settings",
            settings_text(
                *message_roles,
                *reduce_motion,
                *permission_mode,
                *hide_tools,
                model,
                provider,
            ),
        );
    }
    let Some((key, value)) = args.split_once('=') else {
        return SlashOutcome::Status("用法：/settings [theme=珊瑚|scheme=dark|permission=auto|auto-approve=on|hide-tools=on|message-roles=off|reduce-motion=on|provider=名称|model=名称]".to_owned());
    };
    let key = key.trim().to_ascii_lowercase();
    let value = value.trim();
    if value.is_empty() {
        return SlashOutcome::Status("设置值不能为空".to_owned());
    }
    match key.as_str() {
        "theme" | "palette" => match theme::Palette::parse(value) {
            Some(palette) => {
                let scheme = theme::scheme();
                SlashOutcome::Status(apply_theme_pref(
                    theme::ThemePref { palette, scheme },
                    preferences,
                ))
            }
            None => SlashOutcome::Status(
                "可用主题：coral、indigo、graphite、mono、circuit、dusk".to_owned(),
            ),
        },
        "scheme" | "color-scheme" => match theme::Scheme::parse(value) {
            Some(scheme) => {
                let palette = theme::palette();
                SlashOutcome::Status(apply_theme_pref(
                    theme::ThemePref { palette, scheme },
                    preferences,
                ))
            }
            None => SlashOutcome::Status("可用配色模式：auto、dark、light、plain".to_owned()),
        },
        "permission" | "permission-mode" => match PermissionMode::parse(value) {
            Some(mode) => {
                *permission_mode = mode;
                SlashOutcome::Status(i18n::permission_changed(mode))
            }
            None => SlashOutcome::Status(
                crate::slash_commands::PERMISSION_USAGE.to_owned(),
            ),
        },
        "auto-approve" => match parse_setting_bool(value) {
            Some(enabled) => {
                let mode = legacy_permission(enabled);
                *permission_mode = mode;
                SlashOutcome::Status(i18n::permission_changed(mode))
            }
            None => SlashOutcome::Status("布尔设置使用 on 或 off".to_owned()),
        },
        "auto" => match parse_setting_bool(value) {
            Some(false) => {
                *permission_mode = PermissionMode::Auto;
                SlashOutcome::Status(i18n::permission_changed(*permission_mode))
            }
            _ => SlashOutcome::Status("旧 auto 开关已停用；请使用 /settings permission=auto 自动模式，或 /yes 显式开启全自动".to_owned()),
        },
        "hide-tools" | "tools" => match parse_setting_bool(value) {
            Some(enabled) => match crate::appearance_prefs::save_kv(
                preferences,
                "hide_tools",
                if enabled { "true" } else { "false" },
            ) {
                Ok(()) => {
                    *hide_tools = enabled;
                    SlashOutcome::Status(format!("hide-tools={enabled}"))
                }
                Err(error) => SlashOutcome::Status(format!("保存工具显示设置失败：{error}")),
            },
            None => SlashOutcome::Status("布尔设置使用 on 或 off".to_owned()),
        },
        "reduce-motion" => match parse_setting_bool(value) {
            Some(enabled) => match preferences.set_reduce_motion(enabled) {
                Ok(()) => {
                    *reduce_motion = enabled;
                    SlashOutcome::Status(format!("reduce-motion={enabled}"))
                }
                Err(err) => SlashOutcome::Status(format!("保存动画设置失败：{err}")),
            },
            None => SlashOutcome::Status("布尔设置使用 on 或 off".to_owned()),
        },
        "message-roles" => match parse_setting_bool(value) {
            Some(enabled) => match preferences.set_message_roles(enabled) {
                Ok(()) => {
                    *message_roles = enabled;
                    SlashOutcome::Status(format!("message-roles={enabled}"))
                }
                Err(err) => SlashOutcome::Status(format!("保存消息角色标记失败：{err}")),
            },
            None => SlashOutcome::Status("布尔设置使用 on 或 off".to_owned()),
        },
        "provider" => {
            *provider = value.to_owned();
            SlashOutcome::Status(format!("provider={}", view::pretty_route_id(provider)))
        }
        "model" => {
            *model = value.to_owned();
            SlashOutcome::Status(format!(
                "model={}",
                view::pretty_model_label(model, provider)
            ))
        }
        _ => SlashOutcome::Status(format!("未知设置：{key}")),
    }
}

pub(super) fn parse_setting_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "是" | "开启" => Some(true),
        "off" | "false" | "0" | "no" | "否" | "关闭" => Some(false),
        _ => None,
    }
}

pub(super) fn settings_text(
    message_roles: bool,
    reduce_motion: bool,
    permission_mode: PermissionMode,
    hide_tools: bool,
    model: &str,
    provider: &str,
) -> String {
    format!(
        "当前设置\ntheme={}\nscheme={}\npermission={permission_mode}\nhide-tools={hide_tools}\nmessage-roles={message_roles}\nreduce-motion={reduce_motion}\nprovider={}\nmodel={}\n\n修改示例：/settings theme=indigo、/settings permission=acceptEdits",
        theme::palette().as_str(),
        theme::scheme().as_str(),
        if provider.is_empty() {
            "(默认)".to_owned()
        } else {
            view::pretty_route_id(provider)
        },
        if model.is_empty() {
            "(默认)".to_owned()
        } else {
            view::pretty_model_label(model, provider)
        },
    )
}

#[cfg(test)]
mod appearance_settings_tests {
    use super::*;

    #[test]
    fn appearance_toggles_flip_ui_preferences() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let initial_focus = focus_mode();
        let initial_hide = hide_empty_sessions();

        for (row, expected) in [(3, !initial_focus), (4, !initial_hide)] {
            apply_settings_row(
                &runtime,
                &mut false,
                &mut true,
                1,
                row,
                true,
                &mut PermissionMode::Ask,
                &mut false,
                &mut String::new(),
                &mut String::new(),
            )
            .unwrap();
            let actual = match row {
                3 => focus_mode(),
                4 => hide_empty_sessions(),
                _ => unreachable!(),
            };
            assert_eq!(actual, expected, "row {row}");
        }

        // Restore defaults so parallel tests see the standard state.
        FOCUS_MODE.store(initial_focus, Ordering::Relaxed);
        HIDE_EMPTY_SESSIONS.store(initial_hide, Ordering::Relaxed);
    }

    #[test]
    fn appearance_settings_rows_persist_and_reload() {
        let store = std::sync::Arc::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let runtime =
            blora_runtime::Runtime::from_store(store, blora_runtime::RuntimeConfig::legacy());
        let prefs: &dyn display_preferences::DisplayPreferencesBackend = &runtime;
        let original_palette = theme::palette();
        let original_scheme = theme::scheme();
        let original_focus = focus_mode();
        let original_hide_empty = hide_empty_sessions();
        let mut reduce_motion = false;
        let mut message_roles = true;
        let mut permission = PermissionMode::Ask;
        let mut hide_tools = false;

        for row in [0, 1, 3, 4, 6, 7] {
            apply_settings_row(
                prefs,
                &mut reduce_motion,
                &mut message_roles,
                1,
                row,
                true,
                &mut permission,
                &mut hide_tools,
                &mut String::new(),
                &mut String::new(),
            )
            .unwrap();
        }
        apply_settings_row(
            prefs,
            &mut reduce_motion,
            &mut message_roles,
            0,
            1,
            true,
            &mut permission,
            &mut hide_tools,
            &mut String::new(),
            &mut String::new(),
        )
        .unwrap();

        let expected_theme = (theme::palette(), theme::scheme());
        let expected_focus = focus_mode();
        let expected_hide_empty = hide_empty_sessions();
        let expected_image = IMAGE_PROTOCOL_MODE.load(Ordering::Relaxed);
        let expected_video = INLINE_VIDEO_MODE.load(Ordering::Relaxed);
        assert!(hide_tools);

        theme::set_pref(theme::ThemePref {
            palette: theme::Palette::Mineral,
            scheme: theme::Scheme::Auto,
        });
        FOCUS_MODE.store(!expected_focus, Ordering::Relaxed);
        HIDE_EMPTY_SESSIONS.store(!expected_hide_empty, Ordering::Relaxed);
        IMAGE_PROTOCOL_MODE.store(0, Ordering::Relaxed);
        INLINE_VIDEO_MODE.store(1, Ordering::Relaxed);
        let loaded = crate::appearance_prefs::load_and_apply(prefs);
        assert_eq!((theme::palette(), theme::scheme()), expected_theme);
        assert_eq!(focus_mode(), expected_focus);
        assert_eq!(hide_empty_sessions(), expected_hide_empty);
        assert_eq!(IMAGE_PROTOCOL_MODE.load(Ordering::Relaxed), expected_image);
        assert_eq!(INLINE_VIDEO_MODE.load(Ordering::Relaxed), expected_video);
        assert!(loaded.hide_tools);

        theme::set_pref(theme::ThemePref {
            palette: original_palette,
            scheme: original_scheme,
        });
        FOCUS_MODE.store(original_focus, Ordering::Relaxed);
        HIDE_EMPTY_SESSIONS.store(original_hide_empty, Ordering::Relaxed);
        IMAGE_PROTOCOL_MODE.store(0, Ordering::Relaxed);
        INLINE_VIDEO_MODE.store(1, Ordering::Relaxed);
    }

    #[test]
    fn appearance_video_mode_row_cycles_and_restores() {
        let _lock = crate::video::test_tool_lock();
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let initial = INLINE_VIDEO_MODE.load(Ordering::Relaxed);
        INLINE_VIDEO_MODE.store(1, Ordering::Relaxed);
        assert_eq!(inline_video_label(), "封面");
        let mut permission = PermissionMode::Ask;
        let mut hide_tools = false;
        let mut model = String::new();
        let mut provider = String::new();
        for expected in ["内嵌播放", "关闭", "封面"] {
            apply_settings_row(
                &runtime,
                &mut false,
                &mut true,
                1,
                7,
                true,
                &mut permission,
                &mut hide_tools,
                &mut model,
                &mut provider,
            )
            .unwrap();
            assert_eq!(inline_video_label(), expected);
        }
        INLINE_VIDEO_MODE.store(initial, Ordering::Relaxed);
    }

    #[test]
    fn network_custom_port_input_and_security_actions() {
        use crate::network_settings::{
            LAN_SESSIONS, NetworkAction, PAGE, PAIRING, PORT, RATE_STATUS,
        };
        let mut dialog = view::SettingsDialog::new(PAGE);
        dialog.daemon.available = true;
        dialog.finish_network(Ok(serde_json::json!({
            "version": 3, "listen_scope": "lan", "port": 8787,
            "auth_required": true, "rate_limit": true, "token": "bld_abcdefgh1234",
            "token_preview": "bld_…1234", "restart_required": false,
            "lan_urls": [], "lan_session_count": 2, "recent_failures": 4,
            "blocked_ips": []
        })));

        // Direct digit entry replaces preset cycling on the port row.
        dialog.selected = PORT;
        for ch in ['9', '1', '0', '0'] {
            InputAction::Char(ch).apply(&mut dialog);
        }
        assert!(dialog.port_editing());
        assert!(dialog.network_rows(0)[PORT].1.starts_with("9100▌"));
        InputAction::Confirm.apply(&mut dialog);
        assert!(!dialog.port_editing());
        assert!(dialog.network_dirty());
        assert_eq!(dialog.network_rows(0)[PORT].1, "9100（自定义）");
        dialog.network_editor.submit = true;
        assert_eq!(dialog.take_network_update().unwrap()["port"], 9100);
        dialog.finish_network(Ok(serde_json::json!({
            "version": 4, "listen_scope": "lan", "port": 9100,
            "auth_required": true, "rate_limit": true, "token": "bld_abcdefgh1234",
            "token_preview": "bld_…1234", "restart_required": true,
            "lan_urls": []
        })));
        assert!(!dialog.network_dirty());

        // Invalid privileged port stays in edit mode until Esc cancels.
        InputAction::Confirm.apply(&mut dialog);
        for _ in 0..2 {
            InputAction::Backspace.apply(&mut dialog);
        }
        // Pre-filled "9100" -> after two backspaces "91" -> type "8" -> "918"
        InputAction::Char('8').apply(&mut dialog);
        assert_eq!(dialog.network_editor.port_input.as_deref(), Some("918"));
        InputAction::Confirm.apply(&mut dialog);
        assert!(
            dialog.port_editing(),
            "privileged ports below 1024 must be rejected"
        );
        InputAction::Cancel.apply(&mut dialog);
        assert!(!dialog.port_editing());

        assert!(dialog.network_rows(0)[PAIRING].1.contains("Enter 生成"));
        assert!(!dialog.network_rows(0)[PAIRING].1.contains("剩余 0 秒"));

        // Pairing action goes through pending_action and resolves via finish_network_action.
        dialog.selected = PAIRING;
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(dialog.take_network_action(), Some(NetworkAction::Pairing));
        assert!(dialog.network_editor.action_running);
        dialog.finish_network_action(Ok(serde_json::json!({
            "version": 4, "listen_scope": "lan", "port": 8787,
            "auth_required": true, "rate_limit": true, "token": "bld_abcdefgh1234",
            "token_preview": "bld_…1234", "restart_required": false,
            "lan_urls": [], "lan_session_count": 2, "recent_failures": 4,
            "pairing": {"code": "ABCD-EFGH-JKLM", "expires_in": 299}
        })));
        assert!(!dialog.network_editor.action_running);
        assert!(dialog.network_rows(0)[PAIRING].1.contains("ABCD-EFGH-JKLM"));

        // Revoke sessions requires a two-step confirmation; clear failures likewise.
        dialog.selected = LAN_SESSIONS;
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(dialog.take_network_action(), None);
        assert_eq!(dialog.daemon_confirm, Some(LAN_SESSIONS));
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(
            dialog.take_network_action(),
            Some(NetworkAction::RevokeSessions)
        );
        dialog.finish_network_action(Ok(serde_json::json!({
            "version": 4, "listen_scope": "lan", "port": 9100,
            "auth_required": true, "rate_limit": true, "lan_session_count": 0,
            "recent_failures": 4
        })));

        dialog.selected = RATE_STATUS;
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(dialog.take_network_action(), None);
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(
            dialog.take_network_action(),
            Some(NetworkAction::ClearFailures)
        );
    }
}

#[cfg(test)]
mod update_page_tests {
    use super::*;

    #[test]
    fn update_settings_page_rows_and_cycling_work() {
        assert_eq!(
            settings_page_len(crate::update_settings::PAGE),
            crate::update_settings::ROWS
        );
        assert_eq!(page_meta(crate::update_settings::PAGE).title, "自动更新");
        let mut dialog =
            view::SettingsDialog::with_daemon(crate::update_settings::PAGE, "127.0.0.1:1".into());
        dialog.update_page.status = Some(blora_types::update::UpdateStatus {
            current_version: "27.0.0".into(),
            config: Default::default(),
            install_method: blora_types::update::InstallMethodInfo {
                kind: blora_types::update::InstallMethodKind::Npm,
                label: "npm".into(),
                can_auto_apply: true,
                exe_path: String::new(),
            },
            runtime: Default::default(),
            auto_update_disabled: false,
            staged_path: None,
            supports_apply: true,
        });
        dialog.selected = crate::update_settings::ROW_MODE;
        InputAction::Confirm.apply(&mut dialog);
        assert!(dialog.update_page.busy);
        assert!(dialog.update_page.pending_request.is_some());
    }
}

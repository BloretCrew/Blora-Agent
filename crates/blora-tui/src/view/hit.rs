// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Semantic hit and hint action types emitted by view rendering.

use std::path::PathBuf;

/// Media kind carried by an [`ImageTarget`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    Image,
    Video,
}

/// A local image or video that can be previewed on hover and opened on click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageTarget {
    pub path: PathBuf,
    pub label: String,
    pub kind: ImageKind,
}

impl ImageTarget {
    #[must_use]
    pub fn image(path: PathBuf, label: String) -> Self {
        Self {
            path,
            label,
            kind: ImageKind::Image,
        }
    }

    #[must_use]
    pub fn video(path: PathBuf, label: String) -> Self {
        Self {
            path,
            label,
            kind: ImageKind::Video,
        }
    }
}

/// A composer `[图片 #N]` attachment token bound to its image file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageAttachment {
    pub index: usize,
    /// Composer token text: `[图片 #N]` or `[视频 #N]`.
    pub token: String,
    pub target: ImageTarget,
}

/// A clickable region from the last painted frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit {
    Transcript,
    TranscriptJumpBottom,
    MobileLeftToggle,
    MobileRightToggle,
    MobileDrawerDismiss,
    MobileDrawerClose,
    MobilePanelTab(crate::right_panel::Tab),
    MobilePanelClose(crate::right_panel::Tab),
    MobilePanelAction,
    SidebarSession(usize),
    SidebarSettings,
    SettingsBack,
    SidebarToggle,
    ToolSummary(Vec<usize>),
    SideToolSummary(blora_types::SessionId, Vec<usize>),
    ToolDetailRow(usize),
    GitStatus,
    GitTab(usize),
    GitMessage,
    GitGenerate,
    GitPrimary,
    GitFile(usize),
    GitRow(usize),
    GitAction(usize),
    Composer,
    Slash(usize),
    Allow,
    Deny,
    PrevSession,
    NextSession,
    ProjectPicker,
    ProjectPickerRow(usize),
    FolderPickerRow(usize),
    FolderPickerPath,
    FolderPickerOpen,
    SessionPicker,
    SessionPickerRow(usize),
    SessionSearch,
    Mode,
    ModeRow(usize),
    CancelRun,
    ToggleApprove,
    PermissionRow(usize),
    Harness,
    HarnessRow(usize),
    /// A selectable MCP server row inside the MCP manager dialog.
    McpServerRow(usize),
    ContextUsage,
    ContextTab(usize),
    ContextRange(usize),
    ProviderTarget,
    Hint(HintAction),
    Notice,
    /// macOS-style window dots on the login dialog.
    TrafficClose,
    TrafficMinimize,
    TrafficOpenBrowser,
    /// A provider row inside the provider-switch dialog.
    ProviderRow(usize),
    /// A model row in the right pane of the provider-switch dialog.
    ProviderModelRow(usize),
    CrewTeamRow(usize),
    CrewProviderRow(usize),
    /// The breadcrumb back control in the CrewRouter picker.
    CrewBack,
    /// Confirmation actions for a pending CrewRouter routing change.
    ProviderConfirm,
    ProviderCancel,
    /// A row in the add-provider catalog list.
    AddProviderRow(usize),
    AddProviderFormat(i8),
    AddProviderAction(AddProviderAction),
    ConnectAction(ConnectAction),
    ChannelsSettingsRow(crate::channels_wizard::ChannelsRow),
    /// A scheme row inside the theme picker.
    ThemeRow(usize),
    /// Auto / light / dark section tab (`0` auto, `1` light, `2` dark).
    ThemeTab(usize),
    SettingsTab(usize),
    SettingsRow(usize),
    /// Question title in the horizontal tab row.
    QuestionTab(usize),
    /// Option row inside the question dialog: question index, option index.
    QuestionOption(usize, usize),
    /// Picker row inside the focused file or folder question.
    QuestionRow(usize),
    /// Option row inside the daemon exit-confirmation dialog (`0` stop, `1` continue, `2` stay).
    ExitConfirmRow(usize),
    /// An image thumbnail or composer attachment token.
    Image(ImageTarget),
    /// Close the enlarged image preview.
    ImageZoomClose,
    /// Toggle fullscreen for the enlarged image preview.
    ImageZoomToggleFullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddProviderAction {
    Next,
    Back,
    ChooseOAuth,
    ChooseApiKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectAction {
    OverviewRow(usize),
    Next,
    Back,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintAction {
    Send,
    Commands,
    SessionNext,
    New,
    Quit,
    Allow,
    Deny,
    Close,
    Complete,
    Run,
}

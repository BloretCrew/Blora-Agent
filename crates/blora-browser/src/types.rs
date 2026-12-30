// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared browser protocol types.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_SESSION: &str = "default";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_scale")]
    pub device_scale: f64,
    #[serde(default)]
    pub mobile: bool,
}

fn default_scale() -> f64 {
    1.0
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            device_scale: 1.0,
            mobile: false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Locator {
    #[serde(default)]
    pub selectors: Vec<String>,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub attrs: Value,
    #[serde(default)]
    pub path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VisualOp {
    pub id: String,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub page_key: String,
    #[serde(default = "human_actor")]
    pub actor: String,
    #[serde(default = "now_ms")]
    pub created_at: i64,
    pub kind: String,
    #[serde(default)]
    pub target: Locator,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub before: Value,
    #[serde(default)]
    pub after: Value,
    #[serde(default = "draft_status")]
    pub status: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub source_hint: Option<Value>,
}

fn human_actor() -> String {
    "human".to_owned()
}

fn draft_status() -> String {
    "draft".to_owned()
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HumanAction {
    pub id: String,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub tab_id: String,
    #[serde(default)]
    pub page_key: String,
    #[serde(default = "now_ms")]
    pub ts: i64,
    #[serde(default = "human_actor")]
    pub actor: String,
    pub kind: String,
    #[serde(default)]
    pub target: Option<Value>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default)]
    pub redacted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowserState {
    pub session_id: String,
    pub status: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub viewport: Viewport,
    #[serde(default)]
    pub can_go_back: bool,
    #[serde(default)]
    pub can_go_forward: bool,
    #[serde(default)]
    pub tabs: Vec<Value>,
    #[serde(default)]
    pub agent_busy: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum BrowserEvent {
    State {
        state: BrowserState,
    },
    Frame {
        #[serde(skip)]
        jpeg: Vec<u8>,
        seq: u64,
        width: u32,
        height: u32,
        timestamp: f64,
    },
    Edits {
        ops: Vec<VisualOp>,
        trace: Vec<HumanAction>,
    },
    Activity {
        id: String,
        actor: String,
        action: String,
        phase: String,
        #[serde(default)]
        target: Option<Value>,
        #[serde(default)]
        target_rect: Option<Value>,
        #[serde(default)]
        coords: Option<Value>,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        label: Option<String>,
    },
    Dialog {
        id: String,
        dialog_type: String,
        message: String,
        default_prompt: String,
    },
    Error {
        code: String,
        message: String,
    },
    Diagnostic {
        entry: Value,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BrowserRequest {
    pub action: String,
    pub url: Option<String>,
    pub selector: Option<String>,
    pub reference: Option<String>,
    pub text: Option<String>,
    pub key: Option<String>,
    pub x: Option<i64>,
    pub y: Option<i64>,
    pub full_page: bool,
    pub expression: Option<String>,
    pub timeout_secs: Option<u64>,
    pub accept: Option<bool>,
    pub prompt_text: Option<String>,
    pub method: Option<String>,
    pub params: Option<Value>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub label: Option<String>,
    pub op: Option<Value>,
    pub ids: Option<Vec<String>>,
    pub status: Option<String>,
    pub note: Option<String>,
    pub since: Option<u64>,
    pub limit: Option<u64>,
    pub kinds: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default)]
pub struct BrowserOutput {
    pub text: String,
    pub image: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Bundle {
    pub id: String,
    pub session_id: String,
    pub created_at: i64,
    pub page_key: String,
    pub url: String,
    pub title: String,
    pub viewport: Viewport,
    pub instruction: String,
    pub ops: Vec<VisualOp>,
    pub trace: Vec<HumanAction>,
    pub path: String,
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

pub fn event_state(state: &BrowserState) -> BrowserEvent {
    BrowserEvent::State {
        state: state.clone(),
    }
}

pub fn error_event(code: &str, message: impl Into<String>) -> BrowserEvent {
    BrowserEvent::Error {
        code: code.to_owned(),
        message: message.into(),
    }
}

pub fn empty_edits_event() -> BrowserEvent {
    BrowserEvent::Edits {
        ops: Vec::new(),
        trace: Vec::new(),
    }
}

pub fn json_string(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

pub fn value_or_null(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

pub fn json_bool(value: bool) -> Value {
    json!(value)
}

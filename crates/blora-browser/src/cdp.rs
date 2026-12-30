// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Minimal synchronous CDP driver used by one browser-session actor thread.

use crate::proxy::BrowserProxy;
use crate::state::SessionShared;
use crate::types::{BrowserEvent, BrowserState, Viewport};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use blora_types::{BloraError, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const EDITOR_JS: &str = include_str!("runtime/editor.js");

#[derive(Clone, Debug, Default)]
struct RequestInfo {
    url: String,
    method: String,
    resource_type: String,
    start: f64,
    status: Option<i64>,
    mime: Option<String>,
    from_cache: bool,
    from_service_worker: bool,
    target_type: String,
    target_id: String,
}

#[derive(Clone, Debug, Default)]
struct TabState {
    target_id: String,
    page_session: Option<String>,
    frame_id: Option<String>,
    runtime_ctx: Option<i64>,
    url: String,
    title: String,
    diagnostics: DiagnosticsState,
}

#[derive(Clone, Debug, Default)]
struct DiagnosticsState {
    epoch: u64,
    seq: u64,
    logs: Vec<Value>,
    network: Vec<Value>,
    history: Vec<Value>,
    requests: HashMap<String, RequestInfo>,
}

pub struct CdpBrowser {
    child: Option<Child>,
    remote: bool,
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    page_session: Option<String>,
    target_id: String,
    frame_id: Option<String>,
    runtime_ctx: Option<i64>,
    viewport: Viewport,
    shared: Arc<Mutex<SessionShared>>,
    events: broadcast::Sender<BrowserEvent>,
    frame_seq: u64,
    dialogs: Vec<Value>,
    diagnostics: DiagnosticsState,
    session_targets: HashMap<String, (String, String)>,
    tabs: Vec<TabState>,
    active_tab: usize,
    proxy: Option<BrowserProxy>,
    user_data: PathBuf,
}

impl CdpBrowser {
    pub fn launch(
        session_id: &str,
        _workspace: &Path,
        shared: Arc<Mutex<SessionShared>>,
        events: broadcast::Sender<BrowserEvent>,
    ) -> Result<Self> {
        let home = browser_home();
        let user_data = home.join("browser").join(session_id).join("profile");
        let remote_url = std::env::var("BLORA_BROWSER_CDP")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let (child, mut socket, remote, proxy) = if let Some(base) = remote_url {
            let ws_url = remote_ws_url(base.trim())?;
            let (socket, _) = tungstenite::connect(ws_url)
                .map_err(|err| BloraError::Exec(format!("browser websocket: {err}")))?;
            (None, socket, true, None)
        } else {
            let executable = find_browser().ok_or_else(|| {
                BloraError::Other(
                    "no Chrome/Chromium found; install Chromium or set BLORA_BROWSER".to_owned(),
                )
            })?;
            std::fs::create_dir_all(&user_data).map_err(BloraError::exec)?;
            let proxy = BrowserProxy::start(shared.clone())?;
            let mut command = Command::new(&executable);
            command
                .arg("--headless=new")
                .arg("--disable-gpu")
                .arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("--disable-extensions")
                .arg("--disable-sync")
                .arg("--disable-default-apps")
                .arg("--disable-component-update")
                .arg("--disable-domain-reliability")
                .arg("--disable-client-side-phishing-detection")
                .arg("--disable-dev-shm-usage")
                .arg("--disable-crash-reporter")
                .arg("--disable-breakpad")
                .arg("--disable-background-networking")
                .arg("--disable-notifications")
                .arg("--deny-permission-prompts")
                .arg("--disable-features=Translate,OptimizationHints,MediaRouter,InterestFeedContentSuggestions,AutofillServerCommunication")
                .arg("--disable-quic")
                .arg("--force-webrtc-ip-handling-policy=disable_non_proxied_udp")
                .arg("--remote-debugging-port=0")
                .arg(format!("--user-data-dir={}", user_data.display()))
                .arg("--window-size=1280,800")
                .arg("about:blank")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if std::env::var("BLORA_BROWSER_NO_SANDBOX").is_ok() {
                command.arg("--no-sandbox");
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                command.process_group(0);
            }
            if let Ok(log) = std::fs::File::create(user_data.join("chrome.log")) {
                let log_err = log.try_clone().ok();
                command.stdout(Stdio::from(log));
                if let Some(log_err) = log_err {
                    command.stderr(Stdio::from(log_err));
                }
            }
            let mut launched = None;
            let mut last_error = None;
            for attempt in 0..2 {
                let _ = std::fs::remove_file(user_data.join("DevToolsActivePort"));
                let mut child = match command.spawn() {
                    Ok(child) => child,
                    Err(error) => {
                        last_error = Some(BloraError::Exec(format!("start browser: {error}")));
                        break;
                    }
                };
                let port_path = match read_devtools_port(&user_data, Duration::from_secs(30)) {
                    Ok(value) => value,
                    Err(error) => {
                        terminate_child(&mut child);
                        last_error = Some(error);
                        if attempt == 0 {
                            continue;
                        }
                        break;
                    }
                };
                let (port, path) = port_path;
                let url = format!("ws://127.0.0.1:{port}{path}");
                match tungstenite::connect(url) {
                    Ok((socket, _)) => {
                        launched = Some((child, socket));
                        break;
                    }
                    Err(error) => {
                        terminate_child(&mut child);
                        last_error = Some(BloraError::Exec(format!("browser websocket: {error}")));
                        if attempt == 0 {
                            continue;
                        }
                        break;
                    }
                }
            }
            let Some((child, socket)) = launched else {
                return Err(last_error
                    .unwrap_or_else(|| BloraError::Exec("browser failed to start".to_owned())));
            };
            (Some(child), socket, false, Some(proxy))
        };
        if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(8)));
        }
        let mut browser = Self {
            child,
            remote,
            socket,
            next_id: 1,
            page_session: None,
            target_id: String::new(),
            frame_id: None,
            runtime_ctx: None,
            viewport: Viewport::default(),
            shared,
            events,
            frame_seq: 0,
            dialogs: Vec::new(),
            diagnostics: DiagnosticsState::default(),
            session_targets: HashMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            proxy,
            user_data,
        };
        let target =
            browser.command_browser("Target.createTarget", json!({"url": "about:blank"}))?;
        let target_id = target
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| BloraError::Other("browser target missing".to_owned()))?
            .to_owned();
        let attached = browser.command_browser(
            "Target.attachToTarget",
            json!({"targetId": target_id, "flatten": true}),
        )?;
        let page_session = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        browser.target_id = target_id.clone();
        if let Some(session) = page_session.clone() {
            browser
                .session_targets
                .insert(session, ("page".to_owned(), target_id));
        }
        browser.page_session = page_session;
        browser.command("Page.enable", json!({}))?;
        browser.command("Runtime.enable", json!({}))?;
        let _ = browser.command("Log.enable", json!({}));
        let _ = browser.command(
            "Network.enable",
            json!({"maxTotalBufferSize": 10_000_000, "maxResourceBufferSize": 5_000_000}),
        );
        let _ = browser.command("Performance.enable", json!({"timeDomain": "timeTicks"}));
        let _ = browser.command_browser("Browser.setDownloadBehavior", json!({"behavior": "deny"}));
        let _ = browser.command(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": vitals_script()}),
        );
        let _ = browser.command(
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
        );
        if let Ok(tree) = browser.command("Page.getFrameTree", json!({})) {
            if let Some(id) = tree.pointer("/frameTree/frame/id").and_then(Value::as_str) {
                browser.frame_id = Some(id.to_owned());
            }
        }
        browser.set_viewport(Viewport::default())?;
        browser.start_screencast()?;
        let first = browser.current_tab();
        browser.tabs.push(first);
        browser.active_tab = 0;
        browser.refresh_state("ready")?;
        Ok(browser)
    }

    pub fn viewport(&self) -> Viewport {
        self.viewport.clone()
    }

    pub fn set_viewport(&mut self, viewport: Viewport) -> Result<()> {
        self.viewport = viewport.clone();
        self.command(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": viewport.width,
                "height": viewport.height,
                "deviceScaleFactor": viewport.device_scale,
                "mobile": viewport.mobile,
            }),
        )?;
        self.command(
            "Emulation.setTouchEmulationEnabled",
            json!({"enabled": viewport.mobile}),
        )?;
        if let Ok(mut shared) = self.shared.lock() {
            shared.state.viewport = viewport;
        }
        self.publish_state();
        Ok(())
    }

    pub fn start_screencast(&mut self) -> Result<()> {
        let _ = self.command("Page.stopScreencast", json!({}));
        self.command(
            "Page.startScreencast",
            json!({
                "format": "jpeg",
                "quality": 68,
                "maxWidth": 1400,
                "maxHeight": 1200,
                "everyNthFrame": 1,
            }),
        )?;
        Ok(())
    }

    pub fn stop_screencast(&mut self) {
        let _ = self.send_only("Page.stopScreencast", json!({}));
    }

    pub fn navigate(&mut self, url: &str) -> Result<String> {
        self.reset_diagnostics("navigate");
        let result = self.command("Page.navigate", json!({"url": url}))?;
        if let Some(error) = result.get("errorText").and_then(Value::as_str) {
            return Err(BloraError::Other(format!("navigation failed: {error}")));
        }
        self.wait_ready(15)?;
        self.runtime_ctx = None;
        self.frame_id = None;
        self.refresh_state("ready")?;
        self.page_info()
    }

    pub fn wait_ready(&mut self, timeout_secs: u64) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(1, 120));
        loop {
            self.pump_events();
            let state = self
                .evaluate_main("document.readyState")
                .unwrap_or_else(|_| "\"loading\"".to_owned());
            if state.contains("complete") || state.contains("interactive") {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    pub fn refresh_state(&mut self, status: &str) -> Result<()> {
        let info = self.page_info_value();
        let (url, title) = match info {
            Ok(value) => (
                value
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                value
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            ),
            Err(_) => (String::new(), String::new()),
        };
        if let Ok(mut shared) = self.shared.lock() {
            shared.state.status = status.to_owned();
            if !url.is_empty() {
                shared.state.url = url;
            }
            if !title.is_empty() || !shared.state.url.is_empty() {
                shared.state.title = title;
            }
            shared.state.viewport = self.viewport.clone();
        }
        self.sync_tabs_state();
        Ok(())
    }

    fn current_tab(&self) -> TabState {
        let (url, title) = self
            .shared
            .lock()
            .map(|shared| (shared.state.url.clone(), shared.state.title.clone()))
            .unwrap_or_default();
        TabState {
            target_id: self.target_id.clone(),
            page_session: self.page_session.clone(),
            frame_id: self.frame_id.clone(),
            runtime_ctx: self.runtime_ctx,
            url,
            title,
            diagnostics: self.diagnostics.clone(),
        }
    }

    fn sync_tabs_state(&mut self) {
        let current = self.current_tab();
        if self.tabs.is_empty() {
            self.tabs.push(current);
            self.active_tab = 0;
        } else if self.active_tab < self.tabs.len() {
            self.tabs[self.active_tab] = current;
        }
        let values: Vec<Value> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                json!({
                    "tab_id": tab.target_id,
                    "url": tab.url,
                    "title": tab.title,
                    "active": index == self.active_tab,
                })
            })
            .collect();
        if let Ok(mut shared) = self.shared.lock() {
            shared.state.tabs = values;
            let _ = self.events.send(BrowserEvent::State {
                state: shared.state.clone(),
            });
        }
    }

    fn enable_new_page_session(&mut self) -> Result<()> {
        self.command("Page.enable", json!({}))?;
        self.command("Runtime.enable", json!({}))?;
        let _ = self.command("Log.enable", json!({}));
        let _ = self.command(
            "Network.enable",
            json!({"maxTotalBufferSize": 10_000_000, "maxResourceBufferSize": 5_000_000}),
        );
        let _ = self.command("Performance.enable", json!({"timeDomain": "timeTicks"}));
        let _ = self.command(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": vitals_script()}),
        );
        let _ = self.command(
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
        );
        if let Ok(tree) = self.command("Page.getFrameTree", json!({})) {
            if let Some(id) = tree.pointer("/frameTree/frame/id").and_then(Value::as_str) {
                self.frame_id = Some(id.to_owned());
            }
        }
        Ok(())
    }

    pub fn new_tab(&mut self, url: Option<&str>) -> Result<Value> {
        self.sync_tabs_state();
        if self.tabs.len() >= 8 {
            return Err(BloraError::Other(
                "browser tab limit reached (8)".to_owned(),
            ));
        }
        let target = self.command_browser("Target.createTarget", json!({"url": "about:blank"}))?;
        let target_id = target
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| BloraError::Other("browser target missing".to_owned()))?
            .to_owned();
        let attached = self.command_browser(
            "Target.attachToTarget",
            json!({"targetId": target_id, "flatten": true}),
        )?;
        let page_session = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.target_id = target_id.clone();
        if let Some(session) = page_session.clone() {
            self.session_targets
                .insert(session.clone(), ("page".to_owned(), target_id.clone()));
        }
        self.page_session = page_session;
        self.frame_id = None;
        self.runtime_ctx = None;
        self.tabs.push(TabState {
            target_id: target_id.clone(),
            ..TabState::default()
        });
        self.active_tab = self.tabs.len() - 1;
        self.diagnostics = DiagnosticsState::default();
        self.enable_new_page_session()?;
        self.set_viewport(self.viewport.clone())?;
        self.start_screencast()?;
        if let Some(url) = url {
            self.navigate(url)?;
        } else {
            self.refresh_state("ready")?;
        }
        let new_tab = self.current_tab();
        self.tabs[self.active_tab] = new_tab;
        self.sync_tabs_state();
        Ok(json!({"tab_id": target_id, "tabs": self.tabs_value()}))
    }

    pub fn switch_tab(&mut self, tab_id: &str) -> Result<Value> {
        self.sync_tabs_state();
        let Some(index) = self.tabs.iter().position(|tab| tab.target_id == tab_id) else {
            return Err(BloraError::Other(format!("tab not found: {tab_id}")));
        };
        if index == self.active_tab {
            return Ok(json!({"tab_id": tab_id, "tabs": self.tabs_value()}));
        }
        let tab = self.tabs[index].clone();
        self.target_id = tab.target_id.clone();
        self.page_session = tab.page_session.clone();
        self.frame_id = tab.frame_id.clone();
        self.runtime_ctx = tab.runtime_ctx;
        if let Some(session) = tab.page_session.clone() {
            self.session_targets
                .insert(session, ("page".to_owned(), tab.target_id.clone()));
        }
        let _ = self.command_browser("Target.activateTarget", json!({"targetId": tab.target_id}));
        self.active_tab = index;
        self.diagnostics = self.tabs[index].diagnostics.clone();
        self.start_screencast()?;
        self.refresh_state("ready")?;
        Ok(json!({"tab_id": tab_id, "tabs": self.tabs_value()}))
    }

    pub fn close_tab(&mut self, tab_id: &str) -> Result<Value> {
        self.sync_tabs_state();
        if self.tabs.len() <= 1 {
            return Err(BloraError::Other(
                "cannot close the last browser tab".to_owned(),
            ));
        }
        let Some(index) = self.tabs.iter().position(|tab| tab.target_id == tab_id) else {
            return Err(BloraError::Other(format!("tab not found: {tab_id}")));
        };
        if index == self.active_tab {
            let next = if index + 1 < self.tabs.len() {
                index + 1
            } else {
                index - 1
            };
            let next_id = self.tabs[next].target_id.clone();
            self.switch_tab(&next_id)?;
        }
        let closing = self.tabs[index].clone();
        let _ = self.command_browser("Target.closeTarget", json!({"targetId": tab_id}));
        self.tabs.retain(|tab| tab.target_id != tab_id);
        if let Some(session) = closing.page_session {
            self.session_targets.remove(&session);
        }
        if let Some(active) = self
            .tabs
            .iter()
            .position(|tab| tab.target_id == self.target_id)
        {
            self.active_tab = active;
        } else if !self.tabs.is_empty() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.sync_tabs_state();
        Ok(json!({"closed": tab_id, "tabs": self.tabs_value()}))
    }

    pub fn tabs_value(&self) -> Vec<Value> {
        self.tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                json!({
                    "tab_id": tab.target_id,
                    "url": tab.url,
                    "title": tab.title,
                    "active": index == self.active_tab,
                })
            })
            .collect()
    }

    pub fn publish_state(&self) {
        if let Ok(shared) = self.shared.lock() {
            let _ = self.events.send(BrowserEvent::State {
                state: shared.state.clone(),
            });
        }
    }

    pub fn page_info_value(&mut self) -> Result<Value> {
        let text = self.evaluate_main(
            "JSON.stringify({title: document.title || '', url: location.href || '', text: (document.body && document.body.innerText || '').slice(0, 8000)})",
        )?;
        serde_json::from_str(&text).map_err(|err| BloraError::Other(format!("page info: {err}")))
    }

    pub fn page_info(&mut self) -> Result<String> {
        let value = self.page_info_value()?;
        Ok(format!(
            "title: {}\nurl: {}\ntext: {}",
            value
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            value.get("url").and_then(Value::as_str).unwrap_or_default(),
            value
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ))
    }

    pub fn evaluate_main(&mut self, expression: &str) -> Result<String> {
        let result = self.command(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": true,
            }),
        )?;
        if let Some(exception) = result.get("exceptionDetails") {
            return Err(BloraError::Other(format!(
                "evaluate failed: {}",
                exception
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("exception")
            )));
        }
        let value = result
            .get("result")
            .and_then(|result| result.get("value"))
            .cloned()
            .unwrap_or(Value::Null);
        Ok(match value {
            Value::String(text) => text,
            Value::Null => String::new(),
            other => other.to_string(),
        })
    }

    fn ensure_runtime(&mut self) -> Result<i64> {
        if let Some(context) = self.runtime_ctx {
            return Ok(context);
        }
        let frame_id = if let Some(frame) = &self.frame_id {
            frame.clone()
        } else {
            let tree = self.command("Page.getFrameTree", json!({}))?;
            let id = tree
                .get("frameTree")
                .and_then(|tree| tree.get("frame"))
                .and_then(|frame| frame.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| BloraError::Other("main frame missing".to_owned()))?
                .to_owned();
            self.frame_id = Some(id.clone());
            id
        };
        let world = self.command(
            "Page.createIsolatedWorld",
            json!({"frameId": frame_id, "worldName": "blora-editor", "grantUniveralAccess": false}),
        )?;
        let context = world
            .get("executionContextId")
            .and_then(Value::as_i64)
            .ok_or_else(|| BloraError::Other("isolated world missing".to_owned()))?;
        self.evaluate_context(context, EDITOR_JS)?;
        self.runtime_ctx = Some(context);
        Ok(context)
    }

    fn evaluate_context(&mut self, context_id: i64, expression: &str) -> Result<String> {
        let result = self.command(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "contextId": context_id,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        )?;
        if let Some(exception) = result.get("exceptionDetails") {
            let text = exception
                .get("exception")
                .and_then(|value| value.get("description"))
                .and_then(Value::as_str)
                .or_else(|| exception.get("text").and_then(Value::as_str))
                .unwrap_or("exception");
            return Err(BloraError::Other(format!("runtime error: {text}")));
        }
        let value = result
            .get("result")
            .and_then(|result| result.get("value"))
            .cloned()
            .unwrap_or(Value::Null);
        Ok(match value {
            Value::String(text) => text,
            Value::Null => String::new(),
            other => other.to_string(),
        })
    }

    pub fn runtime_call(&mut self, method: &str, args: Value) -> Result<Value> {
        let context = self.ensure_runtime()?;
        let args_json = serde_json::to_string(&args).unwrap_or_else(|_| "[]".to_owned());
        let method_json = serde_json::to_string(method).unwrap_or_else(|_| "\"\"".to_owned());
        let expression = format!(
            "JSON.stringify((function(){{ const api = window.__bloraEditor; if (!api) return {{__error: 'editor runtime missing'}}; const args = {args_json}; if (!Array.isArray(args)) return api[{method_json}](); return api[{method_json}].apply(api, args); }})())"
        );
        let text = self.evaluate_context(context, &expression)?;
        if text.is_empty() {
            return Ok(Value::Null);
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|err| BloraError::Other(format!("runtime result: {err}")))?;
        if let Some(error) = value.get("__error").and_then(Value::as_str) {
            return Err(BloraError::Other(error.to_owned()));
        }
        Ok(value)
    }

    pub fn probe(&mut self, x: f64, y: f64) -> Result<Value> {
        self.runtime_call("probe", json!([x, y]))
    }

    pub fn active_descriptor(&mut self) -> Result<Value> {
        self.runtime_call("active", json!([]))
    }

    pub fn apply_op(&mut self, op: &Value) -> Result<Value> {
        self.runtime_call("apply", json!([op]))
    }

    pub fn revert_op(&mut self, op: &Value) -> Result<Value> {
        self.runtime_call("revert", json!([op]))
    }

    pub fn clear_op(&mut self, op: &Value) -> Result<Value> {
        self.runtime_call("clear", json!([op]))
    }

    pub fn hydrate(&mut self, ops: &[Value]) -> Result<Value> {
        self.runtime_call("hydrate", json!([ops]))
    }

    pub fn resolve_ref(&mut self, reference: &str) -> Result<Option<Value>> {
        let value = self.runtime_call("resolveRef", json!([reference]))?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(value))
    }

    pub fn resolve_locator(&mut self, locator: &Value) -> Result<Option<Value>> {
        let value = self.runtime_call("getRect", json!([locator]))?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(value))
    }

    pub fn source_hint(&mut self, locator: &Value) -> Result<Value> {
        let selectors = locator
            .get("selectors")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let path = locator.get("path").and_then(Value::as_str).unwrap_or("");
        let expression = format!(
            "(function(){{ const selectors = {selectors}; const path = {path}; let el = null; for (const selector of selectors) {{ try {{ el = document.querySelector(selector); if (el) break; }} catch (_) {{}} }} if (!el && path) {{ try {{ el = document.querySelector(path); }} catch (_) {{}} }} if (!el) return null; const out = {{}}; const reactKey = Object.keys(el).find(key => key.startsWith('__reactFiber$') || key.startsWith('__reactInternalInstance$')); if (reactKey) {{ let fiber = el[reactKey]; for (let i = 0; fiber && i < 20; i += 1, fiber = fiber.return) {{ const source = fiber._debugSource || (fiber.memoizedProps && fiber.memoizedProps.__source); if (source && (source.fileName || source.file)) {{ out.framework = 'react'; out.file = source.fileName || source.file; out.line = source.lineNumber || source.line || null; out.column = source.columnNumber || source.column || null; out.confidence = 'medium'; return JSON.stringify(out); }} }} }} const vue = el.__vueParentComponent; if (vue && vue.type && (vue.type.__file || vue.type.__name)) {{ out.framework = 'vue'; out.file = vue.type.__file || null; out.component = vue.type.__name || vue.type.name || null; out.confidence = 'medium'; return JSON.stringify(out); }} if (el.__svelte_meta && el.__svelte_meta.loc) {{ out.framework = 'svelte'; out.file = el.__svelte_meta.loc.file || null; out.line = el.__svelte_meta.loc.line || null; out.column = el.__svelte_meta.loc.column || null; out.confidence = 'medium'; return JSON.stringify(out); }} return null; }})()",
            selectors = serde_json::to_string(&selectors).unwrap_or_else(|_| "[]".to_owned()),
            path = serde_json::to_string(path).unwrap_or_else(|_| "\"\"".to_owned()),
        );
        let text = self.evaluate_main(&expression)?;
        if text.is_empty() || text == "null" {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|err| BloraError::Other(format!("source hint: {err}")))
    }

    fn event_target(&self, value: &Value) -> (String, String) {
        let session = value.get("sessionId").and_then(Value::as_str);
        if let Some(session) = session {
            if let Some((kind, target)) = self.session_targets.get(session) {
                return (kind.clone(), target.clone());
            }
            return ("child".to_owned(), session.to_owned());
        }
        ("page".to_owned(), self.target_id.clone())
    }

    fn send_only_to(&mut self, session: &str, method: &str, params: Value) {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
            "sessionId": session,
        });
        let _ = self.socket.send(Message::Text(payload.to_string().into()));
    }

    fn reset_diagnostics(&mut self, reason: &str) {
        if !self.diagnostics.logs.is_empty() || !self.diagnostics.network.is_empty() {
            let url = self
                .shared
                .lock()
                .map(|shared| shared.state.url.clone())
                .unwrap_or_default();
            let summary = json!({
                "epoch": self.diagnostics.epoch,
                "reason": reason,
                "url": url,
                "logs": self.diagnostics.logs.len(),
                "errors": self.diagnostics.logs.iter().filter(|entry| {
                    matches!(entry.get("level").and_then(Value::as_str), Some("error" | "warn"))
                }).count(),
                "network": self.diagnostics.network.len(),
                "failures": self.diagnostics.network.iter().filter(|entry| {
                    entry.get("failed").and_then(Value::as_bool) == Some(true)
                }).count(),
            });
            self.diagnostics.history.push(summary);
            if self.diagnostics.history.len() > 20 {
                let overflow = self.diagnostics.history.len() - 20;
                self.diagnostics.history.drain(0..overflow);
            }
        }
        self.diagnostics.epoch += 1;
        self.diagnostics.logs.clear();
        self.diagnostics.network.clear();
        self.diagnostics.requests.clear();
        let epoch = self.diagnostics.epoch;
        let _ = self.events.send(BrowserEvent::Diagnostic {
            entry: json!({
                "kind": "reset",
                "reason": reason,
                "epoch": epoch,
                "ts": crate::types::now_ms(),
            }),
        });
    }

    fn next_diag_seq(&mut self) -> u64 {
        self.diagnostics.seq += 1;
        self.diagnostics.seq
    }

    fn push_log(&mut self, mut entry: Value) {
        if let Some(object) = entry.as_object_mut() {
            if let Some(text) = object.get("text").and_then(Value::as_str) {
                let redacted = redact_text(text);
                object.insert("text".to_owned(), json!(redacted));
            }
            if let Some(url) = object.get("url").and_then(Value::as_str) {
                let redacted = redact_url(url);
                object.insert("url".to_owned(), json!(redacted));
            }
        }
        let target_id = entry
            .get("target_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let background = target_id.as_deref().and_then(|id| {
            self.tabs
                .iter()
                .position(|tab| tab.target_id == id)
                .filter(|index| *index != self.active_tab)
        });
        let seq = self.next_diag_seq();
        let epoch = self.diagnostics.epoch;
        if let Some(object) = entry.as_object_mut() {
            object.insert("seq".to_owned(), json!(seq));
            object.insert("epoch".to_owned(), json!(epoch));
            object
                .entry("ts".to_owned())
                .or_insert_with(|| json!(crate::types::now_ms()));
        }
        if let Some(index) = background {
            let logs = &mut self.tabs[index].diagnostics.logs;
            logs.push(entry);
            if logs.len() > 300 {
                let overflow = logs.len() - 300;
                logs.drain(0..overflow);
            }
            return;
        }
        self.diagnostics.logs.push(entry.clone());
        if self.diagnostics.logs.len() > 300 {
            let overflow = self.diagnostics.logs.len() - 300;
            self.diagnostics.logs.drain(0..overflow);
        }
        let _ = self.events.send(BrowserEvent::Diagnostic { entry });
    }

    fn push_network(&mut self, mut entry: Value) {
        let target_id = entry
            .get("target_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let background = target_id.as_deref().and_then(|id| {
            self.tabs
                .iter()
                .position(|tab| tab.target_id == id)
                .filter(|index| *index != self.active_tab)
        });
        let seq = self.next_diag_seq();
        let epoch = self.diagnostics.epoch;
        if let Some(object) = entry.as_object_mut() {
            object.insert("seq".to_owned(), json!(seq));
            object.insert("epoch".to_owned(), json!(epoch));
            object
                .entry("ts".to_owned())
                .or_insert_with(|| json!(crate::types::now_ms()));
        }
        if let Some(index) = background {
            let network = &mut self.tabs[index].diagnostics.network;
            network.push(entry);
            if network.len() > 300 {
                let overflow = network.len() - 300;
                network.drain(0..overflow);
            }
            return;
        }
        self.diagnostics.network.push(entry);
        if self.diagnostics.network.len() > 300 {
            let overflow = self.diagnostics.network.len() - 300;
            self.diagnostics.network.drain(0..overflow);
        }
    }

    pub fn diagnostics_value(
        &mut self,
        since: Option<u64>,
        limit: Option<u64>,
        kinds: Option<&[String]>,
    ) -> Result<Value> {
        let since = since.unwrap_or(0);
        let limit = limit.unwrap_or(200).clamp(1, 500) as usize;
        let has = |name: &str| {
            kinds.is_none_or(|items| {
                items.is_empty() || items.iter().any(|item| item == name || item == "all")
            })
        };
        let logs: Vec<Value> = self
            .diagnostics
            .logs
            .iter()
            .filter(|entry| entry.get("seq").and_then(Value::as_u64).unwrap_or(0) > since)
            .cloned()
            .collect();
        let logs = tail_values(logs, limit);
        let network: Vec<Value> = self
            .diagnostics
            .network
            .iter()
            .filter(|entry| entry.get("seq").and_then(Value::as_u64).unwrap_or(0) > since)
            .cloned()
            .collect();
        let network = tail_values(network, limit);
        let errors: Vec<Value> = logs
            .iter()
            .filter(|entry| {
                matches!(
                    entry.get("level").and_then(Value::as_str),
                    Some("error" | "warn")
                )
            })
            .cloned()
            .collect();
        let failures: Vec<Value> = network
            .iter()
            .filter(|entry| entry.get("failed").and_then(Value::as_bool) == Some(true))
            .cloned()
            .collect();
        let page = self.page_info_value().unwrap_or_else(|_| json!({}));
        let mut output = json!({
            "epoch": self.diagnostics.epoch,
            "url": page.get("url").cloned().unwrap_or(Value::Null),
            "title": page.get("title").cloned().unwrap_or(Value::Null),
            "history": self.diagnostics.history,
            "counts": {
                "logs": self.diagnostics.logs.len(),
                "network": self.diagnostics.network.len(),
            },
        });
        if has("logs") || has("console") || has("errors") {
            output["logs"] = json!(logs);
            output["errors"] = json!(errors);
        }
        if has("network") || has("errors") {
            output["network"] = json!(network);
            output["failures"] = json!(failures);
        }
        if has("performance") || has("perf") {
            output["performance"] = self
                .performance_snapshot()
                .unwrap_or_else(|error| json!({"error": error.to_string()}));
        }
        Ok(output)
    }

    pub fn performance_snapshot(&mut self) -> Result<Value> {
        let metrics = self.command("Performance.getMetrics", json!({}))?;
        let mut metrics_map = serde_json::Map::new();
        if let Some(items) = metrics.get("metrics").and_then(Value::as_array) {
            for item in items {
                if let (Some(name), Some(value)) = (
                    item.get("name").and_then(Value::as_str),
                    item.get("value").and_then(Value::as_f64),
                ) {
                    metrics_map.insert(name.to_owned(), json!(value));
                }
            }
        }
        let timings_expression = r#"(() => {
          const round = value => Math.round(Number(value || 0) * 100) / 100;
          const nav = performance.getEntriesByType('navigation')[0];
          const navigation = nav ? {
            type: nav.type,
            startTime: round(nav.startTime),
            responseStart: round(nav.responseStart),
            domInteractive: round(nav.domInteractive),
            domContentLoaded: round(nav.domContentLoadedEventEnd),
            loadEventEnd: round(nav.loadEventEnd),
            transferSize: nav.transferSize || 0,
            encodedBodySize: nav.encodedBodySize || 0,
            decodedBodySize: nav.decodedBodySize || 0
          } : null;
          const paints = performance.getEntriesByType('paint').map(entry => ({ name: entry.name, startTime: round(entry.startTime) }));
          const allResources = performance.getEntriesByType('resource');
          const resources = allResources.slice(-50).map(entry => ({
            name: entry.name,
            initiatorType: entry.initiatorType,
            duration: round(entry.duration),
            transferSize: entry.transferSize || 0,
            encodedBodySize: entry.encodedBodySize || 0,
            decodedBodySize: entry.decodedBodySize || 0
          }));
          const memory = performance.memory ? {
            usedJSHeapSize: performance.memory.usedJSHeapSize,
            totalJSHeapSize: performance.memory.totalJSHeapSize,
            jsHeapSizeLimit: performance.memory.jsHeapSizeLimit
          } : null;
          const marks = performance.getEntriesByType('mark').slice(-20).map(entry => ({ name: entry.name, startTime: round(entry.startTime) }));
          return JSON.stringify({ navigation, paints, resources, resourceCount: allResources.length, memory, marks });
        })()"#;
        let timings = self
            .evaluate_main(timings_expression)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or(Value::Null);
        let layout = self
            .command("Page.getLayoutMetrics", json!({}))
            .unwrap_or(Value::Null);
        let vitals = self
            .evaluate_main("JSON.stringify(window.__bloraVitals || null)")
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or(Value::Null);
        Ok(json!({
            "metrics": Value::Object(metrics_map),
            "timings": timings,
            "layout": layout,
            "vitals": vitals,
        }))
    }

    pub fn snapshot_text(&mut self) -> Result<String> {
        let value = self.runtime_call("snapshot", json!([]))?;
        let title = value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let url = value.get("url").and_then(Value::as_str).unwrap_or_default();
        let mut lines = vec![format!("Page: {title} | {url}")];
        if let Some(items) = value.get("items").and_then(Value::as_array) {
            for item in items {
                let reference = item.get("ref").and_then(Value::as_str).unwrap_or("?");
                let role = item.get("role").and_then(Value::as_str).unwrap_or("node");
                let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                let mut line = format!("[{reference}] {role} \"{name}\"");
                if let Some(value) = item.get("value").and_then(Value::as_str) {
                    if !value.is_empty() {
                        line.push_str(&format!(" value=\"{value}\""));
                    }
                }
                if item.get("disabled").and_then(Value::as_bool) == Some(true) {
                    line.push_str(" (disabled)");
                }
                if let Some(rect) = item.get("rect") {
                    let x = rect.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let y = rect.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    let w = rect.get("width").and_then(Value::as_f64).unwrap_or(0.0);
                    let h = rect.get("height").and_then(Value::as_f64).unwrap_or(0.0);
                    line.push_str(&format!(" @{x:.0},{y:.0} {w:.0}x{h:.0}"));
                }
                lines.push(line);
            }
        }
        if let Some(text) = value.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                lines.push(String::new());
                lines.push("Text:".to_owned());
                lines.push(text.chars().take(3000).collect());
            }
        }
        Ok(lines.join("\n"))
    }

    pub fn screenshot(&mut self, full_page: bool) -> Result<Vec<u8>> {
        let result = self.command(
            "Page.captureScreenshot",
            json!({"format": "png", "captureBeyondViewport": full_page}),
        )?;
        let data = result
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| BloraError::Other("screenshot data missing".to_owned()))?;
        STANDARD
            .decode(data)
            .map_err(|err| BloraError::Other(format!("screenshot base64: {err}")))
    }

    pub fn mouse(
        &mut self,
        kind: &str,
        x: f64,
        y: f64,
        button: Option<&str>,
        buttons: Option<i64>,
        click_count: Option<i64>,
        modifiers: Option<i64>,
        delta_x: Option<f64>,
        delta_y: Option<f64>,
    ) -> Result<()> {
        let event_type = match kind {
            "move" => "mouseMoved",
            "down" => "mousePressed",
            "up" => "mouseReleased",
            "wheel" => "mouseWheel",
            other => return Err(BloraError::Other(format!("unknown mouse event: {other}"))),
        };
        let button = match button.unwrap_or("left") {
            "right" => "right",
            "middle" => "middle",
            "none" => "none",
            _ => "left",
        };
        let mut params = json!({
            "type": event_type,
            "x": x,
            "y": y,
            "button": button,
            "buttons": buttons.unwrap_or(if kind == "down" { 1 } else { 0 }),
            "clickCount": click_count.unwrap_or(if kind == "down" || kind == "up" { 1 } else { 0 }),
            "modifiers": modifiers.unwrap_or(0),
        });
        if kind == "wheel" {
            params["deltaX"] = json!(delta_x.unwrap_or(0.0));
            params["deltaY"] = json!(delta_y.unwrap_or(0.0));
        }
        self.command("Input.dispatchMouseEvent", params)?;
        Ok(())
    }

    pub fn click_at(&mut self, x: f64, y: f64, click_count: i64) -> Result<()> {
        self.mouse(
            "move",
            x,
            y,
            Some("none"),
            Some(0),
            Some(0),
            None,
            None,
            None,
        )?;
        self.mouse(
            "down",
            x,
            y,
            Some("left"),
            Some(1),
            Some(click_count),
            None,
            None,
            None,
        )?;
        self.mouse(
            "up",
            x,
            y,
            Some("left"),
            Some(0),
            Some(click_count),
            None,
            None,
            None,
        )?;
        Ok(())
    }

    pub fn key(
        &mut self,
        kind: &str,
        key: &str,
        code: Option<&str>,
        text: Option<&str>,
        modifiers: Option<i64>,
    ) -> Result<()> {
        if kind == "insert_text" {
            self.command("Input.insertText", json!({"text": text.unwrap_or(key)}))?;
            return Ok(());
        }
        if kind == "composition" {
            self.command(
                "Input.imeSetComposition",
                json!({
                    "text": text.unwrap_or(""),
                    "selectionStart": text.unwrap_or("").chars().count() as i64,
                    "selectionEnd": text.unwrap_or("").chars().count() as i64,
                }),
            )?;
            return Ok(());
        }
        let event_type = match kind {
            "keydown" => "keyDown",
            "keyup" => "keyUp",
            _ => return Err(BloraError::Other(format!("unknown key event: {kind}"))),
        };
        let key_code = virtual_key_code(key);
        let mut params = json!({
            "type": event_type,
            "key": key,
            "code": code.map(str::to_owned).unwrap_or_else(|| key_to_code(key)),
            "windowsVirtualKeyCode": key_code,
            "nativeVirtualKeyCode": key_code,
            "modifiers": modifiers.unwrap_or(0),
        });
        if kind == "keydown" {
            if let Some(text) = text {
                params["text"] = json!(text);
                params["unmodifiedText"] = json!(text);
            } else if key.chars().count() == 1 {
                params["text"] = json!(key);
                params["unmodifiedText"] = json!(key);
            } else if key == "Enter" {
                params["text"] = json!("\r");
            }
        }
        self.command("Input.dispatchKeyEvent", params)?;
        Ok(())
    }

    pub fn insert_text(&mut self, text: &str) -> Result<()> {
        self.command("Input.insertText", json!({"text": text}))?;
        Ok(())
    }

    pub fn scroll(&mut self, x: f64, y: f64, delta_y: f64) -> Result<()> {
        self.mouse(
            "wheel",
            x,
            y,
            Some("none"),
            Some(0),
            Some(0),
            None,
            Some(0.0),
            Some(delta_y),
        )
    }

    pub fn back(&mut self) -> Result<String> {
        self.reset_diagnostics("back");
        self.evaluate_main("history.back(); 'ok'")?;
        self.wait_ready(10)?;
        self.refresh_state("ready")?;
        self.page_info()
    }

    pub fn forward(&mut self) -> Result<String> {
        self.reset_diagnostics("forward");
        self.evaluate_main("history.forward(); 'ok'")?;
        self.wait_ready(10)?;
        self.refresh_state("ready")?;
        self.page_info()
    }

    pub fn reload(&mut self) -> Result<String> {
        self.reset_diagnostics("reload");
        self.command("Page.reload", json!({}))?;
        self.wait_ready(15)?;
        self.runtime_ctx = None;
        self.refresh_state("ready")?;
        self.page_info()
    }

    pub fn take_dialogs(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.dialogs)
    }

    pub fn handle_dialog(&mut self, accept: bool, prompt_text: Option<&str>) -> Result<()> {
        self.command(
            "Page.handleJavaScriptDialog",
            json!({"accept": accept, "promptText": prompt_text}),
        )?;
        Ok(())
    }

    pub fn pump_events(&mut self) {
        for _ in 0..32 {
            match self.read_message() {
                Ok(Some(value)) => self.handle_event(value),
                Ok(None) => break,
                Err(_) => break,
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.stop_screencast();
        if let Some(child) = self.child.as_mut() {
            terminate_child(child);
        }
        if let Some(proxy) = self.proxy.as_mut() {
            proxy.shutdown();
        }
        if !self.remote {
            let _ = std::fs::remove_dir_all(&self.user_data);
        }
    }

    fn command(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut payload = json!({"id": id, "method": method, "params": params});
        if let Some(session) = &self.page_session {
            payload["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(payload.to_string().into()))
            .map_err(|err| BloraError::Exec(format!("browser send: {err}")))?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if Instant::now() >= deadline {
                return Err(BloraError::Other(format!("browser {method} timed out")));
            }
            let Some(value) = self.read_message()? else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = value.get("error") {
                    return Err(BloraError::Other(format!("browser {method}: {error}")));
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
            self.handle_event(value);
        }
    }

    fn command_browser(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({"id": id, "method": method, "params": params});
        self.socket
            .send(Message::Text(payload.to_string().into()))
            .map_err(|err| BloraError::Exec(format!("browser send: {err}")))?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if Instant::now() >= deadline {
                return Err(BloraError::Other(format!("browser {method} timed out")));
            }
            let Some(value) = self.read_message()? else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = value.get("error") {
                    return Err(BloraError::Other(format!("browser {method}: {error}")));
                }
                return Ok(value.get("result").cloned().unwrap_or(Value::Null));
            }
            self.handle_event(value);
        }
    }

    fn send_only(&mut self, method: &str, params: Value) -> Result<()> {
        let id = self.next_id;
        self.next_id += 1;
        let mut payload = json!({"id": id, "method": method, "params": params});
        if let Some(session) = &self.page_session {
            payload["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(payload.to_string().into()))
            .map_err(|err| BloraError::Exec(format!("browser send: {err}")))?;
        Ok(())
    }

    fn read_message(&mut self) -> Result<Option<Value>> {
        match self.socket.read() {
            Ok(Message::Text(text)) => {
                let value = serde_json::from_str::<Value>(text.as_str())
                    .map_err(|err| BloraError::Other(format!("browser json: {err}")))?;
                Ok(Some(value))
            }
            Ok(Message::Ping(payload)) => {
                let _ = self.socket.send(Message::Pong(payload));
                Ok(None)
            }
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(err))
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                Ok(None)
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                Err(BloraError::Exec("browser connection closed".to_owned()))
            }
            Err(err) => Err(BloraError::Exec(format!("browser read: {err}"))),
        }
    }

    fn handle_event(&mut self, value: Value) {
        let method = value
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        let (target_type, target_id) = self.event_target(&value);
        let session_key = value
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        match method.as_str() {
            "Target.attachedToTarget" => {
                let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
                    return;
                };
                let info = params.get("targetInfo").cloned().unwrap_or(Value::Null);
                let kind = info
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("child")
                    .to_owned();
                let target = info
                    .get("targetId")
                    .and_then(Value::as_str)
                    .unwrap_or(session_id)
                    .to_owned();
                self.session_targets
                    .insert(session_id.to_owned(), (kind.clone(), target));
                if matches!(
                    kind.as_str(),
                    "page" | "iframe" | "worker" | "service_worker" | "shared_worker"
                ) {
                    self.send_only_to(session_id, "Runtime.enable", json!({}));
                    self.send_only_to(session_id, "Log.enable", json!({}));
                    self.send_only_to(
                        session_id,
                        "Network.enable",
                        json!({"maxTotalBufferSize": 10_000_000, "maxResourceBufferSize": 5_000_000}),
                    );
                    if params.get("waitingForDebugger").and_then(Value::as_bool) == Some(true) {
                        self.send_only_to(session_id, "Runtime.runIfWaitingForDebugger", json!({}));
                    }
                }
            }
            "Target.detachedFromTarget" => {
                if let Some(session_id) = params.get("sessionId").and_then(Value::as_str) {
                    self.session_targets.remove(session_id);
                }
            }
            "Page.screencastFrame" => {
                if !session_key.is_empty()
                    && Some(session_key.as_str()) != self.page_session.as_deref()
                {
                    if let Some(frame_id) = params.get("sessionId").and_then(Value::as_i64) {
                        self.send_only_to(
                            &session_key,
                            "Page.screencastFrameAck",
                            json!({"sessionId": frame_id}),
                        );
                    }
                    return;
                }
                if let Some(session_id) = params.get("sessionId").and_then(Value::as_i64) {
                    let _ =
                        self.send_only("Page.screencastFrameAck", json!({"sessionId": session_id}));
                }
                let Some(data) = params.get("data").and_then(Value::as_str) else {
                    return;
                };
                let Ok(jpeg) = STANDARD.decode(data) else {
                    return;
                };
                let metadata = params.get("metadata").cloned().unwrap_or(Value::Null);
                let width = metadata
                    .get("deviceWidth")
                    .and_then(Value::as_f64)
                    .unwrap_or(self.viewport.width as f64) as u32;
                let height = metadata
                    .get("deviceHeight")
                    .and_then(Value::as_f64)
                    .unwrap_or(self.viewport.height as f64) as u32;
                self.frame_seq += 1;
                let _ = self.events.send(BrowserEvent::Frame {
                    jpeg,
                    seq: self.frame_seq,
                    width,
                    height,
                    timestamp: params
                        .get("metadata")
                        .and_then(|m| m.get("timestamp"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                });
            }
            "Page.frameNavigated" => {
                let frame = params.get("frame").cloned().unwrap_or(Value::Null);
                if frame.get("parentId").is_none() {
                    if let Some(id) = frame.get("id").and_then(Value::as_str) {
                        self.frame_id = Some(id.to_owned());
                    }
                    self.runtime_ctx = None;
                    if let Ok(mut shared) = self.shared.lock() {
                        if let Some(url) = frame.get("url").and_then(Value::as_str) {
                            if !url.is_empty() && url != "about:blank" {
                                shared.state.url = url.to_owned();
                                shared.state.status = "ready".to_owned();
                            }
                        }
                    }
                    self.sync_tabs_state();
                }
            }
            "Runtime.executionContextsCleared" => {
                self.runtime_ctx = None;
            }
            "Page.javascriptDialogOpening" => {
                let id = format!("dialog_{}", crate::types::now_ms());
                let dialog_type = params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("alert")
                    .to_owned();
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let default_prompt = params
                    .get("defaultPrompt")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.dialogs.push(params.clone());
                let _ = self.events.send(BrowserEvent::Dialog {
                    id,
                    dialog_type,
                    message,
                    default_prompt,
                });
            }
            "Page.frameRequestedNavigation" => {
                let frame_id = params
                    .get("frameId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let reason = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("other");
                let main_frame = self.frame_id.as_deref().is_none_or(|id| id == frame_id);
                if main_frame && reason != "anchor" {
                    self.reset_diagnostics(reason);
                }
            }
            "Runtime.consoleAPICalled" => {
                let console_type = params.get("type").and_then(Value::as_str).unwrap_or("log");
                let level = match console_type {
                    "error" | "assert" => "error",
                    "warning" => "warn",
                    "debug" | "trace" => "debug",
                    _ => "info",
                };
                let text = console_args_text(
                    params
                        .get("args")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                );
                let (url, line, column) = event_location(&params);
                let entry = json!({
                    "kind": "console",
                    "level": level,
                    "text": text,
                    "source": "console",
                    "console_type": console_type,
                    "url": url,
                    "line": line,
                    "column": column,
                    "target_type": target_type,
                    "target_id": target_id,
                });
                self.push_log(entry);
            }
            "Runtime.exceptionThrown" => {
                let details = params
                    .get("exceptionDetails")
                    .cloned()
                    .unwrap_or(Value::Null);
                let text = details
                    .get("exception")
                    .and_then(|value| value.get("description"))
                    .and_then(Value::as_str)
                    .or_else(|| details.get("text").and_then(Value::as_str))
                    .unwrap_or("Uncaught exception");
                let url = details.get("url").and_then(Value::as_str).or_else(|| {
                    details
                        .pointer("/stackTrace/callFrames/0/url")
                        .and_then(Value::as_str)
                });
                let line = details
                    .get("lineNumber")
                    .and_then(Value::as_i64)
                    .or_else(|| {
                        details
                            .pointer("/stackTrace/callFrames/0/lineNumber")
                            .and_then(Value::as_i64)
                    })
                    .map(|value| value + 1);
                let column = details
                    .get("columnNumber")
                    .and_then(Value::as_i64)
                    .map(|value| value + 1);
                let stack = stack_frames(&details);
                let entry = json!({
                    "kind": "exception",
                    "level": "error",
                    "text": truncate_text(text, 2000),
                    "source": "javascript",
                    "url": url,
                    "line": line,
                    "column": column,
                    "stack": stack,
                    "target_type": target_type,
                    "target_id": target_id,
                });
                self.push_log(entry);
            }
            "Log.entryAdded" => {
                let entry = params.get("entry").cloned().unwrap_or(Value::Null);
                let source = entry
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("browser");
                let level = match entry.get("level").and_then(Value::as_str).unwrap_or("info") {
                    "warning" => "warn",
                    "verbose" => "debug",
                    other => other,
                };
                let text = entry
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let url = entry.get("url").and_then(Value::as_str).map(str::to_owned);
                let line = entry.get("lineNumber").and_then(Value::as_i64);
                let column = entry.get("columnNumber").and_then(Value::as_i64);
                let stack = stack_frames(&entry);
                let log = json!({
                    "kind": "log",
                    "level": level,
                    "text": truncate_text(text, 2000),
                    "source": source,
                    "url": url,
                    "line": line,
                    "column": column,
                    "stack": stack,
                    "target_type": target_type,
                    "target_id": target_id,
                });
                self.push_log(log);
            }
            "Network.requestWillBeSent" => {
                let request_id = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let request = params.get("request").cloned().unwrap_or(Value::Null);
                let url = request
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("GET")
                    .to_owned();
                let resource_type = params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("Other")
                    .to_owned();
                let start = params
                    .get("timestamp")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                if self.diagnostics.requests.len() > 500 {
                    self.diagnostics.requests.clear();
                }
                let key = request_key(&session_key, &request_id);
                self.diagnostics.requests.insert(
                    key,
                    RequestInfo {
                        url,
                        method,
                        resource_type,
                        start,
                        status: None,
                        mime: None,
                        from_cache: false,
                        from_service_worker: false,
                        target_type: target_type.clone(),
                        target_id: target_id.clone(),
                    },
                );
            }
            "Network.responseReceived" => {
                let request_id = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let response = params.get("response").cloned().unwrap_or(Value::Null);
                let status = response.get("status").and_then(Value::as_i64);
                let mime = response
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let from_cache = response
                    .get("fromDiskCache")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let from_sw = response
                    .get("fromServiceWorker")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let response_url = response
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let key = request_key(&session_key, request_id);
                if let Some(info) = self.diagnostics.requests.get_mut(&key) {
                    info.status = status;
                    info.mime = mime;
                    info.from_cache = from_cache;
                    info.from_service_worker = from_sw;
                } else if let Some(url) = response_url {
                    self.diagnostics.requests.insert(
                        key,
                        RequestInfo {
                            url,
                            method: "GET".to_owned(),
                            resource_type: params
                                .get("type")
                                .and_then(Value::as_str)
                                .unwrap_or("Other")
                                .to_owned(),
                            start: 0.0,
                            status,
                            mime,
                            from_cache,
                            from_service_worker: from_sw,
                            target_type: target_type.clone(),
                            target_id: target_id.clone(),
                        },
                    );
                }
            }
            "Network.loadingFinished" => {
                let request_id = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let timestamp = params
                    .get("timestamp")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let size = params
                    .get("encodedDataLength")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as i64;
                let key = request_key(&session_key, request_id);
                if let Some(info) = self.diagnostics.requests.remove(&key) {
                    let duration_ms = if info.start > 0.0 && timestamp > info.start {
                        (timestamp - info.start) * 1000.0
                    } else {
                        0.0
                    };
                    let entry = json!({
                        "kind": "network",
                        "url": info.url,
                        "method": info.method,
                        "type": info.resource_type,
                        "status": info.status,
                        "mime": info.mime,
                        "duration_ms": (duration_ms * 10.0).round() / 10.0,
                        "size": size,
                        "from_cache": info.from_cache,
                        "from_service_worker": info.from_service_worker,
                        "failed": false,
                        "target_type": info.target_type,
                        "target_id": info.target_id,
                    });
                    self.push_network(entry);
                    if info.status.is_some_and(|status| status >= 400) {
                        let log = json!({
                            "kind": "network",
                            "level": "error",
                            "text": format!("HTTP {} {} {}", info.status.unwrap_or(0), info.method, info.url),
                            "source": "network",
                            "url": info.url,
                            "status": info.status,
                            "target_type": info.target_type,
                            "target_id": info.target_id,
                        });
                        self.push_log(log);
                    }
                }
            }
            "Network.loadingFailed" => {
                let request_id = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let timestamp = params
                    .get("timestamp")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let error_text = params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed")
                    .to_owned();
                let canceled = params
                    .get("canceled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let blocked = params
                    .get("blockedReason")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let key = request_key(&session_key, request_id);
                let info = self
                    .diagnostics
                    .requests
                    .remove(&key)
                    .unwrap_or_else(|| RequestInfo {
                        url: String::new(),
                        method: "GET".to_owned(),
                        resource_type: params
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("Other")
                            .to_owned(),
                        start: 0.0,
                        status: None,
                        mime: None,
                        from_cache: false,
                        from_service_worker: false,
                        target_type: target_type.clone(),
                        target_id: target_id.clone(),
                    });
                let duration_ms = if info.start > 0.0 && timestamp > info.start {
                    (timestamp - info.start) * 1000.0
                } else {
                    0.0
                };
                let entry = json!({
                    "kind": "network",
                    "url": info.url,
                    "method": info.method,
                    "type": info.resource_type,
                    "status": info.status,
                    "mime": info.mime,
                    "duration_ms": (duration_ms * 10.0).round() / 10.0,
                    "size": 0,
                    "failed": true,
                    "canceled": canceled,
                    "error": error_text,
                    "blocked_reason": blocked,
                    "target_type": info.target_type,
                    "target_id": info.target_id,
                });
                self.push_network(entry);
                let text = if let Some(blocked) = &blocked {
                    format!(
                        "{} {} failed: {} ({blocked})",
                        info.method, info.url, error_text
                    )
                } else {
                    format!("{} {} failed: {}", info.method, info.url, error_text)
                };
                let log = json!({
                    "kind": "network",
                    "level": if canceled { "warn" } else { "error" },
                    "text": truncate_text(&text, 2000),
                    "source": "network",
                    "url": info.url,
                    "error": error_text,
                    "target_type": info.target_type,
                    "target_id": info.target_id,
                });
                self.push_log(log);
            }
            _ => {}
        }
    }
}

impl Drop for CdpBrowser {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            terminate_child(child);
        }
    }
}

fn terminate_child(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn remote_ws_url(base: &str) -> Result<String> {
    let trimmed = base.trim_end_matches('/');
    let address = trimmed.strip_prefix("http://").ok_or_else(|| {
        BloraError::Other("BLORA_BROWSER_CDP must be http://host:port".to_owned())
    })?;
    let host_port = address.split('/').next().unwrap_or(address);
    let mut stream = TcpStream::connect(host_port)
        .map_err(|err| BloraError::Exec(format!("connect remote browser: {err}")))?;
    use std::io::{Read, Write};
    let request =
        format!("GET /json/version HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|err| BloraError::Exec(format!("remote browser request: {err}")))?;
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let marker = "\"webSocketDebuggerUrl\"";
    let start = response.find(marker).ok_or_else(|| {
        BloraError::Other("remote browser did not return a debugger URL".to_owned())
    })?;
    let rest = &response[start + marker.len()..];
    let quote = rest
        .find('"')
        .ok_or_else(|| BloraError::Other("remote browser debugger URL malformed".to_owned()))?;
    let rest = &rest[quote + 1..];
    let end = rest
        .find('"')
        .ok_or_else(|| BloraError::Other("remote browser debugger URL malformed".to_owned()))?;
    Ok(rest[..end].replace("\\/", "/"))
}

pub fn browser_home() -> PathBuf {
    if let Ok(home) = std::env::var("BLORA_HOME") {
        return PathBuf::from(home);
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".blora");
    }
    PathBuf::from(".blora")
}

pub fn read_devtools_port(user_data: &Path, timeout: Duration) -> Result<(u16, String)> {
    let path = user_data.join("DevToolsActivePort");
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                if let Ok(port) = port.trim().parse::<u16>() {
                    return Ok((port, path.trim().to_owned()));
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(BloraError::Other(
                "browser did not expose DevToolsActivePort".to_owned(),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn find_browser() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("BLORA_BROWSER") {
        return Some(PathBuf::from(path));
    }
    for name in [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "microsoft-edge",
        "msedge",
    ] {
        if let Some(path) = find_in_path(name) {
            return Some(path);
        }
    }
    for candidate in [
        PathBuf::from("target/chromium/chrome"),
        PathBuf::from("target/chromium/chrome-headless-shell"),
        PathBuf::from("../../target/chromium/chrome"),
        PathBuf::from("../../target/chromium/chrome-headless-shell"),
        PathBuf::from("tests/fixtures/chromium/chrome"),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let cache = PathBuf::from(home).join(".cache").join("ms-playwright");
        if let Ok(entries) = std::fs::read_dir(cache) {
            let mut dirs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            dirs.sort();
            for dir in dirs.into_iter().rev() {
                for candidate in [
                    dir.join("chrome-linux64").join("chrome"),
                    dir.join("chrome-linux").join("chrome"),
                    dir.join("chrome-headless-shell-linux64")
                        .join("chrome-headless-shell"),
                ] {
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn virtual_key_code(key: &str) -> i64 {
    match key {
        "Enter" => 13,
        "Tab" => 9,
        "Escape" => 27,
        "Backspace" => 8,
        "Delete" => 46,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Home" => 36,
        "End" => 35,
        "PageUp" => 33,
        "PageDown" => 34,
        " " => 32,
        _ => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) if ch.is_ascii_alphabetic() => ch.to_ascii_uppercase() as i64,
                (Some(ch), None) if ch.is_ascii_digit() => ch as i64,
                _ => 0,
            }
        }
    }
}

fn key_to_code(key: &str) -> String {
    match key {
        " " => "Space".to_owned(),
        "Enter" | "Tab" | "Escape" | "Backspace" | "Delete" | "ArrowLeft" | "ArrowUp"
        | "ArrowRight" | "ArrowDown" | "Home" | "End" | "PageUp" | "PageDown" => key.to_owned(),
        other if other.chars().count() == 1 => {
            let ch = other.chars().next().unwrap_or(' ');
            if ch.is_ascii_alphabetic() {
                format!("Key{}", ch.to_ascii_uppercase())
            } else if ch.is_ascii_digit() {
                format!("Digit{ch}")
            } else {
                other.to_owned()
            }
        }
        other => other.to_owned(),
    }
}

fn request_key(session: &str, request_id: &str) -> String {
    format!("{session}:{request_id}")
}

fn sensitive_text_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"(?i)(\b(?:token|password|passwd|secret|authorization|api[_-]?key|cookie)\b\s*[:=]\s*)([^\s,&;]+)",
        )
        .expect("sensitive text regex")
    })
}

fn bearer_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._~+/=-]+").expect("bearer regex"))
}

fn url_secret_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?i)([?&](?:token|password|passwd|secret|api[_-]?key|code|key)=)[^&\s#]+")
            .expect("url secret regex")
    })
}

fn redact_text(text: &str) -> String {
    let text = bearer_regex().replace_all(text, "${1}[redacted]");
    sensitive_text_regex()
        .replace_all(&text, "${1}[redacted]")
        .into_owned()
}

fn redact_url(url: &str) -> String {
    url_secret_regex()
        .replace_all(url, "${1}[redacted]")
        .into_owned()
}

fn vitals_script() -> &'static str {
    r#"(() => {
      if (window.__bloraVitals) return;
      const state = { lcp: null, cls: 0, longTasks: [], inp: null, fid: null };
      window.__bloraVitals = state;
      const observe = (type, handler) => {
        try {
          new PerformanceObserver(list => handler(list.getEntries())).observe({ type, buffered: true });
        } catch (_) {}
      };
      observe('largest-contentful-paint', entries => {
        const last = entries[entries.length - 1];
        if (last) state.lcp = { value: last.startTime, size: last.size || 0, url: last.url || '' };
      });
      observe('layout-shift', entries => {
        for (const entry of entries) {
          if (!entry.hadRecentInput) state.cls += entry.value || 0;
        }
      });
      observe('longtask', entries => {
        for (const entry of entries) {
          state.longTasks.push({ start: entry.startTime, duration: entry.duration });
          if (state.longTasks.length > 30) state.longTasks.shift();
        }
      });
      observe('event', entries => {
        for (const entry of entries) {
          if (entry.interactionId && entry.duration > (state.inp || 0)) state.inp = entry.duration;
        }
      });
      observe('first-input', entries => {
        const entry = entries[0];
        if (entry) state.fid = entry.processingStart - entry.startTime;
      });
    })()"#
}

fn tail_values(mut values: Vec<Value>, limit: usize) -> Vec<Value> {
    if values.len() > limit {
        let overflow = values.len() - limit;
        values.drain(0..overflow);
    }
    values
}

fn truncate_text(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

fn console_args_text(args: &[Value]) -> String {
    let parts: Vec<String> = args
        .iter()
        .map(|arg| {
            if let Some(value) = arg.get("value") {
                if let Some(text) = value.as_str() {
                    return text.to_owned();
                }
                return value.to_string();
            }
            if let Some(description) = arg.get("description").and_then(Value::as_str) {
                return description.to_owned();
            }
            if let Some(value) = arg.get("unserializableValue").and_then(Value::as_str) {
                return value.to_owned();
            }
            arg.get("type")
                .and_then(Value::as_str)
                .unwrap_or("undefined")
                .to_owned()
        })
        .collect();
    truncate_text(&parts.join(" "), 2000)
}

fn stack_frames(value: &Value) -> Vec<Value> {
    value
        .pointer("/stackTrace/callFrames")
        .or_else(|| value.get("callFrames"))
        .and_then(Value::as_array)
        .map(|frames| {
            frames
                .iter()
                .take(5)
                .map(|frame| {
                    json!({
                        "function": frame.get("functionName").and_then(Value::as_str).unwrap_or(""),
                        "url": frame.get("url").and_then(Value::as_str).unwrap_or(""),
                        "line": frame.get("lineNumber").and_then(Value::as_i64).map(|line| line + 1),
                        "column": frame.get("columnNumber").and_then(Value::as_i64).map(|column| column + 1),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn event_location(value: &Value) -> (Option<String>, Option<i64>, Option<i64>) {
    let frame = value
        .pointer("/stackTrace/callFrames/0")
        .or_else(|| value.pointer("/callFrames/0"));
    match frame {
        Some(frame) => (
            frame.get("url").and_then(Value::as_str).map(str::to_owned),
            frame
                .get("lineNumber")
                .and_then(Value::as_i64)
                .map(|line| line + 1),
            frame
                .get("columnNumber")
                .and_then(Value::as_i64)
                .map(|column| column + 1),
        ),
        None => (None, None, None),
    }
}

pub fn update_state<F: FnOnce(&mut BrowserState)>(shared: &Arc<Mutex<SessionShared>>, update: F) {
    if let Ok(mut guard) = shared.lock() {
        update(&mut guard.state);
    }
}

#[cfg(test)]
mod tests {
    use super::{redact_text, redact_url};

    #[test]
    fn redacts_sensitive_console_and_url_values() {
        let text = redact_text("password=hunter2 Authorization: Bearer abc.def token=xyz");
        assert!(!text.contains("hunter2"));
        assert!(!text.contains("abc.def"));
        assert!(!text.contains("xyz"));
        assert!(text.contains("[redacted]"));
        let url = redact_url("https://example.com/?token=secret&ok=1");
        assert!(!url.contains("secret"));
        assert!(url.contains("ok=1"));
    }
}

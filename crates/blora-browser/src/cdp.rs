// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Minimal synchronous CDP driver used by one browser-session actor thread.

use crate::state::SessionShared;
use crate::types::{BrowserEvent, BrowserState, Viewport};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use blora_types::{BloraError, Result};
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const EDITOR_JS: &str = include_str!("runtime/editor.js");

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
        let remote_url = std::env::var("BLORA_BROWSER_CDP").ok().filter(|value| !value.trim().is_empty());
        let (child, mut socket, remote) = if let Some(base) = remote_url {
            let ws_url = remote_ws_url(base.trim())?;
            let (socket, _) = tungstenite::connect(ws_url)
                .map_err(|err| BloraError::Exec(format!("browser websocket: {err}")))?;
            (None, socket, true)
        } else {
            let executable = find_browser().ok_or_else(|| {
                BloraError::Other(
                    "no Chrome/Chromium found; install Chromium or set BLORA_BROWSER".to_owned(),
                )
            })?;
            std::fs::create_dir_all(&user_data).map_err(BloraError::exec)?;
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
            let child = command
                .spawn()
                .map_err(|err| BloraError::Exec(format!("start browser: {err}")))?;
            let (port, path) = read_devtools_port(&user_data, Duration::from_secs(15))?;
            let url = format!("ws://127.0.0.1:{port}{path}");
            let (socket, _) = tungstenite::connect(url)
                .map_err(|err| BloraError::Exec(format!("browser websocket: {err}")))?;
            (Some(child), socket, false)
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
            user_data,
        };
        let target = browser.command_browser("Target.createTarget", json!({"url": "about:blank"}))?;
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
        browser.target_id = target_id;
        browser.page_session = page_session;
        browser.command("Page.enable", json!({}))?;
        browser.command("Runtime.enable", json!({}))?;
        browser.command(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": console_capture_script()}),
        )?;
        browser.set_viewport(Viewport::default())?;
        browser.start_screencast()?;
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
                value.get("url").and_then(Value::as_str).unwrap_or_default().to_owned(),
                value.get("title").and_then(Value::as_str).unwrap_or_default().to_owned(),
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
        self.publish_state();
        Ok(())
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
            value.get("title").and_then(Value::as_str).unwrap_or_default(),
            value.get("url").and_then(Value::as_str).unwrap_or_default(),
            value.get("text").and_then(Value::as_str).unwrap_or_default(),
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
                exception.get("text").and_then(Value::as_str).unwrap_or("exception")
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

    pub fn snapshot_text(&mut self) -> Result<String> {
        let value = self.runtime_call("snapshot", json!([]))?;
        let title = value.get("title").and_then(Value::as_str).unwrap_or_default();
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
        self.mouse("move", x, y, Some("none"), Some(0), Some(0), None, None, None)?;
        self.mouse("down", x, y, Some("left"), Some(1), Some(click_count), None, None, None)?;
        self.mouse("up", x, y, Some("left"), Some(0), Some(click_count), None, None, None)?;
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
        self.mouse("wheel", x, y, Some("none"), Some(0), Some(0), None, Some(0.0), Some(delta_y))
    }

    pub fn back(&mut self) -> Result<String> {
        self.evaluate_main("history.back(); 'ok'")?;
        self.wait_ready(10)?;
        self.refresh_state("ready")?;
        self.page_info()
    }

    pub fn forward(&mut self) -> Result<String> {
        self.evaluate_main("history.forward(); 'ok'")?;
        self.wait_ready(10)?;
        self.refresh_state("ready")?;
        self.page_info()
    }

    pub fn reload(&mut self) -> Result<String> {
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
            let _ = child.kill();
            let _ = child.wait();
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
        match method.as_str() {
            "Page.screencastFrame" => {
                if let Some(session_id) = params.get("sessionId").and_then(Value::as_i64) {
                    let _ = self.send_only("Page.screencastFrameAck", json!({"sessionId": session_id}));
                }
                let Some(data) = params.get("data").and_then(Value::as_str) else {
                    return;
                };
                let Ok(jpeg) = STANDARD.decode(data) else {
                    return;
                };
                let metadata = params.get("metadata").cloned().unwrap_or(Value::Null);
                let width = metadata.get("deviceWidth").and_then(Value::as_f64).unwrap_or(self.viewport.width as f64) as u32;
                let height = metadata.get("deviceHeight").and_then(Value::as_f64).unwrap_or(self.viewport.height as f64) as u32;
                self.frame_seq += 1;
                let _ = self.events.send(BrowserEvent::Frame {
                    jpeg,
                    seq: self.frame_seq,
                    width,
                    height,
                    timestamp: params.get("metadata").and_then(|m| m.get("timestamp")).and_then(Value::as_f64).unwrap_or(0.0),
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
                        let _ = self.events.send(BrowserEvent::State {
                            state: shared.state.clone(),
                        });
                    }
                }
            }
            "Runtime.executionContextsCleared" => {
                self.runtime_ctx = None;
            }
            "Page.javascriptDialogOpening" => {
                let id = format!("dialog_{}", crate::types::now_ms());
                let dialog_type = params.get("type").and_then(Value::as_str).unwrap_or("alert").to_owned();
                let message = params.get("message").and_then(Value::as_str).unwrap_or_default().to_owned();
                let default_prompt = params.get("defaultPrompt").and_then(Value::as_str).unwrap_or_default().to_owned();
                self.dialogs.push(params.clone());
                let _ = self.events.send(BrowserEvent::Dialog {
                    id,
                    dialog_type,
                    message,
                    default_prompt,
                });
            }
            _ => {}
        }
    }
}

impl Drop for CdpBrowser {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
    }
}

fn remote_ws_url(base: &str) -> Result<String> {
    let trimmed = base.trim_end_matches('/');
    let address = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| BloraError::Other("BLORA_BROWSER_CDP must be http://host:port".to_owned()))?;
    let host_port = address.split('/').next().unwrap_or(address);
    let mut stream = TcpStream::connect(host_port)
        .map_err(|err| BloraError::Exec(format!("connect remote browser: {err}")))?;
    use std::io::{Read, Write};
    let request = format!("GET /json/version HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|err| BloraError::Exec(format!("remote browser request: {err}")))?;
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let marker = "\"webSocketDebuggerUrl\"";
    let start = response
        .find(marker)
        .ok_or_else(|| BloraError::Other("remote browser did not return a debugger URL".to_owned()))?;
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
                    dir.join("chrome-headless-shell-linux64").join("chrome-headless-shell"),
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

fn console_capture_script() -> &'static str {
    "(() => {\
      if (window.__bloraConsole) return;\
      window.__bloraConsole = [];\
      for (const level of ['log','info','warn','error','debug']) {\
        const original = console[level];\
        console[level] = (...args) => {\
          try {\
            window.__bloraConsole.push({level, text: args.map(a => { try { return typeof a === 'string' ? a : JSON.stringify(a); } catch { return String(a); } }).join(' '), time: Date.now()});\
            if (window.__bloraConsole.length > 200) window.__bloraConsole.shift();\
          } catch (_) {}\
          original.apply(console, args);\
        };\
      }\
    })()"
}

pub fn update_state<F: FnOnce(&mut BrowserState)>(shared: &Arc<Mutex<SessionShared>>, update: F) {
    if let Ok(mut guard) = shared.lock() {
        update(&mut guard.state);
    }
}

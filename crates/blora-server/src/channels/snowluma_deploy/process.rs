// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Child-process / Docker lifecycle management for deployed SnowLuma.

use super::config::{generate_webui_password, release_has_bundled_node};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const DOCKER_IMAGE_DEFAULT: &str = "motricseven7/snowluma";
const AUTO_LOGIN_FILE: &str = "blora-login.html";

const AUTO_LOGIN_HTML: &str = r##"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>正在登录 SnowLuma WebUI</title>
<style>
  body { margin: 0; min-height: 100vh; display: flex; align-items: center; justify-content: center; background: #0f1117; color: #e6e8ee; font-family: system-ui, -apple-system, "Segoe UI", sans-serif; }
  .card { width: 360px; max-width: 90vw; padding: 28px; border-radius: 14px; background: #181b24; border: 1px solid #2a2f3d; box-shadow: 0 16px 40px rgba(0,0,0,.35); }
  h2 { margin: 0 0 12px; font-size: 18px; }
  p { color: #a3abc2; font-size: 14px; line-height: 1.6; }
  input { width: 100%; box-sizing: border-box; margin: 6px 0 10px; padding: 10px 12px; border-radius: 8px; border: 1px solid #353c4f; background: #0f1117; color: #e6e8ee; font-size: 14px; }
  button { width: 100%; padding: 10px 12px; border: 0; border-radius: 8px; background: #4f7cff; color: #fff; font-size: 14px; cursor: pointer; }
  a { display: block; margin-top: 14px; text-align: center; color: #8aa6ff; font-size: 13px; text-decoration: none; }
</style>
</head>
<body>
<div class="card">
  <h2>SnowLuma 管理后台</h2>
  <p id="msg">正在自动登录，请稍候…</p>
  <div id="manual" style="display:none">
    <input id="pwd" type="password" placeholder="WebUI 登录密码" autocomplete="current-password">
    <div id="totpWrap" style="display:none">
      <input id="totp" type="text" inputmode="numeric" placeholder="6 位二次验证码（TOTP）">
    </div>
    <button id="loginBtn" type="button">登录并进入后台</button>
  </div>
  <a href="/">前往 WebUI 首页</a>
</div>
<script>
(function () {
  var msg = document.getElementById('msg');
  var manual = document.getElementById('manual');
  var pwdInput = document.getElementById('pwd');
  var totpWrap = document.getElementById('totpWrap');
  var totpInput = document.getElementById('totp');
  var busy = false;
  function fromB64Url(s) {
    var b64 = s.replace(/-/g, '+').replace(/_/g, '/');
    var pad = (4 - (b64.length % 4)) % 4;
    var bin = atob(b64 + '===='.slice(0, pad));
    var bytes = Uint8Array.from(bin, function (c) { return c.charCodeAt(0); });
    return new TextDecoder().decode(bytes);
  }
  function submit(password, totp) {
    if (busy) return;
    busy = true;
    msg.textContent = '正在登录…';
    var body = { password: password };
    if (totp) body.totp = totp;
    fetch('/api/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body)
    }).then(function (r) { return r.json().catch(function () { return {}; }).then(function (d) { return { ok: r.ok, d: d }; }); })
      .then(function (res) {
        busy = false;
        var d = res.d || {};
        if (res.ok && typeof d.token === 'string' && d.token) {
          try { localStorage.setItem('snowluma_token', d.token); } catch (e) {}
          location.replace('/');
          return;
        }
        pwdInput.value = password || pwdInput.value;
        manual.style.display = 'block';
        if (d.needsTotp) {
          totpWrap.style.display = 'block';
          msg.textContent = '该账号已开启二次验证，请输入验证器中的 6 位验证码。';
          totpInput.focus();
          return;
        }
        msg.textContent = (d.message || '自动登录未完成') + '。若你已在 WebUI 修改过密码，请输入新密码。';
        pwdInput.focus();
      })
      .catch(function () {
        busy = false;
        manual.style.display = 'block';
        msg.textContent = '无法连接 WebUI，请确认服务仍在运行，或手动输入密码重试。';
      });
  }
  document.getElementById('loginBtn').addEventListener('click', function () {
    submit(pwdInput.value, totpInput.value.trim());
  });
  [pwdInput, totpInput].forEach(function (el) {
    el.addEventListener('keydown', function (ev) {
      if (ev.key === 'Enter') submit(pwdInput.value, totpInput.value.trim());
    });
  });
  var hash = location.hash.slice(1);
  if (hash) {
    try { history.replaceState(null, '', location.pathname); } catch (e) {}
    var pwd = '';
    try { pwd = fromB64Url(hash); } catch (e) {}
    if (pwd) { submit(pwd, ''); return; }
  }
  manual.style.display = 'block';
  msg.textContent = '请输入密码登录 SnowLuma WebUI。';
  pwdInput.focus();
})();
</script>
</body>
</html>
"##;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct DeployState {
    pub installed: bool,
    pub method: String,
    pub version: Option<String>,
    pub previous_version: Option<String>,
    pub flavor: String,
    pub docker_image: String,
    pub install_dir: PathBuf,
    pub webui_host: String,
    pub webui_port: u16,
    pub http_port: u16,
    pub ws_port: u16,
    pub webui_password: Option<String>,
    pub mode: String,
    pub channel_id: Option<String>,
    pub auto_start: bool,
    pub accept_consent: bool,
    pub hook_autoload: bool,
    pub github_repo: Option<String>,
    pub mirror: Option<String>,
    pub status_command_enabled: bool,
}

impl Default for DeployState {
    fn default() -> Self {
        Self {
            installed: false,
            method: "native".to_owned(),
            version: None,
            previous_version: None,
            flavor: "full".to_owned(),
            docker_image: DOCKER_IMAGE_DEFAULT.to_owned(),
            install_dir: PathBuf::new(),
            webui_host: "127.0.0.1".to_owned(),
            webui_port: 5099,
            http_port: 3000,
            ws_port: 3001,
            webui_password: None,
            mode: blora_types::channels::SNOWLUMA_MODE_WEBSOCKET.to_owned(),
            channel_id: None,
            auto_start: true,
            accept_consent: false,
            hook_autoload: true,
            github_repo: None,
            mirror: None,
            status_command_enabled: true,
        }
    }
}

pub(crate) struct RunningHandle {
    kind: RunningKind,
    stop_flag: Arc<AtomicBool>,
    _process_lock: Option<fs::File>,
    #[allow(dead_code)]
    pub(crate) started_at: Instant,
}

enum RunningKind {
    Child(Mutex<Child>),
    Docker { container: String },
}

pub(crate) struct ProcessSupervisor {
    state: Mutex<DeployState>,
    state_path: PathBuf,
    running: Mutex<Option<Arc<RunningHandle>>>,
    lifecycle: Mutex<()>,
    bound_webui_url: Arc<Mutex<Option<String>>>,
    pid_path: PathBuf,
    process_lock_path: PathBuf,
    qq_runtime: super::qq_runtime::QqRuntime,
    pub(crate) log_path: PathBuf,
    pub(crate) operation_lock_path: PathBuf,
}

impl ProcessSupervisor {
    pub(crate) fn new(deploy_root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&deploy_root);
        let _ = blora_types::restrict_private_path(&deploy_root, true);
        let state_path = deploy_root.join("state.json");
        let mut state = fs::read_to_string(&state_path)
            .ok()
            .and_then(|s| serde_json::from_str::<DeployState>(&s).ok())
            .unwrap_or_default();
        if state.install_dir.as_os_str().is_empty() {
            state.install_dir = deploy_root.join("runtime");
        }
        let log_path = deploy_root.join("logs").join("blora-snowluma.log");
        let pid_path = deploy_root.join("snowluma.pid");
        let bound_webui_url = if read_live_pid(&pid_path).is_some() {
            last_webui_url_from_log(&log_path, 0)
        } else {
            None
        };
        Self {
            state: Mutex::new(state),
            state_path,
            running: Mutex::new(None),
            lifecycle: Mutex::new(()),
            bound_webui_url: Arc::new(Mutex::new(bound_webui_url)),
            pid_path,
            process_lock_path: deploy_root.join("snowluma-process.lock"),
            qq_runtime: super::qq_runtime::QqRuntime::new(&deploy_root),
            log_path,
            operation_lock_path: deploy_root.join(".deploy.lock"),
        }
    }

    pub(crate) fn deploy_root(&self) -> PathBuf {
        self.state_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    pub(crate) fn data_dir(&self) -> PathBuf {
        self.deploy_root().join("data")
    }

    pub(crate) fn releases_dir(&self) -> PathBuf {
        self.deploy_root().join("releases")
    }

    pub(crate) fn downloads_dir(&self) -> PathBuf {
        self.deploy_root().join("downloads")
    }

    pub(crate) fn state_snapshot(&self) -> DeployState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn save_state(&self, next: DeployState) -> Result<(), String> {
        if let Some(parent) = self.state_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建状态目录失败: {e}"))?;
            let _ = blora_types::restrict_private_path(parent, true);
        }
        let mut bytes = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        let tmp = self.state_path.with_extension("json.tmp");
        fs::write(&tmp, &bytes).map_err(|e| format!("写入状态文件失败: {e}"))?;
        let _ = blora_types::restrict_private_path(&tmp, false);
        fs::rename(&tmp, &self.state_path).map_err(|e| format!("提交状态文件失败: {e}"))?;
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }

    pub(crate) fn acquire_operation_lock(&self) -> Result<fs::File, String> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&self.operation_lock_path)
            .map_err(|e| format!("打开部署锁文件失败: {e}"))?;
        fs4::FileExt::try_lock(&file)
            .map_err(|e| format!("已有 SnowLuma 部署/升级/卸载任务正在执行: {e}"))?;
        Ok(file)
    }

    pub(crate) fn append_log(&self, line: &str) {
        if let Some(parent) = self.log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            let ts = chrono::Utc::now().to_rfc3339();
            let _ = writeln!(file, "[{ts}] {line}");
        }
    }

    pub(crate) fn read_logs(&self, tail: usize) -> Vec<String> {
        let limit = tail.min(5000);
        let Ok(mut file) = fs::File::open(&self.log_path) else {
            return Vec::new();
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let read_from = len.saturating_sub(512 * 1024);
        if read_from > 0 {
            let _ = file.seek(SeekFrom::Start(read_from));
        }
        let mut buf = Vec::new();
        let _ = file.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        let mut lines = text.lines();
        if read_from > 0 {
            // The first line may start mid-record after seeking.
            lines.next();
        }
        let mut out: Vec<String> = Vec::new();
        let mut last: Option<&str> = None;
        for line in lines {
            if last == Some(line) {
                continue;
            }
            last = Some(line);
            if is_noise_log_line(line) {
                continue;
            }
            out.push(line.to_owned());
        }
        let start = out.len().saturating_sub(limit);
        out[start..].to_vec()
    }

    pub(crate) fn is_running(&self) -> bool {
        let tracked = {
            let mut slot = self.running.lock().unwrap_or_else(|e| e.into_inner());
            let alive = slot.as_ref().map(|handle| match &handle.kind {
                RunningKind::Child(cell) => matches!(
                    cell.lock().unwrap_or_else(|e| e.into_inner()).try_wait(),
                    Ok(None)
                ),
                RunningKind::Docker { container } => docker_container_running(container),
            });
            match alive {
                Some(true) => Some(true),
                Some(false) => {
                    // Reap the exited child and release the process lock so a
                    // replacement instance can take over without waiting.
                    if let Some(handle) = slot.take() {
                        handle.stop_flag.store(true, Ordering::Relaxed);
                    }
                    let _ = fs::remove_file(&self.pid_path);
                    Some(false)
                }
                None => None,
            }
        };
        match tracked {
            Some(running) => running,
            None => read_live_pid(&self.pid_path).is_some(),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn active_version(&self) -> Option<String> {
        self.state_snapshot().version
    }

    fn command_for_release(
        &self,
        release_dir: &Path,
        state: &DeployState,
    ) -> Result<(PathBuf, Vec<String>, Vec<(String, String)>), String> {
        let entry = release_dir.join("index.mjs");
        if !entry.is_file() {
            return Err(format!(
                "SnowLuma 运行入口不存在: {}（请先完成安装）",
                entry.display()
            ));
        }
        let node = release_has_bundled_node(release_dir)
            .or_else(|| super::config::has_node_runtime().map(|_| PathBuf::from("node")))
            .ok_or_else(|| {
                "未找到 Node.js 运行时。发行包未自带 node，且 PATH 中无 node（Lite 版需 Node 24.22.1+ 或 26.12.1+）".to_owned()
            })?;
        let mut envs = vec![
            ("SNOWLUMA_WEBUI_HOST".to_owned(), state.webui_host.clone()),
            (
                "SNOWLUMA_WEBUI_PORT".to_owned(),
                state.webui_port.to_string(),
            ),
            (
                "SNOWLUMA_HOOK_AUTOLOAD".to_owned(),
                if state.hook_autoload {
                    "1".into()
                } else {
                    "0".into()
                },
            ),
        ];
        if state.webui_password.as_deref().unwrap_or("").is_empty() {
            let pwd = generate_webui_password();
            envs.push(("SNOWLUMA_WEBUI_BOOTSTRAP_PASSWORD".to_owned(), pwd));
        } else {
            envs.push((
                "SNOWLUMA_WEBUI_BOOTSTRAP_PASSWORD".to_owned(),
                state.webui_password.clone().unwrap_or_default(),
            ));
        }
        if state.accept_consent {
            envs.push(("SNOWLUMA_ACCEPT_EULA".to_owned(), "1".to_owned()));
            envs.push(("SNOWLUMA_ACCEPT_PRIVACY".to_owned(), "1".to_owned()));
        }
        match self.qq_runtime.prepare_for_start() {
            Ok(Some(qq_envs)) => {
                for (k, v) in qq_envs {
                    if let Some(existing) = envs.iter_mut().find(|(ek, _)| *ek == k) {
                        existing.1 = v;
                    } else {
                        envs.push((k, v));
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                self.qq_runtime.note_error(&err);
                self.append_log(&format!("QQ managed runtime not started: {err}"));
            }
        }
        Ok((node, vec![entry.to_string_lossy().to_string()], envs))
    }

    /// Returns `true` when this supervisor spawned a new process, `false` when
    /// SnowLuma was already running or managed by another live Blora instance.
    fn start_native_locked(&self, release_dir: &Path) -> Result<bool, String> {
        if self.is_running() {
            return Ok(false);
        }
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();

        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&self.process_lock_path)
            .map_err(|e| format!("打开 SnowLuma 进程锁失败: {e}"))?;
        if fs4::FileExt::try_lock(&lock_file).is_err() {
            self.append_log(
                "another Blora instance already manages SnowLuma for this home; skipping duplicate start",
            );
            return Ok(false);
        }

        let mut state = self.state_snapshot();
        write_auto_login_page(release_dir);
        let data_dir = self.data_dir();
        fs::create_dir_all(&data_dir).map_err(|e| format!("创建数据目录失败: {e}"))?;
        if let Some(parent) = self.log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        compact_log_if_large(&self.log_path, 8 * 1024 * 1024);
        let mut log_out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .map_err(|e| format!("打开日志文件失败: {e}"))?;
        let log_offset = log_out.metadata().map(|m| m.len()).unwrap_or(0);
        let log_err = log_out
            .try_clone()
            .map_err(|e| format!("复制日志句柄失败: {e}"))?;
        let (program, args, envs) = self.command_for_release(release_dir, &state)?;
        self.append_log(&format!(
            "starting native SnowLuma v{} from {}",
            state.version.as_deref().unwrap_or("?"),
            release_dir.display()
        ));
        cleanup_orphan_snowluma_groups(release_dir);
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .current_dir(&data_dir)
            .envs(envs.iter().cloned())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 SnowLuma 进程失败: {e}"))?;
        if let Some(stdout) = child.stdout.take() {
            spawn_filtered_log_reader(stdout, log_out);
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_filtered_log_reader(stderr, log_err);
        }
        let pid = child.id();
        let _ = fs::write(&self.pid_path, pid.to_string());
        let _ = blora_types::restrict_private_path(&self.pid_path, false);
        // Persist a generated bootstrap password if we just created one.
        if let Some((_, val)) = envs
            .iter()
            .find(|(k, _)| k == "SNOWLUMA_WEBUI_BOOTSTRAP_PASSWORD")
        {
            if state.webui_password.as_deref().unwrap_or("").is_empty() {
                state.webui_password = Some(val.clone());
                let _ = self.save_state(state.clone());
            }
        }
        *self
            .bound_webui_url
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let stop_flag = Arc::new(AtomicBool::new(false));
        spawn_webui_url_watcher(
            self.log_path.clone(),
            log_offset,
            Arc::clone(&self.bound_webui_url),
            Arc::clone(&stop_flag),
        );
        let handle = Arc::new(RunningHandle {
            kind: RunningKind::Child(Mutex::new(child)),
            stop_flag,
            _process_lock: Some(lock_file),
            started_at: Instant::now(),
        });
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(true)
    }

    fn start_docker_locked(&self) -> Result<bool, String> {
        if self.is_running() {
            return Ok(false);
        }
        if docker_name_exists("blora-snowluma") {
            let _ = Command::new("docker")
                .args(["rm", "-f", "blora-snowluma"])
                .output();
        }
        let state = self.state_snapshot();
        let data_dir = self.data_dir();
        let config_dir = data_dir.join("config");
        fs::create_dir_all(&config_dir).map_err(|e| format!("创建配置目录失败: {e}"))?;
        let mut cmd = Command::new("docker");
        cmd.args([
            "run",
            "-d",
            "--name",
            "blora-snowluma",
            "--restart",
            if state.auto_start {
                "unless-stopped"
            } else {
                "no"
            },
            "-p",
            &format!("127.0.0.1:{}:5099", state.webui_port),
            "-p",
            &format!("127.0.0.1:{}:3000", state.http_port),
            "-p",
            &format!("127.0.0.1:{}:3001", state.ws_port),
            "-v",
            &format!("{}:/app/config", config_dir.to_string_lossy()),
            "-e",
            &format!("SNOWLUMA_WEBUI_HOST={}", state.webui_host),
            "-e",
            "SNOWLUMA_WEBUI_PORT=5099",
        ]);
        if let Some(pwd) = state.webui_password.as_deref().filter(|s| !s.is_empty()) {
            cmd.args(["-e", &format!("SNOWLUMA_WEBUI_BOOTSTRAP_PASSWORD={pwd}")]);
        }
        if state.accept_consent {
            cmd.args([
                "-e",
                "SNOWLUMA_ACCEPT_EULA=1",
                "-e",
                "SNOWLUMA_ACCEPT_PRIVACY=1",
            ]);
        }
        if state.hook_autoload {
            cmd.args(["-e", "SNOWLUMA_HOOK_AUTOLOAD=1"]);
        }
        cmd.arg(&state.docker_image);
        let output = cmd
            .output()
            .map_err(|e| format!("执行 docker run 失败: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "docker run 失败: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let handle = Arc::new(RunningHandle {
            kind: RunningKind::Docker {
                container: "blora-snowluma".to_owned(),
            },
            stop_flag: Arc::new(AtomicBool::new(false)),
            _process_lock: None,
            started_at: Instant::now(),
        });
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        *self
            .bound_webui_url
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.append_log("started Docker container blora-snowluma");
        Ok(true)
    }

    pub(crate) fn start(&self) -> Result<(), String> {
        let _guard = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.start_locked().map(|_| ())
    }

    /// Auto-start on daemon boot: take ownership of an orphaned SnowLuma if
    /// possible, otherwise leave another live instance alone. Returns whether
    /// this supervisor actually spawned the process.
    pub(crate) fn start_for_autostart(&self) -> Result<bool, String> {
        let _guard = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_running() {
            self.stop_locked()?;
            std::thread::sleep(Duration::from_millis(300));
        }
        self.start_locked()
    }

    fn start_locked(&self) -> Result<bool, String> {
        let state = self.state_snapshot();
        if state.method == "docker" {
            self.start_docker_locked()
        } else {
            let dir = state
                .version
                .as_deref()
                .map(|v| self.releases_dir().join(v))
                .unwrap_or_else(|| state.install_dir.clone());
            self.start_native_locked(&dir)
        }
    }

    pub(crate) fn stop(&self) -> Result<(), String> {
        let _guard = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.stop_locked()
    }

    fn stop_locked(&self) -> Result<(), String> {
        *self
            .bound_webui_url
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let handle = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(handle) = handle else {
            // Only clean up an orphaned process when no other live Blora
            // instance owns the process lock; otherwise a second daemon
            // shutting down would kill the running instance's SnowLuma.
            let _process_lock = match OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&self.process_lock_path)
            {
                Ok(file) => match fs4::FileExt::try_lock(&file) {
                    Ok(()) => Some(file),
                    Err(_) => {
                        self.append_log(
                            "SnowLuma is owned by another Blora instance; leaving it running",
                        );
                        return Ok(());
                    }
                },
                Err(_) => None,
            };
            self.qq_runtime.stop();
            if let Some(pid) = read_live_pid(&self.pid_path) {
                terminate_pid(pid);
                self.append_log(&format!("stopped orphaned SnowLuma process pid={pid}"));
            }
            let _ = fs::remove_file(&self.pid_path);
            let _ = Command::new("docker")
                .args(["stop", "-t", "10", "blora-snowluma"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            return Ok(());
        };
        self.qq_runtime.stop();
        handle.stop_flag.store(true, Ordering::Relaxed);
        match &handle.kind {
            RunningKind::Child(cell) => {
                let mut child = cell.lock().unwrap_or_else(|e| e.into_inner());
                let pid = child.id();
                terminate_process(&mut child, pid);
                let _ = fs::remove_file(&self.pid_path);
                self.append_log(&format!("stopped SnowLuma process pid={pid}"));
            }
            RunningKind::Docker { container } => {
                let _ = Command::new("docker")
                    .args(["stop", "-t", "10", container])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                self.append_log("stopped Docker container blora-snowluma");
            }
        }
        drop(handle);
        Ok(())
    }

    pub(crate) fn restart(&self) -> Result<(), String> {
        let _guard = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.stop_locked()?;
        std::thread::sleep(Duration::from_millis(300));
        self.start_locked().map(|_| ())
    }

    pub(crate) fn webui_url(&self) -> String {
        if let Some(url) = self
            .bound_webui_url
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return url;
        }
        if !self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
            && self.state_snapshot().method != "docker"
            && self.is_running()
            && let Some(url) = last_webui_url_from_log(&self.log_path, 0)
        {
            return url;
        }
        let state = self.state_snapshot();
        format!("http://{}:{}", state.webui_host, state.webui_port)
    }

    pub(crate) fn qq_runtime_snapshot(&self) -> serde_json::Value {
        self.qq_runtime.status_snapshot()
    }

    pub(crate) fn refresh_qq_qr(&self) {
        self.qq_runtime.refresh_qr();
    }

    pub(crate) fn auto_login_url(&self) -> Option<String> {
        let state = self.state_snapshot();
        if state.method != "native" || !self.is_running() {
            return None;
        }
        let pwd = state.webui_password.as_deref().filter(|s| !s.is_empty())?;
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pwd.as_bytes());
        Some(format!("{}/{AUTO_LOGIN_FILE}#{encoded}", self.webui_url()))
    }

    pub(crate) fn check_health(&self, timeout: Duration, cancel: &AtomicBool) -> bool {
        let deadline = Instant::now() + timeout;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(3))
            .redirects(0)
            .build();
        while Instant::now() < deadline {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let url = format!("{}/api/auth/state", self.webui_url());
            if let Ok(resp) = agent.get(&url).call()
                && (200..500).contains(&resp.status())
            {
                return true;
            }
            if !self.is_running() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        false
    }
}

fn write_auto_login_page(release_dir: &Path) {
    let client_dir = release_dir.join("client");
    if !client_dir.is_dir() {
        return;
    }
    if let Err(err) = fs::write(client_dir.join(AUTO_LOGIN_FILE), AUTO_LOGIN_HTML) {
        tracing::warn!(error = %err, "failed to write SnowLuma auto-login page");
    }
}

fn read_log_tail_since(path: &Path, offset: u64) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = offset.min(len.saturating_sub(128 * 1024));
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = String::new();
    file.read_to_string(&mut buf).ok()?;
    Some(buf)
}

fn parse_listening_url(text: &str) -> Option<String> {
    let mut found = None;
    for line in text.lines() {
        let Some(idx) = line.find("listening http") else {
            continue;
        };
        let rest = &line[idx + "listening ".len()..];
        let url: String = rest
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '\'' && *c != '"')
            .collect();
        let url = url.trim_end_matches('/');
        if url.starts_with("http://") || url.starts_with("https://") {
            found = Some(url.to_owned());
        }
    }
    found
}

fn last_webui_url_from_log(path: &Path, offset: u64) -> Option<String> {
    read_log_tail_since(path, offset).and_then(|s| parse_listening_url(&s))
}

fn spawn_webui_url_watcher(
    log_path: PathBuf,
    log_offset: u64,
    slot: Arc<Mutex<Option<String>>>,
    stop_flag: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(45);
        while Instant::now() < deadline && !stop_flag.load(Ordering::Relaxed) {
            if let Some(url) = last_webui_url_from_log(&log_path, log_offset) {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(url);
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
}

fn read_live_pid(path: &Path) -> Option<u32> {
    let raw = fs::read_to_string(path).ok()?;
    let pid: u32 = raw.trim().parse().ok()?;
    if pid > 0 && pid_alive(pid) {
        Some(pid)
    } else {
        None
    }
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    kill(Pid::from_raw(pid as i32), None).is_ok()
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

fn terminate_pid(pid: u32) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        let target = Pid::from_raw(pid as i32);
        let _ = kill(target, Signal::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && pid_alive(pid) {
            std::thread::sleep(Duration::from_millis(200));
        }
        if pid_alive(pid) {
            let _ = kill(Pid::from_raw(-(pid as i32)), Signal::SIGKILL);
            let _ = kill(target, Signal::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn cleanup_orphan_snowluma_groups(entry: &Path) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;

        let needle = entry.to_string_lossy().into_owned();
        // Protect our own ancestor chain (a daemon shell may carry the path in cmdline).
        let mut protected = std::collections::HashSet::new();
        let mut cur = std::process::id() as i32;
        while cur > 1 && protected.insert(cur) {
            cur = fs::read_to_string(format!("/proc/{cur}/stat"))
                .ok()
                .and_then(|s| s.rsplit_once(')').map(|(_, rest)| rest.to_owned()))
                .and_then(|rest| {
                    rest.split_whitespace()
                        .nth(1)
                        .and_then(|s| s.parse::<i32>().ok())
                })
                .unwrap_or(0);
        }

        let mut pids = Vec::new();
        let mut groups = Vec::new();
        for dir in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = dir.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
                continue;
            };
            if protected.contains(&pid) || pid <= 1 {
                continue;
            }
            let Ok(cmdline) = fs::read(dir.path().join("cmdline")) else {
                continue;
            };
            let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            if !cmdline.contains(&needle) {
                continue;
            }
            pids.push(pid);
            if let Ok(stat) = fs::read_to_string(dir.path().join("stat")) {
                let pgrp = stat
                    .rsplit_once(')')
                    .map(|(_, rest)| rest)
                    .and_then(|rest| rest.split_whitespace().nth(2))
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(0);
                // Only signal whole groups when the orphan leads its own group;
                // otherwise a shared daemon process group would be killed too.
                if pgrp == pid && !protected.contains(&pgrp) {
                    groups.push(pgrp);
                }
            }
        }
        for pid in &pids {
            let _ = kill(Pid::from_raw(*pid), Signal::SIGTERM);
        }
        std::thread::sleep(Duration::from_millis(500));
        for pid in &pids {
            let _ = kill(Pid::from_raw(*pid), Signal::SIGKILL);
        }
        for pgid in groups {
            let _ = kill(Pid::from_raw(-pgid), Signal::SIGKILL);
        }
    }
}

fn terminate_process(child: &mut Child, pid: u32) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        // Kill the whole process group first so SnowLuma's forked app child dies too.
        let _ = kill(Pid::from_raw(-(pid as i32)), Signal::SIGTERM);
        let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break,
        }
    }
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        let _ = kill(Pid::from_raw(-(pid as i32)), Signal::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn docker_container_running(name: &str) -> bool {
    let Ok(out) = Command::new("docker")
        .args(["inspect", "-f", "{{.State.Running}}", name])
        .output()
    else {
        return false;
    };
    out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true"
}

fn docker_name_exists(name: &str) -> bool {
    let Ok(out) = Command::new("docker")
        .args(["ps", "-aq", "--filter", &format!("name=^{name}$")])
        .output()
    else {
        return false;
    };
    !String::from_utf8_lossy(&out.stdout).trim().is_empty()
}

pub(crate) fn docker_available() -> bool {
    Command::new("docker")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub(crate) fn remove_dir_checked(root: &Path, target: &Path) -> Result<(), String> {
    if !target.starts_with(root) || target == root || !target.exists() {
        return Ok(());
    }
    let canonical_root = root
        .canonicalize()
        .map_err(|e| format!("无法解析部署目录: {e}"))?;
    let canonical_target = target
        .canonicalize()
        .map_err(|e| format!("无法解析待删除目录: {e}"))?;
    if canonical_target == canonical_root || !canonical_target.starts_with(&canonical_root) {
        return Err("拒绝删除部署根目录之外的路径".to_owned());
    }
    fs::remove_dir_all(&canonical_target).map_err(|e| format!("删除目录失败: {e}"))
}

fn spawn_filtered_log_reader<R: Read + Send + 'static>(reader: R, mut file: fs::File) {
    std::thread::spawn(move || {
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(reader);
        let mut buf = Vec::new();
        let mut last: Option<String> = None;
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            while matches!(buf.last(), Some(b'\n' | b'\r')) {
                buf.pop();
            }
            if buf.is_empty() {
                continue;
            }
            let line = String::from_utf8_lossy(&buf).into_owned();
            if is_noise_log_line(&line) {
                continue;
            }
            if last.as_deref() == Some(line.as_str()) {
                continue;
            }
            last = Some(line.clone());
            let _ = file.write_all(line.as_bytes());
            let _ = file.write_all(b"\n");
        }
    });
}

fn compact_log_if_large(path: &Path, max_bytes: u64) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() <= max_bytes {
        return;
    }
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    let mut kept: Vec<&str> = Vec::new();
    let mut last: Option<&str> = None;
    for line in content.lines() {
        if last == Some(line) {
            continue;
        }
        last = Some(line);
        if is_noise_log_line(line) {
            continue;
        }
        kept.push(line);
    }
    let start = kept.len().saturating_sub(500);
    let mut out = kept[start..].join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    let tmp = path.with_extension("log.tmp");
    if fs::write(&tmp, out).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn log_line_pid(line: &str) -> Option<u32> {
    let idx = line.find("PID=")?;
    let digits: String = line[idx + 4..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

#[cfg(target_os = "linux")]
fn process_is_live(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.trim_start().chars().next());
    !matches!(state, Some('Z' | 'X' | 'x'))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_is_live(pid: u32) -> bool {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    kill(Pid::from_raw(pid as i32), None).is_ok()
}

#[cfg(not(unix))]
fn process_is_live(_pid: u32) -> bool {
    true
}

/// SnowLuma's Hook scans every `/proc` entry whose process name is `qq`,
/// including exited/zombie children and Electron helpers. In long-lived
/// containers that floods the log with warnings unrelated to the actual login
/// state; hide that noise while keeping actionable lines.
fn is_noise_log_line(line: &str) -> bool {
    const ALWAYS_NOISE: &[&str] = &[
        "[Hook] auto-load skip:",
        "[Hook] awaiting login:",
        "[Hook] pipe connected:",
        "[QQHook.Runtime] Client private-message reporting is available:",
        "[QQHook.Runtime] Client private-message reporting is unavailable:",
    ];
    if ALWAYS_NOISE.iter().any(|needle| line.contains(needle)) {
        return true;
    }
    const PID_SCOPED: &[&str] = &[
        "[Hook] account watch root failed:",
        "[Hook] account detection failed:",
        "[Hook] load failed:",
    ];
    if PID_SCOPED.iter().any(|needle| line.contains(needle)) {
        return log_line_pid(line).is_none_or(|pid| !process_is_live(pid));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_last_listening_url_from_snowluma_logs() {
        let log = "22:47:37 WARN [WebUI] port 5099 is in use, using 5107 instead\n\
                   22:47:37 INFO [WebUI] listening http://127.0.0.1:5107\n\
                   noise http://127.0.0.1:9999";
        assert_eq!(
            parse_listening_url(log).as_deref(),
            Some("http://127.0.0.1:5107")
        );
        assert_eq!(parse_listening_url("starting node"), None);
    }

    #[test]
    fn writes_same_origin_auto_login_page() {
        let tmp = tempfile::tempdir().unwrap();
        let release = tmp.path();
        fs::create_dir_all(release.join("client")).unwrap();
        write_auto_login_page(release);
        let html = fs::read_to_string(release.join("client").join(AUTO_LOGIN_FILE)).unwrap();
        assert!(html.contains("snowluma_token"));
        assert!(html.contains("/api/login"));
        assert!(html.contains("location.hash"));
    }

    #[test]
    fn read_logs_hides_hook_noise_and_consecutive_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let sup = ProcessSupervisor::new(tmp.path().join("snowluma"));
        fs::create_dir_all(sup.log_path.parent().unwrap()).unwrap();
        fs::write(
            &sup.log_path,
            concat!(
                "02:50:37 INFO [App] SnowLuma starting\n",
                "02:50:46 WARN [Hook] account watch root failed: PID=999999 err=ESRCH\n",
                "02:50:46 WARN [Hook] account watch root failed: PID=999999 err=ESRCH\n",
                "02:50:46 ERROR [Hook] load failed: PID=999999 err=component loading failed [COMPONENT_LOAD_FAILED]\n",
                "02:50:46 WARN [QQHook.Runtime] Client private-message reporting is unavailable: PID=1 status=-1 reason=2\n",
                "02:50:47 INFO [WebUI] listening http://127.0.0.1:5099\n",
                "02:50:47 INFO [WebUI] listening http://127.0.0.1:5099\n",
            ),
        )
        .unwrap();
        let lines = sup.read_logs(20);
        assert_eq!(
            lines,
            vec![
                "02:50:37 INFO [App] SnowLuma starting".to_owned(),
                "02:50:47 INFO [WebUI] listening http://127.0.0.1:5099".to_owned(),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn stop_leaves_snowluma_owned_by_another_instance_running() {
        use std::os::unix::process::ExitStatusExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("snowluma");
        let sup = ProcessSupervisor::new(root.clone());
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        fs::write(root.join("snowluma.pid"), child.id().to_string()).unwrap();
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(root.join("snowluma-process.lock"))
            .unwrap();
        fs4::FileExt::try_lock(&lock).unwrap();

        sup.stop().unwrap();
        assert!(
            child.try_wait().unwrap().is_none(),
            "non-owning supervisor must not kill another instance's SnowLuma"
        );

        drop(lock);
        sup.stop().unwrap();
        let status = child.wait().unwrap();
        assert!(
            status.signal().is_some() || !status.success(),
            "orphan cleanup should terminate the process after the owner releases the lock"
        );
    }
}

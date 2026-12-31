// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Child-process / Docker lifecycle management for deployed SnowLuma.

use super::config::{generate_webui_password, release_has_bundled_node};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const DOCKER_IMAGE_DEFAULT: &str = "motricseven7/snowluma";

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
        }
    }
}

pub(crate) struct RunningHandle {
    kind: RunningKind,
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
        Self {
            state: Mutex::new(state),
            state_path,
            running: Mutex::new(None),
            log_path: deploy_root.join("logs").join("blora-snowluma.log"),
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
        let Ok(content) = fs::read_to_string(&self.log_path) else {
            return Vec::new();
        };
        let lines: Vec<String> = content.lines().map(str::to_owned).collect();
        let start = lines.len().saturating_sub(tail.min(5000));
        lines[start..].to_vec()
    }

    pub(crate) fn is_running(&self) -> bool {
        let slot = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let Some(handle) = slot.as_ref() else {
            return false;
        };
        match &handle.kind {
            RunningKind::Child(cell) => {
                match cell.lock().unwrap_or_else(|e| e.into_inner()).try_wait() {
                    Ok(None) => true,
                    Ok(Some(_)) | Err(_) => false,
                }
            }
            RunningKind::Docker { container } => docker_container_running(container),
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
        Ok((node, vec![entry.to_string_lossy().to_string()], envs))
    }

    pub(crate) fn start_native(&self, release_dir: &Path) -> Result<(), String> {
        let mut state = self.state_snapshot();
        {
            let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_some() && self.is_running() {
                return Ok(());
            }
        }
        let data_dir = self.data_dir();
        fs::create_dir_all(&data_dir).map_err(|e| format!("创建数据目录失败: {e}"))?;
        if let Some(parent) = self.log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let log_out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .map_err(|e| format!("打开日志文件失败: {e}"))?;
        let log_err = log_out
            .try_clone()
            .map_err(|e| format!("复制日志句柄失败: {e}"))?;
        let (program, args, envs) = self.command_for_release(release_dir, &state)?;
        self.append_log(&format!(
            "starting native SnowLuma v{} from {}",
            state.version.as_deref().unwrap_or("?"),
            release_dir.display()
        ));
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .current_dir(&data_dir)
            .envs(envs.iter().cloned())
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("启动 SnowLuma 进程失败: {e}"))?;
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
        let handle = Arc::new(RunningHandle {
            kind: RunningKind::Child(Mutex::new(child)),
            started_at: Instant::now(),
        });
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(())
    }

    pub(crate) fn start_docker(&self) -> Result<(), String> {
        if !self.is_running() && docker_name_exists("blora-snowluma") {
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
            started_at: Instant::now(),
        });
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        self.append_log("started Docker container blora-snowluma");
        Ok(())
    }

    pub(crate) fn start(&self) -> Result<(), String> {
        let state = self.state_snapshot();
        if state.method == "docker" {
            self.start_docker()
        } else {
            let dir = state
                .version
                .as_deref()
                .map(|v| self.releases_dir().join(v))
                .unwrap_or_else(|| state.install_dir.clone());
            self.start_native(&dir)
        }
    }

    pub(crate) fn stop(&self) -> Result<(), String> {
        let handle = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(handle) = handle else {
            let _ = Command::new("docker")
                .args(["stop", "-t", "10", "blora-snowluma"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            return Ok(());
        };
        match &handle.kind {
            RunningKind::Child(cell) => {
                let mut child = cell.lock().unwrap_or_else(|e| e.into_inner());
                let pid = child.id();
                terminate_process(&mut child, pid);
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
        Ok(())
    }

    pub(crate) fn restart(&self) -> Result<(), String> {
        self.stop()?;
        std::thread::sleep(Duration::from_millis(300));
        self.start()
    }

    pub(crate) fn webui_url(&self) -> String {
        let state = self.state_snapshot();
        format!("http://{}:{}", state.webui_host, state.webui_port)
    }

    pub(crate) fn check_health(&self, timeout: Duration, cancel: &AtomicBool) -> bool {
        let url = format!("{}/api/auth/state", self.webui_url());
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

fn terminate_process(child: &mut Child, pid: u32) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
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

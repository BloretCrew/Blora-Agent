// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Managed Linux QQ runtime for SnowLuma.
//!
//! SnowLuma only starts OneBot listeners once a QQ process is injected and a
//! QQ account is online. Under Linux Yama (`ptrace_scope=1`), sibling processes
//! cannot ptrace each other, so QQ is spawned as a direct child of the SnowLuma
//! process that runs the injector via a small `NODE_OPTIONS` preload script.
//! Xvfb supplies a virtual display when none exists; QR login URLs are decoded
//! from the X11 screen using a runtime-loaded `libX11.so.6`.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const QQ_CONFIG_URL: &str = "https://cdn-go.cn/qq-web/im.qq.com_new/latest/rainbow/linuxConfig.js";
const QQ_SIGN_URL: &str =
    "https://im.qq.com/http2rpc/gotrpc/noauth/trpc.qqntv2.urlsign.UrlSign/GetSign";
const X_PRELOAD_FILE: &str = "blora-qq-preload.mjs";

const QQ_PRELOAD_MJS: &str = r#"
// Only run inside the SnowLuma process that performs ptrace injection
// (SNOWLUMA_UPDATE_ROOT is set on the real application child process).
if (process.env.BLORA_QQ_MANAGED === '1' && process.env.SNOWLUMA_UPDATE_ROOT && !globalThis.__bloraQqSpawned) {
  globalThis.__bloraQqSpawned = true;
  const { spawn } = await import('node:child_process');
  const fs = await import('node:fs');
  // Node worker threads share process.env but have separate `globalThis` isolates,
  // so the in-memory flag above alone can spawn a second QQ from a worker thread.
  // Use an atomic exclusive lock file keyed by the running QQ pid instead.
  const lockFile = process.env.BLORA_QQ_SPAWN_LOCK || '';
  let ownsLock = false;
  if (lockFile) {
    for (let attempt = 0; attempt < 3 && !ownsLock; attempt++) {
      try {
        fs.writeFileSync(lockFile, String(process.pid), { flag: 'wx' });
        ownsLock = true;
      } catch (e) {
        if (e && e.code !== 'EEXIST') break;
        try {
          const existing = Number(fs.readFileSync(lockFile, 'utf8').trim());
          // Reuse lock if previous holder is still alive (same SnowLuma process or a live QQ).
          process.kill(existing, 0);
          break;
        } catch (_) {
          try { fs.unlinkSync(lockFile); } catch {}
        }
      }
    }
    if (!ownsLock) {
      // Another thread/process already owns QQ spawning for this deployment.
    }
  } else {
    ownsLock = true;
  }
  if (ownsLock) {
  const bin = process.env.BLORA_QQ_BIN;
  const args = JSON.parse(process.env.BLORA_QQ_ARGS || '[]');
  const logFd = fs.openSync(process.env.BLORA_QQ_LOG, 'a');
  // Strip preload/update markers from QQ's environment: otherwise QQ's Electron
  // children inherit NODE_OPTIONS and spawn further QQ instances recursively.
  const qqEnv = { ...process.env };
  delete qqEnv.NODE_OPTIONS;
  delete qqEnv.SNOWLUMA_UPDATE_ROOT;
  delete qqEnv.BLORA_QQ_MANAGED;
  // Isolate QQ's native ~/.config/QQ (login databases / MSF state) from other QQ
  // instances sharing the machine's root HOME, which can corrupt QR login sessions.
  if (process.env.BLORA_QQ_HOME) {
    qqEnv.HOME = process.env.BLORA_QQ_HOME;
    qqEnv.XDG_CONFIG_HOME = process.env.BLORA_QQ_HOME + '/.config';
    qqEnv.XDG_DATA_HOME = process.env.BLORA_QQ_HOME + '/.local/share';
    qqEnv.XDG_CACHE_HOME = process.env.BLORA_QQ_HOME + '/.cache';
  }
  delete qqEnv.BLORA_QQ_HOME;
  delete qqEnv.BLORA_QQ_SPAWN_LOCK;
  // Keep QQ in the same process group (detached: false) so stopping SnowLuma's
  // process group also terminates QQ and its helpers.
  const child = spawn(bin, args, { env: qqEnv, stdio: ['ignore', logFd, logFd], detached: false });
  const pid = child.pid;
  fs.writeSync(1, `[Blora] spawned managed QQ pid=${pid} from pid=${process.pid}\n`);

  // Retry loading ONLY our managed main QQ process. SnowLuma's built-in auto-load
  // gives up after non-libc errors (e.g. early boot before wrapper.node is ready),
  // and must never be pointed at Electron --type= children or foreign QQ processes.
  const host = process.env.SNOWLUMA_WEBUI_HOST || '127.0.0.1';
  const basePort = Number(process.env.SNOWLUMA_WEBUI_PORT || 5099) || 5099;
  const pwd = process.env.SNOWLUMA_WEBUI_BOOTSTRAP_PASSWORD || '';
  let base = null;
  let token = null;

  async function findWebuiBase() {
    for (let p = basePort; p < basePort + 30; p++) {
      try {
        const r = await fetch(`http://${host}:${p}/api/auth/state`, { signal: AbortSignal.timeout(2000) });
        if (r.ok || r.status === 401) return `http://${host}:${p}`;
      } catch {}
    }
    return null;
  }

  async function fetchToken() {
    if (!base || !pwd) return null;
    try {
      const res = await fetch(`${base}/api/login`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ password: pwd }),
        signal: AbortSignal.timeout(5000)
      });
      const data = await res.json().catch(() => ({}));
      return data && data.token ? data.token : null;
    } catch {
      return null;
    }
  }

  setInterval(async () => {
    try {
      if (!pid || child.exitCode !== null || child.signalCode || !pwd) return;
      if (!base) base = await findWebuiBase();
      if (!base) return;
      if (!token) token = await fetchToken();
      if (!token) return;
      const listRes = await fetch(`${base}/api/processes`, { headers: { 'x-snowluma-token': token } });
      if (listRes.status === 401 || listRes.status === 403) { token = null; return; }
      const listData = await listRes.json().catch(() => ({}));
      const list = (listData && listData.list) || [];
      const me = list.find((p) => p && p.pid === pid);
      if (!me) return;
      if (me.injected && me.status !== 'error') return;
      if (me.status === 'loading') return;
      await fetch(`${base}/api/processes/${pid}/load`, {
        method: 'POST',
        headers: { 'x-snowluma-token': token },
        signal: AbortSignal.timeout(30000)
      }).catch(() => {});
    } catch {}
  }, 15000).unref();

  process.on('exit', () => {
    try { process.kill(pid, 'SIGKILL'); } catch {}
    if (lockFile) { try { fs.unlinkSync(lockFile); } catch {} }
  });
  child.on('exit', () => {
    if (lockFile) { try { fs.unlinkSync(lockFile); } catch {} }
  });
  }
}
"#;

pub(crate) struct QqRuntime {
    root: PathBuf,
    qq_dir: PathBuf,
    data_dir: PathBuf,
    preload_path: PathBuf,
    log_path: PathBuf,
    state: Mutex<QqRuntimeState>,
}

struct QqRuntimeState {
    xvfb: Option<Child>,
    display: String,
    started: bool,
    bootstrapping: bool,
    last_error: Option<String>,
    last_qr_url: Option<String>,
    last_qr_checked: Option<Instant>,
    qr_miss_count: u32,
    last_qr_click: Option<Instant>,
}

impl QqRuntime {
    pub(crate) fn new(deploy_root: &Path) -> Self {
        let qq_root = deploy_root.join("qq");
        Self {
            root: deploy_root.to_path_buf(),
            qq_dir: qq_root.join("QQ"),
            data_dir: qq_root.join("profile"),
            preload_path: qq_root.join(X_PRELOAD_FILE),
            log_path: deploy_root.join("logs").join("qq-client.log"),
            state: Mutex::new(QqRuntimeState {
                xvfb: None,
                display: String::new(),
                started: false,
                bootstrapping: false,
                last_error: None,
                last_qr_url: None,
                last_qr_checked: None,
                qr_miss_count: 0,
                last_qr_click: None,
            }),
        }
    }

    pub(crate) fn prepare_for_start(&self) -> Result<Option<Vec<(String, String)>>, String> {
        #[cfg(not(target_os = "linux"))]
        {
            return Ok(None);
        }
        #[cfg(target_os = "linux")]
        self.prepare_linux()
    }

    #[cfg(target_os = "linux")]
    fn prepare_linux(&self) -> Result<Option<Vec<(String, String)>>, String> {
        let bin = self.find_or_install_qq()?;
        let display = self.ensure_x_display()?;
        std::fs::create_dir_all(&self.data_dir)
            .map_err(|e| format!("创建 QQ 数据目录失败: {e}"))?;
        // Reap leftover QQ processes still holding this profile: Electron's
        // SingletonLock would otherwise make a freshly spawned QQ exit immediately.
        cleanup_profile_qq(&self.data_dir);
        for lock_file in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
            let _ = std::fs::remove_file(self.data_dir.join(lock_file));
        }
        if let Some(parent) = self.log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Some(parent) = self.preload_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建 QQ 脚本目录失败: {e}"))?;
        }
        std::fs::write(&self.preload_path, QQ_PRELOAD_MJS)
            .map_err(|e| format!("写入 QQ 托管脚本失败: {e}"))?;

        // Dedicated native HOME so ~/.config/QQ is never shared with other instances.
        let qq_home = self.root.join("qq").join("home");
        std::fs::create_dir_all(qq_home.join(".config"))
            .map_err(|e| format!("创建 QQ 隔离 HOME 失败: {e}"))?;

        let profile_str = self.data_dir.to_string_lossy().to_string();
        let args = serde_json::to_string(&vec![
            "--no-sandbox",
            "--disable-gpu",
            "--disable-crash-reporter",
            "--disable-breakpad",
            "--ozone-platform=x11",
            // QQ's login page rotates its QR from a JS timer. On an unfocused Xvfb
            // display Chromium throttles background timers, which leaves the expired
            // QR on screen forever (phones report "二维码已过期"). Disable throttling.
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
            "--disable-renderer-backgrounding",
            "--disable-features=CalculateNativeWinOcclusion,IntensiveWakeUpThrottling",
            &format!("--user-data-dir={profile_str}"),
        ])
        .unwrap_or_else(|_| "[]".to_owned());

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.started = true;
            st.display = display.clone();
            st.last_error = None;
        }

        let mut envs = vec![
            ("BLORA_QQ_MANAGED".to_owned(), "1".to_owned()),
            ("BLORA_QQ_BIN".to_owned(), bin.to_string_lossy().to_string()),
            ("BLORA_QQ_ARGS".to_owned(), args),
            (
                "BLORA_QQ_LOG".to_owned(),
                self.log_path.to_string_lossy().to_string(),
            ),
            ("SNOWLUMA_HOOK_AUTOLOAD".to_owned(), "1".to_owned()),
        ];
        if !display.is_empty() {
            envs.push(("DISPLAY".to_owned(), display));
        }
        envs.push((
            "BLORA_QQ_HOME".to_owned(),
            qq_home.to_string_lossy().to_string(),
        ));
        envs.push((
            "BLORA_QQ_SPAWN_LOCK".to_owned(),
            qq_home
                .parent()
                .unwrap_or(&self.root)
                .join("qq-spawn.lock")
                .to_string_lossy()
                .to_string(),
        ));
        envs.push((
            "NODE_OPTIONS".to_owned(),
            format!("--import={}", self.preload_path.display()),
        ));
        Ok(Some(envs))
    }

    fn find_or_install_qq(&self) -> Result<PathBuf, String> {
        let local_bin = self.qq_dir.join("qq");
        if local_bin.is_file() {
            return Ok(local_bin);
        }
        if let Some(system_qq) = find_system_qq() {
            return Ok(system_qq);
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.bootstrapping {
                return Err("正在下载并安装官方 QQ 客户端，请稍后重试".to_owned());
            }
            st.bootstrapping = true;
        }
        let result = install_qq_from_official(&self.root, &self.qq_dir);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.bootstrapping = false;
        match result {
            Ok(bin) => {
                st.last_error = None;
                Ok(bin)
            }
            Err(err) => {
                st.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn ensure_x_display(&self) -> Result<String, String> {
        let existing = std::env::var("DISPLAY").unwrap_or_default();
        if !existing.trim().is_empty() {
            let socket = existing
                .strip_prefix(':')
                .and_then(|d| d.split('.').next())
                .map(|n| format!("/tmp/.X11-unix/X{n}"));
            if socket
                .as_deref()
                .is_none_or(|p| x_display_socket_live(Path::new(p)))
            {
                return Ok(existing);
            }
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(child) = st.xvfb.as_mut() {
                if matches!(child.try_wait(), Ok(None)) {
                    return Ok(st.display.clone());
                }
            }
        }
        for num in 91..=130 {
            let sock = format!("/tmp/.X11-unix/X{num}");
            let lock = format!("/tmp/.X{num}-lock");
            if Path::new(&sock).exists() {
                if x_display_socket_live(Path::new(&sock)) {
                    continue;
                }
                // Previous Xvfb instances can leave sockets/locks behind when
                // killed (e.g. containers whose init does not reap children);
                // reclaim stale display numbers instead of exhausting :91-:109.
                let _ = std::fs::remove_file(&sock);
                let _ = std::fs::remove_file(&lock);
            } else {
                let _ = std::fs::remove_file(&lock);
            }
            let spawn = Command::new("Xvfb")
                .arg(format!(":{num}"))
                .args(xvfb_args())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            if let Ok(mut child) = spawn {
                for _ in 0..15 {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        break;
                    }
                    if Path::new(&sock).exists() {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.display = format!(":{num}");
                        st.xvfb = Some(child);
                        return Ok(st.display.clone());
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                // Never drop an unreaped or still-running failed Xvfb child.
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        Err("无法启动虚拟显示 Xvfb（请安装 xorg-x11-server-Xvfb / xvfb）".to_owned())
    }

    pub(crate) fn status_snapshot(&self) -> serde_json::Value {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let installed = self.qq_dir.join("qq").is_file() || find_system_qq().is_some();
        if st.started
            && st
                .last_qr_checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
        {
            st.last_qr_checked = Some(Instant::now());
            let display = if st.display.is_empty() {
                ":91".to_owned()
            } else {
                st.display.clone()
            };
            focus_login_window(&display);
            if let Some(url) = read_qr_url_from_display(&display) {
                st.last_qr_url = Some(url);
                st.qr_miss_count = 0;
            } else {
                // Clear stale/expired QR URLs once the QR leaves the screen
                // (e.g. QQ shows an expired overlay after a minute or two).
                st.qr_miss_count = st.qr_miss_count.saturating_add(1);
                if st.qr_miss_count >= 3 {
                    st.last_qr_url = None;
                }
            }

            // QQ Linux shows a refresh mask over an expired QR; a synthetic click on
            // the QR center asks QQ for a fresh code without restarting. Keep clicks
            // gentle (>=30s apart, only after sustained misses) to avoid QQ rate limits.
            if st.qr_miss_count >= 3
                && st
                    .last_qr_click
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                && click_login_qr_center(&display)
            {
                st.last_qr_click = Some(Instant::now());
                st.qr_miss_count = 0;
                // Allow QQ ~2s to fetch and redraw the new QR before re-reading.
                st.last_qr_checked = Some(Instant::now() + Duration::from_secs(2));
            }
        }
        serde_json::json!({
            "supported": cfg!(target_os = "linux"),
            "managed": st.started,
            "qqInstalled": installed,
            "display": st.display,
            "bootstrapping": st.bootstrapping,
            "qrLoginUrl": st.last_qr_url,
            "lastError": st.last_error,
        })
    }

    pub(crate) fn refresh_qr(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // Debounce rapid repeated r presses so QQ is not rate-limited.
        if st
            .last_qr_click
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
        {
            st.last_qr_checked = None;
            return true;
        }
        let display = {
            st.last_qr_url = None;
            st.qr_miss_count = 0;
            if st.display.is_empty() {
                ":91".to_owned()
            } else {
                st.display.clone()
            }
        };
        drop(st);
        let clicked = click_login_qr_center(&display);
        // Give QQ time to redraw the new QR, then force the next status snapshot to re-read.
        std::thread::sleep(Duration::from_millis(1500));
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_qr_checked = None;
        st.last_qr_click = Some(Instant::now());
        clicked
    }

    pub(crate) fn note_error(&self, err: &str) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_error = Some(err.to_owned());
        st.started = false;
    }

    pub(crate) fn stop(&self) {
        cleanup_profile_qq(&self.data_dir);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.started = false;
        if let Some(mut xvfb) = st.xvfb.take() {
            let _ = xvfb.kill();
            let _ = xvfb.wait();
        }
    }
}

fn xvfb_args() -> &'static [&'static str] {
    &["-screen", "0", "1280x800x24", "-nolisten", "tcp"]
}

#[cfg(target_os = "linux")]
fn x_display_socket_live(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

#[cfg(target_os = "linux")]
const QT_CLICK_PY: &str = r#"import ctypes, sys, time
x11 = ctypes.CDLL('libX11.so.6')
xtst = ctypes.CDLL('libXtst.so.6')
x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
x11.XFlush.argtypes = [ctypes.c_void_p]
xtst.XTestFakeMotionEvent.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
xtst.XTestFakeButtonEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
d = x11.XOpenDisplay(sys.argv[1].encode())
if not d:
    sys.exit(2)
x, y = int(sys.argv[2]), int(sys.argv[3])
xtst.XTestFakeMotionEvent(d, -1, x, y, 0)
x11.XFlush(d)
time.sleep(0.08)
xtst.XTestFakeButtonEvent(d, 1, 1, 0)
time.sleep(0.04)
xtst.XTestFakeButtonEvent(d, 1, 0, 0)
x11.XFlush(d)
x11.XCloseDisplay(d)
"#;

#[cfg(target_os = "linux")]
fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> bool {
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn click_login_qr_center(display: &str) -> bool {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, MapState};

    focus_login_window(display);
    // QQ 记住账号后会直接显示头像 + 蓝色「登录」按钮的一键登录页，而不是二维码。
    // 此时优先点击该按钮，否则状态一直读不到二维码（面板卡在「二维码暂未显示」）。
    if let Some((w, h, rgb)) = x11_capture_rgb(display)
        && let Some((cx, cy)) = login_button_center_from_rgb(w, h, &rgb)
    {
        return click_at(display, cx, cy);
    }
    let Ok((conn, screen_num)) = x11rb::connect(Some(display)) else {
        return false;
    };
    let root = conn.setup().roots[screen_num].root;
    // Locate the topmost visible login-sized window (QQ login dialog ~320x460);
    // avoid blind clicks on the root center once QQ's main window is open.
    let mut target: Option<(i16, i16)> = None;
    if let Some(reply) = conn.query_tree(root).ok().and_then(|c| c.reply().ok()) {
        for win in reply.children.into_iter().rev() {
            let Some(attrs) = conn
                .get_window_attributes(win)
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                continue;
            };
            if attrs.map_state != MapState::VIEWABLE {
                continue;
            }
            let Some(geom) = conn.get_geometry(win).ok().and_then(|c| c.reply().ok()) else {
                continue;
            };
            if !(180..=650).contains(&geom.width) || !(300..=720).contains(&geom.height) {
                continue;
            }
            if let Some(tr) = conn
                .translate_coordinates(win, root, 0, 0)
                .ok()
                .and_then(|c| c.reply().ok())
            {
                let cx = tr.dst_x.saturating_add((geom.width / 2) as i16);
                let cy = tr
                    .dst_y
                    .saturating_add((u32::from(geom.height) * 468 / 1000) as i16);
                target = Some((cx, cy));
                break;
            }
        }
    }
    drop(conn);
    let Some((cx, cy)) = target else {
        return false;
    };
    click_at(display, cx, cy)
}

/// 在屏幕截图中查找 QQ 一键登录页的蓝色「登录」按钮（宽条形，约 rgb(0, 153, 255)），
/// 返回其屏幕中心坐标。
#[cfg(target_os = "linux")]
fn login_button_center_from_rgb(width: u32, height: u32, rgb: &[u8]) -> Option<(i16, i16)> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgb.len() < w.saturating_mul(h).saturating_mul(3) {
        return None;
    }
    let is_blue = |x: usize, y: usize| -> bool {
        let i = (y * w + x) * 3;
        let (r, g, b) = (rgb[i], rgb[i + 1], rgb[i + 2]);
        r <= 70 && (110..=200).contains(&g) && b >= 210
    };
    let mut box_x0: Option<usize> = None;
    let mut box_x1 = 0usize;
    let mut box_y0 = usize::MAX;
    let mut box_y1 = 0usize;
    for y in 0..h {
        let mut x = 0;
        while x < w {
            if !is_blue(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < w && is_blue(x, y) {
                x += 1;
            }
            if x - start >= 80 {
                box_x0 = Some(box_x0.map_or(start, |v| v.min(start)));
                box_x1 = box_x1.max(x - 1);
                box_y0 = box_y0.min(y);
                box_y1 = box_y1.max(y);
            }
        }
    }
    let x0 = box_x0?;
    if box_y1.saturating_sub(box_y0) + 1 < 12 {
        return None;
    }
    Some((((x0 + box_x1) / 2) as i16, ((box_y0 + box_y1) / 2) as i16))
}

#[cfg(target_os = "linux")]
fn click_at(display: &str, cx: i16, cy: i16) -> bool {
    // Use proven libX11/libXtst sequence via python3 ctypes (or xdotool fallback).
    // Never block longer than a few seconds if X server misbehaves.
    let mut py = Command::new("python3");
    py.args(["-c", QT_CLICK_PY, display, &cx.to_string(), &cy.to_string()]);
    if run_with_timeout(&mut py, Duration::from_secs(4)) {
        return true;
    }
    let mut xd = Command::new("xdotool");
    xd.env("DISPLAY", display).args([
        "mousemove",
        "--",
        &cx.to_string(),
        &cy.to_string(),
        "click",
        "1",
    ]);
    run_with_timeout(&mut xd, Duration::from_secs(3))
}

#[cfg(not(target_os = "linux"))]
fn click_login_qr_center(_display: &str) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn cleanup_profile_qq(profile: &Path) {
    let needle = format!("--user-data-dir={}", profile.to_string_lossy());
    let mut pids = Vec::new();
    for dir in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = dir.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        if pid <= 1 || pid == std::process::id() as i32 {
            continue;
        }
        let Ok(cmdline) = std::fs::read(dir.path().join("cmdline")) else {
            continue;
        };
        let cmd = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if cmd.contains("/qq") && cmd.contains(&needle) {
            pids.push(pid);
        }
    }
    if pids.is_empty() {
        return;
    }
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        for &pid in &pids {
            let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
        }
        std::thread::sleep(Duration::from_millis(500));
        for &pid in &pids {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pids;
}

fn find_system_qq() -> Option<PathBuf> {
    for candidate in [
        "/opt/QQ/qq",
        "/usr/bin/qq",
        "/usr/local/bin/qq",
        "/opt/qq/qq",
        "/usr/share/qq/qq",
    ] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let p = dir.join("qq");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .build()
}

fn install_qq_from_official(root: &Path, qq_dir: &Path) -> Result<PathBuf, String> {
    let (arch_key, _) = match std::env::consts::ARCH {
        "x86_64" => ("x64", "x64DownloadUrl"),
        "aarch64" => ("arm64", "armDownloadUrl"),
        other => {
            return Err(format!(
                "架构 {other} 不支持自动安装 Linux QQ，请手动安装官方 QQ 客户端"
            ));
        }
    };
    let cfg_key = if arch_key == "arm64" {
        "armDownloadUrl"
    } else {
        "x64DownloadUrl"
    };
    let agent = http_agent();
    let cfg_text = agent
        .get(QQ_CONFIG_URL)
        .call()
        .map_err(|e| format!("获取官方 QQ 下载信息失败: {e}"))?
        .into_string()
        .map_err(|e| format!("读取官方 QQ 配置失败: {e}"))?;
    let start = cfg_text.find('{').ok_or("官方 QQ 配置格式异常")?;
    let end = cfg_text.rfind('}').ok_or("官方 QQ 配置格式异常")?;
    let json: serde_json::Value = serde_json::from_str(&cfg_text[start..=end])
        .map_err(|e| format!("解析官方 QQ 配置失败: {e}"))?;
    let url = json
        .get(cfg_key)
        .and_then(|v| v.get("rpm"))
        .and_then(serde_json::Value::as_str)
        .ok_or("官方 QQ 配置未提供 RPM 下载地址")?;

    let sign_body = serde_json::json!({ "url": url });
    let sign_resp: serde_json::Value = agent
        .post(QQ_SIGN_URL)
        .set("Content-Type", "application/json")
        .set(
            "x-oidb",
            "{\"uint32_command\":\"0x9b8e\",\"uint32_service_type\":1}",
        )
        .send_json(sign_body)
        .map_err(|e| format!("获取 QQ 下载签名失败: {e}"))?
        .into_json()
        .map_err(|e| format!("解析 QQ 下载签名失败: {e}"))?;
    let signed_url = sign_resp
        .pointer("/data/url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(url)
        .to_owned();

    let download_dir = root.join("qq-downloads");
    std::fs::create_dir_all(&download_dir).map_err(|e| format!("创建 QQ 下载目录失败: {e}"))?;
    let rpm_path = download_dir.join(format!("qq-{arch_key}.rpm"));
    if !rpm_path.is_file() {
        let tmp = download_dir.join(format!("qq-{arch_key}.part"));
        let resp = agent
            .get(&signed_url)
            .call()
            .map_err(|e| format!("下载官方 QQ 安装包失败: {e}"))?;
        let mut out =
            std::fs::File::create(&tmp).map_err(|e| format!("创建 QQ 临时文件失败: {e}"))?;
        io::copy(&mut resp.into_reader(), &mut out)
            .map_err(|e| format!("写入 QQ 安装包失败: {e}"))?;
        out.sync_all()
            .map_err(|e| format!("保存 QQ 安装包失败: {e}"))?;
        std::fs::rename(&tmp, &rpm_path).map_err(|e| format!("提交 QQ 安装包失败: {e}"))?;
    }

    let staging = root.join(format!("qq-staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("创建 QQ 解压目录失败: {e}"))?;
    extract_rpm_cpio(&rpm_path, &staging).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staging);
        format!("解压官方 QQ 安装包失败: {e}")
    })?;
    let unpacked = staging.join("opt").join("QQ");
    if !unpacked.join("qq").is_file() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("官方 QQ 安装包内未找到 opt/QQ/qq 主程序".to_owned());
    }
    if let Some(parent) = qq_dir.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_dir_all(qq_dir);
    std::fs::rename(&unpacked, qq_dir)
        .or_else(|_| copy_dir_recursive(&unpacked, qq_dir))
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("安装 QQ 到目标目录失败: {e}")
        })?;
    let _ = std::fs::remove_dir_all(&staging);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(qq_dir.join("qq"), std::fs::Permissions::from_mode(0o755));
    }
    Ok(qq_dir.join("qq"))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
            std::fs::set_permissions(&target, entry.metadata()?.permissions())?;
        }
    }
    Ok(())
}

fn extract_rpm_cpio(rpm_path: &Path, dest: &Path) -> Result<(), String> {
    let data = std::fs::read(rpm_path).map_err(|e| e.to_string())?;
    let mut pos = 96usize;
    for hdr_idx in 0..2 {
        if pos + 16 > data.len() {
            return Err("RPM 头部不完整".to_owned());
        }
        let ilen = u32::from_be_bytes(data[pos + 8..pos + 12].try_into().unwrap()) as usize;
        let dlen = u32::from_be_bytes(data[pos + 12..pos + 16].try_into().unwrap()) as usize;
        let mut size = 16 + ilen * 16 + dlen;
        if hdr_idx == 0 {
            size = size.div_ceil(8) * 8;
        }
        pos += size;
    }
    if pos >= data.len() {
        return Err("RPM 缺少 cpio payload".to_owned());
    }
    let mut decoder = xz2::read::XzDecoder::new(&data[pos..]);
    let mut cpio = Vec::new();
    decoder
        .read_to_end(&mut cpio)
        .map_err(|e| format!("xz 解压失败: {e}"))?;
    extract_newc_cpio(&cpio, dest)
}

use std::io::Read;

fn extract_newc_cpio(cpio: &[u8], dest: &Path) -> Result<(), String> {
    let mut pos = 0usize;
    while pos + 110 <= cpio.len() {
        let magic = &cpio[pos..pos + 6];
        if magic != b"070701" && magic != b"070702" {
            return Err("cpio 条目魔数无效".to_owned());
        }
        let hex_field = |off: usize| -> Result<usize, String> {
            std::str::from_utf8(&cpio[pos + off..pos + off + 8])
                .ok()
                .and_then(|s| usize::from_str_radix(s, 16).ok())
                .ok_or_else(|| "cpio 字段解析失败".to_owned())
        };
        let mode = hex_field(14)?;
        let filesize = hex_field(54)?;
        let namesize = hex_field(94)?;
        pos += 110;
        if namesize == 0 || pos + namesize > cpio.len() {
            return Err("cpio 文件名长度异常".to_owned());
        }
        let name = String::from_utf8_lossy(&cpio[pos..pos + namesize - 1]).into_owned();
        pos = (pos + namesize + 3) & !3;
        if name == "TRAILER!!!" {
            return Ok(());
        }
        if pos + filesize > cpio.len() {
            return Err("cpio 数据截断".to_owned());
        }
        let file_data = &cpio[pos..pos + filesize];
        pos = (pos + filesize + 3) & !3;

        let rel = name.trim_start_matches("./").trim_start_matches('/');
        if rel.is_empty() {
            continue;
        }
        let target = dest.join(rel);
        if !target.starts_with(dest) {
            return Err("cpio 路径越界".to_owned());
        }
        match mode & 0o170000 {
            0o040000 => std::fs::create_dir_all(&target).map_err(|e| e.to_string())?,
            0o100000 => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(&target, file_data).map_err(|e| e.to_string())?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &target,
                        std::fs::Permissions::from_mode((mode & 0o777) as u32),
                    );
                }
            }
            0o120000 => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::symlink;
                    if let Some(parent) = target.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let link_to = String::from_utf8_lossy(file_data).into_owned();
                    let _ = symlink(link_to, &target);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn read_qr_url_from_display(display: &str) -> Option<String> {
    x11_capture_rgb(display).and_then(|(w, h, rgb)| decode_qr_from_rgb(w, h, &rgb))
}

#[cfg(not(target_os = "linux"))]
fn read_qr_url_from_display(_display: &str) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn x11_capture_rgb(display: &str) -> Option<(u32, u32, Vec<u8>)> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};

    let (conn, screen_num) = x11rb::connect(Some(display)).ok()?;
    let screen = &conn.setup().roots[screen_num];
    let win = screen.root;
    let geom = conn.get_geometry(win).ok()?.reply().ok()?;
    let w = u32::from(geom.width);
    let h = u32::from(geom.height);
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return None;
    }
    let img = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            win,
            0,
            0,
            geom.width,
            geom.height,
            !0u32,
        )
        .ok()?
        .reply()
        .ok()?;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    let bpp = img.data.len() / ((w * h) as usize).max(1);
    if bpp >= 4 {
        for px in img.data.chunks(bpp) {
            // Xvfb 24-bit TrueColor default masks are 0xff0000 / 0xff00 / 0xff.
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
    }
    if rgb.len() == (w * h * 3) as usize {
        Some((w, h, rgb))
    } else {
        None
    }
}

fn decode_qr_from_rgb(width: u32, height: u32, rgb: &[u8]) -> Option<String> {
    let pixels = (width as usize).saturating_mul(height as usize);
    if pixels == 0 || rgb.len() < pixels * 3 {
        return None;
    }
    let mut gray = Vec::with_capacity(pixels);
    for px in rgb.chunks_exact(3).take(pixels) {
        let luma =
            (u32::from(px[0]) * 299 + u32::from(px[1]) * 587 + u32::from(px[2]) * 114) / 1000;
        gray.push(luma as u8);
    }
    // QQ renders a stylized dot-matrix QR with a large center logo. RXing verifies
    // Reed-Solomon error correction; only accept a payload if it also looks like a
    // genuine QQ login URL so partial decodes can never surface a corrupted token.
    for global in [false, true] {
        if let Some(url) = decode_qr_luma(&gray, width, height, global) {
            return Some(url);
        }
    }
    None
}

fn decode_qr_luma(gray: &[u8], width: u32, height: u32, global: bool) -> Option<String> {
    let src = rxing::Luma8Source::new(gray.to_vec(), width, height).ok()?;
    let mut reader = rxing::MultiFormatReader::default();
    let mut hints = rxing::DecodeHints::default();
    hints.PossibleFormats = Some(std::collections::HashSet::from([
        rxing::BarcodeFormat::QR_CODE,
    ]));
    hints.TryHarder = Some(true);
    reader.set_hints(&hints);
    let text = if global {
        let bin = rxing::common::GlobalHistogramBinarizer::new(src);
        let mut bitmap = rxing::BinaryBitmap::new(bin);
        reader
            .decode_with_state(&mut bitmap)
            .ok()?
            .getText()
            .to_owned()
    } else {
        let bin = rxing::common::HybridBinarizer::new(src);
        let mut bitmap = rxing::BinaryBitmap::new(bin);
        reader
            .decode_with_state(&mut bitmap)
            .ok()?
            .getText()
            .to_owned()
    };
    let trimmed = text.trim();
    if is_plausible_qq_qr_url(trimmed) {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn is_plausible_qq_qr_url(url: &str) -> bool {
    if !(url.starts_with("https://") || url.starts_with("http://")) || !url.is_ascii() {
        return false;
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if !(url.contains("qq.com") || url.contains("qrcode")) {
        return false;
    }
    if let Some((_, query)) = url.split_once('?') {
        for pair in query.split('&') {
            if let Some(("k", val)) = pair.split_once('=') {
                let len = val.len();
                if !(16..=64).contains(&len)
                    || !val
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'_'))
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Raise and focus the QQ login window so Chromium treats its page as active.
#[cfg(target_os = "linux")]
fn focus_login_window(display: &str) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        ConfigureWindowAux, ConnectionExt, InputFocus, MapState, StackMode,
    };
    let Ok((conn, screen_num)) = x11rb::connect(Some(display)) else {
        return;
    };
    let root = conn.setup().roots[screen_num].root;
    if let Some(reply) = conn.query_tree(root).ok().and_then(|c| c.reply().ok()) {
        for win in reply.children.into_iter().rev() {
            let Some(attrs) = conn
                .get_window_attributes(win)
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                continue;
            };
            if attrs.map_state != MapState::VIEWABLE {
                continue;
            }
            let Some(geom) = conn.get_geometry(win).ok().and_then(|c| c.reply().ok()) else {
                continue;
            };
            if !(180..=650).contains(&geom.width) || !(300..=720).contains(&geom.height) {
                continue;
            }
            let _ =
                conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            let _ = conn.set_input_focus(InputFocus::PARENT, win, x11rb::CURRENT_TIME);
            let _ = conn.flush();
            break;
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn focus_login_window(_display: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_login_qr_center_handles_missing_display_gracefully() {
        assert!(!click_login_qr_center(":198"));
    }

    #[test]
    fn qr_url_validation_rejects_corrupted_decodes() {
        // Real garbage produced by an error-correcting decoder failing on stylized QRs.
        assert!(!is_plausible_qq_qr_url(
            "htxÀs://txz.qq.com/p?k=1HxKñf3FrÜQJ&zGIunÞC*dy6cieGo12m&f=1600001615"
        ));
        assert!(!is_plausible_qq_qr_url(
            "https://txz.qq.com/p?k=short&f=1600001615"
        ));
        assert!(!is_plausible_qq_qr_url(
            "https://example.com/?k=123456789012345678901234"
        ));
        assert!(is_plausible_qq_qr_url(
            "https://txz.qq.com/p?k=-pq7AbCdefGhijKlmnoPQRstuVWXyzKNY&f=1600001615"
        ));
        assert!(is_plausible_qq_qr_url("https://im.qq.com/r/qrlogin-test"));
    }

    #[test]
    fn xvfb_args_include_screen_number_zero() {
        let args = xvfb_args();
        assert_eq!(args[0], "-screen");
        assert_eq!(args[1], "0");
        assert_eq!(args[2], "1280x800x24");
    }

    #[test]
    fn preload_strips_node_options_and_targets_only_managed_pid() {
        assert!(QQ_PRELOAD_MJS.contains("delete qqEnv.NODE_OPTIONS"));
        assert!(QQ_PRELOAD_MJS.contains("flag: 'wx'"));
        assert!(QQ_PRELOAD_MJS.contains("BLORA_QQ_SPAWN_LOCK"));
        assert!(QQ_PRELOAD_MJS.contains("delete qqEnv.SNOWLUMA_UPDATE_ROOT"));
        assert!(QQ_PRELOAD_MJS.contains("p.pid === pid"));
        assert!(!QQ_PRELOAD_MJS.contains("SNOWLUMA_HOOK_AUTOLOAD_ALL"));
        // Must not install SIGTERM/SIGINT handlers that bypass SnowLuma's own shutdown.
        assert!(!QQ_PRELOAD_MJS.contains("process.on('SIGTERM'"));
        assert!(!QQ_PRELOAD_MJS.contains("process.on(\"SIGTERM\""));
    }

    #[test]
    fn cpio_newc_extracts_files_and_dirs_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let entry_name = "opt/QQ/hello.txt\0";
        let content = b"hello qq";
        let mut cpio = Vec::new();
        let hdr = format!(
            "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            0u32,
            0o100644u32,
            0u32,
            0u32,
            1u32,
            0u32,
            content.len(),
            0u32,
            0u32,
            0u32,
            0u32,
            entry_name.len(),
            0u32
        );
        cpio.extend_from_slice(hdr.as_bytes());
        cpio.extend_from_slice(entry_name.as_bytes());
        while !cpio.len().is_multiple_of(4) {
            cpio.push(0);
        }
        cpio.extend_from_slice(content);
        while !cpio.len().is_multiple_of(4) {
            cpio.push(0);
        }
        let trailer_name = "TRAILER!!!\0";
        let thdr = format!(
            "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            0u32,
            0u32,
            0u32,
            0u32,
            1u32,
            0u32,
            0u32,
            0u32,
            0u32,
            0u32,
            0u32,
            trailer_name.len(),
            0u32
        );
        cpio.extend_from_slice(thdr.as_bytes());
        cpio.extend_from_slice(trailer_name.as_bytes());
        while !cpio.len().is_multiple_of(4) {
            cpio.push(0);
        }

        extract_newc_cpio(&cpio, tmp.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("opt/QQ/hello.txt")).unwrap(),
            "hello qq"
        );
    }

    #[test]
    fn qr_decoder_reads_generated_qr_code() {
        let text = "https://im.qq.com/r/qrlogin-test";
        let code = qrcode::QrCode::new(text.as_bytes()).unwrap();
        let side = code.width() + 8;
        let scale = 8usize;
        let mut img = image024::RgbaImage::from_pixel(
            (side * scale) as u32,
            (side * scale) as u32,
            image024::Rgba([255, 255, 255, 255]),
        );
        for y in 0..code.width() {
            for x in 0..code.width() {
                if code[(x, y)] == qrcode::Color::Dark {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            img.put_pixel(
                                ((x + 4) * scale + dx) as u32,
                                ((y + 4) * scale + dy) as u32,
                                image024::Rgba([0, 0, 0, 255]),
                            );
                        }
                    }
                }
            }
        }
        let raw = img.into_raw();
        // Re-encode as RGB
        let mut rgb = Vec::with_capacity(side * scale * side * scale * 3);
        for px in raw.chunks(4) {
            rgb.extend_from_slice(&px[..3]);
        }
        assert_eq!(
            decode_qr_from_rgb((side * scale) as u32, (side * scale) as u32, &rgb).as_deref(),
            Some(text)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn quick_login_button_is_detected_from_rgb_frame() {
        let (w, h) = (1280u32, 800u32);
        let mut rgb = vec![242u8; (w * h * 3) as usize];
        for y in 488..520 {
            for x in 512..768 {
                let i = ((y * w + x) * 3) as usize;
                rgb[i] = 0;
                rgb[i + 1] = 153;
                rgb[i + 2] = 255;
            }
        }
        assert_eq!(login_button_center_from_rgb(w, h, &rgb), Some((639, 503)));
        let blank = vec![240u8; (w * h * 3) as usize];
        assert_eq!(login_button_center_from_rgb(w, h, &blank), None);
    }
}

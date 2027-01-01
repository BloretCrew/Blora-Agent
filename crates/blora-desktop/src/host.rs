// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Native Blora host. The daemon owns every agent operation; this process owns
//! only the window, tray, single-instance lifecycle, and shell interactions.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;

use crate::service::{self, CommandRunner};
use crate::{
    LocalService, bootstrap_url, daemon_status, discover, navigation_allowed_with_origin,
    service_ready, wait_for_ready,
};

const SERVICE_START_TIMEOUT: Duration = Duration::from_secs(30);
const WATCHER_ACTIVE_INTERVAL: Duration = Duration::from_secs(2);
const WATCHER_IDLE_INTERVAL: Duration = Duration::from_secs(12);
const WATCHER_OFFLINE_INTERVAL: Duration = Duration::from_secs(20);

fn watcher_interval(has_daemon: bool, has_active_work: bool) -> Duration {
    if !has_daemon {
        WATCHER_OFFLINE_INTERVAL
    } else if has_active_work {
        WATCHER_ACTIVE_INTERVAL
    } else {
        WATCHER_IDLE_INTERVAL
    }
}

#[cfg(target_os = "windows")]
const DAEMON_BINARY: &str = "blora.exe";
#[cfg(not(target_os = "windows"))]
const DAEMON_BINARY: &str = "blora";

struct HostState {
    home: PathBuf,
    user_home: PathBuf,
    connection: Mutex<Option<Connection>>,
    recent_session: Mutex<Option<String>>,
    pending_session: Mutex<Option<String>>,
    recent_menu_item: Mutex<Option<MenuItem<tauri::Wry>>>,
    connecting: AtomicBool,
    page_ready: AtomicBool,
    present_on_load: AtomicBool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Connection {
    origin: String,
    instance_id: Option<String>,
}

impl Connection {
    fn from_service(service: &LocalService) -> Self {
        Self {
            origin: service.endpoint.origin().ascii_serialization(),
            instance_id: service.instance_id.clone(),
        }
    }
}

pub fn run() {
    let user_home = dirs::home_dir().expect("cannot determine user home directory");
    let home = std::env::var_os("BLORA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home.join(".blora"));
    #[cfg(target_os = "linux")]
    if let Ok(executable) = std::env::current_exe() {
        // Without a user desktop entry GNOME/Wayland has no icon to associate
        // with the running window. Best-effort registration for app menus.
        let icons: [(u32, &[u8]); 4] = [
            (32, include_bytes!("../icons/32x32.png")),
            (128, include_bytes!("../icons/128x128.png")),
            (256, include_bytes!("../icons/128x128@2x.png")),
            (512, include_bytes!("../icons/icon.png")),
        ];
        let _ = service::ensure_desktop_launcher(&executable, &user_home, &icons);
    }
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(
            |app, _arguments, _cwd| {
                show_main(app);
            },
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(HostState {
            home,
            user_home,
            connection: Mutex::new(None),
            recent_session: Mutex::new(None),
            pending_session: Mutex::new(None),
            recent_menu_item: Mutex::new(None),
            connecting: AtomicBool::new(false),
            page_ready: AtomicBool::new(false),
            present_on_load: AtomicBool::new(false),
        })
        .plugin(
            tauri::plugin::Builder::<tauri::Wry, ()>::new("origin-guard")
                .on_navigation(|webview, url| {
                    let current = webview
                        .app_handle()
                        .state::<HostState>()
                        .connection
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_ref()
                        .map(|connection| connection.origin.clone());
                    if navigation_allowed_with_origin(current.as_deref(), url) {
                        true
                    } else if matches!(url.scheme(), "http" | "https") {
                        let _ = open::that(url.as_str());
                        false
                    } else {
                        false
                    }
                })
                .build(),
        )
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // The daemon and its jobs outlive the desktop window. The tray
                // is the explicit way to exit the client.
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(|app| {
            let recent_item = MenuItem::with_id(
                app,
                "open-recent",
                "Open Recent Session",
                false,
                None::<&str>,
            )?;
            app.state::<HostState>()
                .recent_menu_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .replace(recent_item.clone());
            let menu = Menu::with_items(
                app,
                &[
                    &MenuItem::with_id(app, "open", "Open Blora", true, None::<&str>)?,
                    &recent_item,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "quit", "Quit Blora Desktop", true, None::<&str>)?,
                ],
            )?;
            let tray = TrayIconBuilder::with_id("blora")
                .menu(&menu)
                .icon(
                    app.default_window_icon()
                        .cloned()
                        .ok_or("missing application icon")?,
                )
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => show_main(app),
                    "open-recent" => open_recent_session(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            tray.set_visible(true)?;
            let window_builder = tauri::webview::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("Blora Agent")
            .inner_size(1280.0, 820.0)
            .visible(false)
            .on_page_load(|window, payload| {
                if payload.event() == PageLoadEvent::Finished {
                    on_page_finished(&window, payload.url());
                }
            });
            let window_builder = match app.default_window_icon().cloned() {
                Some(icon) => window_builder.icon(icon)?,
                None => window_builder,
            };
            window_builder.build()?;
            spawn_background_watcher(app.handle().clone());
            // Keep the window hidden until the automatically started service
            // has issued a session, so the bundled bootstrap document is never
            // a visible connection-status page.
            spawn_connection(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            select_directory,
            open_artifact,
            open_logs
        ])
        .build(tauri::generate_context!())
        .expect("failed to start Blora Agent Desktop");
    app.run(|_app, _event| {
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = _event {
            show_main(_app);
        }
    });
}

fn show_main(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if is_on_connection(&window, app) {
        let _ = window.show();
        let _ = window.set_focus();
    }
    spawn_connection(app.clone());
}

fn open_recent_session(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let recent = app
        .state::<HostState>()
        .recent_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(session_id) = recent {
        bind_recent_session(&window, app, Some(session_id));
    } else {
        show_main(app);
    }
}

fn is_on_connection(window: &WebviewWindow, app: &AppHandle) -> bool {
    let state = app.state::<HostState>();
    if !state.page_ready.load(Ordering::SeqCst) {
        return false;
    }
    let connection = state
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    connection.is_some_and(|connection| {
        window
            .url()
            .ok()
            .is_some_and(|url| url.origin().ascii_serialization() == connection.origin)
    })
}

fn on_page_finished(window: &WebviewWindow, loaded_url: &url::Url) {
    let app = window.app_handle();
    let state = app.state::<HostState>();
    let connection = state
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let matches = connection
        .is_some_and(|connection| loaded_url.origin().ascii_serialization() == connection.origin);
    if !matches {
        return;
    }
    state.page_ready.store(true, Ordering::SeqCst);
    apply_pending_session(window, loaded_url);
    if state.present_on_load.swap(false, Ordering::SeqCst) {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn spawn_connection(app: AppHandle) {
    let state = app.state::<HostState>();
    if state.connecting.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let result = connect_now(&app);
        app.state::<HostState>()
            .connecting
            .store(false, Ordering::SeqCst);
        if let Err(error) = result {
            eprintln!("cannot connect Blora Agent Desktop: {error}");
            report_connection_error(&app, &error);
        }
    });
}

fn connect_now(app: &AppHandle) -> Result<(), String> {
    let (home, user_home) = {
        let state = app.state::<HostState>();
        (state.home.clone(), state.user_home.clone())
    };
    let service = ensure_service(&home, &user_home, SERVICE_START_TIMEOUT)?;
    let desired = Connection::from_service(&service);
    let Some(window) = app.get_webview_window("main") else {
        return Err("主窗口尚未创建".to_owned());
    };
    let state = app.state::<HostState>();
    let already_connected = state
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        == Some(&desired)
        && state.page_ready.load(Ordering::SeqCst)
        && window
            .url()
            .ok()
            .is_some_and(|url| url.origin().ascii_serialization() == desired.origin);
    if already_connected {
        return Ok(());
    }
    let url = bootstrap_url(&service).map_err(|error| error.to_string())?;
    let previous = state
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace(desired.clone());
    let was_ready = state.page_ready.swap(false, Ordering::SeqCst);
    let was_present = state.present_on_load.swap(true, Ordering::SeqCst);
    // The navigation guard must know the new origin before navigate() runs.
    if let Err(error) = window.navigate(url) {
        let mut connection = state
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *connection == Some(desired) {
            *connection = previous;
        }
        drop(connection);
        state.page_ready.store(was_ready, Ordering::SeqCst);
        state.present_on_load.store(was_present, Ordering::SeqCst);
        return Err(error.to_string());
    }
    Ok(())
}

fn ensure_service(
    home: &Path,
    user_home: &Path,
    timeout: Duration,
) -> Result<LocalService, String> {
    ensure_service_with(
        home,
        user_home,
        &service::SystemCommandRunner,
        bundled_daemon_path,
        timeout,
    )
}

fn ensure_service_with(
    home: &Path,
    user_home: &Path,
    runner: &dyn CommandRunner,
    daemon: impl FnOnce() -> Option<PathBuf>,
    timeout: Duration,
) -> Result<LocalService, String> {
    if let Ok(service) = discover(home)
        && service_ready(&service).is_ok()
    {
        return Ok(service);
    }
    let mut last_error = discover(home)
        .err()
        .map(|error| error.to_string())
        .unwrap_or_else(|| "Blora 后台服务尚未就绪".to_owned());
    if service::is_registered(user_home) {
        match service::start(user_home, runner) {
            Ok(()) => match wait_for_ready(home, timeout, service_ready) {
                Ok(service) => return Ok(service),
                Err(error) => last_error = format!("Blora 后台服务未在超时内就绪：{error}"),
            },
            Err(error) => last_error = format!("无法启动已注册的 Blora 后台服务：{error}"),
        }
    }
    let Some(daemon) = daemon() else {
        return Err(format!("未找到随应用提供的 Blora 后台程序，且{last_error}"));
    };
    service::install(&daemon, home, user_home, runner)
        .map_err(|error| format!("无法注册当前用户的后台服务：{error}"))?;
    wait_for_ready(home, timeout, service_ready)
        .map_err(|error| format!("Blora 后台服务未在超时内就绪：{error}"))
}

fn daemon_candidates_for(executable: &Path) -> Option<[PathBuf; 2]> {
    let directory = executable.parent()?;
    let suffix = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        _ => return None,
    };
    Some([
        directory.join(DAEMON_BINARY),
        directory.join(format!("blora-{suffix}{}", std::env::consts::EXE_SUFFIX)),
    ])
}

fn bundled_daemon_path() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os("BLORA_DAEMON_BINARY") {
        let candidate = PathBuf::from(override_path);
        return candidate.is_file().then_some(candidate);
    }
    let current = std::env::current_exe().ok()?;
    daemon_candidates_for(&current)?
        .into_iter()
        .find(|candidate| candidate.is_file())
}

fn report_connection_error(app: &AppHandle, error: &str) {
    app.dialog()
        .message(format!("无法启动或连接 Blora 后台服务：{error}"))
        .title("Blora Agent")
        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
        .show(|_| {});
}

fn bind_recent_session(window: &WebviewWindow, app: &AppHandle, session_id: Option<String>) {
    let Some(session_id) = session_id.filter(|id| valid_session_id(id)) else {
        return;
    };
    let current = app
        .state::<HostState>()
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let on_origin = current.as_ref().is_some_and(|connection| {
        window
            .url()
            .ok()
            .is_some_and(|url| url.origin().ascii_serialization() == connection.origin)
    });
    if on_origin && app.state::<HostState>().page_ready.load(Ordering::SeqCst) {
        let _ = window.show();
        let _ = window.set_focus();
        if let Err(error) = eval_bind_session(window, &session_id) {
            eprintln!("cannot bind Blora session: {error}");
        }
        return;
    }
    app.state::<HostState>()
        .pending_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace(session_id);
    spawn_connection(app.clone());
}

fn apply_pending_session(window: &WebviewWindow, loaded_url: &url::Url) {
    let app = window.app_handle();
    let state = app.state::<HostState>();
    let Some(session_id) = state
        .pending_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    else {
        return;
    };
    if !valid_session_id(&session_id) {
        state
            .pending_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        return;
    }
    let expected_origin = state
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|connection| connection.origin.clone());
    let matches =
        expected_origin.is_some_and(|origin| loaded_url.origin().ascii_serialization() == origin);
    if matches {
        if let Ok(script) = bind_session_script(&session_id)
            && window.eval(script).is_ok()
        {
            state
                .pending_session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
        }
    } else {
        state
            .pending_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}

fn bind_session_script(session_id: &str) -> Result<String, serde_json::Error> {
    Ok(format!(
        "window.BloraAgentPage?.bindLocalSession({});",
        serde_json::to_string(session_id)?
    ))
}

fn eval_bind_session(window: &WebviewWindow, session_id: &str) -> Result<(), String> {
    let script = bind_session_script(session_id).map_err(|error| error.to_string())?;
    window.eval(script).map_err(|error| error.to_string())
}

fn spawn_background_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        let mut baseline = true;
        let mut last_waiting = BTreeSet::new();
        let mut last_active = BTreeSet::new();
        let mut interval = WATCHER_ACTIVE_INTERVAL;
        loop {
            std::thread::sleep(interval);
            let home = {
                let state = app.state::<HostState>();
                state.home.clone()
            };
            let Ok(service) = discover(&home) else {
                baseline = true;
                last_waiting.clear();
                last_active.clear();
                interval = watcher_interval(false, false);
                continue;
            };
            let Ok(status) = daemon_status(&service) else {
                interval =
                    watcher_interval(true, !last_active.is_empty() || !last_waiting.is_empty());
                continue;
            };
            let waiting = status
                .get("waiting_sessions")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .filter(|id| valid_session_id(id))
                .map(str::to_owned)
                .collect::<BTreeSet<_>>();
            let active = status
                .get("active_sessions")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|session| {
                    session
                        .get("session_id")
                        .and_then(serde_json::Value::as_str)
                })
                .filter(|id| valid_session_id(id))
                .map(str::to_owned)
                .collect::<BTreeSet<_>>();
            if baseline {
                baseline = false;
                last_waiting = waiting;
                last_active = active;
                interval =
                    watcher_interval(true, !last_active.is_empty() || !last_waiting.is_empty());
                continue;
            }
            update_recent_session(&app, &active, &waiting);
            let new_waiting = waiting.difference(&last_waiting).next().cloned();
            if let Some(session_id) = new_waiting {
                notify(
                    &app,
                    "需要处理",
                    "Blora 会话正在等待审批或输入。",
                    Some(&session_id),
                );
            }
            let finished = last_active
                .difference(&active)
                .find(|id| !waiting.contains(*id))
                .cloned();
            if let Some(session_id) = finished {
                notify(
                    &app,
                    "任务已结束",
                    "Blora 会话已结束运行。",
                    Some(&session_id),
                );
            }
            last_waiting = waiting;
            last_active = active;
            interval = watcher_interval(true, !last_active.is_empty() || !last_waiting.is_empty());
        }
    });
}

fn update_recent_session(app: &AppHandle, active: &BTreeSet<String>, waiting: &BTreeSet<String>) {
    let candidate = waiting
        .iter()
        .next()
        .or_else(|| active.iter().next())
        .cloned();
    let Some(session_id) = candidate else {
        return;
    };
    let state = app.state::<HostState>();
    *state
        .recent_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session_id);
    if let Some(item) = state
        .recent_menu_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
    {
        let _ = item.set_enabled(true);
    }
}

fn notify(app: &AppHandle, title: &str, body: &str, session_id: Option<&str>) {
    let _ = app.notification().builder().title(title).body(body).show();
    if let Some(session_id) = session_id.filter(|id| valid_session_id(id)) {
        let state = app.state::<HostState>();
        *state
            .recent_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session_id.to_owned());
        if let Some(item) = state
            .recent_menu_item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = item.set_enabled(true);
        }
    }
}

fn webview_url(window: &WebviewWindow) -> Result<url::Url, String> {
    window.url().map_err(|error| error.to_string())
}

fn require_daemon_origin(window: &WebviewWindow, app: &AppHandle) -> Result<Connection, String> {
    let url = webview_url(window)?;
    let origin = url.origin().ascii_serialization();
    let connection = app
        .state::<HostState>()
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    match connection {
        Some(connection) if connection.origin == origin => Ok(connection),
        _ => Err("当前页面不属于已连接的 Blora 后台服务".to_owned()),
    }
}

fn valid_session_id(value: &str) -> bool {
    value.strip_prefix("ses_").is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 128
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    })
}

fn validate_open_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("只能打开绝对路径".to_owned());
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("路径不能包含上一级目录".to_owned());
    }
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| format!("无法读取目标路径：{error}"))?;
    if metadata.file_type().is_symlink() {
        return Err("不能打开符号链接".to_owned());
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Err("目标不是普通文件或目录".to_owned());
    }
    Ok(())
}

fn open_log_file(home: &Path) -> Result<PathBuf, String> {
    let logs_dir = home.join("logs");
    if let Ok(metadata) = std::fs::symlink_metadata(&logs_dir) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("日志目录不安全".to_owned());
        }
    } else {
        std::fs::create_dir_all(&logs_dir).map_err(|error| format!("无法创建日志目录：{error}"))?;
    }
    let path = logs_dir.join("desktop.log");
    if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err("日志文件不安全".to_owned());
        }
    }
    let file: File = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("无法打开日志文件：{error}"))?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("无法设置日志文件权限：{error}"))?;
    }
    Ok(path)
}

#[tauri::command]
async fn select_directory(window: WebviewWindow, app: AppHandle) -> Result<Option<String>, String> {
    require_daemon_origin(&window, &app)?;
    let (sender, receiver) = mpsc::channel();
    app.dialog().file().pick_folder(move |folder| {
        let result = folder
            .and_then(|path| path.into_path().ok())
            .map(|path| path.to_string_lossy().into_owned());
        let _ = sender.send(result);
    });
    tauri::async_runtime::spawn_blocking(move || {
        receiver
            .recv_timeout(Duration::from_secs(300))
            .unwrap_or(None)
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
fn open_artifact(window: WebviewWindow, app: AppHandle, path: String) -> Result<(), String> {
    require_daemon_origin(&window, &app)?;
    let path = PathBuf::from(path);
    validate_open_path(&path)?;
    open::that(path).map_err(|error| format!("无法打开目标：{error}"))
}

#[tauri::command]
fn open_logs(window: WebviewWindow, app: AppHandle) -> Result<(), String> {
    require_daemon_origin(&window, &app)?;
    let home = app.state::<HostState>().home.clone();
    let path = open_log_file(&home)?;
    open::that(path).map_err(|error| format!("无法打开日志：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_session_ids_and_binding_script() {
        assert!(valid_session_id("ses_abc123"));
        assert!(!valid_session_id("ses_"));
        assert!(!valid_session_id("abc123"));
        assert!(!valid_session_id("ses_a'b"));
        let script = bind_session_script("ses_abc123").unwrap();
        assert_eq!(
            script,
            "window.BloraAgentPage?.bindLocalSession(\"ses_abc123\");"
        );
    }

    #[test]
    fn open_path_rejects_traversal_relative_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("artifact.txt");
        std::fs::write(&file, b"artifact").unwrap();
        assert!(validate_open_path(&file).is_ok());
        assert!(validate_open_path(Path::new("relative.txt")).is_err());
        assert!(validate_open_path(&temp.path().join("../escape")).is_err());
        #[cfg(unix)]
        {
            let link = temp.path().join("link.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(validate_open_path(&link).is_err());
        }
    }

    struct RecordingRunner {
        calls: std::cell::RefCell<Vec<(String, Vec<String>)>>,
    }

    impl CommandRunner for RecordingRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
            self.calls.borrow_mut().push((
                program.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            ));
            Ok(())
        }
    }

    #[test]
    fn watcher_backs_off_when_idle_or_offline() {
        assert_eq!(watcher_interval(false, false), WATCHER_OFFLINE_INTERVAL);
        assert_eq!(watcher_interval(true, false), WATCHER_IDLE_INTERVAL);
        assert_eq!(watcher_interval(true, true), WATCHER_ACTIVE_INTERVAL);
        assert!(WATCHER_ACTIVE_INTERVAL < WATCHER_IDLE_INTERVAL);
        assert!(WATCHER_IDLE_INTERVAL < WATCHER_OFFLINE_INTERVAL);
    }

    #[test]
    fn daemon_candidate_is_the_sibling_of_the_desktop_host() {
        let exe = Path::new("/Applications/Blora Agent.app/Contents/MacOS/blora-desktop");
        let candidates = daemon_candidates_for(exe).unwrap();
        assert_eq!(candidates[0], exe.parent().unwrap().join(DAEMON_BINARY));
        assert!(candidates[1].starts_with(exe.parent().unwrap()));
        assert!(
            candidates[1]
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("blora-")
        );
    }

    #[test]
    fn missing_service_is_registered_from_the_bundled_daemon() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let user_home = temp.path().join("user");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&user_home).unwrap();
        let daemon = temp.path().join(DAEMON_BINARY);
        std::fs::write(&daemon, b"daemon").unwrap();
        let runner = RecordingRunner {
            calls: std::cell::RefCell::new(Vec::new()),
        };
        let result =
            ensure_service_with(&home, &user_home, &runner, || Some(daemon), Duration::ZERO);
        assert!(result.is_err());
        assert!(service::is_registered(&user_home));
        assert!(!runner.calls.borrow().is_empty());
    }

    #[test]
    fn missing_service_without_bundled_daemon_fails_without_running_commands() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let user_home = temp.path().join("user");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&user_home).unwrap();
        let runner = RecordingRunner {
            calls: std::cell::RefCell::new(Vec::new()),
        };
        let result = ensure_service_with(&home, &user_home, &runner, || None, Duration::ZERO);
        assert!(result.is_err());
        assert!(runner.calls.borrow().is_empty());
    }

    #[test]
    fn log_file_is_created_with_owner_only_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let path = open_log_file(temp.path()).unwrap();
        assert_eq!(path, temp.path().join("logs/desktop.log"));
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}

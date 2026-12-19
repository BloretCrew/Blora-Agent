// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Native Blora host. The daemon owns every agent operation; this process owns
//! only the window, tray, single-instance lifecycle, and shell interactions.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;

use crate::{
    LocalService, bootstrap_url, daemon_status, discover, is_bundled_app_url,
    navigation_allowed_with_origin, service_ready, wait_for_ready,
};

struct HostState {
    home: PathBuf,
    user_home: PathBuf,
    connection: Mutex<Option<Connection>>,
    recent_session: Mutex<Option<String>>,
    pending_session: Mutex<Option<String>>,
    recent_menu_item: Mutex<Option<MenuItem<tauri::Wry>>>,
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
            let window = tauri::webview::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("Blora Agent")
            .inner_size(1280.0, 820.0)
            .visible(false)
            .on_page_load(|window, payload| {
                if payload.event() == PageLoadEvent::Finished {
                    apply_pending_session(&window);
                }
            })
            .build()?;
            spawn_background_watcher(app.handle().clone());
            window.show()?;
            window.set_focus()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_session,
            show_status,
            start_service,
            select_directory,
            open_artifact,
            open_logs,
            quit_host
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
    let _ = window.show();
    let _ = window.set_focus();
    let on_launch_page = window
        .url()
        .ok()
        .is_some_and(|url| is_bundled_app_url(&url));
    if !on_launch_page && let Err(error) = show_connection(&window, app) {
        eprintln!("cannot reconnect Blora Agent Desktop: {error}");
    }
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
    let _ = window.show();
    let _ = window.set_focus();
    if let Some(session_id) = recent {
        bind_recent_session(&window, app, Some(session_id));
    } else if let Err(error) = show_connection(&window, app) {
        eprintln!("cannot reconnect Blora Agent Desktop: {error}");
    }
}

fn service(app: &AppHandle) -> Result<LocalService, String> {
    let state = app.state::<HostState>();
    discover(&state.home).map_err(|error| error.to_string())
}

/// Re-open the daemon-owned Web UI. An unchanged live daemon keeps its
/// existing session. A restarted daemon, a changed port, or a launch-page
/// window gets a fresh single-use ticket. A missing daemon returns control to
/// the bundled launch page so the user can start the registered service.
fn show_connection(window: &WebviewWindow, app: &AppHandle) -> Result<(), String> {
    let service = match service(app) {
        Ok(service) => service,
        Err(error) => {
            reset_to_launch(window, app)?;
            return Err(error);
        }
    };
    let desired = Connection::from_service(&service);
    let current = app
        .state::<HostState>()
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let window_matches = window
        .url()
        .ok()
        .is_some_and(|url| url.origin().ascii_serialization() == desired.origin);
    if current.as_ref() == Some(&desired) && window_matches {
        return Ok(());
    }
    connect_new_session(window, app, &service, desired)
}

fn open_session_inner(window: &WebviewWindow, app: &AppHandle) -> Result<(), String> {
    let service = match service(app) {
        Ok(service) => service,
        Err(error) => {
            reset_to_launch(window, app)?;
            return Err(error);
        }
    };
    let desired = Connection::from_service(&service);
    connect_new_session(window, app, &service, desired)
}

fn connect_new_session(
    window: &WebviewWindow,
    app: &AppHandle,
    service: &LocalService,
    desired: Connection,
) -> Result<(), String> {
    let url = match bootstrap_url(service) {
        Ok(url) => url,
        Err(error) => {
            reset_to_launch(window, app)?;
            return Err(error.to_string());
        }
    };
    // The navigation guard must know the new origin before navigate() runs.
    // The old connection is kept until the daemon has issued a valid URL, so
    // a transient bootstrap failure never exposes a blank privileged origin.
    app.state::<HostState>()
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace(desired);
    window.navigate(url).map_err(|error| error.to_string())
}

fn reset_to_launch(window: &WebviewWindow, app: &AppHandle) -> Result<(), String> {
    app.state::<HostState>()
        .connection
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    app.state::<HostState>()
        .pending_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    let launch = launch_page_url();
    if window.url().ok().as_ref() == Some(&launch) {
        return Ok(());
    }
    window.navigate(launch).map_err(|error| error.to_string())
}

fn launch_page_url() -> url::Url {
    #[cfg(target_os = "windows")]
    {
        url::Url::parse("http://tauri.localhost/index.html")
            .expect("the bundled Windows launch URL is valid")
    }
    #[cfg(not(target_os = "windows"))]
    {
        url::Url::parse("tauri://localhost/index.html").expect("the bundled launch URL is valid")
    }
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
    if on_origin {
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
    if let Err(error) = show_connection(window, app) {
        eprintln!("cannot reconnect Blora Agent Desktop: {error}");
    }
}

fn apply_pending_session(window: &WebviewWindow) {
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
    let matches = expected_origin.is_some_and(|origin| {
        window
            .url()
            .ok()
            .is_some_and(|url| url.origin().ascii_serialization() == origin)
    });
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
        loop {
            std::thread::sleep(Duration::from_secs(3));
            let home = {
                let state = app.state::<HostState>();
                state.home.clone()
            };
            let Ok(service) = discover(&home) else {
                baseline = true;
                last_waiting.clear();
                last_active.clear();
                continue;
            };
            let Ok(status) = daemon_status(&service) else {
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

fn require_launch_origin(window: &WebviewWindow) -> Result<(), String> {
    let url = webview_url(window)?;
    if is_bundled_app_url(&url) {
        Ok(())
    } else {
        Err("该操作只能由 Blora 启动页调用".to_owned())
    }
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
fn open_session(window: WebviewWindow, app: AppHandle) -> Result<(), String> {
    require_launch_origin(&window)?;
    let result = open_session_inner(&window, &app).and_then(|()| {
        window.show().map_err(|error| error.to_string())?;
        window.set_focus().map_err(|error| error.to_string())
    });
    result
}

#[tauri::command]
fn show_status(window: WebviewWindow, app: AppHandle) -> Result<serde_json::Value, String> {
    require_launch_origin(&window)?;
    let service = service(&app)?;
    daemon_status(&service).map_err(|error| error.to_string())
}

/// Start only the current-user service registered by the installer. The shell
/// never launches its own agent runtime when a service is absent or unhealthy.
#[tauri::command]
fn start_service(window: WebviewWindow, app: AppHandle) -> Result<(), String> {
    require_launch_origin(&window)?;
    let state = app.state::<HostState>();
    crate::service::start(&state.user_home, &crate::service::SystemCommandRunner)?;
    let home = state.home.clone();
    drop(state);
    wait_for_ready(&home, Duration::from_secs(30), service_ready)
        .map(|_| ())
        .map_err(|error| format!("Blora 后台服务未在 30 秒内就绪：{error}"))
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

#[tauri::command]
fn quit_host(window: WebviewWindow, app: AppHandle) -> Result<(), String> {
    require_launch_origin(&window)?;
    // Service, jobs, and CLI sessions continue after the desktop exits.
    app.exit(0);
    Ok(())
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

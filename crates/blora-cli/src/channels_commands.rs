// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `blora channels …`: IM 渠道配置、扫码登录、启停与配对审批。

use std::path::Path;
use std::time::{Duration, Instant};

use blora_storage::{GroupMessageRecord, SqliteStore};
use blora_tui::daemon_client::DaemonClient;
use blora_types::channels::{
    ApprovedUser, ChannelConfig, ChannelPermissionInfo, ChannelPermissionStatus,
    ChannelSecretPreviews, ChannelStatusInfo, ChannelStore, GROUP_SCOPE_ALL,
    GROUP_SCOPE_AUTHORIZED, GroupAuthView, GroupSettingsPatch, GroupStore, PLATFORM_BLUEBUBBLES,
    PLATFORM_FEISHU, PLATFORM_QQ, PLATFORM_SNOWLUMA, PLATFORM_WECOM, PLATFORM_WEIXIN,
    PairingApproveOutcome, PairingSnapshot, PairingStore, PendingPairingView, QrLoginStartResponse,
    QrLoginStatusResponse,
};
use qrcode::QrCode;

use crate::cli_schema::{AddChannelArgs, ChannelsCommands, GroupCommands, PairingCommands};

const QR_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const QR_LOGIN_TIMEOUT: Duration = Duration::from_secs(8 * 60);
/// 初始二维码之外，最多因过期/链接更新重绘的次数，避免刷屏。
const MAX_QR_REFRESHES: usize = 3;

pub(crate) fn dispatch(
    home: Option<&Path>,
    command: &ChannelsCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = crate::state_commands::resolve_home(home)?;
    let store = ChannelStore::new(ChannelStore::default_root(Some(&home)));
    let daemon_client = daemon(&home);

    match command {
        ChannelsCommands::List | ChannelsCommands::Status => {
            list_channels(&store, daemon_client.as_ref())?;
            Ok(())
        }
        ChannelsCommands::Add(args) => {
            add_channel(&home, &store, daemon_client.as_ref(), args.as_ref())
        }
        ChannelsCommands::QrWeixin { id } => {
            let Some(client) = daemon_client.as_ref() else {
                return Err(weixin_daemon_required("扫码登录").into());
            };
            run_qr_login(
                client,
                LoginKind::Weixin,
                id.as_deref(),
                "请使用微信「扫一扫」扫描上方二维码完成登录。",
            )
        }
        ChannelsCommands::Start { id } => {
            set_channel_running(&store, daemon_client.as_ref(), id, true, "start")
        }
        ChannelsCommands::Stop { id } => {
            set_channel_running(&store, daemon_client.as_ref(), id, false, "stop")
        }
        ChannelsCommands::Restart { id } => {
            set_channel_running(&store, daemon_client.as_ref(), id, true, "restart")
        }
        ChannelsCommands::Enable { id } => {
            set_channel_running(&store, daemon_client.as_ref(), id, true, "start")
        }
        ChannelsCommands::Disable { id } => {
            set_channel_running(&store, daemon_client.as_ref(), id, false, "stop")
        }
        ChannelsCommands::Remove { id, yes } => {
            if !yes {
                return Err(format!(
                    "删除渠道会移除本地凭证与配置，如确认删除请加 `--yes`：\n  blora channels remove {id} --yes"
                )
                .into());
            }
            if let Some(client) = daemon_client.as_ref() {
                client.channel_delete(id)?;
                println!("已删除渠道 {id}（daemon 在线）。");
            } else {
                let existed = store.get(id)?.is_some();
                store.delete(id)?;
                if existed {
                    println!("已从本地配置删除渠道 {id}（daemon 未运行）。");
                } else {
                    println!("本地不存在渠道 {id}，无需删除。");
                }
            }
            Ok(())
        }
        ChannelsCommands::Pairing { command } => {
            pairing_dispatch(&store, daemon_client.as_ref(), command)
        }
        ChannelsCommands::Groups { command } => {
            groups_dispatch(&store, daemon_client.as_ref(), command)
        }
    }
}

fn daemon(home: &Path) -> Option<DaemonClient> {
    crate::daemon::read_discovery(home).ok().flatten()?;
    DaemonClient::connect_discovered(home).ok()
}

fn weixin_daemon_required(action: &str) -> String {
    format!(
        "微信{action}需要 daemon 在后台执行长轮询与消息收发，请先运行 `blora daemon start` 后重试。"
    )
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// 列表与凭证脱敏展示
// ---------------------------------------------------------------------------

struct StatusRow {
    id: String,
    platform: String,
    state: String,
    summary: String,
    permissions: String,
    last_error: String,
    platform_permissions: Vec<ChannelPermissionInfo>,
}

fn credential_summary(previews: &ChannelSecretPreviews) -> String {
    let mut parts = Vec::new();
    if let Some(value) = previews.token_preview.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("token={value}"));
    }
    if let Some(value) = previews
        .app_secret_preview
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("appSecret={value}"));
    }
    if let Some(value) = previews.secret_preview.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("secret={value}"));
    }
    if let Some(value) = previews
        .password_preview
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("password={value}"));
    }
    if parts.is_empty() {
        "（无已存凭证）".to_owned()
    } else {
        parts.join(" ")
    }
}

fn permission_summary(perms: &[ChannelPermissionInfo]) -> String {
    if perms.is_empty() {
        return "-".to_owned();
    }
    let mut available = 0usize;
    let mut unavailable = 0usize;
    let mut unknown = 0usize;
    let mut disabled = 0usize;
    for perm in perms {
        match perm.status {
            ChannelPermissionStatus::Available => available += 1,
            ChannelPermissionStatus::Unavailable => unavailable += 1,
            ChannelPermissionStatus::Unknown => unknown += 1,
            ChannelPermissionStatus::Disabled => disabled += 1,
        }
    }
    let mut parts = vec![format!("{available} 可用")];
    if unavailable > 0 {
        parts.push(format!("{unavailable} 不可用"));
    }
    if unknown > 0 {
        parts.push(format!("{unknown} 未检测"));
    }
    if disabled > 0 {
        parts.push(format!("{disabled} 已关闭"));
    }
    parts.join("/")
}

fn render_permission_details(rows: &[StatusRow]) -> String {
    let mut out = String::new();
    for row in rows {
        if row.platform_permissions.is_empty() {
            continue;
        }
        out.push_str(&format!("平台权限（{}）：{}\n", row.id, row.permissions));
        for perm in &row.platform_permissions {
            let code = perm.code.as_deref().unwrap_or("");
            let detail = perm.detail.as_deref().unwrap_or("");
            out.push_str(&format!(
                "  [{:<6}] {} {} {}\n",
                perm.status.label(),
                perm.label,
                if code.is_empty() {
                    String::new()
                } else {
                    format!("({code})")
                },
                detail
            ));
        }
    }
    out
}

fn rows_from_daemon(items: Vec<ChannelStatusInfo>) -> Vec<StatusRow> {
    items
        .into_iter()
        .map(|info| {
            let mut state = info.state;
            if !info.config.enabled {
                state = format!("{state}(disabled)");
            }
            let permissions = if info.platform_permissions.is_empty() {
                "-".to_owned()
            } else {
                permission_summary(&info.platform_permissions)
            };
            StatusRow {
                id: info.config.id,
                platform: info.config.platform,
                state,
                summary: credential_summary(&info.previews),
                permissions,
                last_error: info.last_error.unwrap_or_else(|| "-".to_owned()),
                platform_permissions: info.platform_permissions,
            }
        })
        .collect()
}

fn rows_from_local(configs: Vec<ChannelConfig>) -> Vec<StatusRow> {
    configs
        .into_iter()
        .map(|cfg| {
            let (_, previews) = cfg.redacted();
            let mut state = "stopped(offline-config)".to_owned();
            if !cfg.enabled {
                state = format!("{state}/disabled");
            }
            StatusRow {
                id: cfg.id,
                platform: cfg.platform,
                state,
                summary: credential_summary(&previews),
                permissions: "-".to_owned(),
                last_error: "-".to_owned(),
                platform_permissions: Vec::new(),
            }
        })
        .collect()
}

fn print_rows(rows: &[StatusRow], daemon_online: bool) {
    if daemon_online {
        println!("渠道列表（daemon 在线，共 {} 个）：", rows.len());
    } else {
        println!(
            "渠道列表（daemon 未运行，仅显示本地离线配置，共 {} 个）：",
            rows.len()
        );
    }
    if rows.is_empty() {
        println!("（暂无渠道，可用 `blora channels add <platform>` 添加）");
        return;
    }
    println!(
        "{:<20} {:<13} {:<26} {:<30} {:<24} LAST ERROR",
        "ID", "PLATFORM", "STATE", "凭证摘要", "平台权限"
    );
    for row in rows {
        println!(
            "{:<20} {:<13} {:<26} {:<30} {:<24} {}",
            row.id, row.platform, row.state, row.summary, row.permissions, row.last_error
        );
    }
    let details = render_permission_details(rows);
    if !details.is_empty() {
        print!("{details}");
    }
    println!("提示：凭证摘要已脱敏；私聊默认需配对审批，可用 `blora channels pairing list` 查看。");
}

fn list_channels(
    store: &ChannelStore,
    client: Option<&DaemonClient>,
) -> Result<(), Box<dyn std::error::Error>> {
    match client {
        Some(client) => match client.channels_list() {
            Ok(items) => print_rows(&rows_from_daemon(items), true),
            Err(err) => {
                eprintln!("读取 daemon 渠道状态失败（{err}），回退显示本地配置。");
                print_rows(&rows_from_local(store.list()?), false);
            }
        },
        None => print_rows(&rows_from_local(store.list()?), false),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 新增渠道
// ---------------------------------------------------------------------------

fn first_env(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

fn default_channel_id(store: &ChannelStore, platform: &str) -> String {
    let base = match platform {
        PLATFORM_BLUEBUBBLES => "imessage",
        other => other,
    };
    if store.get(base).ok().flatten().is_none() {
        return base.to_owned();
    }
    for index in 2..10_000u32 {
        let candidate = format!("{base}-{index}");
        if store.get(&candidate).ok().flatten().is_none() {
            return candidate;
        }
    }
    format!("{base}-{}", uuid::Uuid::new_v4().simple())
}

fn build_add_config(
    store: &ChannelStore,
    args: &AddChannelArgs,
) -> Result<ChannelConfig, Box<dyn std::error::Error>> {
    let id = match args.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => id.to_owned(),
        None => default_channel_id(store, &args.platform),
    };
    let mut cfg = ChannelConfig::new(&args.platform, &id);
    cfg.name = args.name.clone();
    cfg.workspace = args.workspace.clone();
    if let Some(policy) = &args.dm_policy {
        cfg.dm_policy = policy.clone();
    }
    if let Some(policy) = &args.group_policy {
        cfg.group_policy = policy.clone();
    }
    cfg.allow_all_users = args.allow_all_users;
    for item in &args.allowed_user {
        for user in item.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if !cfg.allowed_users.iter().any(|u| u == user) {
                cfg.allowed_users.push(user.to_owned());
            }
        }
    }

    match args.platform.as_str() {
        PLATFORM_FEISHU => {
            cfg.app_id = args
                .app_id
                .clone()
                .or_else(|| first_env(&["BLORA_FEISHU_APP_ID", "FEISHU_APP_ID"]));
            cfg.app_secret = args
                .app_secret
                .clone()
                .or_else(|| first_env(&["BLORA_FEISHU_APP_SECRET", "FEISHU_APP_SECRET"]));
            if let Some(domain) = args
                .domain
                .clone()
                .or_else(|| first_env(&["BLORA_FEISHU_DOMAIN"]))
            {
                cfg.domain = domain;
            }
        }
        PLATFORM_WECOM => {
            cfg.bot_id = args
                .bot_id
                .clone()
                .or_else(|| first_env(&["BLORA_WECOM_BOT_ID", "WECOM_BOT_ID"]));
            cfg.secret = args
                .secret
                .clone()
                .or_else(|| first_env(&["BLORA_WECOM_SECRET", "WECOM_SECRET"]));
        }
        PLATFORM_QQ => {
            cfg.app_id = args
                .app_id
                .clone()
                .or_else(|| first_env(&["BLORA_QQ_APP_ID", "QQ_APP_ID"]));
            cfg.app_secret = args
                .app_secret
                .clone()
                .or_else(|| first_env(&["BLORA_QQ_APP_SECRET", "QQ_APP_SECRET"]));
            if let Some(domain) = args.domain.clone().map(|d| d.trim().to_lowercase()) {
                if domain == "sandbox" {
                    cfg.domain = "sandbox".to_owned();
                } else if domain != "qq" && domain != "production" {
                    return Err("QQ --domain 只支持 sandbox（沙箱环境），不传则为正式环境".into());
                }
            }
        }
        PLATFORM_SNOWLUMA => {
            cfg.token = args
                .token
                .clone()
                .or_else(|| first_env(&["BLORA_SNOWLUMA_TOKEN", "SNOWLUMA_ACCESS_TOKEN"]));
            cfg.base_url = args
                .base_url
                .clone()
                .or_else(|| first_env(&["BLORA_SNOWLUMA_BASE_URL"]));
            cfg.websocket_url = args
                .websocket_url
                .clone()
                .or_else(|| first_env(&["BLORA_SNOWLUMA_WEBSOCKET_URL"]));
            cfg.connection_mode = args
                .connection_mode
                .clone()
                .or_else(|| first_env(&["BLORA_SNOWLUMA_CONNECTION_MODE"]))
                .unwrap_or_else(|| "websocket".to_owned());
            cfg.connection_mode =
                blora_types::channels::normalize_snowluma_mode(&cfg.connection_mode)
                    .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?
                    .to_owned();
            cfg.webhook_base_url = args.webhook_base_url.clone();
            cfg.webhook_listen = args.webhook_listen.clone();
        }
        PLATFORM_BLUEBUBBLES => {
            cfg.server_url = args
                .server_url
                .clone()
                .or_else(|| first_env(&["BLORA_BLUEBUBBLES_SERVER_URL", "BLUEBUBBLES_SERVER_URL"]));
            cfg.password = args
                .password
                .clone()
                .or_else(|| first_env(&["BLORA_BLUEBUBBLES_PASSWORD", "BLUEBUBBLES_PASSWORD"]));
            cfg.webhook_base_url = args
                .webhook_base_url
                .clone()
                .or_else(|| first_env(&["BLORA_BLUEBUBBLES_WEBHOOK_BASE_URL"]));
            cfg.webhook_listen = args.webhook_listen.clone();
        }
        _ => {}
    }

    cfg.validate(true).map_err(|err| {
        let example = match args.platform.as_str() {
            PLATFORM_FEISHU => {
                "示例：blora channels add feishu --app-id <cli_xxx> --app-secret <secret> [--domain lark]（或加 --qr 扫码建应用）"
            }
            PLATFORM_WECOM => {
                "示例：blora channels add wecom --bot-id <bot_id> --secret <secret>"
            }
            PLATFORM_BLUEBUBBLES => {
                "示例：blora channels add bluebubbles --server-url http://<mac-host>:1234 --password <password> [--webhook-base-url http://<blora-host>:8788 --webhook-listen 0.0.0.0:8788]"
            }
            PLATFORM_QQ => {
                "示例：blora channels add qq --app-id <AppID> --app-secret <AppSecret> [--group-policy mention] [--domain sandbox]"
            }
            PLATFORM_SNOWLUMA => {
                "示例：blora channels add snowluma --token <accessToken> [--connection-mode websocket] [--websocket-url ws://127.0.0.1:3001/]，或加 --deploy --yes-consent 直接部署"
            }
            _ => "示例：blora channels add <platform> --id <id>",
        };
        format!("{err}\n请补齐必填参数。{example}")
    })?;
    Ok(cfg)
}

fn add_channel(
    _home: &Path,
    store: &ChannelStore,
    client: Option<&DaemonClient>,
    args: &AddChannelArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    if args.platform == PLATFORM_SNOWLUMA {
        if args.deploy {
            let home = crate::state_commands::resolve_home(None)?;
            return crate::snowluma_commands::deploy_for_channel(&home, args);
        }
        if args.qr {
            return Err(
                "SnowLuma 不支持扫码登录；请使用 --token <accessToken> 或 --deploy 部署".into(),
            );
        }
    }

    if args.platform == PLATFORM_QQ && args.qr {
        return Err(
            "QQ 官方机器人不支持扫码登录，请使用 --app-id / --app-secret（在 q.qq.com 控制台获取）"
                .into(),
        );
    }

    if args.platform == PLATFORM_WEIXIN {
        let Some(client) = client else {
            return Err(weixin_daemon_required("扫码登录").into());
        };
        return run_qr_login(
            client,
            LoginKind::Weixin,
            args.id.as_deref(),
            "请使用微信「扫一扫」扫描上方二维码完成登录。",
        );
    }

    if args.platform == PLATFORM_FEISHU && args.qr {
        let Some(client) = client else {
            return Err(
                "飞书 --qr 扫码建应用需要 daemon 运行，请先执行 `blora daemon start`，或改用 --app-id / --app-secret 手动填写。"
                    .into(),
            );
        };
        return run_qr_login(
            client,
            LoginKind::Feishu,
            args.id.as_deref(),
            "请使用飞书「扫一扫」扫描上方二维码，按页面指引完成应用创建与授权。",
        );
    }

    let cfg = build_add_config(store, args)?;
    if cfg.platform == PLATFORM_SNOWLUMA {
        let mode = cfg.snowluma_mode();
        match mode.as_str() {
            blora_types::channels::SNOWLUMA_MODE_WEBSOCKET => {
                println!(
                    "提示：正向 WebSocket 模式连接 SnowLuma wsServers（默认 {}）。",
                    cfg.snowluma_ws_url()
                );
            }
            blora_types::channels::SNOWLUMA_MODE_HTTP_SSE => {
                println!(
                    "提示：HTTP SSE 模式使用 SnowLuma httpServers {} 并需开启 enableSse=true，事件地址为 {{base}}/_events。",
                    cfg.snowluma_http_base()
                );
            }
            blora_types::channels::SNOWLUMA_MODE_WEBSOCKET_REVERSE
            | blora_types::channels::SNOWLUMA_MODE_HTTP_WEBHOOK => {
                println!(
                    "提示：反向/上报模式需要将 SnowLuma 连接地址指向 http://<daemon可达地址>/webhooks/snowluma/{}/<回调令牌>，令牌计算为 hex(HMAC_SHA256(accessToken, \"snowluma-webhook\"))。",
                    cfg.id
                );
            }
            _ => {}
        }
        if cfg.group_policy == "disabled" {
            println!(
                "提示：群聊策略默认 disabled；如需群内使用请加 --group-policy mention 或开启对应群授权。"
            );
        }
    }
    if cfg.platform == PLATFORM_QQ {
        if cfg.group_policy == "disabled" {
            println!(
                "提示：QQ 群聊策略当前为 disabled（不在群内响应）；如需群内 @ 对话，请加 --group-policy mention 或在 Web/TUI 设置里修改群聊策略。"
            );
        }
        println!(
            "提示：请确认已在 q.qq.com 控制台配置服务器出口 IP 白名单，并开通群聊 / 单聊权限。"
        );
    }
    if cfg.platform == PLATFORM_BLUEBUBBLES
        && cfg.webhook_base_url.is_none()
        && let Some(listen) = cfg.webhook_listen.as_deref()
    {
        println!(
            "提示：已配置 webhook-listen={listen} 但未设置 --webhook-base-url，请确认 BlueBubbles 服务端能访问到本机回调地址。"
        );
    }

    if let Some(client) = client {
        let info = client.channel_create(&cfg)?;
        println!(
            "已创建并热加载渠道 {}（平台 {}，状态 {}）。",
            info.config.id, info.config.platform, info.state
        );
        if let Some(error) = &info.last_error {
            println!("最近错误：{error}");
        }
        print_pairing_hint(&info.config.id);
    } else {
        store.save(&cfg)?;
        println!(
            "配置已写入本地（渠道 id：{}），启动 daemon 后生效（可运行 `blora daemon start`）。",
            cfg.id
        );
        print_pairing_hint(&cfg.id);
    }
    Ok(())
}

fn print_pairing_hint(channel_id: &str) {
    println!(
        "默认私聊策略为配对审批：给机器人发消息后执行 `blora channels pairing list` 查看 8 位配对码，再用 `blora channels pairing approve {channel_id} <配对码>` 批准。"
    );
}

// ---------------------------------------------------------------------------
// 二维码渲染与扫码轮询
// ---------------------------------------------------------------------------

fn render_qr_halfblock(url: &str) -> Result<Vec<String>, String> {
    if url.trim().is_empty() {
        return Err("二维码内容为空".to_owned());
    }
    let code = QrCode::new(url.as_bytes()).map_err(|err| format!("生成二维码失败：{err}"))?;
    const QUIET: usize = 2;
    let width = code.width();
    let side = width + QUIET * 2;
    let dark = |x: usize, y: usize| -> bool {
        if x < QUIET || y < QUIET || x >= QUIET + width || y >= QUIET + width {
            return false;
        }
        code[(x - QUIET, y - QUIET)] == qrcode::Color::Dark
    };
    let mut rows = Vec::with_capacity(side.div_ceil(2));
    let mut y = 0;
    while y < side {
        let mut line = String::with_capacity(side);
        for x in 0..side {
            let top = dark(x, y);
            let bottom = y + 1 < side && dark(x, y + 1);
            line.push(match (top, bottom) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        rows.push(line);
        y += 2;
    }
    Ok(rows)
}

fn print_qr(url: &str, hint: &str) -> Result<(), String> {
    let rows = render_qr_halfblock(url)?;
    // 显式黑前景 + 白底，保证深色/浅色终端配色下都能被摄像头识别。
    println!();
    let side = rows.first().map(|r| r.chars().count() + 4).unwrap_or(40);
    let white_row = format!("\x1b[30;47m{:width$}\x1b[0m", "", width = side);
    println!("{white_row}");
    for row in &rows {
        println!("\x1b[30;47m  {row}  \x1b[0m");
    }
    println!("{white_row}\n");
    println!("{hint}");
    println!("二维码链接：{url}");
    Ok(())
}

#[derive(Clone, Copy)]
enum LoginKind {
    Weixin,
    Feishu,
}

impl LoginKind {
    fn label(self) -> &'static str {
        match self {
            LoginKind::Weixin => "微信",
            LoginKind::Feishu => "飞书",
        }
    }
}

fn start_qr(
    client: &DaemonClient,
    kind: LoginKind,
    channel_id: Option<&str>,
) -> Result<QrLoginStartResponse, Box<dyn std::error::Error>> {
    Ok(match kind {
        LoginKind::Weixin => client.weixin_qr_start(channel_id, None)?,
        LoginKind::Feishu => client.feishu_onboard_start(channel_id, None)?,
    })
}

fn poll_qr_status(
    client: &DaemonClient,
    kind: LoginKind,
    login_id: &str,
) -> Result<QrLoginStatusResponse, Box<dyn std::error::Error>> {
    Ok(match kind {
        LoginKind::Weixin => client.weixin_qr_status(login_id)?,
        LoginKind::Feishu => client.feishu_onboard_status(login_id)?,
    })
}

fn run_qr_login(
    client: &DaemonClient,
    kind: LoginKind,
    channel_id: Option<&str>,
    scan_hint: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let start = start_qr(client, kind, channel_id)?;
    println!(
        "{}扫码登录会话已创建（login_id={}），8 分钟内有效。",
        kind.label(),
        start.login_id
    );
    print_qr(&start.qr_url, scan_hint)?;

    let deadline = Instant::now() + QR_LOGIN_TIMEOUT;
    let mut last_qr_url = start.qr_url;
    let mut refresh_count = 0usize;
    let mut last_status = String::new();

    while Instant::now() < deadline {
        std::thread::sleep(QR_POLL_INTERVAL);
        let status = poll_qr_status(client, kind, &start.login_id)?;
        if let Some(new_url) = status.qr_url.as_deref()
            && !new_url.is_empty()
            && new_url != last_qr_url
            && refresh_count < MAX_QR_REFRESHES
            && status.status != "confirmed"
            && status.status != "failed"
        {
            print_qr(new_url, scan_hint)?;
            last_qr_url = new_url.to_owned();
            refresh_count += 1;
            println!("二维码已更新（第 {refresh_count}/{MAX_QR_REFRESHES} 次刷新）。");
        }

        if status.status != last_status {
            match status.status.as_str() {
                "wait" => println!("等待{}「扫一扫」扫码…", kind.label()),
                "scanned" => println!("已扫码，请在{}内确认…", kind.label()),
                "expired" => println!(
                    "二维码已过期，正在等待后台刷新新二维码（也可直接复制最新二维码链接重试）…"
                ),
                "confirmed" => {}
                other => println!("当前状态：{other}"),
            }
            last_status = status.status.clone();
        }

        match status.status.as_str() {
            "confirmed" => {
                let resolved_id = status
                    .channel_id
                    .clone()
                    .or_else(|| channel_id.map(str::to_owned))
                    .unwrap_or_else(|| "<已写入的微信渠道 id>".to_owned());
                println!("{}登录成功！渠道 id：{resolved_id}", kind.label());
                if let Some(message) = status.message.as_deref().filter(|m| !m.is_empty()) {
                    println!("{message}");
                }
                print_pairing_hint(&resolved_id);
                return Ok(());
            }
            "failed" => {
                return Err(status
                    .message
                    .unwrap_or_else(|| format!("{}扫码登录失败", kind.label()))
                    .into());
            }
            _ => {}
        }
    }
    Err(format!(
        "{}扫码登录超时（8 分钟），请重新执行扫码命令。",
        kind.label()
    )
    .into())
}

// ---------------------------------------------------------------------------
// 启停、启用/停用、删除
// ---------------------------------------------------------------------------

fn print_channel_state(info: &ChannelStatusInfo, action_label: &str) {
    println!(
        "已{action_label}渠道 {}，当前状态：{}",
        info.config.id, info.state
    );
    if !info.platform_permissions.is_empty() {
        println!(
            "平台权限：{}",
            permission_summary(&info.platform_permissions)
        );
        for perm in &info.platform_permissions {
            if perm.status == ChannelPermissionStatus::Unavailable {
                println!(
                    "  不可用：{}{}",
                    perm.label,
                    perm.detail
                        .as_deref()
                        .map(|detail| format!("（{detail}）"))
                        .unwrap_or_default()
                );
            }
        }
    }
    if let Some(error) = info.last_error.as_deref().filter(|s| !s.is_empty()) {
        println!("最近错误：{error}");
    }
}

fn set_channel_running(
    store: &ChannelStore,
    client: Option<&DaemonClient>,
    id: &str,
    enabled: bool,
    action: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(client) = client {
        let existing = client
            .channels_list()
            .ok()
            .and_then(|items| {
                items
                    .into_iter()
                    .find(|item| item.config.id == id)
                    .map(|item| item.config)
            })
            .or(store.get(id)?);
        if (action == "start" || action == "stop")
            && let Some(mut cfg) = existing
            && cfg.enabled != enabled
        {
            cfg.enabled = enabled;
            client.channel_update(id, &cfg)?;
        }
        let info = client.channel_action(id, action)?;
        print_channel_state(&info, action);
        return Ok(());
    }

    let Some(mut cfg) = store.get(id)? else {
        return Err(format!("本地未找到渠道 {id}，无法离线修改 enabled 状态。").into());
    };
    cfg.enabled = enabled;
    store.save(&cfg)?;
    println!(
        "daemon 未运行，已离线更新本地渠道 {id} 的 enabled={enabled}（下次启动 daemon 时生效）。"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 配对审批
// ---------------------------------------------------------------------------

fn pairing_dispatch(
    store: &ChannelStore,
    client: Option<&DaemonClient>,
    command: &PairingCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        PairingCommands::List { channel } => {
            let snapshot = match client {
                Some(client) => client.channels_pairing_list(channel.as_deref())?,
                None => {
                    let pairing = PairingStore::load(store.root());
                    pairing.snapshot(channel.as_deref(), now_ms())?
                }
            };
            print_pairing_snapshot(&snapshot, now_ms(), client.is_some());
            Ok(())
        }
        PairingCommands::Approve {
            channel_id,
            code_or_user,
        } => {
            if let Some(client) = client {
                let value = client.channels_pairing_approve(channel_id, code_or_user)?;
                println!("已通过 daemon 提交配对批准（渠道 {channel_id}）：{value}");
            } else {
                let pairing = PairingStore::load(store.root());
                let approved_id = approve_local(&pairing, channel_id, code_or_user, now_ms())?;
                println!("已批准渠道 {channel_id} 下的用户 {approved_id}（本地配对文件已更新）。");
            }
            Ok(())
        }
        PairingCommands::Revoke {
            channel_id,
            user_id,
        } => {
            if let Some(client) = client {
                client.channels_pairing_revoke(channel_id, user_id)?;
                println!("已通过 daemon 撤销渠道 {channel_id} 下用户 {user_id} 的授权。");
            } else {
                let pairing = PairingStore::load(store.root());
                pairing.revoke(channel_id, user_id)?;
                println!("已在本地撤销渠道 {channel_id} 下用户 {user_id} 的授权。");
            }
            Ok(())
        }
    }
}

fn is_pairing_code(text: &str) -> bool {
    text.len() == 8 && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// daemon 离线时的本地配对审批：优先按 8 位配对码匹配，再按用户 ID 兜底。
fn approve_local(
    store: &PairingStore,
    channel_id: &str,
    code_or_user: &str,
    now_ms: i64,
) -> Result<String, String> {
    let input = code_or_user.trim();
    if is_pairing_code(input) {
        match store
            .approve_with_code(channel_id, input, now_ms)
            .map_err(|e| format!("读取配对记录失败：{e}"))?
        {
            PairingApproveOutcome::Approved { user_id } => return Ok(user_id),
            PairingApproveOutcome::Locked { remaining_secs } => {
                return Err(format!(
                    "配对尝试过于频繁，已被临时锁定，请在 {remaining_secs} 秒后重试（或直接传入用户 ID）。"
                ));
            }
            PairingApproveOutcome::InvalidOrExpired => {}
        }
    }
    store
        .approve_user(channel_id, input, now_ms)
        .map_err(|e| format!("批准用户失败：{e}"))?
        .ok_or_else(|| format!("未找到渠道 {channel_id} 下可批准的用户或有效配对码：{input}"))
}

fn print_pairing_snapshot(snapshot: &PairingSnapshot, now: i64, daemon_online: bool) {
    let source = if daemon_online {
        "daemon 在线"
    } else {
        "本地离线配置"
    };
    println!("待批准配对（{source}，{} 条）：", snapshot.pending.len());
    if snapshot.pending.is_empty() {
        println!("  （暂无待批准请求）");
    } else {
        println!(
            "  {:<18} {:<13} {:<24} {:<16} 剩余有效",
            "渠道", "平台", "用户 ID", "昵称"
        );
        for item in &snapshot.pending {
            print_pending_row(item, now);
        }
    }

    println!("\n已批准用户（{} 个）：", snapshot.approved.len());
    if snapshot.approved.is_empty() {
        println!("  （暂无已批准用户）");
    } else {
        for user in &snapshot.approved {
            print_approved_row(user);
        }
    }
}

fn print_pending_row(item: &PendingPairingView, now: i64) {
    let remaining_ms = (item.expires_at_ms - now).max(0);
    let remaining = if remaining_ms < 60_000 {
        format!("{}秒", remaining_ms / 1000)
    } else {
        format!("{}分钟", (remaining_ms + 59_999) / 60_000)
    };
    println!(
        "  {:<18} {:<13} {:<24} {:<16} {}",
        item.channel_id,
        item.platform,
        item.user_id,
        item.user_name.as_deref().unwrap_or("-"),
        remaining
    );
}

fn print_approved_row(user: &ApprovedUser) {
    let time = chrono::DateTime::from_timestamp_millis(user.approved_at_ms)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| user.approved_at_ms.to_string());
    println!(
        "  {:<18} {:<13} {:<24} {:<16} {}",
        user.channel_id,
        user.platform,
        user.user_id,
        user.user_name.as_deref().unwrap_or("-"),
        time
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snowluma_add_config_validates_modes_and_token() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(tmp.path().join("channels"));
        let build_from = |extra: &[&str]| {
            let mut argv = vec![
                "blora".to_owned(),
                "channels".to_owned(),
                "add".to_owned(),
                "snowluma".to_owned(),
            ];
            argv.extend(extra.iter().map(|s| (*s).to_owned()));
            let cli = <crate::cli_schema::Cli as clap::Parser>::try_parse_from(argv).unwrap();
            match cli.command {
                Some(crate::cli_schema::Commands::Channels {
                    command: ChannelsCommands::Add(args),
                }) => build_add_config(&store, &args),
                _ => panic!("expected channels add"),
            }
        };
        assert!(build_from(&[]).is_err());
        let cfg = build_from(&["--token", "tok1234567890abcdef"]).unwrap();
        assert_eq!(cfg.platform, "snowluma");
        assert_eq!(cfg.snowluma_mode(), "websocket");
        assert_eq!(cfg.snowluma_ws_url(), "ws://127.0.0.1:3001/");
        let reverse = build_from(&[
            "--token",
            "tok1234567890abcdef",
            "--connection-mode",
            "http-webhook",
            "--base-url",
            "http://127.0.0.1:3000",
        ])
        .unwrap();
        assert_eq!(reverse.snowluma_mode(), "http-webhook");
        assert_eq!(reverse.snowluma_http_base(), "http://127.0.0.1:3000");
    }

    #[test]
    fn qq_add_config_validates_secret_and_sandbox() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(tmp.path().join("channels"));
        let build_from = |extra: &[&str]| {
            let mut argv = vec![
                "blora".to_owned(),
                "channels".to_owned(),
                "add".to_owned(),
                "qq".to_owned(),
            ];
            argv.extend(extra.iter().map(|s| (*s).to_owned()));
            let cli = <crate::cli_schema::Cli as clap::Parser>::try_parse_from(argv).unwrap();
            match cli.command {
                Some(crate::cli_schema::Commands::Channels {
                    command: ChannelsCommands::Add(args),
                }) => build_add_config(&store, &args),
                _ => panic!("expected channels add"),
            }
        };

        let err = build_from(&[]).unwrap_err().to_string();
        assert!(err.contains("AppID") && err.contains("blora channels add qq"));

        let cfg = build_from(&[
            "--app-id",
            "10200009",
            "--app-secret",
            "qq-sec-123",
            "--group-policy",
            "mention",
        ])
        .unwrap();
        assert_eq!(cfg.platform, "qq");
        assert_eq!(cfg.group_policy, "mention");
        assert_eq!(cfg.domain, "qq");
        assert_eq!(cfg.qq_api_base(), "https://api.bot.qq.com");

        let sandbox_cfg = build_from(&[
            "--app-id",
            "10200009",
            "--app-secret",
            "qq-sec-123",
            "--domain",
            "sandbox",
        ])
        .unwrap();
        assert!(sandbox_cfg.qq_is_sandbox());
        assert_eq!(
            sandbox_cfg.qq_api_base(),
            "https://sandbox.api.sgroup.qq.com"
        );

        assert!(
            build_from(&[
                "--app-id",
                "10200009",
                "--app-secret",
                "qq-sec-123",
                "--domain",
                "lark",
            ])
            .is_err()
        );
    }

    use blora_types::channels::PairingIssue;

    #[test]
    fn channels_qr_halfblock_renders_symmetric_lines_with_blocks() {
        let url = "https://ilinkai.weixin.qq.com/example?token=abcdefghijklmnop";
        let rows = render_qr_halfblock(url).expect("render qr");
        assert!(rows.len() >= 10);
        let expected_width = rows[0].chars().count();
        assert_eq!(rows.len(), expected_width.div_ceil(2));
        for row in &rows {
            assert_eq!(row.chars().count(), expected_width);
            assert!(row.starts_with("  ") && row.ends_with("  "));
        }
        let all = rows.concat();
        assert!(all.chars().any(|c| matches!(c, '█' | '▀' | '▄')));
        assert!(render_qr_halfblock("").is_err());
    }

    #[test]
    fn channels_offline_store_and_add_config_work() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("channels");
        let store = ChannelStore::new(&root);

        let args = AddChannelArgs {
            platform: PLATFORM_WECOM.to_owned(),
            id: None,
            name: Some("客服机器人".to_owned()),
            workspace: None,
            dm_policy: None,
            group_policy: None,
            allowed_user: vec!["u1,u2".to_owned(), " u3 ".to_owned()],
            allow_all_users: false,
            app_id: None,
            app_secret: None,
            domain: None,
            qr: false,
            bot_id: Some("bot-123".to_owned()),
            secret: Some("top-secret-value".to_owned()),
            server_url: None,
            password: None,
            webhook_base_url: None,
            webhook_listen: None,
            token: None,
            base_url: None,
            websocket_url: None,
            connection_mode: None,
            deploy: false,
            flavor: None,
            yes_consent: false,
            local_package: None,
        };
        let cfg = build_add_config(&store, &args).expect("build wecom config");
        assert_eq!(cfg.id, "wecom");
        assert_eq!(cfg.allowed_users, vec!["u1", "u2", "u3"]);
        assert_eq!(cfg.dm_policy, "pairing");
        store.save(&cfg).unwrap();

        let loaded = store.get("wecom").unwrap().unwrap();
        assert_eq!(loaded.bot_id.as_deref(), Some("bot-123"));
        let (_, previews) = loaded.redacted();
        let summary = credential_summary(&previews);
        assert!(summary.contains("secr…alue") || summary.contains("…"));
        assert!(!summary.contains("top-secret-value"));

        // 未传 --id 时自动生成不冲突的新 id。
        let cfg2 = build_add_config(&store, &args).expect("second config");
        assert_ne!(cfg2.id, cfg.id);

        // 缺少必填凭证时给出中文错误而不保存。
        let mut missing = args;
        missing.secret = None;
        let err = build_add_config(&store, &missing).unwrap_err().to_string();
        assert!(err.contains("secret") && err.contains("blora channels add wecom"));

        store.delete("wecom").unwrap();
        assert!(store.get("wecom").unwrap().is_none());
    }

    #[test]
    fn channels_permission_summary_and_details_render_statuses() {
        let mut cfg = ChannelConfig::new("qq", "qq-perm");
        cfg.enabled = true;
        let status = ChannelStatusInfo {
            config: cfg,
            previews: ChannelSecretPreviews::default(),
            state: "online".to_owned(),
            last_error: None,
            connected_at: None,
            platform_permissions: vec![
                ChannelPermissionInfo::new(
                    "qq.group_base",
                    "基础事件",
                    ChannelPermissionStatus::Available,
                )
                .with_code("1<<25")
                .with_detail("已连接"),
                ChannelPermissionInfo::new(
                    "qq.interaction_events",
                    "互动事件",
                    ChannelPermissionStatus::Unavailable,
                )
                .with_code("1<<26")
                .with_detail("未开通"),
            ],
            group_permissions: Default::default(),
        };
        let rows = rows_from_daemon(vec![status]);
        assert_eq!(rows[0].permissions, "1 可用/1 不可用");
        let details = render_permission_details(&rows);
        assert!(details.contains("平台权限（qq-perm）"));
        assert!(details.contains("互动事件"));
        assert!(details.contains("1<<26"));
        assert!(details.contains("未开通"));
        let local = rows_from_local(vec![ChannelConfig::new("qq", "qq-local")]);
        assert_eq!(local[0].permissions, "-");
    }

    #[test]
    fn channels_offline_pairing_approve_and_revoke() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("channels");
        std::fs::create_dir_all(&root).unwrap();
        let cfg = ChannelConfig::new(PLATFORM_FEISHU, "fs1");
        let now = now_ms();

        let pairing = PairingStore::load(&root);
        let code = match pairing
            .issue_or_existing(&cfg, "ou_alice", Some("Alice".to_owned()), now)
            .unwrap()
        {
            PairingIssue::Issued { code, .. } => code,
            other => panic!("expected issued code, got {other:?}"),
        };
        let snapshot = pairing.snapshot(Some("fs1"), now).unwrap();
        assert_eq!(snapshot.pending.len(), 1);
        assert_eq!(snapshot.pending[0].user_id, "ou_alice");

        // 大小写不敏感的 8 位配对码。
        let approved = approve_local(&pairing, "fs1", &code.to_ascii_lowercase(), now).unwrap();
        assert_eq!(approved, "ou_alice");
        assert!(pairing.is_approved("fs1", "ou_alice"));

        // 直接按用户 ID 批准。
        pairing
            .issue_or_existing(&cfg, "ou_bob", None, now + 20_000)
            .unwrap();
        let approved_bob = approve_local(&pairing, "fs1", "ou_bob", now + 21_000).unwrap();
        assert_eq!(approved_bob, "ou_bob");
        assert!(pairing.is_approved("fs1", "ou_bob"));

        // 重新加载 PairingStore 验证持久化，再撤销。
        let reloaded = PairingStore::load(&root);
        let snap = reloaded.snapshot(Some("fs1"), now + 22_000).unwrap();
        assert_eq!(snap.approved.len(), 2);
        assert!(snap.pending.is_empty());

        reloaded.revoke("fs1", "ou_alice").unwrap();
        assert!(!reloaded.is_approved("fs1", "ou_alice"));
        assert!(reloaded.is_approved("fs1", "ou_bob"));

        // 过滤条件不匹配的渠道快照为空。
        assert!(
            reloaded
                .snapshot(Some("other"), now)
                .unwrap()
                .pending
                .is_empty()
        );
    }
}

fn groups_dispatch(
    store: &ChannelStore,
    client: Option<&DaemonClient>,
    command: &GroupCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    match command {
        GroupCommands::List { channel } => {
            let (pending, approved, online) = if let Some(client) = client {
                let snap = client.channels_groups_list(channel.as_deref())?;
                (snap.pending, snap.approved, true)
            } else {
                let gs = GroupStore::load(store.root());
                let snap = gs.snapshot(channel.as_deref());
                (snap.pending, snap.approved, false)
            };
            println!(
                "群聊授权记录（{}，{} 条待批准 / {} 个已批准群）：",
                if online {
                    "daemon 在线"
                } else {
                    "本地离线文件"
                },
                pending.len(),
                approved.len()
            );
            if pending.is_empty() {
                println!("待批准群：无");
            } else {
                println!("待批准群：");
                for g in &pending {
                    print_group_line(g);
                }
            }
            if approved.is_empty() {
                println!("已授权群：无");
            } else {
                println!("已授权群：");
                for g in &approved {
                    print_group_line(g);
                }
            }
            println!(
                "提示：私聊已授权用户在群里 @ 机器人即可自动提交群授权申请；群 ID 为平台的群标识（QQ 为 group_openid，非 QQ 群号）。"
            );
        }
        GroupCommands::Approve {
            channel_id,
            group_id,
            scope,
        } => {
            if let Some(client) = client {
                let v = client.channels_group_approve(channel_id, group_id, scope.as_deref())?;
                println!(
                    "已通过 daemon 批准群 {}（渠道 {}），当前范围：{}",
                    v.group_id,
                    v.channel_id,
                    v.mode_label()
                );
            } else {
                let gs = GroupStore::load(store.root());
                let platform = store
                    .get(channel_id)
                    .ok()
                    .flatten()
                    .map(|c| c.platform)
                    .unwrap_or_else(|| "unknown".to_owned());
                let v = gs.approve_group(
                    channel_id,
                    &platform,
                    group_id,
                    scope.as_deref(),
                    None,
                    now_ms,
                )?;
                println!(
                    "已在本地批准群 {}（渠道 {}），当前范围：{}（重启/热应用后生效）。",
                    v.group_id,
                    v.channel_id,
                    v.mode_label()
                );
            }
        }
        GroupCommands::Scope {
            channel_id,
            group_id,
            scope,
        } => {
            if let Some(client) = client {
                let v = client.channels_group_scope(channel_id, group_id, scope)?;
                println!(
                    "已通过 daemon 将群 {} 成员范围切换为：{}",
                    v.group_id,
                    v.mode_label()
                );
            } else {
                let gs = GroupStore::load(store.root());
                match gs.set_member_scope(channel_id, group_id, scope)? {
                    Some(v) => println!(
                        "已在本地将群 {} 成员范围切换为：{}",
                        v.group_id,
                        v.mode_label()
                    ),
                    None => {
                        return Err(
                            format!("群 {group_id} 尚未批准，请先执行 groups approve").into()
                        );
                    }
                }
            }
        }
        GroupCommands::Revoke {
            channel_id,
            group_id,
        } => {
            if let Some(client) = client {
                client.channels_group_revoke(channel_id, group_id)?;
                println!(
                    "已通过 daemon 撤销群 {} 的授权（渠道 {}）。",
                    group_id, channel_id
                );
            } else {
                let gs = GroupStore::load(store.root());
                gs.revoke_group(channel_id, group_id)?;
                println!(
                    "已在本地移除群 {} 的授权记录（渠道 {}）。",
                    group_id, channel_id
                );
            }
        }
        GroupCommands::Mode {
            channel_id,
            group_id,
            mode,
        } => {
            let patch = GroupSettingsPatch {
                group_mode: Some(mode.clone()),
                ..GroupSettingsPatch::default()
            };
            let view = if let Some(client) = client {
                client.channels_group_settings(channel_id, group_id, &patch)?
            } else {
                let gs = GroupStore::load(store.root());
                gs.update_group_settings(channel_id, group_id, patch)?
                    .ok_or_else(|| format!("群 {group_id} 尚未批准，请先执行 groups approve"))?
            };
            println!(
                "群 {}（渠道 {}）已切换为 {}（{}）。",
                view.group_id,
                view.channel_id,
                view.group_mode_label(),
                view.group_mode
            );
        }
        GroupCommands::Settings {
            channel_id,
            group_id,
            mode,
            min_interval_secs,
            max_per_hour,
            quiet_hours,
            wake_keywords,
            clear_keywords,
            wake_aliases,
            clear_aliases,
            allow_at_all,
            sample_probability,
            classifier_provider,
            classifier_model,
            patrol_interval_secs,
        } => {
            let mut patch = GroupSettingsPatch {
                group_mode: mode.clone(),
                proactive_min_interval_secs: *min_interval_secs,
                proactive_max_per_hour: *max_per_hour,
                quiet_hours: quiet_hours.clone(),
                allow_at_all: *allow_at_all,
                wake_sample_probability: *sample_probability,
                wake_classifier_provider: classifier_provider.clone(),
                wake_classifier_model: classifier_model.clone(),
                patrol_interval_secs: *patrol_interval_secs,
                ..GroupSettingsPatch::default()
            };
            if !wake_keywords.is_empty() {
                patch.wake_keywords = Some(wake_keywords.clone());
            } else if *clear_keywords {
                patch.wake_keywords = Some(Vec::new());
            }
            if !wake_aliases.is_empty() {
                patch.wake_aliases = Some(wake_aliases.clone());
            } else if *clear_aliases {
                patch.wake_aliases = Some(Vec::new());
            }
            let view = if let Some(client) = client {
                client.channels_group_settings(channel_id, group_id, &patch)?
            } else {
                let gs = GroupStore::load(store.root());
                gs.update_group_settings(channel_id, group_id, patch)?
                    .ok_or_else(|| format!("群 {group_id} 尚未批准，请先执行 groups approve"))?
            };
            println!(
                "已更新群 {}（渠道 {}）配置：\n  模式：{}（{}）\n  主动发言：最小间隔 {} 秒，每小时最多 {} 条\n  免打扰：{}\n  唤醒关键词：{}\n  唤醒别名：{}\n  @全体成员：{}\n  随机抽样概率：{}\n  判定模型覆盖：provider={} model={}\n  定时巡场：{}",
                view.group_id,
                view.channel_id,
                view.group_mode_label(),
                view.group_mode,
                view.proactive_min_interval_secs,
                view.proactive_max_per_hour,
                view.quiet_hours.as_deref().unwrap_or("（关闭）"),
                if view.wake_keywords.is_empty() {
                    "（无）".to_owned()
                } else {
                    view.wake_keywords.join(", ")
                },
                if view.wake_aliases.is_empty() {
                    "（无）".to_owned()
                } else {
                    view.wake_aliases.join(", ")
                },
                if view.allow_at_all {
                    "允许"
                } else {
                    "禁止"
                },
                view.wake_sample_probability,
                view.wake_classifier_provider
                    .as_deref()
                    .unwrap_or("（继承渠道默认）"),
                view.wake_classifier_model
                    .as_deref()
                    .unwrap_or("（继承渠道默认）"),
                if view.patrol_interval_secs == 0 {
                    "关闭".to_owned()
                } else {
                    format!("每 {} 秒", view.patrol_interval_secs)
                }
            );
        }
        GroupCommands::Timeline {
            channel_id,
            group_id,
            limit,
            before_seq,
            clear,
        } => {
            let db_path = store
                .root()
                .parent()
                .map(|p| p.join("state.sqlite"))
                .unwrap_or_else(|| store.root().join("state.sqlite"));
            if *clear {
                if let Some(client) = client {
                    let _ = client.channels_group_clear_timeline(channel_id, group_id)?;
                    println!("已通过 daemon 清空群 {group_id}（渠道 {channel_id}）时间线。");
                } else {
                    let db = SqliteStore::open(&db_path)?;
                    let n = db.clear_group_timeline(channel_id, group_id)?;
                    println!("已清空群 {group_id}（渠道 {channel_id}）时间线，共删除 {n} 条消息。");
                }
                return Ok(());
            }
            let messages: Vec<GroupMessageRecord> = if let Some(client) = client {
                client.channels_group_timeline(channel_id, group_id, *limit, *before_seq)?
            } else {
                let db = SqliteStore::open(&db_path)?;
                if let Some(before) = before_seq {
                    db.list_group_messages_before(channel_id, group_id, *before, *limit)?
                } else {
                    db.list_group_messages(channel_id, group_id, *limit)?
                }
            };
            if messages.is_empty() {
                println!("群 {group_id}（渠道 {channel_id}）暂无持久化时间线消息。");
            } else {
                println!(
                    "群 {group_id}（渠道 {channel_id}）时间线（{} 条）：",
                    messages.len()
                );
                for m in &messages {
                    let name = m
                        .sender_name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&m.sender_id);
                    let consumed = if m.consumed_at.is_some() {
                        "已消费"
                    } else {
                        "未读"
                    };
                    println!(
                        "  #{} [{}] {} ({}): {} [{}]",
                        m.seq,
                        m.timestamp
                            .with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M:%S"),
                        name,
                        m.sender_id,
                        m.content.replace('\n', " "),
                        consumed
                    );
                }
            }
        }
        GroupCommands::Logs {
            channel,
            group,
            limit,
        } => {
            let db_path = store
                .root()
                .parent()
                .map(|p| p.join("state.sqlite"))
                .unwrap_or_else(|| store.root().join("state.sqlite"));
            let logs = if let Some(client) = client {
                client.channels_group_wake_logs(channel.as_deref(), group.as_deref(), *limit)?
            } else {
                let db = SqliteStore::open(&db_path)?;
                db.list_group_wake_logs(channel.as_deref(), group.as_deref(), *limit)?
            };
            if logs.is_empty() {
                println!("暂无群聊唤醒日志。");
            } else {
                for log in &logs {
                    println!(
                        "  [{}] 群 {}（渠道 {}） trigger={} decision={} reason={}{}",
                        log.timestamp
                            .with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M:%S"),
                        log.group_id,
                        log.channel_id,
                        log.trigger,
                        log.decision,
                        log.reason,
                        log.run_id
                            .as_deref()
                            .map(|rid| format!(" run_id={rid}"))
                            .unwrap_or_default()
                    );
                }
            }
        }
    }
    let _ = (GROUP_SCOPE_ALL, GROUP_SCOPE_AUTHORIZED);
    Ok(())
}

fn print_group_line(g: &GroupAuthView) {
    println!(
        "  - [{}] 群 {}（渠道 {}） 群模式：{} 成员范围：{} 申请人：{}{}",
        g.mode_label(),
        g.group_id,
        g.channel_id,
        g.group_mode_label(),
        if g.status == "approved" {
            "已授权"
        } else {
            &g.member_scope
        },
        g.requester_name.as_deref().unwrap_or("-"),
        format!("（ID {}）", g.requester_id)
    );
}

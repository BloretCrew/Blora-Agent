// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::PathBuf;

use blora_runtime::PermissionMode;
use clap::{Args, Parser, Subcommand};

use crate::startup::parse_permission;
use crate::{
    agent_commands::AgentCommands, daemon_commands::DaemonCommands, github::GithubCommands,
    memory_commands::MemoryCommands, plugin_commands::PluginCommands,
    session_commands::SessionCommands, task_commands::TaskCommands, user_commands::UserCommands,
};

#[derive(Parser)]
#[command(
    name = "blora",
    version,
    about = "Blora Agent. Run `blora` for the TUI, `blora -p` for a headless one-shot, `blora --web` for the browser UI.",
    after_help = crate::LICENSE_NOTICE,
    subcommand_precedence_over_arg = true
)]
pub(crate) struct Cli {
    /// Override Blora home directory (default: $BLORA_HOME or ~/.blora).
    /// A non-default home does not auto-connect the shared connector unless
    /// BLORA_CONNECTOR_CONFIG is set explicitly.
    #[arg(long, global = true, env = "BLORA_HOME")]
    pub(crate) home: Option<PathBuf>,
    /// Workspace for TUI or Web (default: current directory).
    #[arg(long, global = true)]
    pub(crate) workspace: Option<PathBuf>,
    /// Open the local Web UI instead of the TUI.
    #[arg(long)]
    pub(crate) web: bool,
    /// Bind address used with `--web` (default: 127.0.0.1:8787). If it is taken, `--web`
    /// asks whether to release the port, use a random port (the default), or open the
    /// existing service.
    #[arg(long, default_value = "127.0.0.1:8787")]
    pub(crate) bind: String,
    /// Headless one-shot. Creates a session, runs the prompt, prints the result, and exits.
    #[arg(short = 'p', long = "print", num_args = 0..=1, default_missing_value = "")]
    pub(crate) print: Option<String>,
    /// Output for `--print`: `text`, `json`, or `stream-json`.
    #[arg(long, default_value = "text", value_parser = ["text", "json", "stream-json"])]
    pub(crate) output_format: String,
    /// Turn budget for `--print` (default 40).
    #[arg(long)]
    pub(crate) max_turns: Option<u32>,
    /// Existing session for `--print` (`ses_…`). Omit to create one.
    #[arg(long)]
    pub(crate) session: Option<String>,
    /// Permission mode for `--print`: auto (default), acceptEdits, default, plan, or bypassPermissions. Overrides --yes.
    #[arg(long, value_parser = parse_permission)]
    pub(crate) permission: Option<PermissionMode>,
    /// Explicitly request full-auto permissions (`--permission bypassPermissions`) for `--print`.
    #[arg(long)]
    pub(crate) yes: bool,
    /// Model override for `--print`.
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Provider for `--print`: openai, responses, anthropic, or a saved provider.
    #[arg(long)]
    pub(crate) provider: Option<String>,
    /// Enable the completion review for this run.
    #[arg(long, global = true, conflicts_with = "no_recap")]
    pub(crate) recap: bool,
    /// Disable the completion review for this run.
    #[arg(long = "no-recap", global = true, conflicts_with = "recap")]
    pub(crate) no_recap: bool,
    #[command(subcommand)]
    pub(crate) command: Option<Commands>,
}

impl Cli {
    /// Per-run completion-review override from `--recap` / `--no-recap`.
    pub(crate) fn recap_option(&self) -> Option<bool> {
        if self.recap {
            Some(true)
        } else if self.no_recap {
            Some(false)
        } else {
            None
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum Commands {
    /// Inspect or edit deterministic permission rules in the user config.
    Permissions {
        #[command(subcommand)]
        command: PermissionCommands,
    },
    /// Print license information.
    License,
    /// Session commands.
    Session {
        #[command(subcommand)]
        command: SessionCommands,
    },
    /// Run an agent turn against a session.
    Run {
        /// Session identifier (`ses_…`).
        #[arg(long)]
        session: String,
        /// User prompt.
        prompt: String,
        /// Explicitly request full-auto permissions (same as `--permission bypassPermissions`).
        #[arg(long)]
        yes: bool,
        /// Permission mode: auto (default), acceptEdits, default, plan, or bypassPermissions. Overrides --yes.
        #[arg(long, value_parser = parse_permission)]
        permission: Option<PermissionMode>,
        /// Model name override.
        #[arg(long)]
        model: Option<String>,
        /// Provider: openai, responses, anthropic, or a saved provider.
        #[arg(long)]
        provider: Option<String>,
        /// Run tools in a detached git worktree.
        #[arg(long)]
        worktree: bool,
    },
    /// Manage the packaged desktop installation and its current-user service.
    Desktop {
        #[command(subcommand)]
        command: DesktopCommands,
    },
    /// Run the local daemon in the foreground or detach on Unix.
    Daemon {
        #[command(subcommand)]
        command: DaemonCommands,
    },
    /// Agent Client Protocol over stdin/stdout.
    Acp,
    /// Agent SDK JSON-RPC protocol over stdin/stdout.
    Sdk {
        /// Use newline-delimited JSON-RPC on stdin/stdout.
        #[arg(long, default_value_t = true)]
        stdio: bool,
        /// Enable deterministic scripted providers for offline tests only.
        #[arg(long)]
        allow_test_provider: bool,
    },
    /// Open the local Web UI.
    Web {
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Alias for the default TUI entry. Prefer `blora`.
    #[command(hide = true)]
    Tui {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Explicit backend override. By default, connect to or start the local daemon.
        #[arg(long, value_parser = ["local", "daemon"])]
        backend: Option<String>,
    },
    /// Alias for `blora web`.
    #[command(hide = true)]
    Serve {
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Durable background tasks.
    Task {
        #[command(subcommand)]
        command: TaskCommands,
    },
    /// Subagent control.
    Agent {
        #[command(subcommand)]
        command: AgentCommands,
    },
    /// Copy the SQLite state file (and WAL) to a backup path.
    Backup { path: Option<PathBuf> },
    /// Restore state from a backup SQLite file.
    Restore { path: PathBuf },
    /// Show recorded token usage.
    Usage {
        #[arg(long)]
        session: Option<String>,
    },
    /// Multi-user gateway (token auth required for /api).
    Gateway {
        /// Bind address (defaults to loopback with --sdk-only).
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Serve only SDK v1, behind a trusted HTTPS proxy, with a dedicated home and workspace.
        #[arg(long)]
        sdk_only: bool,
    },
    /// Gateway users.
    User {
        #[command(subcommand)]
        command: UserCommands,
    },
    /// Plugin marketplace.
    Plugin {
        #[command(subcommand)]
        command: PluginCommands,
    },
    /// Distill long-term memories from a session.
    Memory {
        #[command(subcommand)]
        command: MemoryCommands,
    },
    /// Run Blora from a GitHub issue or pull request.
    Github {
        #[command(subcommand)]
        command: GithubCommands,
    },
    /// Connect CrewRouter: one login enables model calls and remote access.
    Connect {
        #[command(subcommand)]
        command: ConnectCommands,
    },
    /// 管理 IM 渠道（微信、飞书、企业微信、iMessage、QQ、SnowLuma）与配对审批。
    Channels {
        #[command(subcommand)]
        command: ChannelsCommands,
    },
    /// SnowLuma 部署、进程托管与升级回滚（QQ OneBot v11）。
    Snowluma {
        #[command(subcommand)]
        command: SnowlumaCommands,
    },
    /// 检查、下载、安装或回滚 Blora Agent 自身版本。
    Update {
        #[command(subcommand)]
        command: Option<UpdateCommands>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum UpdateCommands {
    /// 显示当前版本、自动更新配置与可用/已暂存版本状态。
    Status {
        #[arg(long)]
        json: bool,
    },
    /// 立即检查 GitHub Releases 是否有新版本。
    Check {
        #[arg(long)]
        channel: Option<String>,
    },
    /// 下载最新（或指定）版本并立即切换、重启 daemon。
    Now {
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        yes: bool,
    },
    /// 回滚到上一个已安装版本。
    Rollback {
        #[arg(long)]
        yes: bool,
    },
    /// 查看或修改自动更新配置。
    Config {
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        interval_hours: Option<u64>,
        #[arg(long)]
        clear_dismissed: bool,
    },
    /// 内部：供后台更新流程以独立进程执行切换（不对外暴露）。
    #[command(name = "__helper", hide = true)]
    Helper {
        #[arg(long)]
        action: String,
        #[arg(long)]
        target: String,
        #[arg(long)]
        exe_path: PathBuf,
        #[arg(long)]
        lifecycle_root: Option<PathBuf>,
        #[arg(long)]
        restart_daemon: bool,
        #[arg(long)]
        no_restart_daemon: bool,
        #[arg(long)]
        pointer_switch: bool,
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum SnowlumaCommands {
    /// 下载、校验、安装、配置并启动 SnowLuma 与 Blora 渠道。
    Deploy {
        /// 连接模式：websocket / websocket-reverse / http-sse / http-webhook。
        #[arg(long)]
        mode: Option<String>,
        /// 指定版本（如 2.4.2 或 v2.4.2；默认最新正式版）。
        #[arg(long)]
        version: Option<String>,
        /// 发行包类型：full 或 lite。
        #[arg(long, value_parser = ["full", "lite"])]
        flavor: Option<String>,
        /// 部署方式：native（原生发行包）或 docker。
        #[arg(long, value_parser = ["native", "docker"])]
        method: Option<String>,
        /// 渠道 ID（默认 snowluma-main）。
        #[arg(long)]
        channel_id: Option<String>,
        /// accessToken（留空自动生成）。
        #[arg(long)]
        token: Option<String>,
        /// WebUI 端口（默认 5099，冲突时自动选择空闲端口）。
        #[arg(long)]
        webui_port: Option<u16>,
        /// OneBot HTTP 端口（默认 3000）。
        #[arg(long)]
        http_port: Option<u16>,
        /// OneBot WebSocket 端口（默认 3001）。
        #[arg(long)]
        ws_port: Option<u16>,
        /// 自定义回调基础地址（反向 WS / HTTP 上报使用）。
        #[arg(long)]
        webhook_base_url: Option<String>,
        /// 离线本地压缩包路径（.tar.gz 或 .zip）。
        #[arg(long)]
        local_package: Option<String>,
        /// GitHub 镜像/代理前缀。
        #[arg(long)]
        mirror: Option<String>,
        /// GitHub 仓库（owner/name，默认 TomyJan/SnowLuma）。
        #[arg(long)]
        github_repo: Option<String>,
        /// 确认同意 SnowLuma 的 EULA 与隐私政策（非交互必需）。
        #[arg(long = "yes-consent")]
        yes_consent: bool,
        /// 轮询等待部署完成的秒数（默认 180，0 表示仅提交任务）。
        #[arg(long, default_value_t = 180)]
        wait: u64,
    },
    /// 查看 SnowLuma 部署与运行状态。
    Status,
    /// 启动 SnowLuma 进程。
    Start,
    /// 停止 SnowLuma 进程。
    Stop,
    /// 重启 SnowLuma 进程。
    Restart,
    /// 升级到最新或指定版本。
    Upgrade {
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        mirror: Option<String>,
        /// GitHub 仓库（默认沿用已保存仓库或 TomyJan/SnowLuma）。
        #[arg(long)]
        github_repo: Option<String>,
        #[arg(long, default_value_t = 180)]
        wait: u64,
    },
    /// 回滚到上一版本。
    Rollback,
    /// 查看最近日志。
    Logs {
        #[arg(long, default_value_t = 100)]
        tail: usize,
    },
    /// 卸载 SnowLuma。
    Uninstall {
        /// 同时删除 data 数据目录（默认保留）。
        #[arg(long)]
        purge_data: bool,
        /// 同时删除关联 Blora 渠道。
        #[arg(long)]
        remove_channel: bool,
        /// 删除已安装运行时版本目录。
        #[arg(long)]
        delete_runtime: bool,
        /// 确认卸载。
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum DesktopCommands {
    /// Check the service the desktop client would connect to.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Prevent new work while a packaged update is being activated.
    Maintenance {
        #[arg(long)]
        off: bool,
    },
    /// Install a verified desktop release for the current user.
    Install {
        /// Directory containing blora-release.json and the platform binaries.
        source: PathBuf,
        /// Override the immutable install root.
        #[arg(long)]
        install_root: Option<PathBuf>,
        /// Override the directory that receives the `blora` launcher.
        #[arg(long)]
        bin_dir: Option<PathBuf>,
    },
    /// Stage and activate a newer desktop release, rolling back on failure.
    Update {
        /// Directory containing blora-release.json and the platform binaries.
        source: PathBuf,
        /// Override the immutable install root.
        #[arg(long)]
        install_root: Option<PathBuf>,
        /// Override the directory that receives the `blora` launcher.
        #[arg(long)]
        bin_dir: Option<PathBuf>,
    },
    /// Switch back to the release that preceded the active installation.
    Rollback {
        /// Override the immutable install root.
        #[arg(long)]
        install_root: Option<PathBuf>,
        /// Override the directory that receives the `blora` launcher.
        #[arg(long)]
        bin_dir: Option<PathBuf>,
    },
    /// Remove the desktop installation and service, keeping user data by default.
    Uninstall {
        /// Delete the Blora home as well. Unsafe targets are always rejected.
        #[arg(long)]
        purge_data: bool,
        /// Override the immutable install root.
        #[arg(long)]
        install_root: Option<PathBuf>,
        /// Override the directory that receives the `blora` launcher.
        #[arg(long)]
        bin_dir: Option<PathBuf>,
    },
    /// Recover an interrupted install, update, rollback, or uninstall.
    Recover {
        /// Override the immutable install root.
        #[arg(long)]
        install_root: Option<PathBuf>,
        /// Override the directory that receives the `blora` launcher.
        #[arg(long)]
        bin_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum PermissionCommands {
    /// List configured rules.
    List,
    /// Add an allow, ask, or deny rule for a tool, command, path, or domain.
    Add {
        effect: String,
        kind: String,
        pattern: String,
    },
    /// Remove a rule by its zero-based list index.
    Remove { index: usize },
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConnectCommands {
    /// Sign in with a device code; configures model calls and the remote connector.
    Login {
        /// CrewRouter origin (default: current connection or https://crewrouter.com).
        #[arg(long)]
        server: Option<String>,
        /// Connector display name (default: hostname).
        #[arg(long)]
        name: Option<String>,
        /// Only authorize model access, without the remote connector.
        #[arg(long)]
        model_only: bool,
    },
    /// Show model and remote connection status.
    Status,
    /// Reconnect the daemon-managed connector.
    Start,
    /// Take the remote connection offline, keeping credentials.
    Stop,
    /// Revoke the connector and delete both local configs.
    Logout,
    /// Pair with a one-time code (deprecated; prefer `login`).
    Pair {
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        code: String,
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum ChannelsCommands {
    /// 列出渠道配置与运行状态（daemon 未运行时显示本地配置）。
    List,
    /// 同 list，查看渠道运行状态。
    Status,
    /// 新增渠道；weixin 默认进入扫码登录，feishu 可加 --qr 扫码建应用。
    Add(Box<AddChannelArgs>),
    /// 微信扫码登录（新建或给指定渠道 id 重新扫码）。
    QrWeixin {
        /// 渠道 id（省略时自动分配，已存在同名则新建后缀 id）。
        #[arg(long)]
        id: Option<String>,
    },
    /// 启动渠道。
    Start { id: String },
    /// 停止渠道。
    Stop { id: String },
    /// 重启渠道。
    Restart { id: String },
    /// 启用并启动渠道。
    Enable { id: String },
    /// 停用并停止渠道。
    Disable { id: String },
    /// 删除渠道（需加 --yes 确认）。
    Remove {
        id: String,
        /// 确认删除。
        #[arg(long)]
        yes: bool,
    },
    /// 管理私聊配对码审批与已授权用户。
    Pairing {
        #[command(subcommand)]
        command: PairingCommands,
    },
    /// 管理群聊授权（批准申请群、选择所有人可用或仅已授权成员）。
    Groups {
        #[command(subcommand)]
        command: GroupCommands,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum GroupCommands {
    /// 查看待批准与已批准的群聊授权记录。
    List {
        /// 只看指定渠道 id 的群授权。
        #[arg(long)]
        channel: Option<String>,
    },
    /// 批准某个群（默认成员范围为仅私聊已授权成员）。
    Approve {
        /// 渠道 id。
        channel_id: String,
        /// 群 ID（QQ 填群聊授权申请里显示的 group_openid）。
        group_id: String,
        /// 成员范围：authorized（仅私聊已授权成员，默认）或 all（所有人可用）。
        #[arg(long, value_parser = ["authorized", "all"])]
        scope: Option<String>,
    },
    /// 切换已批准群的成员范围（all 或 authorized）。
    Scope {
        channel_id: String,
        group_id: String,
        #[arg(value_parser = ["authorized", "all"])]
        scope: String,
    },
    /// 撤销某个群的授权或移除其待批准申请。
    Revoke {
        channel_id: String,
        group_id: String,
    },
    /// 切换已批准群的群聊模式（mention / observe / proactive）。
    Mode {
        channel_id: String,
        group_id: String,
        #[arg(value_parser = ["mention", "observe", "proactive"])]
        mode: String,
    },
    /// 更新已批准群的主动发言/唤醒/判定模型配置。
    Settings {
        channel_id: String,
        group_id: String,
        /// 群模式：mention / observe / proactive。
        #[arg(long, value_parser = ["mention", "observe", "proactive"])]
        mode: Option<String>,
        /// 主动发言最小间隔秒数（>= 5）。
        #[arg(long)]
        min_interval_secs: Option<u64>,
        /// 每小时最多主动发言条数（>= 1）。
        #[arg(long)]
        max_per_hour: Option<u32>,
        /// 免打扰时段，如 23:00-08:00；传空字符串清除。
        #[arg(long)]
        quiet_hours: Option<String>,
        /// 唤醒关键词，可重复传入。
        #[arg(long = "wake-keyword")]
        wake_keywords: Vec<String>,
        /// 清空唤醒关键词。
        #[arg(long)]
        clear_keywords: bool,
        /// 唤醒别名，可重复传入。
        #[arg(long = "wake-alias")]
        wake_aliases: Vec<String>,
        /// 清空唤醒别名。
        #[arg(long)]
        clear_aliases: bool,
        /// 是否允许 <@all> @全体成员。
        #[arg(long)]
        allow_at_all: Option<bool>,
        /// 随机抽样唤醒概率（0~1，默认 0 关闭）。
        #[arg(long)]
        sample_probability: Option<f64>,
        /// 每群覆盖的唤醒判定模型供应商（空字符串清除）。
        #[arg(long)]
        classifier_provider: Option<String>,
        /// 每群覆盖的唤醒判定模型名称（空字符串清除）。
        #[arg(long)]
        classifier_model: Option<String>,
        /// 定时巡场间隔秒数（0 关闭）。
        #[arg(long)]
        patrol_interval_secs: Option<u64>,
    },
    /// 查看或清空某个群的持久化时间线。
    Timeline {
        channel_id: String,
        group_id: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// 只显示该序号之前的消息（分页）。
        #[arg(long)]
        before_seq: Option<i64>,
        /// 清空该群时间线。
        #[arg(long)]
        clear: bool,
    },
    /// 查看群聊唤醒判定日志。
    Logs {
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        group: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Debug, Args)]
pub(crate) struct AddChannelArgs {
    /// 平台类型。
    #[arg(value_parser = ["weixin", "feishu", "wecom", "bluebubbles", "qq", "snowluma"])]
    pub(crate) platform: String,
    /// 自定义渠道 id（字母、数字、-、_）。
    #[arg(long)]
    pub(crate) id: Option<String>,
    /// 渠道显示名称。
    #[arg(long)]
    pub(crate) name: Option<String>,
    /// 绑定工作区路径。
    #[arg(long)]
    pub(crate) workspace: Option<String>,
    /// 私聊策略：pairing / allowlist / open / disabled（默认 pairing）。
    #[arg(long)]
    pub(crate) dm_policy: Option<String>,
    /// 群聊策略：disabled / mention / allowlist / open / pairing（默认 disabled）。
    #[arg(long)]
    pub(crate) group_policy: Option<String>,
    /// 允许的用户 ID，可重复传入或用逗号分隔。
    #[arg(long)]
    pub(crate) allowed_user: Vec<String>,
    /// 允许所有用户私聊（谨慎开启）。
    #[arg(long)]
    pub(crate) allow_all_users: bool,
    /// 飞书 App ID 或 QQ 机器人 AppID（也可用环境变量 BLORA_FEISHU_APP_ID / BLORA_QQ_APP_ID）。
    #[arg(long)]
    pub(crate) app_id: Option<String>,
    /// 飞书 App Secret 或 QQ 机器人 AppSecret（也可用 BLORA_FEISHU_APP_SECRET / BLORA_QQ_APP_SECRET）。
    #[arg(long)]
    pub(crate) app_secret: Option<String>,
    /// 环境/站点：飞书填 feishu 或 lark；QQ 填 sandbox 启用沙箱（默认正式环境）。
    #[arg(long)]
    pub(crate) domain: Option<String>,
    /// 飞书扫码创建并授权应用，免填 App ID（需要 daemon 运行）。
    #[arg(long)]
    pub(crate) qr: bool,
    /// 企业微信 AI Bot 的 botId（也可用 BLORA_WECOM_BOT_ID）。
    #[arg(long)]
    pub(crate) bot_id: Option<String>,
    /// 企业微信 AI Bot 的 secret（也可用 BLORA_WECOM_SECRET）。
    #[arg(long)]
    pub(crate) secret: Option<String>,
    /// BlueBubbles 服务器地址（也可用 BLORA_BLUEBUBBLES_SERVER_URL）。
    #[arg(long)]
    pub(crate) server_url: Option<String>,
    /// BlueBubbles 密码（也可用 BLORA_BLUEBUBBLES_PASSWORD）。
    #[arg(long)]
    pub(crate) password: Option<String>,
    /// BlueBubbles 回调公网/可达基础地址（用于接收消息 webhook）。
    #[arg(long)]
    pub(crate) webhook_base_url: Option<String>,
    /// BlueBubbles webhook 本地监听地址，格式 host:port。
    #[arg(long)]
    pub(crate) webhook_listen: Option<String>,
    /// SnowLuma OneBot accessToken（也可用环境变量 BLORA_SNOWLUMA_TOKEN）。
    #[arg(long)]
    pub(crate) token: Option<String>,
    /// HTTP 服务地址（SnowLuma 也可用 BLORA_SNOWLUMA_BASE_URL）。
    #[arg(long)]
    pub(crate) base_url: Option<String>,
    /// SnowLuma WebSocket 服务地址（也可用 BLORA_SNOWLUMA_WEBSOCKET_URL）。
    #[arg(long)]
    pub(crate) websocket_url: Option<String>,
    /// SnowLuma 连接模式：websocket / websocket-reverse / http-sse / http-webhook。
    #[arg(long)]
    pub(crate) connection_mode: Option<String>,
    /// 部署 SnowLuma 本机实例并自动配置该渠道（需要 daemon 运行）。
    #[arg(long)]
    pub(crate) deploy: bool,
    /// SnowLuma 部署包类型：full（完整版）或 lite（Lite 版）。
    #[arg(long, value_parser = ["full", "lite"])]
    pub(crate) flavor: Option<String>,
    /// 部署前确认同意 SnowLuma 的 EULA 与隐私政策。
    #[arg(long = "yes-consent")]
    pub(crate) yes_consent: bool,
    /// 本地 SnowLuma 压缩包路径（离线安装）。
    #[arg(long)]
    pub(crate) local_package: Option<String>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum PairingCommands {
    /// 查看待批准配对请求与已批准用户。
    List {
        /// 只查看指定渠道 id 的配对记录。
        #[arg(long)]
        channel: Option<String>,
    },
    /// 批准配对：传入 8 位配对码或待批准的用户 ID。
    Approve {
        /// 渠道 id。
        channel_id: String,
        /// 8 位配对码或用户 ID。
        code_or_user: String,
    },
    /// 撤销某用户的渠道访问授权。
    Revoke {
        /// 渠道 id。
        channel_id: String,
        /// 用户 ID。
        user_id: String,
    },
}

#[cfg(test)]
mod connect_tests {
    use super::{
        AddChannelArgs, ChannelsCommands, Cli, Commands, ConnectCommands, PairingCommands,
    };
    use clap::Parser;

    #[test]
    fn parses_connect_login_flags() {
        let cli = Cli::try_parse_from([
            "blora",
            "connect",
            "login",
            "--server",
            "https://crew.example.com",
            "--name",
            "box",
            "--model-only",
        ])
        .unwrap();
        let Some(Commands::Connect {
            command:
                ConnectCommands::Login {
                    server,
                    name,
                    model_only,
                },
        }) = cli.command
        else {
            panic!("expected connect login");
        };
        assert_eq!(server.as_deref(), Some("https://crew.example.com"));
        assert_eq!(name.as_deref(), Some("box"));
        assert!(model_only);
    }

    #[test]
    fn parses_connect_lifecycle_commands() {
        for text in ["status", "start", "stop", "logout"] {
            let cli = Cli::try_parse_from(["blora", "connect", text]).unwrap();
            assert!(matches!(cli.command, Some(Commands::Connect { .. })));
        }
        let cli = Cli::try_parse_from([
            "blora",
            "connect",
            "pair",
            "--server",
            "https://crew.example.com",
            "--code",
            "123456",
        ])
        .unwrap();
        let Some(Commands::Connect {
            command: ConnectCommands::Pair { code, .. },
        }) = cli.command
        else {
            panic!("expected connect pair");
        };
        assert_eq!(code, "123456");
    }

    #[test]
    fn connect_pair_requires_code() {
        assert!(Cli::try_parse_from(["blora", "connect", "pair"]).is_err());
    }

    #[test]
    fn recap_flags_are_per_run_overrides() {
        let cli = Cli::try_parse_from(["blora", "--recap"]).unwrap();
        assert_eq!(cli.recap_option(), Some(true));
        let cli = Cli::try_parse_from(["blora", "--no-recap"]).unwrap();
        assert_eq!(cli.recap_option(), Some(false));
        let cli = Cli::try_parse_from(["blora"]).unwrap();
        assert_eq!(cli.recap_option(), None);
        assert!(Cli::try_parse_from(["blora", "--recap", "--no-recap"]).is_err());
    }

    #[test]
    fn parses_channels_add_and_login() {
        let cli = Cli::try_parse_from([
            "blora",
            "channels",
            "add",
            "feishu",
            "--app-id",
            "cli_xxx",
            "--app-secret",
            "secret-yyy",
            "--domain",
            "lark",
            "--allowed-user",
            "ou_a,ou_b",
            "--allowed-user",
            "ou_c",
        ])
        .unwrap();
        let Some(Commands::Channels {
            command: ChannelsCommands::Add(boxed_args),
        }) = cli.command
        else {
            panic!("expected channels add feishu");
        };
        let AddChannelArgs {
            platform,
            app_id,
            app_secret,
            domain,
            allowed_user,
            ..
        } = *boxed_args;
        assert_eq!(platform, "feishu");
        assert_eq!(app_id.as_deref(), Some("cli_xxx"));
        assert_eq!(app_secret.as_deref(), Some("secret-yyy"));
        assert_eq!(domain.as_deref(), Some("lark"));
        assert_eq!(allowed_user, vec!["ou_a,ou_b", "ou_c"]);

        let cli =
            Cli::try_parse_from(["blora", "channels", "qr-weixin", "--id", "wx-home"]).unwrap();
        let Some(Commands::Channels {
            command: ChannelsCommands::QrWeixin { id },
        }) = cli.command
        else {
            panic!("expected channels qr-weixin");
        };
        assert_eq!(id.as_deref(), Some("wx-home"));

        let cli = Cli::try_parse_from([
            "blora",
            "channels",
            "add",
            "qq",
            "--app-id",
            "10200001",
            "--app-secret",
            "qq-secret",
            "--domain",
            "sandbox",
            "--group-policy",
            "mention",
        ])
        .unwrap();
        let Some(Commands::Channels {
            command: ChannelsCommands::Add(args),
        }) = cli.command
        else {
            panic!("expected channels add qq");
        };
        assert_eq!(args.platform, "qq");
        assert_eq!(args.app_id.as_deref(), Some("10200001"));
        assert_eq!(args.domain.as_deref(), Some("sandbox"));
        assert_eq!(args.group_policy.as_deref(), Some("mention"));

        let cli = Cli::try_parse_from([
            "blora", "channels", "groups", "approve", "qq-main", "G_OPENID", "--scope", "all",
        ])
        .unwrap();
        let Some(Commands::Channels {
            command: ChannelsCommands::Groups { command },
        }) = cli.command
        else {
            panic!("expected channels groups approve");
        };
        assert!(
            matches!(command, super::GroupCommands::Approve { ref scope, .. } if scope.as_deref() == Some("all"))
        );

        assert!(Cli::try_parse_from(["blora", "channels", "add", "unknown"]).is_err());

        let cli = Cli::try_parse_from([
            "blora",
            "channels",
            "groups",
            "mode",
            "qq-main",
            "G1",
            "proactive",
        ])
        .unwrap();
        let Some(Commands::Channels {
            command: ChannelsCommands::Groups { command },
        }) = cli.command
        else {
            panic!("expected channels groups mode");
        };
        assert!(
            matches!(command, super::GroupCommands::Mode { ref mode, .. } if mode == "proactive")
        );

        let cli = Cli::try_parse_from([
            "blora",
            "channels",
            "groups",
            "settings",
            "qq-main",
            "G1",
            "--mode",
            "observe",
            "--wake-keyword",
            "总结",
            "--allow-at-all",
            "true",
        ])
        .unwrap();
        let Some(Commands::Channels {
            command: ChannelsCommands::Groups { command },
        }) = cli.command
        else {
            panic!("expected channels groups settings");
        };
        assert!(matches!(
            command,
            super::GroupCommands::Settings {
                ref mode,
                ref wake_keywords,
                allow_at_all: Some(true),
                ..
            } if mode.as_deref() == Some("observe") && wake_keywords == &vec!["总结".to_owned()]
        ));

        let cli = Cli::try_parse_from([
            "blora", "channels", "groups", "timeline", "qq-main", "G1", "--limit", "20", "--clear",
        ])
        .unwrap();
        let Some(Commands::Channels {
            command: ChannelsCommands::Groups { command },
        }) = cli.command
        else {
            panic!("expected channels groups timeline");
        };
        assert!(matches!(
            command,
            super::GroupCommands::Timeline {
                limit: 20,
                clear: true,
                ..
            }
        ));
    }

    #[test]
    fn parses_channels_pairing_and_lifecycle() {
        let cli =
            Cli::try_parse_from(["blora", "channels", "pairing", "approve", "c1", "ABCDEFGH"])
                .unwrap();
        let Some(Commands::Channels {
            command:
                ChannelsCommands::Pairing {
                    command:
                        PairingCommands::Approve {
                            channel_id,
                            code_or_user,
                        },
                },
        }) = cli.command
        else {
            panic!("expected channels pairing approve");
        };
        assert_eq!(channel_id, "c1");
        assert_eq!(code_or_user, "ABCDEFGH");

        let cli = Cli::try_parse_from(["blora", "channels", "remove", "c1"]).unwrap();
        let Some(Commands::Channels {
            command: ChannelsCommands::Remove { yes, .. },
        }) = cli.command
        else {
            panic!("expected channels remove");
        };
        assert!(!yes);
    }
}

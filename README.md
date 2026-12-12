# Blora Agent

从零实现的本地优先 Agent Harness，覆盖 **Code**、**Work** 和 **Agent** 三种工作模式。

本仓库是全新代码，不 Fork、不改造、不拼接任何现有 Harness。同目录下的其他项目只作设计对照。

**许可证：GNU GPL v3 或更高版本。** 见 [`LICENSE`](LICENSE)。

## 能力

- Canonical Event Log + SQLite 追加写存储
- 可恢复 Session / Run 状态机
- 本地工具：`read_file`、`view_image`、`write_file`、`list_dir`、`glob`、`search`、`grep`、`shell`、`apply_patch`、`process`、`notebook_edit`、`lsp`；超长工具输出落盘到 `.blora/tool-output/` 可分页回读
- 多模态：图片附件写入 `.blora/attachments/`，支持视觉的模型收到图像内容块
- 工具发现：`tool_search` 延迟声明 MCP/插件工具；MCP 支持多服务器、resources/prompts、stdio/HTTP
- 编排：后台子代理、`goal`、`team`/`team_task` Kanban、`workflow`、`artifact`、`structured_output`、`schedule`
- 自动化：Python/JavaScript `execute_code`、原生 CDP `browser`、`computer`（默认关闭）、图片编辑/视频/TTS/vision
- 项目规则从仓库根逐级向下发现 `AGENTS.md` / `CLAUDE.md`，外加全局 `~/.blora/rules.md`
- 工作区路径沙箱；权限模式 `plan` / `ask` / `auto-edit` / `yolo`（`--permission`，`--yes` = yolo），shell 命令按只读 / 改动 / 危险分级，危险命令永远要确认
- 模型用 `update_plan` 维护清单，`plan.updated` 事件进投影，CLI 与 Web API 可见
- 真实 Provider 的 OpenAI Chat / Responses / Anthropic 流式接口
- CLI、TUI、本地 Web UI（Blora Design；会话 / 任务 / 审批 / 工作区 / 设置）
- Work 模式：延迟任务、cron、暂停/恢复、`blora task pump`
- Agent 模式：`delegate` / `handoff`，深度/并发预算；research/review/plan 只读
- TUI/Web 交互审批、Git 工具、worktree 执行、上下文压缩、checkpoint、artifact
- Provider：`openai` / `responses` / `anthropic` / `crewrouter`，逗号分隔回退
- `blora session fork|export|archive`、MCP（`BLORA_MCP_COMMAND`）、`blora acp`、`BLORA_HOOKS_DIR`
- 插件 JSON、显式记忆、sandbox/container 执行、`blora backup` / `usage`
- 会话搜索、事件时间线、产物与工作区文件只读查看
- Gemini、PTY、SSH 远程执行、多用户 Gateway、插件市场、自动记忆、WebSocket
- GitHub：`blora github install` 后，在 Issue 或 PR 评论 `/blora`、`/ba` 或 `@blora`，由评论决定回复、改代码或开 PR

## 快速开始

```bash
cargo test --workspace
cargo run -p blora-cli --                  # TUI
cargo run -p blora-cli -- --web            # Web UI，默认 http://127.0.0.1:8787（仅回环；端口占用时可释放端口/随机端口/强行打开，默认随机端口）
cargo run -p blora-cli -- web              # 同上
cargo run -p blora-cli -- user add me      # 创建网关用户，打印一次性令牌 blt_…
cargo run -p blora-cli -- gateway          # 多用户网关，默认 0.0.0.0:8787，需令牌
cargo run -p blora-cli -- session create --workspace .
cargo run -p blora-cli -- run --session ses_… --yes "list files"
cargo run -p blora-cli -- task create --session ses_… --title scan --prompt "list files" --cron "0 * * * *" --yes
cargo run -p blora-cli -- task pump
cargo run -p blora-cli -- acp
```

单用户 Web 只接受回环 `Host`，绑定 `0.0.0.0` 会直接报错；需要从局域网访问时请用 `gateway`，它要求 `blt_…` 令牌。这样默认配置下，浏览器里的任意网页无法通过 DNS rebinding 驱动本机 Agent。

## 27.0 Beta 测试版

GitHub 测试版和 npm 安装器发布后，可以这样安装：

```bash
npm install -g @bloret-crew/blora-agent
blora --version
```

连接 CrewRouter（单包安装，仅需 `blora` 命令）：

```bash
npm install -g @bloret-crew/blora-agent
blora daemon start --background
blora connect login --server https://crew.example.com
# 浏览器确认一次授权：模型调用与远程连接（本机 Daemon 托管）同时生效
```

`login` 一次 OAuth 设备授权会写入两份独立凭据：模型网关的 `crewrouter.json` 与远程连接的 `connector.json`。也可用 `--model-only` 只登录模型。旧配对码方式保留为高级/兼容选项：`blora connect pair --server <url> --code <CODE>`（标记 deprecated）。

常用命令：`blora connect status`（模型与远程两行状态）、`blora connect start`（Daemon 立即重连）、`blora connect stop`（远程离线、凭据保留）、`blora connect logout`（撤销连接器并清除两份配置）。本地 Daemon 仅监听回环地址，`crc_` 连接器令牌与 Daemon 控制令牌分离保存（配置文件权限 `0600`）；`blora-connector` 作为 Daemon 不可用时的独立兜底保留。

CrewRouter 里的项目选择只会使用 daemon 已知的工作区。默认允许 daemon 启动目录及其子目录；需要从其他目录添加项目时，启动 daemon 前设置 `BLORA_WORKSPACE_ROOTS`（平台路径列表，Unix 用 `:` 分隔）：

```bash
export BLORA_WORKSPACE_ROOTS=/home/me/projects:/srv/work
blora daemon start --background
```

npm 安装器会从对应的 GitHub Release 下载 Linux x86_64、macOS x86_64/Apple Silicon 或 Windows x86_64 二进制。源代码构建仍使用 Rust：

```bash
cargo install --path crates/blora-cli --locked
```

真实模型：

```bash
export BLORA_API_KEY=...
export BLORA_API_BASE=https://api.openai.com/v1   # 可选
export BLORA_MODEL=gpt-4o-mini                    # 可选
cargo run -p blora-cli -- run --session ses_… --yes "fix the failing test"
```

数据目录：`$BLORA_HOME`，默认 `~/.blora/state.sqlite`。网络命令默认拒绝，设置 `BLORA_NETWORK=1` 后才可审批执行。

`web_search` 和 `web_fetch` 同样受网络策略约束，跳过审批不会开启网络，计划模式仍拒绝联网。`web_search` 还需要设置 `SEARXNG_URL`（启用 JSON 的 SearXNG 服务）、`BRAVE_SEARCH_API_KEY`、`TAVILY_API_KEY` 或 `EXA_API_KEY` 之一；多个后端可用时，可用 `BLORA_SEARCH_BACKEND` 指定 `searxng`、`brave`、`tavily` 或 `exa`。`web_fetch` 读取已知网址不需要搜索后端。使用 TUI 时应在启动 daemon 的环境中设置这些变量；仅重开客户端不会更新已有 daemon 的环境。SDK 需由宿主显式允许网络并注入搜索配置。

默认 `blora` 与 `blora tui` 按需启动同一数据目录的回环 daemon，并打开主 TUI。退出客户端不等于停服；用 `blora daemon status --json` 检查活动与中断请求，用 `blora daemon stop` 停止空闲服务。旧 Web 和非交互 Runtime 命令不会打开 daemon 正占用的数据库。Web 共享接入、远程网络档位和完整跨平台验收尚未交付。

### Windows

在 Windows 上用同样的 `cargo run -p blora-cli` 启动 TUI 或 Web。需要已安装 Git，因为工具命令走 POSIX shell：

- 若 `bash` 或 `sh` 在 `PATH` 上（Git for Windows 会提供），命令用 `sh -c` 执行，`cd`、管道和引号与 Linux 一致。
- 否则使用 `cmd.exe /D /C`。这时 `ls` 这类命令不可用，除非它们自己也在 `PATH` 上。
- `BLORA_SHELL` 可指定解释器：`bash` 的路径、`cmd`，或 `powershell`。
- 浏览器用 `cmd /C start` 打开。复制文本优先用 `clip`，粘贴用 PowerShell 的 `Get-Clipboard`。这些子进程不弹出控制台窗口。
- 结束超时进程用 `taskkill /T /F`。`BLORA_EXEC=pty` 在 Windows 上退回普通 shell，因为没有 Unix 的 `script`。
- `BLORA_EXEC=bwrap` 只在 Linux 上可用。Docker 隔离仍然调用本机 `docker`。
- Hook 可以是 `.exe`、`.cmd`、`.bat`、`.ps1`。没有扩展名的脚本只在 POSIX shell 下按 shebang 运行。
- 数据目录默认是 `%USERPROFILE%\.blora`。Unix daemon home 使用 `0700`；Windows daemon home 和 control token 使用当前用户 SID 的受保护 DACL。Windows 后台 daemon 与 ACL 均需 Windows CI runner 实际验收；后台启动不是 Windows Service。

## 仓库结构

```text
Cargo.toml
crates/           Rust workspace
web/              Web UI
docs/             架构、ADR、研究材料
scripts/check.sh
```

对照用源码（不是本项目实现）仍放在 `grok-build/`、`hermes-agent/` 等目录。

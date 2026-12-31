# Blora Agent <picture><img align="left" src="/docs/Bloriko.png" width="34%" alt="" /></picture>

Bloret's Harness。Blora Agent 是 [CrewRouter](github.com/BloretCrew/Blora-Agent) 的一部分。Blora Agent 包括 TUI, Web, Desktop 以及 SDK。

![Repository size](https://img.shields.io/github/repo-size/BloretCrew/Blora-Agent?style=social&label=Repository%20size)
![Stars](https://img.shields.io/github/stars/BloretCrew/Blora-Agent?style=social&label=Stars)
[![npm](https://img.shields.io/npm/v/@bloret-crew%2Fblora-agent?style=flat-square&label=npm&logo=npm&logoColor=white)](https://www.npmjs.com/package/@bloret-crew/blora-agent)
![License](https://img.shields.io/github/license/BloretCrew/Blora-Agent?label=License)
[![Latest version](https://img.shields.io/github/v/release/BloretCrew/Blora-Agent?label=Latest%20version)](https://github.com/BloretCrew/Blora-Agent/releases)

<img width="1087" height="824" alt="image" src="https://github.com/user-attachments/assets/54539979-10cd-48fa-a67b-8dfe6d83443e" />

## 能力

- Canonical Event Log + SQLite 追加写存储
- 可恢复 Session / Run 状态机
- 本地工具：`read_file`、`view_image`、`write_file`、`list_dir`、`glob`、`search`、`grep`、`shell`、`apply_patch`、`process`、`notebook_edit`、`lsp`；超长工具输出落盘到 `.blora/tool-output/` 可分页回读
- 多模态：图片附件写入 `.blora/attachments/`，支持视觉的模型收到图像内容块
- 工具发现：`tool_search` 延迟声明 MCP/插件工具；MCP 支持多服务器、resources/prompts、stdio/HTTP
- 编排：后台子代理、`goal`、`team`/`team_task` Kanban、`workflow`、`artifact`、`structured_output`、`schedule`
- 自动化：Python/JavaScript `execute_code`、原生 CDP `browser`（共享 Web 面板、可视化编辑、控制台/性能诊断、多标签页）、`computer`（默认关闭）、图片编辑/视频/TTS/vision
- 项目规则从仓库根逐级向下发现 `AGENTS.md` / `CLAUDE.md`，外加全局 `~/.blora/rules.md`
- 工作区路径边界；权限模式 `auto`（默认，自动模式）/ `acceptEdits`（允许编辑）/ `default`（默认确认）/ `plan` / `bypassPermissions`（全自动），旧别名 `ask` / `auto-edit` / `yolo` 继续兼容；`--yes` 显式选择全自动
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
cargo run -p blora-cli -- --web            # Web UI，默认随机端口（仅回环）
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

自更新（默认 `stable` 正式版频道，后台自动下载校验并在空闲或下次启动时生效）：

```bash
blora update                            # 查看版本与更新状态
blora update check                      # 立即检查新版本
blora update config --channel beta      # 切换到测试版频道（stable / beta）
blora update config --mode notify       # 更新策略：staged（默认）/ notify / off
blora update now --yes                  # 立即安装最新版本并重启 daemon
blora update rollback --yes             # 回滚上一版本
```

也可以在 TUI 输入 `/update`（或“设置 → 自动更新”）及 Web“设置 → 更新”中管理。设置 `BLORA_DISABLE_AUTOUPDATER=1` 可关闭后台自动更新。详见 [`docs/operations/auto-update.md`](docs/operations/auto-update.md)。

`login` 一次 OAuth 设备授权会写入两份独立凭据：模型网关的 `crewrouter.json` 与远程连接的 `connector.json`。也可用 `--model-only` 只登录模型。旧配对码方式保留为高级/兼容选项：`blora connect pair --server <url> --code <CODE>`（标记 deprecated）。

常用命令：`blora connect status`（模型与远程两行状态）、`blora connect start`（Daemon 立即重连）、`blora connect stop`（远程离线、凭据保留）、`blora connect logout`（撤销连接器并清除两份配置）。Daemon 默认仅监听回环地址，可在 TUI「设置 → 网络」显式开放局域网；`crc_` 连接器令牌、Daemon 控制令牌与局域网访问令牌分离保存（配置文件权限 `0600`）；`blora-connector` 作为 Daemon 不可用时的独立兜底保留。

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

### 联网搜索与网页读取

未设置宿主网络策略、也没有保存过联网偏好的本地工作区，默认启用前台联网搜索和网页读取，每次访问前先询问。后台联网和备用服务回退默认关闭。可在 TUI「设置 → 联网」或本地 Web 设置页修改；在 TUI 主会话输入 `/web-access` 查看执行端的设置、版本和诊断。示例：

```text
/web-access search=ask fetch=ask backend=auto
/web-access search=allow fetch=ask background=on
/web-access search=deny fetch=deny background=off fallback=off
```

- `search` 是关键词搜索，`fetch` 是读取已知公开网址，后者无需搜索 Key。`ask` 为一次性审批，`allow` 为当前用户、当前工作区的持久授权，`deny` 禁用；`inherit` 在未设置 `BLORA_NETWORK` 时需要审批，显式开启时沿用原权限模式。Plan 或宿主显式禁网（`BLORA_NETWORK=0`）优先。设置不授予 Shell 联网权限。非交互任务不会自动批准 `ask`；定时任务、后台子代理和后台工作流必须另外开启 `background=on` 且对应操作为 `allow`。
- `auto` 优先已配置的 SearXNG（`SEARXNG_URL`，需启用 JSON）、Brave（`BRAVE_SEARCH_API_KEY`）、Tavily（`TAVILY_API_KEY`）、Exa（`EXA_API_KEY`），再尝试当前已绑定账号的 `hosted`，最后轮换匿名 DuckDuckGo、Exa MCP 和 Parallel MCP 搜索。匿名服务可能限流或拒绝请求，查询会发送给相应服务。指定 provider 的凭据有效但请求失败时，临时错误、限流或 401/403 会继续到下一条已启用路径；无结果、查询错误和额度不足不会换源。`fallback=off` 时不尝试备用服务，默认关闭。
- 可固定 `backend=duckduckgo|searxng|brave|tavily|exa|hosted|anthropic|responses`。匿名搜索无需 key，仅提供搜索。`anthropic` 和 `responses` 仅使用官方端点和专用 `ANTHROPIC_API_KEY` 或 `OPENAI_API_KEY`，可能产生额外费用，不使用模型中转凭据。执行端 `BLORA_SEARCH_BACKEND` 优先于工作区；`BLORA_SEARCH_ENDPOINT` 仅用于自配 HTTP 后端。密钥不要填入会话或设置表单。
- 设置由实际执行进程读取，保存后下一轮刷新工具，撤权后丢弃在途响应，无法追回已发送数据。修改启动环境或升级程序需要在空闲时重启实际 daemon；只重开 TUI 不会更新进程环境。多用户网关不共享个人搜索凭据或开放本地设置。SDK 仍受宿主权限与显式服务配置限制。

离线验收：运行 `cargo build -p blora-cli && cargo test -p blora-server`（使用本地临时 home 与模拟服务）。

默认 `blora` 与 `blora tui` 按需启动同一数据目录的回环 daemon，并打开主 TUI。退出客户端不等于停服；用 `blora daemon status --json` 检查活动与中断请求，用 `blora daemon stop` 停止空闲服务。旧 Web 和非交互 Runtime 命令不会打开 daemon 正占用的数据库。完整跨平台验收尚未交付。

### Daemon 网络与访问鉴权

Daemon 默认只监听 `127.0.0.1`（未保存网络设置时，直接 `blora daemon start` 使用 `127.0.0.1:8787`，TUI 自动拉起使用临时端口）。需要从同一局域网的其他设备访问时，在 TUI 打开「设置 → 网络」（需连接本机 daemon）调整：

- 监听范围：`仅本机` 只绑定回环地址；`局域网` 绑定通配地址 `0.0.0.0`，并强制开启访问令牌鉴权与固定端口。
- 监听端口：既可用 `←`/`→` 循环预设（`0` 自动分配、`8787`、`9000`、`8080`、`3000`），也可在端口行直接输入数字自定义（`1024–65535`，仅回环允许 `0`）；自定义端口显示为「`<端口>`（自定义）」。`Enter` 确认输入、`Esc` 取消当前输入。
- 访问鉴权：除轮换的 Daemon 控制令牌外，另签发 `bld_…` 访问令牌供远程客户端与浏览器登录使用；关闭鉴权时自动退回仅本机监听。令牌保存在 `$BLORA_HOME/daemon.access`（`0600`），可显示/隐藏或轮换，轮换后旧令牌立即失效并使已签发的局域网登录会话全部失效。
- 失败限速：开启后单个 IP 在 60 秒内累计 20 次鉴权失败返回 `429`，每次成功鉴权会清除该 IP 的失败计数。网络页「失败限速状态」行显示近 1 分钟失败次数与触发限速的 IP 数，`Enter` 两次确认可清除计数解封。
- 局域网会话：显示当前活跃的浏览器会话数，连续两次 `Enter` 可撤销全部会话（本机已登录 Cookie 立即失效）。轮换访问令牌或关闭鉴权也会自动撤销全部局域网会话与未使用配对码。
- 应用方式：保存写入 `$BLORA_HOME/daemon.network.json`（版本化，冲突时提示重新读取），部分修改需「重启 Daemon 应用」后生效；`blora daemon start [--background]` 与 supervise 在未显式传 `--bind` 时也会沿用已保存设置。显式指定非回环 `--bind` 时必须是通配地址，且必须已保存「局域网 + 鉴权开启」的网络设置，否则拒绝启动。

**局域网浏览器登录**（远程访问 Web UI）：

1. 保存并重启 Daemon 使局域网开放生效后，本机用户在「设置 → 网络」的「局域网登录配对码」行按 `Enter` 生成配对码（形如 `ABCD-EFGH-JKLM`，5 分钟有效、仅可使用一次）。配对码生成需要开启访问鉴权。
2. 局域网内其他设备用浏览器打开网络页显示的 `http://<局域网IP>:<端口>`：未登录的远程访问会被自动重定向到 `/lan-login` 登录页。
3. 在登录页输入配对码（可带连字符，不区分大小写）或完整 `bld_…` 访问令牌。验证成功后服务端签发 `HttpOnly; SameSite=Strict` 会话 Cookie（12 小时有效），并 303 跳转回 `/`；之后该浏览器的 `/api/*` 与 `/ws` 请求都凭 Cookie 鉴权，也可直接携带会话 Cookie 访问 `/`。
4. 登录接口同样执行跨站 `Origin` 校验与失败限速；Cookie 通过明文 HTTP 传输，因此仍需可信局域网或 HTTPS 反向代理。

其他安全约束：

- 发现文件 `daemon.json` 始终发布回环地址，本机 TUI/CLI 与 `blora daemon status` 继续走回环；`/daemon/*` 控制接口（含网络设置、配对码生成、会话撤销与计数清除）仅接受持有控制令牌的本机请求，远程无法调用。
- 远程 API 客户端也可直接用 `Authorization: Bearer bld_…` 访问 daemon 模式的 `/api/*` 与 `/ws`；未开启鉴权时不接受访问令牌。
- 局域网开放走明文 HTTP，仅用于可信局域网或置于 HTTPS 反向代理之后；TUI 网络页会显示该提示并预览当前局域网访问地址。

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

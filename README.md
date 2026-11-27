# Blora Agent

从零实现的本地优先 Agent Harness，覆盖 **Code**、**Work** 和 **Agent** 三种工作模式。

本仓库是全新代码，不 Fork、不改造、不拼接任何现有 Harness。同目录下的其他项目只作设计对照。

**许可证：GNU GPL v3 或更高版本。** 见 [`LICENSE`](LICENSE)。

## 能力

- Canonical Event Log + SQLite 追加写存储
- 可恢复 Session / Run 状态机
- 本地工具：`read_file`、`write_file`、`list_dir`、`glob`、`search`、`shell`、`apply_patch`、`process`；超长工具输出落盘到 `.blora/tool-output/` 可分页回读
- 项目规则从仓库根逐级向下发现 `AGENTS.md` / `CLAUDE.md`，外加全局 `~/.blora/rules.md`
- 工作区路径沙箱；权限模式 `plan` / `ask` / `auto-edit` / `yolo`（`--permission`，`--yes` = yolo），shell 命令按只读 / 改动 / 危险分级，危险命令永远要确认
- 模型用 `update_plan` 维护清单，`plan.updated` 事件进投影，CLI 与 Web API 可见
- Mock Provider 与 OpenAI Chat / Responses / Anthropic 流式接口
- CLI、TUI、本地 Web UI（Blora Design；会话 / 任务 / 审批 / 工作区 / 设置）
- Work 模式：延迟任务、cron、暂停/恢复、`blora task pump`
- Agent 模式：`delegate` / `handoff`，深度/并发预算；research/review/plan 只读
- TUI/Web 交互审批、Git 工具、worktree 执行、上下文压缩、checkpoint、artifact
- Provider：`openai` / `responses` / `anthropic` / `mock`，逗号分隔回退
- `blora session fork|export|archive`、MCP（`BLORA_MCP_COMMAND`）、`blora acp`、`BLORA_HOOKS_DIR`
- 插件 JSON、显式记忆、sandbox/container 执行、`blora backup` / `usage`
- 会话搜索、事件时间线、产物与工作区文件只读查看
- Gemini、PTY、SSH 远程执行、多用户 Gateway、插件市场、自动记忆、WebSocket
- GitHub：`blora github install` 后，在 Issue 或 PR 评论 `/blora`、`/ba` 或 `@blora`，由评论决定回复、改代码或开 PR

## 快速开始

```bash
cargo test --workspace
cargo run -p blora-cli --                  # 有 daemon 时附着有限 viewer；否则为旧本地 TUI
cargo run -p blora-cli -- tui              # 本地 Runtime 主 TUI；daemon 已占用 home 时拒绝
cargo run -p blora-cli -- tui --backend daemon  # 附着运行中的 daemon，使用主 TUI（/files 浏览，/edit 编辑，/git 打开 Git 面板）
cargo run -p blora-cli -- --web            # Web UI，默认 http://127.0.0.1:8787
cargo run -p blora-cli -- web              # 同上
cargo run -p blora-cli -- daemon start      # 前台启动 loopback daemon
cargo run -p blora-cli -- daemon start --background  # 后台启动；Windows 实现待原生验收
cargo run -p blora-cli -- daemon supervise --max-restarts 5  # 前台监督；异常退出后有限重启
# Linux systemd user service template: contrib/systemd/blora-daemon.service
cargo run -p blora-cli -- daemon status     # 检查运行中 daemon
cargo run -p blora-cli -- daemon attach     # daemon 不在时按需后台启动，session viewer（列表/搜索/新建会话/摘要/SSE/lease/run/审批/input/steer；按 u 查询 request，按 f 只读浏览 session workspace 与预览文本文件；按 g 查看 Git 状态/变更/diff/log，c 输入提交说明后 y 二次确认本地 commit；s 选择 push/pull 后 y 再次确认，n 取消保留变更；设置未迁移）
cargo run -p blora-cli -- daemon stop      # 有运行工作时拒绝
cargo run -p blora-cli -- daemon stop --stop-running  # 显式取消运行后停服
cargo run -p blora-cli -- session run-status --session ses_… --request req_… # daemon 停止后只读查询；interrupted 时先人工核对副作用
cargo run -p blora-cli -- session create --workspace .
cargo run -p blora-cli -- run --session ses_… --mock --yes "list files"
cargo run -p blora-cli -- task create --session ses_… --title scan --prompt "list files" --cron "0 * * * *" --mock --yes
cargo run -p blora-cli -- task pump
cargo run -p blora-cli -- acp
```

Linux 可选 systemd user service 模板位于 `contrib/systemd/blora-daemon.service`。手动安装前确认 CLI 位于 `~/.cargo/bin/blora`（或调整 unit 的 `PATH`），然后运行：

```bash
mkdir -p ~/.config/systemd/user
cp contrib/systemd/blora-daemon.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now blora-daemon.service
```

macOS 可选 LaunchAgent plist 位于 `contrib/macos/org.bloret-crew.blora-daemon.plist`。安装前确认 CLI 位于 `~/.cargo/bin/blora`，再手动安装和加载：

```bash
mkdir -p ~/Library/LaunchAgents
cp contrib/macos/org.bloret-crew.blora-daemon.plist ~/Library/LaunchAgents/
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/org.bloret-crew.blora-daemon.plist
```

停止时使用 `cargo run -p blora-cli -- daemon stop`；launchd 将因 supervisor 正常退出而停止该 job。Linux systemd 与 macOS launchd 模板都只是用户自行安装示例，不会自动安装；静态 lint 不等于目标主机上的安装、生命周期或开机验收，也不覆盖 Windows Service 和断电/内核故障。可用 `systemctl --user status blora-daemon.service` 查看 Linux 状态。

Daemon 仅绑定 loopback；home 与 `daemon.control` 通过 Unix 私有权限或 Windows 当前用户 SID 专属 ACL 保护。能以同一用户身份访问该 home 的进程仍可调用普通 API；loopback 不提供同用户进程隔离。不要将 daemon 端口转发到 LAN。Windows ACL 和后台启动已实现，仍需 Windows runner 实测验收。

## 0.1.0 测试版

GitHub 测试版和 npm 安装器发布后，可以这样安装：

```bash
npm install -g @bloret-crew/blora-agent@beta
blora --version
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

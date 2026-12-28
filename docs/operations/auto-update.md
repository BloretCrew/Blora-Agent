# Blora Agent 自动更新

Blora Agent 内置完整的自更新系统（`crates/blora-updater`），默认在后台检查 GitHub Releases，自动下载并校验新版本归档、暂存到本地磁盘，并在 **daemon 无活动任务时或下次启动前** 安全切换。切换失败会自动回滚，不会丢失会话数据。

## 支持的安装形态

| 安装方式 | 自动检测依据 | 切换策略 |
|---|---|---|
| **npm**（新版 wrapper，默认） | `BLORA_NPM_WRAPPER=2` 或路径位于 `node_modules/@bloret-crew/blora-agent/bin/` | 二进制装入 `~/.blora/updates/releases/<ver>/`，原子更新 `~/.blora/updates/active.json` 指针。`blora.js` wrapper 下次启动优先运行指针指向的二进制，**不修改 `node_modules`，不执行 `npm i -g`** |
| **npm**（旧版 wrapper） | 路径在 npm 包目录但无 wrapper v2 标识 | 在 daemon 停止后原地原子替换二进制（Windows 先将旧 exe 重命名后写入新文件），保留旧二进制备份供回滚 |
| **独立二进制**（PATH 上的 `blora`） | 普通非 npm 可执行文件 | 停 daemon 后原子替换二进制文件并自动重启；同时有启动前零网络暂存应用逻辑 |
| **桌面版生命周期安装** | `BLORA_INSTALL_ROOT` 或 `<install_root>/releases/<ver>/bin/blora` + `active.json` | 下载 `blora-desktop-*` 归档并校验清单，直接复用 `blora_desktop::lifecycle::update` 事务（不可变版本目录、SQLite 快照、服务定义重写、健康检查与自动回滚） |
| **桌面安装包**（DMG / `.app` / NSIS） | `.app/Contents/MacOS` 内嵌二进制 | 只检查并提示新版本（`notify`），避免原地破坏未签名的应用包 |
| **源码 / 开发构建** | debug 构建、`target/` 路径、版本 `0.0.0` | 跳过自动更新 |

## 发布频道与版本源

- 版本源：`GET https://api.github.com/repos/BloretCrew/Blora-Agent/releases?per_page=30`。
- 不使用 `/releases/latest`，因为当前仓库 Release 多数标记为 `prerelease: true`，而 `/releases/latest` 会返回 404。
- **默认频道 `stable`**：只选择非 draft、非 prerelease 且不含预发布后缀的最高 SemVer 版本，严格大于当前版本才更新。若当前运行的是 `27.0.0-beta.x` 而仓库尚无 `27.0.0` 正式版，不会降级或强推。
- **可选频道 `beta`**：包含 prerelease 的 Release，按 SemVer 比较（`beta.10 > beta.5`）。
- 每次请求携带 `If-None-Match`（ETag），304 响应直接复用本地缓存；后台检查默认缓存 TTL 为 1 小时，调度间隔默认 6 小时。429/403 额度耗尽时根据 `X-RateLimit-Reset` 延后重试。

## 配置项与持久化文件

配置文件：`<BLORA_HOME>/update.json`（默认 `~/.blora/update.json`，Unix 权限 `0600`）：

```json
{
  "mode": "staged",
  "channel": "stable",
  "check_interval_hours": 6,
  "dismissed_version": null
}
```

- `mode`：
  - `staged`（默认）：自动检查 + 后台下载校验暂存，daemon 无活动任务时自动切换生效。
  - `notify`：只检查并提示新版本，不自动下载或切换。
  - `off`：关闭自动检查与自动更新；手动执行 `blora update` 仍可正常更新。
- `channel`：`stable`（默认）或 `beta`。
- `check_interval_hours`：后台检查间隔（最小 1 小时，默认 6 小时）。

运行状态保存在 `~/.blora/updates/state.json`（含阶段 `phase`、已暂存版本 `staged_version`、上一版本 `previous_version`、失败次数与最近错误），所有变更通过临时文件 + 原子 rename 写入。同一目标版本自动切换连续失败 3 次后暂停自动重试，直到出现更新版本或用户手动触发。

## CLI 使用

```bash
# 查看当前版本、安装方式、自动更新配置和可用/暂存版本
blora update
blora update status --json

# 立即检查（--channel beta 临时按测试频道查）
blora update check
blora update check --channel beta

# 修改配置
blora update config --mode notify
blora update config --mode staged --channel stable --interval-hours 6

# 立即下载并切换、重启 daemon（交互终端会确认；非交互传 --yes）
blora update now --yes
blora update now --version 27.1.0 --yes

# 回滚到上一版本
blora update rollback --yes
```

当本地 daemon 正在运行且支持 `update.management` 能力时，`blora update` 优先调用 daemon 的 `/api/update/*` 接口，使 CLI、TUI 和 Web 共享同一套后台状态与文件锁；daemon 未运行时则直接由 CLI 在本地完成下载、暂存与切换。

## TUI 与 Web 入口

- **TUI**：
  - 输入 `/update` 直接打开“自动更新”设置页，也可在“设置 → 自动更新”中找到。
  - 支持切换策略（`staged`/`notify`/`off`）、频道（`stable`/`beta`）、检查间隔，以及手动“检查更新”、“立即更新并重启”、“回滚上一版本”（后两者需按两次 Enter 确认）。
  - 后台下载暂存完成后，TUI 会弹一次非阻塞 notice 提醒，不中断正在进行的会话。加载动画统一使用项目指定的星动画 `spinner(tick)`。
- **Web 界面**：打开“设置”（`#baSettingsBtn`），左侧导航点击 **“更新”**。可修改策略和频道、查看 Release 链接、手动检查/更新/回滚。全局启动后也会有一次轻量 toast 提示。

## HTTP API

路由注册在 `blora-server`，返回 JSON：

| 方法与路径 | 说明 | 鉴权 |
|---|---|---|
| `GET /api/update/status` | 完整 `UpdateStatus`（配置、安装方式、运行阶段） | 控制令牌 / Bearer / 桌面票据 / LAN 会话 |
| `POST /api/update/check` | 强制查询 GitHub Releases（body 可带 `{"channel": "beta"}`），返回最新状态 | 同上 |
| `POST /api/update/apply` | 下载（若未暂存）并通过独立 helper 后台切换重启（body `{ "version"?, "force"? }`） | 同上 |
| `POST /api/update/rollback` | 回滚到上一版本（body `{ "force"? }`） | 同上 |
| `PUT /api/update/config` | 更新 `update.json` 中的配置字段 | 同上 |

`/health` 的 `capabilities` 包含 `"update.management"`，客户端可据此做能力协商。

## 安全与可靠性

1. **SHA-256 校验**：下载官方 `SHA256SUMS.txt` 并精确匹配归档文件名与 64 位十六进制摘要，不匹配立即中止并删除临时文件。
2. **解压安全**：拒绝绝对路径、`..` 路径穿越、反斜杠异常、符号链接、硬链接及超过大小上限（512MB 压缩包 / 1GB 解压总量）的条目。
3. **Smoke test**：暂存后执行新二进制 `--version`（15 秒超时），确认退出码为 0 且输出版本号与目标一致才允许激活。
4. **切换不中断会话**：由独立的 detached helper 进程执行（脱离 daemon 信号组）。切换前先请求 daemon 进入维护模式（`require_idle: true`，若有活动任务返回 409 拒绝切换），再优雅停止 daemon 并等待 `<home>/daemon.lock` 释放。
5. **健康检查与回滚**：重启后最多等待 45 秒检查 `/health` 返回的 `version` 是否等于目标版本。失败会自动恢复旧指针或备份二进制并尝试拉起旧版本，随后解除 `maintenance.json` 避免卡在维护状态。
6. **Token 与网络**：支持 `BLORA_UPDATE_GITHUB_TOKEN` / `BLORA_GITHUB_TOKEN` / `GITHUB_TOKEN` / `GH_TOKEN` 提额（匿名 60 次/小时提升到 5000 次/小时）；token 只发往 API 主机，跨域重定向到下载 CDN 时剥离 `Authorization`；支持 `HTTPS_PROXY` 等环境变量代理。
7. **清理策略**：保留当前版本与上一版本目录，清理超过 24 小时未使用的孤儿暂存目录与下载临时文件。

## 环境变量参考

| 变量 | 作用 |
|---|---|
| `BLORA_DISABLE_AUTOUPDATER=1` | 完全关闭后台自动检查、下载与自动切换（手动命令仍可用） |
| `BLORA_OFFLINE=1` | 离线模式，不访问外网更新源 |
| `BLORA_UPDATE_CHANNEL=beta` | 临时覆盖更新频道 |
| `BLORA_DISABLE_STAGED_UPDATE=1` | npm wrapper 忽略 `active.json` 指针，回退运行 npm 包内自带的二进制 |
| `BLORA_UPDATE_GITHUB_TOKEN` / `GITHUB_TOKEN` | GitHub API 鉴权 Token |
| `BLORA_UPDATE_REPO` / `BLORA_UPDATE_API_BASE` / `BLORA_UPDATE_DOWNLOAD_BASE` | 高级/测试覆盖：仓库名、API 基址、Release 下载基址 |

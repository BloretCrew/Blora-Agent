# SnowLuma 接入与部署指南

SnowLuma 是独立的第三方 QQ 客户端互操作运行时，把 QQ 原生会话转换为 **OneBot v11** 动作与事件。Blora Agent 内置了 SnowLuma 渠道适配器（`platform: "snowluma"`），并支持在 Blora 内**下载、校验、安装、配置和托管 SnowLuma**，无需手动编辑端口与令牌。

> 合规提示：SnowLuma 与腾讯 / QQ 无隶属或授权关系，使用**源码可见非商业许可**（非 OSI 开源许可），并受 `EULA.md` 与 `PRIVACY.md` 约束。首次在 Blora 内安装前必须明确勾选同意 EULA 与隐私政策；Blora 不代用户接受。

## 1. 部署（推荐）

### Web 图形向导

1. 确保 Blora daemon 正在运行（`blora daemon start`），打开 Web 界面。
2. 点击右上角齿轮「设置」或输入 `/settings`，在左侧分类栏点击 **「SnowLuma 部署」**（也可通过「IM 渠道 → 添加渠道 → SnowLuma → 部署向导」进入）。
3. 按 7 步向导操作：
   - **第 1 步 环境检测**：显示 OS/架构、原生发行包支持、系统 Node 版本、Docker 可用性、端口占用与已安装实例状态，可修改 WebUI / HTTP / WebSocket 端口（被占用时自动挑选空闲端口）。
   - **第 2 步 安装选项**：选择原生发行包（完整版 / Lite 版）或 Docker 容器，可指定版本号、GitHub 镜像前缀、离线安装包路径；**勾选同意 EULA 与隐私政策**。
   - **第 3 步 连接配置**：选择连接模式（正向 WebSocket / 反向 WebSocket / HTTP+SSE / HTTP+上报），可自定义 accessToken（留空自动生成）、Blora 渠道 ID、权限模式、私聊/群聊策略、回调地址、WebUI 密码与已有配置处理策略（覆盖并备份 / 合并 / 跳过）。
   - **第 4 步 下载安装**：显示实时阶段、百分比与状态；下载包经 SHA-256 校验后在临时目录解压安装，支持中途取消。
   - **第 5 步 启动就绪**：启动 SnowLuma 子进程（`cwd` 为独立 `data/` 数据目录），轮询 WebUI 健康检查，展示 WebUI 地址与初始密码（支持显示/隐藏与复制）以及实时运行日志。
   - **第 6 步 QQ 接入**：打开 SnowLuma WebUI、复制初始密码；提示先启动并登录 QQ 客户端。Blora 已默认设置 `SNOWLUMA_HOOK_AUTOLOAD=1`（自动加载发现的 QQ 进程），在 WebUI 确认账号已接入后点击「测试 OneBot 连接」验证 `get_login_info`。
   - **第 7 步 完成**：汇总版本、WebUI、渠道 ID 与连接模式，并提供「打开 SnowLuma WebUI」「前往 Blora 渠道管理」按钮。
4. 安装完成后，Blora 会**自动保存并热启动对应的 SnowLuma 渠道**，无需手动复制令牌。

### 部署管理面板

「SnowLuma 部署」主面板提供：

- 实时运行状态卡片（运行中 / 已停止 / 未安装、当前与上一版本、WebUI 地址、渠道 ID、部署目录）
- **启动 / 停止 / 重启**、**检查并升级到最新版**、**回滚到上一版本**（升级失败也会自动回滚）
- **查看 / 刷新最近日志**、**测试 OneBot 连接**
- **卸载**：可分别选择是否清除数据目录（默认保留 `data/`）、删除关联 Blora 渠道（默认勾选）和删除运行时版本文件
- 随 Blora daemon 启动自动拉起 SnowLuma（可在安装时开关），daemon 退出时自动停止其托管的 SnowLuma 进程

### CLI 部署

```bash
# 确保 daemon 已启动
blora daemon start

# 部署 SnowLuma 并创建渠道（需显式同意 EULA 与隐私政策）
blora snowluma deploy --yes-consent

# 指定连接模式、渠道 ID 与 Lite 发行版
blora snowluma deploy --mode http-sse --flavor lite --channel-id my-qq --yes-consent

# 离线安装本地已下载的压缩包（.tar.gz 或 .zip）
blora snowluma deploy --local-package /path/to/SnowLuma-v2.4.2-linux-x64.tar.gz --yes-consent

# 渠道管理快捷方式（等价于 snowluma deploy）
blora channels add snowluma --deploy --yes-consent

# 查看状态、启停、升级、回滚、日志与卸载
blora snowluma status
blora snowluma start
blora snowluma stop
blora snowluma restart
blora snowluma upgrade --wait 240
blora snowluma rollback
blora snowluma logs --tail 100
blora snowluma uninstall --yes                 # 默认保留 data/ 数据目录
blora snowluma uninstall --yes --purge-data --remove-channel --delete-runtime
```

### TUI 渠道设置中的图形向导与管理面板

TUI 采用 **3 步安装向导 + 精简管理面板**（安装无需打开浏览器，登录后台一键直达）：

1. **入口**：打开 `/settings` 切到「消息渠道」→ `a` 新增渠道 → 选择 **SnowLuma / QQ OneBot**：
   - 第 1/2 项直接进入一键部署向导（自动预选连接模式，默认仅需勾选许可协议）
   - 第 3 项「连接已有 SnowLuma 实例」进入常规渠道表单
   - 第 4 项「管理已部署的 SnowLuma」直接进入管理面板
2. **3 步向导**：
   - **1 安装设置**：仅显示「连接模式」和「许可协议」两项；高级项（端口、发行版、令牌、WebUI 密码、渠道策略等）默认折叠在「高级选项」内。按 `Ctrl+S` 或选中「一键部署并接入」开始安装。
   - **2 下载安装**：实时进度条、阶段和运行日志，完成后自动进入第 3 步。
   - **3 接入完成**：首行即为 **「打开 SnowLuma 后台（浏览器自动登录）→」**，按 `Enter` 或 `o` 打开浏览器并免输密码进入 WebUI；随后按页面 3 步指引确认 QQ 客户端已登录、在「QQ 进程」页确认已接入，最后按 `t` 测试连接。
3. **精简部署管理面板**（日常维护只看 4 个主操作）：
   - 默认只展示：**打开 SnowLuma 后台（浏览器自动登录）**、**测试 OneBot 连接**、**刷新状态**、**更多管理（启停 / 升级 / 密码 / 卸载）**。
   - 打开 WebUI 默认使用 `webuiAutoLoginUrl`：SnowLuma 启动时会将同源登录辅助页 `blora-login.html` 写入其 `client/` 目录，链接密码放在 URL hash（不会发送给服务器，页面读取后立即清除地址栏），登录成功后写入官方 `snowluma_token` 并跳转后台；若账号已修改密码或开启 2FA，辅助页提供密码 / 验证码输入框手动登录。
   - **Linux 自动托管 QQ 客户端**：SnowLuma 本身只是注入器，必须有一个 NTQQ (`qq`) 进程接入后才会启动 OneBot 端口（默认 3001）。Blora 在 Linux 启动原生 SnowLuma 时会自动准备并拉起官方 QQ 客户端：优先使用本机已安装的 QQ，未安装时从腾讯官方 `linuxConfig.js` 获取最新 RPM，通过官方 `UrlSign/GetSign` 签名接口下载并纯 Rust 解压到部署目录 `qq/QQ/`；无桌面会话时自动启动 `Xvfb` 提供虚拟显示；通过 `NODE_OPTIONS` 预加载脚本让 SnowLuma 执行注入的进程派生 QQ 作为直接子进程（兼容 `kernel.yama.ptrace_scope=1` 的父子 ptrace 限制），并在 QQ 初始化完成后自动重试注入。抓屏解码得到的 QQ 登录二维码链接会作为 `qqRuntime.qrLoginUrl` 返回，TUI 面板直接显示可扫二维码，扫码确认后 SnowLuma 自动开启 OneBot 监听，Blora 渠道自动上线。若环境没有 `Xvfb`（`xorg-x11-server-Xvfb` / `xvfb`），需安装该包或在有桌面的环境中运行。
   - 若 5099 被占用导致 SnowLuma 自动换用其他端口（如 5107），Blora 会从子进程监听日志识别真实端口并展示正确的 `webuiUrl`，进程通过生命周期互斥锁与 PID 文件避免重复拉起。
   - 按 `m` 或选中「更多管理」展开启动/停止/重启、重新配置、升级、回滚（存在上一版本时）、复制地址/密码与卸载；卸载仍可独立按 `u` 展开确认项。

### 部署目录布局

默认根目录为 `<Blora 数据目录>/snowluma/`（与 `channels/` 同级）：

- `releases/<version>/`：各版本解压后的 SnowLuma 运行时（含 `index.mjs` 与 native 扩展）
- `data/`：持久化运行工作目录（SnowLuma 的 `config/`、消息数据库与日志），跨升级保留
- `state.json`（0600 权限）：当前/上一版本、端口、连接模式、关联渠道 ID、自动启动与初始 WebUI 密码（仅受鉴权的 API 与本地用户可读）
- `downloads/`：已校验的安装包缓存
- `logs/blora-snowluma.log`：SnowLuma 进程 stdout/stderr 与 Blora 操作日志

## 2. 四种 OneBot 连接模式与自动生成的配置

部署会在 `data/config/onebot.json` 生成符合 SnowLuma schema 的完整配置，并同步创建对应的 Blora 渠道（`instances/<channelId>.json`）：

| 连接模式 `connectionMode` | SnowLuma 侧自动生成的网络节点 | Blora 渠道连接方式 |
| --- | --- | --- |
| `websocket`（默认） | `wsServers` 监听 `127.0.0.1:<wsPort>/`，`role=Universal`，`messageFormat=array`，`reportSelfMessage=false` | Blora 作为客户端连接 `websocketUrl`（默认 `ws://127.0.0.1:3001/`），单连接收发动作（echo 关联）与事件 |
| `websocket-reverse` | `wsClients` 连接 `ws://<回调地址>/webhooks/snowluma/<渠道ID>/<路径令牌>`，`role=Universal` | Blora 在回调路由接受 WS 升级（读取 `X-Client-Role` 识别 Api/Event/Universal），支持断线后 SnowLuma 自动重连 |
| `http-sse` | `httpServers` 监听 `127.0.0.1:<httpPort>/`，`enableSse=true` | Blora 通过 HTTP POST `<base>/<action>` 调用动作，连接 `<base>/_events` SSE 流接收事件（支持 `Last-Event-ID` 游标重放、chunked 解码、400/409 自动清游标重订阅） |
| `http-webhook` | `httpServers`（HTTP 动作）+ `httpClients` POST `<回调地址>/webhooks/snowluma/<渠道ID>/<路径令牌>` | Blora 通过 HTTP POST 调用动作；SnowLuma POST 事件到 Blora 回调路由 |

**回调安全**：

- 回调路径的 `<路径令牌>` 为 `hex(HMAC_SHA256(accessToken, "snowluma-webhook"))`，不会把明文 `accessToken` 暴露在 URL 中。
- HTTP 上报若带 `X-Signature` 请求头，Blora 严格按 `sha1=<HMAC_SHA1(accessToken, body)>` 常量时间比较校验，不匹配返回 401。
- 若配置了 `webhookListen`（`host:port`），SnowLuma 适配器还会额外启动一个仅含回调与健康检查路由的独立 HTTP 监听（方便 daemon 只绑 `127.0.0.1` 但 SnowLuma 在局域网其他主机访问回调）。
- 若 `data/config/` 下已存在 `onebot.json`，默认覆盖前会备份为 `onebot.json.bak.<timestamp>`；也可选择合并（保留其他非 Blora 节点）或跳过。注意 SnowLuma 的 `onebot_<uin>.json`（按账号独立配置）优先级高于全局 `onebot.json`，若检测到这类文件会在结果与状态中提示到 WebUI 确认对应账号的网络节点。

## 3. 手动添加已有 SnowLuma 实例

如果 SnowLuma 已经在别处运行，只需在 SnowLuma WebUI 的 OneBot 网络配置里取得对应节点的 `accessToken`：

```bash
# 正向 WebSocket（最常见：SnowLuma wsServers 默认 3001）
blora channels add snowluma \
  --token <accessToken> \
  --connection-mode websocket \
  --websocket-url ws://127.0.0.1:3001/

# HTTP + SSE（SnowLuma httpServers 需开启「SSE / enableSse」）
blora channels add snowluma \
  --token <accessToken> \
  --connection-mode http-sse \
  --base-url http://127.0.0.1:3000

# 反向 WebSocket（SnowLuma wsClients 指向 Blora 回调 URL）
# 1. 先在 Blora 创建渠道并查看回调地址路径格式（令牌 = hex(HMAC_SHA256(accessToken,"snowluma-webhook"))）
# 2. 在 SnowLuma WebUI 新建 wsClients，url 填 ws://<Blora地址>/webhooks/snowluma/<id>/<令牌>，role 选 Universal
blora channels add snowluma \
  --token <accessToken> \
  --connection-mode websocket-reverse \
  --webhook-base-url http://127.0.0.1:8788

# HTTP 动作 + HTTP 事件上报（SnowLuma httpClients.url 指向回调 http:// 地址）
blora channels add snowluma \
  --token <accessToken> \
  --connection-mode http-webhook \
  --base-url http://127.0.0.1:3000 \
  --webhook-base-url http://127.0.0.1:8788
```

环境变量覆盖：

- `BLORA_SNOWLUMA_TOKEN`
- `BLORA_SNOWLUMA_BASE_URL`
- `BLORA_SNOWLUMA_WEBSOCKET_URL`
- `BLORA_SNOWLUMA_CONNECTION_MODE`

## 4. 消息、事件与富媒体能力

- **私聊与临时会话**：支持好友私聊（`friend`）、群临时会话（`group`，回复会自动带来源 `group_id`）。私聊会话键按 `(channel_id, user_id)` 隔离。
- **群聊**：识别消息中的 `at` 段是否 @ 了机器人 `self_id`。被 @ 的消息作为正常 `Message` 交给 Agent；未 @ 的群消息作为 `GroupObserved` 进入群时间线/唤醒门控（在「Group 群聊」页将群模式设为 `observe` 或 `proactive` 即可启用实时感知、时间线与主动发言）。
- **@ 与引用**：入站 `@成员` 转成可读的 `@昵称/@QQ号`，`reply` 段 ID 作为回复锚点；出站支持 `<@QQ号>`（转为 OneBot `at` 段）与 `<@all>`（仅在群设置 `allowAtAll=true` 时生效），首条回复自动携带 `reply` 段。
- **支持的入站消息段**：`text`、`markdown`、`at`、`reply`、`image`、`record`（语音，含 URL）、`video`、`file`（文件名、大小、file_id/URL）、`json` / `xml` 卡片、`face` / `mface` 表情、`forward` 合并转发（含内联内容递归展开）、`poke`、`flash_file`、`inline_keyboard` 按钮文案；同时兼容 `messageFormat: "string"` 的 CQ 码格式（`[CQ:...]` 与 HTML 实体反转义）。
- **出站富媒体**：
  - Markdown `![说明](工作区相对路径或URL)` 发送图片；本地文件必须位于会话工作区内（canonicalize 防逃逸），自动编码为 `base64://` 发送（SnowLuma 与 Blora 不在同一台机器或容器也能正常读取媒体），发送失败自动降级为文本描述并记录 `SendReceipt.failures`。
  - 本地链接按扩展名区分 `[语音](x.mp3)` → `record`、`[视频](x.mp4)` → `video`、其他 `[文件](x.pdf)` → `file`。图片/语音/视频直接作为消息段发送；**文件通过 `upload_group_file` / `upload_private_file`（`upload_file=true`）发送**，失败自动降级文本。
- **其他能力**：私聊「正在输入」状态（`set_input_status`，4 秒节流）、昵称查询（`get_stranger_info` / `get_group_member_info` 缓存）、群通知（授权变更自动推送）、`notice` / `request` / `meta_event` 结构化日志记录，以及 `bot_offline` 离线告警。
- **防回环**：默认忽略 `post_type="message_sent"` 与 `user_id == self_id` 的消息（Blora 配置文件 `reportSelfMessage` 也为 `false`），且按消息 ID + 序号做有界去重。
- **`#sl` 状态回复开关**：SnowLuma 自带 `statusCommand`（默认 `trigger: "#sl"`）会自动回复版本/平台/运行时长。可在 Blora 设置的 SnowLuma 面板（或部署向导）中关闭「允许 SnowLuma 回复 #sl 状态查询」；Blora 会同步改写全局 `onebot.json` 与所有 `onebot_<uin>.json` 的 `statusCommand.enabled`，并在运行中自动重启 SnowLuma 使其生效。
- **平台能力联动**：SnowLuma 渠道在线时与 QQ 官方机器人一样开启「Group 群聊」入口（TUI、Web、模式选择器）。

## 5. 部署 API 一览

所有 `/api/snowluma/deploy/*` 接口均在 `/api` 下受 gateway 鉴权保护；回调接口 `/webhooks/snowluma/*` 走路径令牌 + HMAC 签名校验。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/snowluma/deploy/status` | 安装/运行状态、版本、端口、Node/Docker 支持情况、WebUI 地址与初始密码、`statusCommandEnabled`（是否回复 `#sl`） |
| GET | `/api/snowluma/deploy/releases?mirror=` | 查询官方可用版本与资产列表 |
| POST | `/api/snowluma/deploy/install` | 提交安装/离线安装任务，返回任务 JSON（含 `id`） |
| GET | `/api/snowluma/deploy/job/{id}` | 查询任务阶段、进度、消息与安装结果摘要 |
| GET | `/api/snowluma/deploy/events` | SSE 实时推送任务进度事件 |
| POST | `/api/snowluma/deploy/cancel` | 取消正在进行的安装/升级任务（body 可选 `{jobId}`） |
| POST | `/api/snowluma/deploy/start` / `stop` / `restart` | 进程启动 / 停止 / 重启 |
| POST | `/api/snowluma/deploy/upgrade` | 升级到最新或指定版本（失败自动回滚） |
| POST | `/api/snowluma/deploy/rollback` | 回滚到上一版本 |
| POST | `/api/snowluma/deploy/uninstall` | 卸载（`purgeData`、`removeChannel`、`deleteRuntime`） |
| GET | `/api/snowluma/deploy/logs?tail=N` | 获取最近 N 行日志 |
| POST | `/api/snowluma/deploy/configure-channel` | 创建或更新关联的 Blora SnowLuma 渠道 |
| POST | `/api/snowluma/deploy/status-command` | 开启/关闭 SnowLuma `#sl` 状态回复（body `{enabled: bool}`），同步改写 `onebot.json` 与账号配置并在运行中重启生效 |
| POST | `/api/snowluma/deploy/test` | 测试 WebUI 可达性与 OneBot `get_login_info` |

## 6. 常见问题与已知限制

- **部署提示缺少 Node.js**：Lite 发行版不捆绑 Node，要求 Node `^24.22.1 || >=26.12.1`；若完整版资产内也未带 `node` 二进制，请安装 Node 24+ 或改用自带运行时的完整包。Windows 使用 `node.exe`。
- **平台支持**：原生发行包覆盖 Linux x64/arm64 与 Windows x64。macOS 原生包不存在，可选择 **Docker 模式**（需安装并启动 Docker）或手动部署 SnowLuma 后手动添加渠道。
- **SnowLuma WebUI 登录后提示改密码**：SnowLuma 首次启动生成的密码带 `mustChangePassword=true`，登录后按页面提示设置新密码即可；若不修改直接关闭，下次启动会重新生成随机密码。
- **机器人在 QQ 内收不到消息**：先确认 QQ 客户端已登录且 SnowLuma WebUI 中对应账号处于已接入状态，并点击「测试 OneBot 连接」检查 `get_login_info`。若使用 `http-sse` 或 `http-webhook` 手动连接 SnowLuma，请确认 `enableSse` 已开启或 `httpClients.url` 填了正确的回调 URL（含路径令牌）。
- **语音消息格式**：QQ 原生语音经 OneBot `record` 段发送，具体编码转换由 SnowLuma（FFmpeg 扩展）负责；若音频格式不被 QQ 接受，适配器会自动降级为文本提示。
- **合规风险**：使用第三方 QQ 协议运行时存在 QQ 账号被限制/冻结的风险，请遵守 SnowLuma EULA 与《QQ 用户协议》，避免高频营销或骚扰行为。

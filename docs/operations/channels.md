# IM 渠道接入（微信、飞书、企业微信、iMessage、QQ、SnowLuma）

Blora Agent 内置纯 Rust 实现的 IM 渠道框架（`crates/blora-server/src/channels/`），把外部聊天消息接入与本地 TUI/Web 相同的 **Agent 模式**（`Mode::Agent`）运行时：渠道里的每条会话都会创建真实的 Blora Agent 会话，复用工具执行、权限策略、待审批确认与 `ask_user` 提问能力。

当前支持六个平台（微信、飞书、企微、iMessage、QQ 官方、SnowLuma OneBot），后续平台（Telegram、Discord、Slack、钉钉、WhatsApp Cloud 等）可在 `crates/blora-server/src/channels/platforms/mod.rs` 工厂中按同一 `ChannelAdapter` trait 扩展：

| 平台 | 渠道 `platform` 标识 | 连接方式 | 公网入站要求 | 主要能力 |
| --- | --- | --- | --- | --- |
| 个人微信（iLink Bot） | `weixin` | 纯出站 HTTPS 长轮询 | 不需要 | 扫码登录、1v1 私聊、typing 指示、1800 字分片、失效自动重试 |
| 飞书 / Lark | `feishu` | WebSocket 长连接（`pbbp2`） | 不需要 | 扫码建应用或手填 App 凭证、流式编辑回复、Markdown post、卡片按钮审批、话题回复 |
| 企业微信 AI Bot | `wecom` | 官方 WebSocket（WSS）长连接 | 不需要 | `bot_id`/`secret` 订阅、Markdown 回复、被动回复优先 + 主动发送降级、限流保护 |
| iMessage | `bluebubbles` | BlueBubbles Server REST + 自动注册 webhook | BlueBubbles 所在 Mac 需能访问回调地址（本机回环即可，跨机用局域网/Tailscale 地址） | 自动注册与退出注销 webhook、气泡拆段、配对审批、可选 typing/已读回执 |
| QQ 机器人（官方开放平台） | `qq` | 官方 WebSocket 网关长连接（基础 intent `1<<25`，默认探测 `1<<24`/`1<<26` 扩展事件并在无权限时自动降级）+ 官方 OpenAPI REST | 不需要公网回调，但 QQ 后台需配置服务器公网出口 IP 白名单 | QQ 群聊 @机器人（`GROUP_AT_MESSAGE_CREATE`）、QQ 单聊私聊（`C2C_MESSAGE_CREATE`）、群成员变动/入群申请事件、消息按钮/快捷菜单互动回调、AppID/AppSecret 换取 `access_token` 并自动刷新、沙箱开关、单聊“输入中”状态 |
| SnowLuma（QQ OneBot v11） | `snowluma` | 支持全部四种 OneBot 连接模式：正向 WebSocket（`wsServers`）、反向 WebSocket（`wsClients`）、HTTP + SSE、HTTP + 事件上报（`httpClients`） | 正向 WS / HTTP+SSE 不需要入站；反向 WS / 上报可配独立 `webhookListen` | **可在 Blora 内部署并提供图形向导**（下载校验/进程托管/自动写配置/升级回滚/卸载）；QQ 私聊、群聊 @ 与全量群消息感知、临时会话、引用/@、图片/语音/视频/文件、JSON/XML/合并转发卡片，兼容 QQ 群聊 Group 模式 |

## 核心行为

### 配对与白名单（私聊授权）与群聊授权（按群审批 + 成员范围）

群聊与私聊采用**两级独立授权**模型，避免「填错群号」或「路人误批工具」风险：

#### 1. 私聊授权（用户维度）
- 判定为「私聊已授权用户」的条件：`allowedUsers` 名单包含该用户 ID，或该用户在配对记录中已批准（`allowAllUsers: true` 仅限私聊开放配置）。白名单里的 ID 使用平台 OpenID（QQ 私聊为 `user_openid`）。
- 默认 `dmPolicy = "pairing"`：陌生人私聊收到 **8 位配对码**（1 小时有效；每渠道最多 3 个待批码；同一用户 10 分钟内只能请求一次；连续输错 5 次锁定 1 小时）。批准方式：`blora channels pairing approve <渠道ID> <配对码或用户ID>`、HTTP `POST /api/channels/pairing/approve`、Web「设置 → 配对审批」或 TUI `/settings → 渠道` 按 `p`。
- **安全底线**：工具审批 `/approve` / `/deny`、飞书卡片审批按钮，**永远只允许「私聊已授权用户」操作**——即便群设置为「所有人可用」，未在私聊授权的群成员回复 `/approve` 也会被明确拒绝。`/new`（重置上下文）同样仅限私聊已授权用户执行，避免群内路人清空他人上下文。`allowAllUsers: true` 只是私聊开放开关，**不会**让群成员获得群内授权身份或工具审批权限：群聊里的「私聊已授权」只认 `allowedUsers` 白名单与配对审批通过的记录。

#### 2. 群聊授权（群维度审批 + 成员范围选择）
- 群授权持久化在 `<channels>/groups/groups.json`（Unix **0600** 权限），字段含 `channelId`、平台群 ID `groupId`（**QQ 为回调中的 `group_openid` 编码，不是数字 QQ 群号**）、`status`（`pending` 待批准 / `approved` 已授权）与 `memberScope`（`authorized` 或 `all`）。
- **推荐工作流（自动申请）**：
  1. **私聊已授权用户**在群里 `@机器人` 发消息 → 若本群尚未授权，机器人自动把本群登记为「待批准」（默认成员范围 **`authorized` 仅私聊已授权成员可用**），并在群里回复提示本群待批。
  2. 未在私聊授权的路人在未授权群里 `@` 机器人 → 机器人只回复「请先私聊配对并完成本群授权」的指引，**不会把陌生人的群塞进管理员待批列表**（防骚扰污染）；所有回复按「渠道+群+用户」10 分钟限流防刷屏。
  3. 管理员在 **Web「设置 → IM 渠道 → 群聊授权」**、**TUI `/settings → 渠道`（按 `g` 或点「群授权」）**、CLI `blora channels groups` 或 `POST /api/channels/groups` 批准该群，并可选择：
     - **仅私聊已授权成员可用（`authorized`，默认）**：群已批准，但只有完成私聊授权的成员能在群里驱动 Agent；其他人 @ 会收到范围提示（10 分钟限流）。
     - **所有人可用（`all`）**：群内任何人 @ 都能使用 Agent（但 `/approve` 工具审批依然仅限私聊已授权用户！）。
  4. 撤销群授权后，该群回到「未授权」状态。手动添加群时请在群里发送 **`/group`** 获取真实群 `group_openid`，不要填 QQ 数字群号。
  5. **授权变更自动通知群聊**：管理员通过 Web / TUI / CLI（在线经管理 API）批准群、切换成员范围或撤销群授权时，若该渠道在线，机器人会自动向群聊推送一条简短通知（已授权及成员范围 / 范围已切换 / 授权已撤销）；渠道离线时跳过通知，不影响授权操作本身。
- **群里随时查询状态**：群内发送 `/group`（或 `@机器人 /group`）立即回复本群当前是否已授权、成员范围及群 ID（只读、不受 10 分钟限流影响）。
- **兼容旧字段**：`groupPolicy = "disabled"` 仍会完全关闭群聊；其他 `groupPolicy` 值保留兼容解析，群聊准入由新的 `GroupStore` 群授权状态决定。

### 权限与 IM 内审批

- 渠道 `permissionMode` 默认 `"auto"`：对应 `PermissionMode::Auto`，`auto_approve` 始终为 `false`（只有显式配置 `"yolo"` 才自动放行）。普通工作区编辑自动执行，高影响命令/不确定操作会在 IM 中推送审批提示。
- 若希望**每次写文件和 shell 命令都确认**，设置 `"permissionMode": "ask"`（或 `"default"`）。
- **群聊审批提示**：在群聊里触发需要审批的工具调用时，审批提示会附带说明——仅私聊已授权成员可回复 `/approve` / `/deny`；若发起人尚未完成私聊授权，会明确提示需由群内已授权成员审批，或请发起人先私聊机器人完成配对。
- IM 内控制命令（忙时也立即处理，不排队）：
  - `/approve [ID]`、`/deny [ID]`：批准/拒绝工具调用（飞书也可直接点消息卡片的“批准/拒绝”按钮，按钮原地变为终态）。
  - `/new`（或 `/reset`）：结束当前上下文，开始全新会话。
  - `/stop`：取消正在运行的任务并清空排队消息；在多人共享的话题会话里，普通成员只能停止自己发起的任务并清空自己的排队消息，私聊已授权成员可停止全部。
  - `/status`：查看会话 ID、权限模式、运行/排队状态和待审批数量。
  - `/group`：群聊内查看本群授权状态（只读、不受限流）；私聊内发送会提示到群聊里使用。
  - `/help`：按场景显示命令帮助（群聊内会标注仅私聊已授权成员可用的命令）。
- Agent 调用 `ask_user` 向你提问时，直接在聊天里回复选项编号或答案文本即可继续；在群聊（含共享话题会话）里仅发起人或私聊已授权成员可以回答。
- 会话隔离规则：私聊按 `(channel_id, chat_id)` 共享会话；群聊非话题按 `(chat_id, user_id)` 隔离成员；话题（`thread_id`）内共享上下文。多人共享的话题会话里，排队消息启动前会按当前发言者刷新 IM 身份上下文与记忆命名空间，不会串用上一位发言者的身份或记忆。

### 配置文件与存储位置

默认目录为 `<Blora 数据目录>/channels`（可用环境变量 `BLORA_CHANNELS_DIR` 覆盖）：

- `instances/<id>.json`：每个渠道一个 JSON 配置文件，Unix 权限强制 **0600**（目录 0700，拒绝符号链接，原子写）。权限非 0600 的文件会被拒绝读取。
- `sessions.json`：IM 会话键到 Blora SessionId 的映射。
- 配对存储：待批与已授权记录分文件持久化（0600）。
- 微信上下文 token 与长轮询游标独立持久化：先投递消息再推进游标，避免重启丢消息。

敏感字段支持环境变量覆盖（适合无头服务器，不必写进 JSON）：

| 平台 | 环境变量 |
| --- | --- |
| 微信 | `BLORA_WEIXIN_TOKEN`、`BLORA_WEIXIN_ACCOUNT_ID`、`BLORA_WEIXIN_BASE_URL` |
| 飞书 | `BLORA_FEISHU_APP_ID`、`BLORA_FEISHU_APP_SECRET`、`BLORA_FEISHU_DOMAIN`（`feishu`/`lark`） |
| 企业微信 | `BLORA_WECOM_BOT_ID`、`BLORA_WECOM_SECRET` |
| BlueBubbles | `BLORA_BLUEBUBBLES_SERVER_URL`、`BLORA_BLUEBUBBLES_PASSWORD` |
| QQ | `BLORA_QQ_APP_ID`、`BLORA_QQ_APP_SECRET`、`BLORA_QQ_BASE_URL`（通常无需改）、`BLORA_QQ_TOKEN_URL`（可选，单独覆盖凭证接口地址）、`BLORA_QQ_EXTRA_INTENTS`（可选，默认 `group_member,interaction`；设 `none` 关闭扩展事件探测） |
| SnowLuma | `BLORA_SNOWLUMA_TOKEN`、`BLORA_SNOWLUMA_BASE_URL`、`BLORA_SNOWLUMA_WEBSOCKET_URL`、`BLORA_SNOWLUMA_CONNECTION_MODE`（`websocket`/`websocket-reverse`/`http-sse`/`http-webhook`） |

## 使用入口

### 1. CLI（`blora channels`）

daemon 在线时优先走 HTTP API 实时热生效；daemon 未运行时 `list` / `add`（非扫码）/ `start` / `stop` / `enable` / `disable` / `pairing` 直接读写本地 0600 配置并提示启动后生效。

```bash
# 查看渠道与运行状态（凭证始终脱敏显示）
blora channels list

# 微信：扫码登录（终端打印 Unicode 二维码，自动落盘并启动）
blora channels add weixin

# 飞书：扫码免填 App ID 创建并授权应用（推荐，自动识别 feishu / lark）
blora channels add feishu --qr

# 飞书：或使用已有自建应用的 App ID / Secret
blora channels add feishu --app-id cli_xxx --app-secret xxx --domain feishu

# 企业微信 AI Bot
blora channels add wecom --bot-id <botId> --secret <secret>

# QQ 官方机器人（QQ 群聊 @机器人 + QQ 单聊私聊；群策略默认 disabled，这里开启 mention）
blora channels add qq --app-id <AppID> --app-secret <AppSecret> --group-policy mention
# QQ 沙箱环境联调（domain=sandbox）：
# blora channels add qq --app-id <AppID> --app-secret <AppSecret> --domain sandbox --group-policy mention

# SnowLuma（QQ OneBot v11）：部署（需 --yes-consent 同意其 EULA 与隐私政策）
blora snowluma deploy --yes-consent
blora channels add snowluma --deploy --yes-consent
# SnowLuma 托管管理：status / start / stop / restart / upgrade / rollback / logs / uninstall
blora snowluma status
# 已有 SnowLuma 实例手动添加：
blora channels add snowluma --token <accessToken> --connection-mode websocket --websocket-url ws://127.0.0.1:3001/
# http-sse / http-webhook / websocket-reverse 模式详见 docs/operations/snowluma-deploy.md

# iMessage（BlueBubbles Server 需运行在一台 Mac 上）
blora channels add bluebubbles --server-url http://127.0.0.1:1234 --password <密码>
# 跨机且 daemon 只绑了 127.0.0.1 时，可单独开放 webhook 监听：
# blora channels add bluebubbles --server-url http://192.168.1.5:1234 --password <密码> \
#   --webhook-listen 0.0.0.0:8765 --webhook-base-url http://192.168.1.20:8765

# 微信重新扫码（更新凭证） / 飞书重扫可在 TUI 或重新 add
blora channels qr-weixin --id <已有微信渠道ID>

# 启停、重启、启停自动拉起、删除（删除需 --yes）
blora channels start <id>
blora channels stop <id>
blora channels restart <id>
blora channels enable <id>
blora channels disable <id>
blora channels remove <id> --yes

# 配对管理
blora channels pairing list [--channel <id>]
blora channels pairing approve <渠道ID> <配对码或用户ID>
blora channels pairing revoke <渠道ID> <用户ID>

# 群聊授权管理（群 ID 为平台 OpenID，例如 QQ 的 group_openid）
blora channels groups list [--channel <渠道ID>]
blora channels groups approve <渠道ID> <群ID> [--scope authorized|all]
blora channels groups scope <渠道ID> <群ID> all
blora channels groups revoke <渠道ID> <群ID>
```

通用选项：`--id`、`--name`、`--workspace`、`--dm-policy`、`--group-policy`、`--allowed-user`（可重复或逗号分隔）、`--allow-all-users`。

### 2. TUI `/settings` 设置里的「渠道」分页

渠道配置已并入 TUI 正式的 `/settings` 多页设置弹窗，成为顶部第 7 个标签「**渠道**」（不再需要面对原来那个独立的大表单弹窗）：

- **打开方式**：输入 `/settings` 后用 `Tab` / `Shift+Tab`（或鼠标点击顶部标签）切到「渠道」；直接输入 `/channels`（别名 `/im`）会**直接打开设置并定位到「渠道」页**。
- **操作风格**：以列表 + 明确的中文操作菜单 + 分步向导为主，不堆叠快捷键：
  - **渠道列表**：每行一个渠道，显示状态标记（在线 `●`、停止 `○`、异常 `!`、连接中用星动画）、名称/平台与状态摘要；QQ 渠道行尾额外显示平台权限摘要（如「权限 X 可用 · Y 不可用 · Z 未检测」）。`↑↓`（或 `j`/`k`、鼠标点击）选择，`Enter` 打开该渠道的「管理菜单」，底部只显示一行当前可用的按键提示。
  - **管理菜单（`Detail`）**：上方显示脱敏摘要（平台、名称、平台权限摘要、权限模式、私聊/群策略、工作区、密钥预览），下方是纵向菜单项：「启动渠道 / 停止渠道」「编辑渠道」「重新扫码 / 扫码建应用」（按平台显示）「查看平台权限」（QQ 或有权限数据的渠道）「私聊授权管理」「删除渠道」「返回渠道列表」。删除会进入二次确认菜单，默认选中「取消」。
  - **平台权限列表页（`Permissions`）**：在详情菜单选择「查看平台权限」进入，逐项展示状态图标与标签（`✓` 可用、`✕` 不可用、`?` 未检测、`—` 已关闭）、中文名称、权限码与底部选中项详情；`↑↓` 浏览、`r` 刷新、`Esc` 返回详情。
  - **新增渠道**：按 `a`（或点底部「+ 新增渠道」）出现 6 个平台的简明选择页；微信直接进扫码二维码页，飞书先选「扫码创建（推荐）」或「手动填写凭证」，企微/iMessage/QQ 进入精简表单。
  - **精简编辑表单**：默认只显示名称、ID、工作区、权限模式、私聊策略、群聊开关和该平台核心凭证等少量常用字段（「群聊开关」只区分关闭/开启，具体哪些群能用统一去「群聊授权」页设置）；白名单等兼容项收在默认折叠的「高级设置（白名单等，一般不用改）」里。`Enter` 编辑当前文本字段（再次 `Enter` 确认输入），`Ctrl+S` 保存并热应用。密钥留空即保持原值，绝不把掩码当新值提交。
  - **内嵌二维码**：Unicode 半块大二维码（自带白边）+ 统一星动画 `spinner(tick)` 与中文状态提示；过期自动刷新，成功后自动刷新列表并显示「渠道添加成功」。
  - **群权限页（图形化开关）**：列表页按 `g` 或点底部「群聊授权」进入，每个群一张双行卡片：
    - 已开启的群直接显示分段开关胶囊 `● 所有人可用` / `○ 仅私聊授权成员`，鼠标点击对应胶囊（或键盘 `m` / `←→`）即可切换，立即生效；点「移除」或按 `x` 关闭该群授权。
    - 待批准群提供两个明确按钮：`[ 批准：所有人可用 ]` 与 `[ 批准：仅私聊授权成员 ]`；键盘 `Enter`（或底部「批准为所有人可用」）默认批准为所有人可用，按 `a` 批准为仅私聊授权成员。
    - 页面顶部直接提示：群成员报「尚未完成私聊授权」时，选「所有人可用」即可（工具审批仍限私聊授权用户）。
  - **私聊用户（配对与授权）**：分为「待批准私聊请求」「已授权用户」两栏，显示昵称与脱敏 ID，每行右侧直接提供 `[ 批准 ]` / `[ 撤销 ]` 按钮；`←→` 或 `b` 切换焦点分区，`Enter` 批准选中待批用户，`x` 撤销选中已授权用户，`Esc` 返回渠道列表。
  - **底部可点击快捷按钮栏**：内容区下方常驻一行药丸按钮（鼠标直接点击，悬停高亮），按钮与键盘快捷键走同一处理逻辑：
    - 列表页：`[ + 添加渠道 ] [ 私聊授权 ] [ 群聊授权 ] [ 刷新 ]`；群权限页：`[ 批准为所有人可用 ] [ 批准为仅授权用户 ] [ 移除选中 ] [ 返回 ]`（无待批申请时批准按钮自动置灰）；编辑表单：`[ 保存 (Ctrl+S) ] [ 取消返回 ]`（鼠标点保存等价于 `Ctrl+S`）。
    - 二维码页：`[ 重新获取二维码 ] [ 返回列表 ]`；配对页：`[ 批准选中待批 ] [ 撤销选中授权 ] [ 刷新 ] [ 返回列表 ]`（对应列表为空时按钮自动置灰且不可点击）。

### 3. Web 图形设置界面（推荐桌面/浏览器用户使用）

Web 界面内置了正式的图形「设置」窗口（左侧分类栏 + 右侧卡片式面板），IM 渠道作为其中一个分类，全程鼠标可完成配置：

- **打开方式**（三处均可）：
  - 聊天页顶栏右侧的齿轮「**设置**」按钮（`#baSettingsBtn`）。
  - 输入框右侧 `＋`（更多操作）弹出菜单中的「**IM 渠道设置**」。
  - 斜杠命令 `/settings`（或 `/channels`、`/im`，直接进入 IM 渠道分类）。
- **渠道列表页**：每个渠道一行卡片，实时显示平台徽标、状态胶囊（运行中 / 启动中·带星动画 / 重连中 / 异常原因 / 已停止）、脱敏账号与密钥预览；右侧提供编辑图标按钮与图形化启动/停止开关；重启与删除位于编辑页底部，重新扫码在编辑页凭证区，私聊/群聊授权在对应子页。QQ 渠道卡片还显示「平台权限」摘要与「查看权限」展开区，可展开查看全部可用/不可用/未检测/已关闭权限及详情。
  - **状态无感自动刷新**：列表与配对页每 5 秒后台静默拉取一次状态；当渠道卡片集合未变化时**只就地更新状态胶囊、异常文案、权限摘要与已展开权限面板、不重绘按钮**，展开状态在刷新间保持，且鼠标正在页面上移动/点击或窗口在后台标签页时自动暂停，不打扰操作。
- **添加渠道**：点击右上角「＋ 添加渠道」进入六平台卡片选择页（微信、飞书、企业微信、iMessage、QQ 官方机器人、SnowLuma），扫码渠道直接进入二维码页，其余进入分区表单；QQ 表单提供 AppID、AppSecret（密码框留空保留原值）与「沙箱环境调试」勾选项。
- **扫码二维码**：由后端用本地 `qrcode` crate 生成 **SVG** 返回（`qrSvg` 字段，附带原始 `qrUrl` 与复制链接按钮），280px 白底卡片内嵌展示，绝不经第三方二维码服务；二维码下方显示**有效期倒计时与剩余进度条**，状态每 2s 轮询更新，二维码刷新后倒计时同步重置，成功后自动刷新列表并返回。
- **编辑表单**：按「基础信息 / 接入凭证 / 访问控制」三张卡片分组，工作区、白名单、群 ID 等低频项收进可折叠的「高级选项」（QQ 渠道在「接入凭证」下方额外显示只读「QQ 平台权限」卡片）；密钥输入框为密码类型（可点「显示」临时查看新输入内容），编辑时占位提示已有的脱敏预览，**留空提交 null 由后端保留原密钥**，不会把掩码当新密钥写回。`open` 策略未勾选「允许所有用户」时前端会拦截并高亮该勾选框、平滑滚动到对应位置；勾选后高亮自动消除。群策略下方按平台给出简短策略提示。
- **配对审批**（「私聊授权」子页）：支持在待批准卡片上点「批准该用户」，或在顶部选择渠道输入 8 位配对码批准；已授权用户可随时「撤销授权」。
- **鉴权**：沿用页面同源会话与 CSRF 头；若 daemon 开启访问令牌且返回 401，页面会显示明确的中文登录提示。
- **星动画**：所有加载、连接中、保存中、扫码等待状态统一使用与 TUI 完全一致的 20 字符星序列（`✦ ✧ … ✽` 往返），与 `crates/blora-tui/src/view/text_helpers.rs` 的 `spinner(tick)` 同源。

### 4. HTTP 管理 API 与 Webhook

- **管理 API**（`/api/channels*`，在 `daemon_mode` 下自动受 `gateway_auth` 的 `Authorization: Bearer <control_token>` 保护；返回视图对 `token`/`appSecret`/`secret`/`password` 脱敏，更新时省略或留空密钥会自动保留原密钥）：
  - 群授权：`GET /api/channels/groups?channelId=` 返回 `{pending, approved}`；`POST /api/channels/groups`（`{channelId, groupId, memberScope}`）批准/添加群；`POST /api/channels/groups/scope`（`{channelId, groupId, memberScope}`）切换成员范围；`POST /api/channels/groups/revoke` 撤销。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/channels` | 列出所有渠道配置（脱敏）与实时状态（含 `platformPermissions` 与按群 `groupPermissions`） |
| POST | `/api/channels` | 新增渠道（`ChannelConfig` JSON），校验、0600 落盘并按 `enabled` 热启动 |
| GET / PUT / DELETE | `/api/channels/{id}` | 查询 / 更新并热重启 / 停止并删除渠道 |
| POST | `/api/channels/{id}/start`、`/stop`、`/restart` | 单渠道生命周期控制 |
| GET | `/api/channels/pairing?channelId=` | 查询待批与已批准配对列表 |
| POST | `/api/channels/pairing/approve` | body `{channelId, code}` 或 `{channelId, codeOrUser}` |
| POST | `/api/channels/pairing/revoke` | body `{channelId, userId}` |
| POST / GET | `/api/channels/weixin/qr/start`、`/api/channels/weixin/qr/{loginId}` | 微信扫码登录状态机（支持 `scaned_but_redirect` 跳转、过期自动刷新二维码、超时上限） |
| POST / GET | `/api/channels/feishu/onboard/start`、`/api/channels/feishu/onboard/{loginId}` | 飞书扫码建应用（`init`/`begin`/`poll`，识别 `tenant_brand` 自动选 `lark`/`feishu`，自动写入扫码人 `open_id` 到初始 `allowedUsers`） |

- **SnowLuma 部署 API**：`/api/snowluma/deploy/*`（安装/查询/取消/启停/升级/回滚/卸载/日志/测试连接，见 `docs/operations/snowluma-deploy.md`）。
- **SnowLuma 回调**（`/webhooks/snowluma/{channel_id}/{token}`）：支持 GET WebSocket 升级（反向 WS）与 POST 事件上报；路径 token 为 `hex(HMAC_SHA256(accessToken,"snowluma-webhook"))`，上报若带 `X-Signature` 则校验 `sha1=HMAC_SHA1(accessToken, body)`。
- **BlueBubbles 回调**（`/webhooks/bluebubbles/{channel_id}/{token}`）：不经过 Bearer 鉴权，但路径 `token` 必须常量时间等于 `hex(HMAC_SHA256(password, "bluebubbles-webhook"))`，错误返回 401；body 上限 1MB（超限 413）；响应带 `Cache-Control: no-store` 且不落完整 URI 日志。渠道启动时自动在 BlueBubbles Server 注册回调 URL（复用相同 URL、清理指向本渠道旧 token 或含明文 `password=` 的历史 webhook），停止或删除渠道时自动 `DELETE` 注销。若配置了 `webhookListen`，会额外起一个只含 webhook 与健康检查路由的独立 HTTP 监听。

## 各平台配置步骤与已知限制

### 个人微信（`weixin`）

1. 确保 daemon 已启动（`blora daemon start`），执行 `blora channels add weixin` 扫码确认。
2. 扫码成功后自动保存 `accountId`、`token`、`baseUrl` 并热启动长轮询，扫码人 `ilink_user_id` 自动加入初始 `allowedUsers`。私聊发送第一条非白名单消息会触发配对流程。
   扫码后 `allowedUsers` 已包含机主本人，因此其他微信好友私聊默认会被静默忽略；如需让其他家人/同事通过配对码接入，可在渠道配置中清空 `allowedUsers`（保留 `dmPolicy: "pairing"`）后由管理员审批。
3. 长连接参数对齐 iLink 协议（`iLink-App-Id: bot`、客户端版本 `131584`、`context_token` 关联会话）。若带 `context_token` 发送返回 `-14`/`-2` 会话类错误，自动去掉 token 重发一次并在成功后清除旧 token。
4. 若长轮询返回 `-14`，渠道进入 `error` 状态并提示重新扫码（不会盲目重连刷屏）。

**已知限制**：iLink bot 主要面向 **1v1 私聊**（`groupPolicy` 默认 `disabled`）；本批为文本 + typing 交互，图片/文件 CDN 上下行接口预留到后续批次；微信端发送有 1.5s 气泡间隔与 1800 字安全切分。

### 飞书 / Lark（`feishu`）

- **扫码建应用（推荐）**：`blora channels add feishu --qr` 或在 `/channels` 表单里按 `Ctrl+Q`。扫码后自动拿到 `client_id`/`client_secret`，按 `tenant_brand` 自动配置 `feishu` 或 `lark` 域名，并把扫码人 `open_id` 写入初始 `allowedUsers`。
- **手动配置自建应用**：`blora channels add feishu --app-id ... --app-secret ...`。需在开发者后台为应用开启**机器人**能力，并在事件订阅中选择**长连接**模式、订阅 `im.message.receive_v1` 消息事件，开通 `im:message`、`im:message:send_as_bot`（及卡片回调相关权限）后发布应用版本。
- 群内默认需要 `@机器人`（`requireMention = true`，群策略需配 `groupPolicy: mention` 或 `allowlist`）；机器人自身消息（`sender_type = app`）会被过滤以防回环。
- 回复采用流式消息编辑（约 0.8s 刷新预览光标，结束后去掉光标并补发超长分片）；带 Markdown 的内容以原生支持 `md` 标签的 `post` 消息发送，被拒时自动降级纯文本；被撤回/不存在的锚点（`99992354` 等）自动降级新发；话题内通过真实 `message_id` 做 `reply` + `reply_in_thread=true`，不使用不被支持的 `receive_id_type=thread_id`。
- 同一 `app_id` 在同一进程内做单实例互斥锁，避免两个渠道实例互踢长连接。

### 企业微信 AI Bot（`wecom`）

1. 在企业微信管理后台创建 AI Bot 获取 `botId` 与 `secret`，执行 `blora channels add wecom --bot-id ... --secret ...`。
2. 连接 `wss://openws.work.weixin.qq.com` 后发送 `aibot_subscribe` 订阅握手（附稳定随机 `device_id`），握手 `errcode=0` 后标记在线，每 30s 发送应用层心跳。
3. 回复优先用回调关联的 `req_id` 走 `aibot_respond_msg` 被动回复（`markdown` 格式）；关联 `req_id` 过期、返回错误或 5s 未确认时自动降级为 `aibot_send_msg` 主动发送。
4. 每会话 30 条/分钟保护（默认最小间隔约 2.05s），单条 4000 字上限。凭证在其他实例被踢下线（互踢）时返回不可重试错误并停止自动重连，避免两个实例互相抢连。

### iMessage / BlueBubbles（`bluebubbles`）

1. **前置条件**：准备一台 Mac，安装并运行 [BlueBubbles Server](https://bluebubbles.app/)，登录 Apple ID 并保持 Messages 正常收发。Blora daemon 可以跑在这台 Mac 本机，也可以跑在局域网/内网另一台能访问该 Mac 的机器上。
2. **网络与回调地址**：
   - **同机运行**（Blora 与 BlueBubbles 在同一台 Mac）：直接用默认配置即可，`webhookBaseUrl` 缺省使用 daemon 地址（`http://127.0.0.1:<port>`）。
   - **跨机运行**：BlueBubbles Server 必须能通过 HTTP 访问到 Blora 的 webhook。若 Blora daemon 只监听 `127.0.0.1`，最省事的办法是给渠道设置 `webhookListen`（如 `"0.0.0.0:8765"`）并把 `webhookBaseUrl` 设为 `http://<Blora机器可达IP>:8765`（也可把 daemon 本身绑定到局域网/Tailscale 地址并在 `webhookBaseUrl` 中指向它）。
3. **增强能力（可选）**：在 BlueBubbles Server 中启用 Private API 并连接好 Mac Helper 后，渠道会自动开启发送方“正在输入…”指示与已读回执；未启用 Private API 时静默降级，不影响收发。
4. **群聊**：群 `chatGuid`（含 `;+;`）严格原样使用，绝不按参与者反查私聊以免发错群；群策略默认 `disabled`，开启 `groupPolicy: "mention"`（也可配 `groupAllowedIds` 限定具体群 GUID）后匹配文本中包含 `blora`（或自定义 `mentionPatterns`）的消息；`groupPolicy: "allowlist"` 则还要求发言人在 `allowedUsers` 或已批准配对名单中。
5. **消息样式**：iMessage 不支持消息编辑，回复按空行自然段拆成多条气泡发送（单泡 ≤4000 字，不带 `(1/3)` 编号后缀），发送前轻量剥离 Markdown 标记但保留裸 URL 以便 iMessage 自动生成链接预览。

### QQ 官方机器人（`qq`）

采用 **QQ 开放平台官方机器人接口**（非第三方协议/QQ 号外挂，参考官方文档 <https://bot.q.qq.com/wiki/develop/api-v2/>），同一 `AppID` 即可同时覆盖 **QQ 群聊 @机器人** 与 **QQ 用户私聊机器人（C2C）**。

1. **接入准备（q.qq.com 控制台）**：
   - 在 [QQ 开放平台](https://q.qq.com/) 注册开发者并创建机器人，在「开发管理 / 开发设置」取得 **AppID** 和 **AppSecret（ClientSecret）**（旧版静态 Token 鉴权官方已弃用，Blora 使用官方 `access_token` 鉴权）。
   - 为机器人开通 **QQ 群聊** 与 **单聊（C2C）** 对应能力/权限（QQ 侧部分能力需要平台审核或实名认证；未开通时连接网关会收到关闭码 `4013`/`4014`）。
   - 在控制台「开发设置 → IP 白名单」填入 **运行 Blora daemon 机器的公网出口 IP**（纯出站 WSS + HTTPS，不需要公网域名或入站端口，但调用正式 OpenAPI 校验来源 IP）。
   - **正式 vs 沙箱**：正式环境 OpenAPI 基础地址为 `https://api.bot.qq.com`（WSS 接入点由 `GET /gateway` 动态返回，默认 `wss://api.bot.qq.com/websocket/`）。开启「沙箱环境」（`domain: "sandbox"`）后改用官方沙箱接口与网关 `https://sandbox.api.sgroup.qq.com`；若机器人未提交上线审核已下架，正式网关可能返回 `4914`，需先在沙箱联调或完成上线审核。
2. **凭证与连接**：
   - 启动时向**固定凭证接口** `https://bots.qq.com/app/getAppAccessToken`（`{"appId", "clientSecret"}`，**正式与沙箱环境共用此地址**，不能用沙箱域名请求凭证，否则会报 `HTTP 404 code=11001 不支持的调用`）换取 `access_token` 并缓存（兼容 `expires_in` 为字符串或数字），REST 请求携带 `Authorization: QQBot <token>`。只有业务接口（`/gateway`、`/v2/...`）区分正式 `https://api.bot.qq.com` 与沙箱 `https://sandbox.api.sgroup.qq.com`。一般无需设置 `baseUrl`；仅当自定义 `baseUrl` 指向测试服务时默认连带使用 `{baseUrl}/app/getAppAccessToken`，也可用环境变量 `BLORA_QQ_TOKEN_URL` 单独指定凭证地址。
   - WebSocket 先收 `op=10` Hello，发送 `op=2` Identify（`token: "QQBot <access_token>"`）。基础订阅始终包含 `1 << 25` `GROUP_AND_C2C_EVENT`（群聊 @ 与 C2C 单聊），并默认同时探测 `1 << 24` `GROUP_MEMBER_EVENT`（群成员加入/退出、入群申请）与 `1 << 26` `INTERACTION`（消息按钮/快捷菜单互动）；可用环境变量 `BLORA_QQ_EXTRA_INTENTS` 调整（`group_member`、`interaction`，或 `none` 关闭扩展探测）。若平台因未开通对应事件权限返回关闭码 `4014`，适配器会自动缩窄/逐位探测 intent 并回退到 `1 << 25` 基础订阅继续运行，同时在日志与渠道状态 `lastError` 中提示申请权限；**未申请也能正常使用群聊与单聊基础能力**。权限申请通过后重启渠道（或重启服务）即自动启用扩展事件，无需改代码。支持心跳 `op=1`/`op=11`、`op=6` Resume 断线补发、`op=7` 网关要求重连，以及 `op=9` 会话失效自动重登。
   - 收到 `40011027`（AccessToken 无效/过期）或 HTTP 401 时自动作废缓存重新换取 `access_token`，并**用完全相同的 `msg_id` 与 `msg_seq` 幂等重试一次**。
   - 启动/重连时自动同步 QQ 斜杠命令面板（`GET/POST/PUT /v2/panels`）：为单聊与群聊各维护一个全局（`target_type=all`）Blora 指令面板（remark=`blora-agent-commands-v1`），注册 `/help`、`/status`、`/stop`、`/new`、`/approve`、`/deny`，群聊额外注册 `/group`；点击后填入聊天输入框即可执行。面板接口未开通或无权限时仅记录告警，不影响消息收发。
3. **群聊与私聊权限策略**：
   - **群聊**：`GROUP_AT_MESSAGE_CREATE`（群里 @ 机器人）`mentioned_bot` 恒为 `true`，走正常消息处理；`GROUP_MESSAGE_CREATE`（全量群消息）在 `mentions[].is_you=true` 时同样走消息处理，否则作为 `ChannelEvent::GroupObserved` 进入群时间线/唤醒门控（未开通 QQ 群聊全量消息权限时收不到该事件，会自动降级为仅基于 @ 消息积累上下文）。`groupPolicy` 默认 `disabled`，群聊使用请设为 **`mention`**（@ 即可对话，也可配 `groupAllowedIds` 限定 `group_openid`）。
   - **QQ 单聊（C2C）**：响应 `C2C_MESSAGE_CREATE`，走标准 `dmPolicy`（默认 `pairing`，陌生人收到 8 位配对码，管理员用 `blora channels pairing approve` 或 Web/TUI 批准）。会话运行模式为 `Mode::Agent`。
   - **ID 说明**：QQ 官方 OpenAPI 返回的是 OpenID 而不是 QQ 号——群 ID 是 `group_openid`（32 位左右的字符串），发言人在群内标识是 `member_openid`，私聊用户标识是 `user_openid`，白名单与群白名单均填对应 OpenID。群内会话按 `(group_openid, member_openid)` 隔离成员上下文。
   - 消息去重按 `id` + `message_scene.ext` 中的 `msg_idx` 去重，并自动过滤机器人自己（`author.bot = true`）与「戳一戳」（`message_type = 104`）消息。
   - **群资料与群状态事件**：群聊首次收到消息时调用 `GET /v2/groups/{group_openid}/info`（缓存 10 分钟）取 `group_name` 与 `group_member_num`，连同发送者 `author.member_role`（`member`/`admin`/`owner`）写入 `<im-meta>` 与会话 IM 上下文。网关在 `1<<25` 下推送的 `GROUP_ADD_ROBOT` / `GROUP_DEL_ROBOT`、`GROUP_BOT_RECV_SCOPE_CHANGE`、`GROUP_BOT_PROACTIVE_MSG_CHANGE`、`GROUP_BOT_PERMISSION_CHANGE`、`GROUP_MEMBER_ROLE_CHANGE`、`FRIEND_ADD` / `FRIEND_DEL`（含 `scene` / `scene_param`）、`C2C_MSG_RECEIVE` / `C2C_MSG_REJECT`、`SUBSCRIBE_MESSAGE_STATUS` 会按结构化字段记录日志（旧事件 `GROUP_MSG_RECEIVE` / `GROUP_MSG_REJECT` 官方已下线并合并到 `GROUP_BOT_RECV_SCOPE_CHANGE`）；机器人进出群与群成员变动会清空该群资料缓存，下条消息重新拉取最新群名与成员数。
   - **扩展事件（`1<<24` / `1<<26`，未开通自动降级）**：
     - `1<<24` `GROUP_MEMBER_EVENT`：`GROUP_MEMBER_ADD` / `GROUP_MEMBER_REMOVE` 记录结构化日志（`group_openid`、`member_openid`、`user_openid`、`timestamp` 等）并使群资料缓存失效；`GROUP_JOIN_REQUEST` 记录 `join_request_id`、申请人、来源、验证信息、风险提示与自动审批策略 ID（仅记录日志，不自动审批；官方要求机器人是群管理员才能收到）。
     - `1<<26` `INTERACTION`：收到 `INTERACTION_CREATE` 后，`type=11`（消息按钮回调）与 `type=12`（单聊快捷菜单）会立即调用 `PUT /interactions/{interaction_id}`（`{"code":0}`）回应，避免客户端一直 loading，并转换为入站消息交给 Agent（群聊场景 `chat_id=group_openid`、`user_id=group_member_openid`，私聊场景 `chat_id/user_id=user_openid`，`message_id` 与被动回复锚点为互动事件 ID，可直接被动回复）；`type=13` 消息反馈、`14` 清空会话、`15` 故事集、`16` 切换模型、`18/19` 授权等仅记录结构化日志，无需回应。同一 `interaction_id` 只回应一次。
   - **平台权限可视化（渠道级 + 群级）**：QQ 适配器通过 `QqPermissionTracker` 汇总网关协商结果、OpenAPI 错误码、群 `bot_state` 接口（`GET /v2/groups/{group_openid}/bot_state`）与实时事件，写入 `ChannelStatusInfo.platformPermissions`（渠道级数组）与 `ChannelStatusInfo.groupPermissions`（按 `group_openid` 索引的数组）；`GET /api/channels`、`GET /api/channels/{id}` 与 `GET /api/channels/qq/status` 均返回这些字段（空值时也返回 `[]` / `{}`）。
     - 每项权限包含 `id`、`label`、`status`、`detail`、`code`；`status` 取值：`available`（可用）、`unavailable`（不可用，如网关 4014 或接口返回权限错误码）、`unknown`（未检测，尚未拿到数据）、`disabled`（已通过 `BLORA_QQ_EXTRA_INTENTS` 等配置关闭）。
     - 渠道级权限覆盖：基础群聊/C2C 事件 `1<<25`、群成员事件 `1<<24`、互动事件 `1<<26`、群聊全量消息、主动消息、富媒体、Markdown、消息按钮/键盘、群资料查询、群成员列表/详情（内邀能力）、入群申请审批、群管理权限（移除成员/撤回他人消息/@全体成员）与斜杠命令面板。群级权限覆盖该群的群聊全量消息、群内主动消息、入群申请审批及三项管理员权限。
     - 群内状态在 READY/RESUMED 时同步，并在收到 `GROUP_BOT_RECV_SCOPE_CHANGE`、`GROUP_BOT_PROACTIVE_MSG_CHANGE`、`GROUP_MEMBER_ROLE_CHANGE`、`GROUP_BOT_PERMISSION_CHANGE`、`GROUP_MESSAGE_CREATE`、`GROUP_JOIN_REQUEST` 时实时更新；发送或接口调用遇到 `11253`、`304037`、`40034127`、`40034105`、`40054013`、`40054009`、`40034143`、`40034144`、`40064007`、`40064008`、`40093005`、`40103006` 等错误码时，对应权限项会转为 `unavailable` 并附带原因。
     - 展示入口：TUI 设置「渠道」列表/详情/「查看平台权限」列表页与「群聊」页、Web 设置渠道卡片（展开查看）与 QQ 编辑表单及 Group 页、CLI `blora channels list/status`（权限摘要列 + 明细）与启停/重启输出。`permissionMode` 表示 Agent 工具审批策略，与这里的「平台权限」不同。在 QQ 开放平台新申请权限后需重启渠道或重启 daemon，适配器才会重新执行完整 intent 探测。
6. **回复方式与官方限制**：
   - **发消息地址**：群聊 `POST /v2/groups/{group_openid}/messages`，私聊 `POST /v2/users/{user_openid}/messages`。所有 QQ 出站消息统一经过富文本管线：输入仍为 Markdown 字符串，含 Markdown 语法或 `@` 时优先尝试 `msg_type: 2`（`markdown.content`），失败自动降级为 legacy `<@id>` 文本、纯 `@昵称` 标签或纯文本 `msg_type: 0`；`<@openid>` 转为 `<qqbot-at-user id="..." />`，`<@all>` 仅在群配置 `allowAtAll=true` 时转为 `<qqbot-at-everyone />`，否则移除。`![说明](工作区路径或URL)` 会读取/下载图片（工作区路径经 canonicalize 限制在工作区内；远程 URL 限 5MB / 15s）并上传 `POST /v2/groups/{group_openid}/files` 后以 `msg_type: 7` 发送；`[文件名](工作区路径)` 以同样方式上传文件（上限 20MB）；读取/上传失败会记录到返回结果的 `failures` 并降级为文本，不阻断后续内容。配置了渠道 `arkTemplateId` 时可尝试 `msg_type: 3` Ark 卡片，失败回退 Markdown/文本。单条文本按段落切分（单段 ≤1600 字，避免触发 `40054007` 超长限制）。
   - **被动回复优先**：携带用户消息 `msg_id` 并自动递增 `msg_seq`（官方限制：单聊每条消息 60 分钟内最多被动回复 4 次、群聊默认 5 次，本框架保留 1 次余量给后续交互）。当遇到 `msg_id` 过期/无效/被动回复次数耗尽（`40034005`、`304103`、`40034128`、`40034024` 等），或长任务跑完后 `msg_seq` 已用满，**自动去掉 `msg_id` 转为官方主动消息发送兜底**。
   - **主动消息注意**：主动消息受 QQ 官方频控（如单关系维度 20 条/分钟、1000 条/天）与用户「允许接收主动消息」开关限制；若用户关闭推送返回 `40054013`（用户拒收）或群未开启主动发言开关返回 `40034105`，不会无限重试。部分场景禁发 URL（`40054010`）时会自动剔除裸链接重试一次。
   - **不支持编辑/群聊流式**：QQ 群消息不支持流式参数与消息原地编辑，因此默认等 Agent 完整生成后再分段发送；私聊任务执行期间会节流发送官方「输入中」状态（`msg_type = 6` `input_notify`）。需要工具审批时回复 `/approve` 或 `/deny`。
   - **富上下文入站**：用户发来的图片/视频/文件附件 URL（自动补全 `https:` 前缀）、文件名、MIME 类型、宽高与大小，以及语音消息的 `asr_refer_text` 转写文本、`voice_wav_url` 转码地址、结构化卡片（`ark_data` 的类型/标题/描述/链接/来源/标签/昵称/地址）、引用消息（`message_type=103`，含嵌套 `msg_elements`）正文都会整理进提示文本交给 Agent，Agent 可按需在工作区下载或分析。
6. **常见报错排查**：
   - `code=100016`（获取凭证失败）：AppID 或 AppSecret 填错，或复制时带了空格/换行。
   - `code=100007` / `10004`：AppID 无效或机器人已被封禁/删除。
   - WS 关闭码 `4013` / `4014`：基础群聊/单聊事件权限未开通（若仅扩展 intent `1<<24`/`1<<26` 被拒，Blora 会自动降级到 `1<<25` 并继续运行，只在日志与渠道状态 `lastError` 中提示到 q.qq.com 申请；只有基础 intent 也被拒绝时才停止自动重连并给出中文指引）。
   - WS 关闭码 `4914` / `4915`：机器人已下架仅沙箱可用（勾选沙箱环境）/ 已被封禁（去 q.qq.com 查看处罚）。
   - 频道场景兼容：代码也能解析 `AT_MESSAGE_CREATE` / `DIRECT_MESSAGE_CREATE` 并回复到 `/channels/{channel_id}/messages`，但默认不订阅频道 intent；需要时可自行扩展 intents。

### SnowLuma（`snowluma`）

SnowLuma 通过 OneBot v11 把 QQ 原生客户端会话接入 Blora，支持 QQ 数字群号与 QQ 号直接作为会话 ID（无需官方开放平台 OpenID 映射），并支持**部署向导**和**手动连接已有实例**两种路径：

- **部署向导**：Web 设置左侧「SnowLuma 部署」提供 7 步图形向导（环境检测 → 安装选项与 EULA/隐私政策同意 → 连接模式与渠道配置 → 下载 SHA-256 校验与解压安装 → 启动与 WebUI 密码展示 → QQ 登录与 OneBot 测试 → 完成），并在管理面板提供启停、升级/回滚、日志与卸载。Blora 会托管 SnowLuma 子进程（或使用 Docker），自动生成符合 SnowLuma schema 的 `config/onebot.json` 和对应 Blora 渠道。详细说明见 [`docs/operations/snowluma-deploy.md`](snowluma-deploy.md)。
- **四种连接模式**：`websocket`（连 SnowLuma `wsServers`）、`websocket-reverse`（SnowLuma `wsClients` 连 Blora 回调路径）、`http-sse`（HTTP 动作 + `<base>/_events` 事件流，支持游标重放）、`http-webhook`（HTTP 动作 + `httpClients` POST 事件上报，校验 HMAC-SHA1 签名）。
- **群聊与私聊**：支持好友私聊、群临时会话（自动带 `group_id`）、群聊 @ 机器人（`mentioned_bot`）与全量群消息 `GroupObserved`（接入 Group 模式的 `observe` / `proactive` 时间线与主动发言）。SnowLuma 渠道在线时与 QQ 官方渠道一样启用「Group 群聊」入口。
- **富媒体与卡片**：支持入站文本、@、引用、图片、语音 URL、视频、文件、`json`/`xml` 卡片、表情、合并转发、markdown、按钮等消息段及 CQ 码格式；出站支持 Markdown、`<@QQ号>` / `<@all>`、图片（URL 或工作区内 `base64://`）、语音/视频段与群/私聊文件上传（`upload_*_file`），媒体失败自动降级文本。
- **防回环与安全**：忽略 `message_sent` 与自发消息，按消息 ID+序号去重；反向/上报回调使用 HMAC-SHA256 路径令牌与可选 HMAC-SHA1 签名校验。

## 群聊实时感知、主动发言与 Group 模式

- **按群三档模式**（管理员在 Web/TUI 的 Group 页面或 `blora channels groups mode/settings` 配置，默认 `mention`）：
  - `mention`：现状，仅 @/回复/命令触发，按成员隔离会话，不记录群消息。
  - `observe`：记录群内实时消息到持久化时间线；BA 仅在被 @/回复/命令时运行，运行时能看到未读时间线上下文；群内共享一个 `Mode::Group` 会话（会话键 `im:{channel}:group:{chat_id}`，话题群保持 thread 共享）。
  - `proactive`：在 `observe` 基础上由唤醒门控决定是否主动叫醒 BA；被叫醒后可调用 `im_send` 主动发言、@ 成员，或输出 `[SILENT]` 保持沉默。
- **时间线与唤醒日志**：保存在 `~/.blora/state.sqlite` 的 `group_messages` / `group_wake_logs` 表（迁移 32，迁移 33 增加 `recalled_at` 撤回状态与发送人索引）。**默认永久保留全部本地消息**（`timelineAutoPrune` 默认关闭，不再自动清理）；如需开启自动清理，可在渠道级设置中打开 `timelineAutoPrune` 并配置保留天数 / 每群最大条数（`0` 表示该项不限制）。可在 Group 页面或 `blora channels groups timeline` 查看/清空；群成员范围 `authorized` 时只记录私聊已授权成员的消息。已撤回消息保留记录但标记 `recalledAt`，时间线中显示为 `[已撤回]`，历史搜索仍可查到。每次唤醒命中/未命中都会写入唤醒日志（trigger/decision/reason/run_id），便于 Group 页面观测调优。
- **唤醒门控（混合式）**：本地规则基线——冷却（`proactiveMinIntervalSecs` 默认 60）、每小时上限（`proactiveMaxPerHour` 默认 3）、免打扰时段（`quietHours` 如 `23:00-08:00`）、关键词（`wakeKeywords`）与别名（`wakeAliases`）大小写不敏感匹配、60 秒内 ≥8 条消息的活跃度阈值、可选随机抽样概率（`wakeSampleProbability` 默认 0），命中后 1 秒防抖合并突发消息。可选轻量判定模型默认关闭，可在渠道级设置默认 `wakeClassifierProvider`/`wakeClassifierModel` 并按群覆盖，复用现有供应商凭据，8 秒超时；错误/超时/非 JSON/缺少字段一律 fail closed（不唤醒）。定时巡场按群 `patrolIntervalSecs` 周期性把未读时间线批量交给 BA，默认 0 关闭。
- **`im_send` 工具**：仅 `Mode::Group` 声明与执行；只允许发到当前群会话绑定的群。参数 `content`（Markdown 字符串）与可选 `reply_to_message_id`；每次调用经过富文本出站管线并受冷却/每小时上限约束（同一 run 内多次调用绕过冷却但仍计入每小时预算）。一次运行中至少成功调用一次后，抑制最终回复文本；未调用时最终文本照常发送（主动运行无 anchor，被 @ 的回复保留引用）。`[SILENT]` 或主动运行空文本不发送任何消息。
- **`im_search_messages` 工具**：仅 `Mode::Group`，只读；搜索本地永久保存的当前群历史消息。参数：`query`（按空白分词，多词 AND 匹配正文）、`sender`（发送人 ID 精确或昵称子串）、`from` / `to`（本地时间或日期范围，支持 `YYYY-MM-DD`、`YYYY-MM-DD HH:MM[:SS]`、RFC3339）、`limit`（默认 20，最大 100）、`order`（`newest` / `oldest`）、`include_recalled`（默认 `true`，设为 `false` 可排除已撤回消息）。返回消息序号、message_id、时间、发送人/ID/角色、正文（超长截断）、附件标记、引用目标及撤回状态。
- **`im_recall` 工具**：仅 `Mode::Group`，非只读；撤回 Blora 之前在本群发送的消息，参数 `message_id` 或 `message_ids`（最多 20 条，来自时间线或 `im_send` 返回）。仅允许撤回 Blora 自己发送的消息（校验本地记录发送者）；平台层通过适配器的 `recall_message` 执行（SnowLuma 调用 OneBot `delete_msg`），成功后本地记录标记 `recalled_at`。平台不支持撤回时返回明确错误；QQ 官方渠道不支持撤回自身消息。接收群撤回通知（SnowLuma `group_recall`）时同步更新本地撤回状态。
- **独立 Group 界面**：仅当 QQ 渠道 `online` 时显示入口（Web 侧栏「Group 群聊」与智能体模式选择中的 Group 选项；TUI 设置「群聊」分页与模式选择器 Group 选项）。页面只做监控与配置：只读群列表/状态（批准/成员范围仍在 IM 渠道设置的「群聊授权」中管理）、平台权限（群内）展示、持久化时间线、唤醒日志、群模式与主动发言/唤醒配置、判定模型覆盖、渠道级默认设置与时间线保留/清空。QQ 渠道未开通群聊全量消息权限时页面会显示诊断提示，此时 observe/proactive 仍可基于被 @ 的消息积累上下文。
- **CLI**：`blora channels groups mode <channel> <group> <mention|observe|proactive>`、`blora channels groups settings <channel> <group> [--mode ...] [--min-interval-secs N] [--max-per-hour N] [--quiet-hours HH:MM-HH:MM] [--wake-keyword K]... [--wake-alias A]... [--allow-at-all true|false] [--sample-probability P] [--classifier-provider P] [--classifier-model M] [--patrol-interval-secs N]`、`blora channels groups timeline <channel> <group> [--limit N] [--before-seq S] [--clear]`、`blora channels groups logs [--channel C] [--group G] [--limit N]`。
- **隐私与存储**：时间线与唤醒日志仅保存在本地 `state.sqlite`；渠道配置与群授权继续保存在 0600 权限 JSON 文件中，判定模型不新增密钥字段。

## 测试与验证

所有渠道测试均离线运行，使用本地 mock HTTP / WebSocket 服务端与 `blora-model-test` 的 `ScriptedProvider`，不需要真实账号：

```bash
cargo test -p blora-types channels
cargo test -p blora-server --lib channels
cargo test -p blora-cli --bin blora channels
cargo test -p blora-tui --lib channels
```

覆盖内容包括：QQ 官方 WSS Identify/心跳/重连意图、扩展 intent 4014 自动降级与互动回调应答、token 刷新幂等重试与 `msg_seq` 递增、过期主动兜底、QQ 配对→审批→Agent 写文件与群聊 @ 全链路 E2E、0600 权限与脱敏、配对限流/锁定/撤销、工具审批闭环端到端（未授权配对 → 创建 `Mode::Agent` 会话 → `write_file` 审批挂起 → `/approve` 放行写文件 → `/status`、`/new`、停止注销 webhook）、HTTP Bearer 鉴权与 webhook HMAC/1MB 限长、微信 `context_token` 失效回退与扫码状态机、飞书 protobuf 帧与卡片同步 ACK/回复降级/扫码建应用、企微订阅握手与被动回复 `req_id` 关联。

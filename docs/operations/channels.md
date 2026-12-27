# IM 渠道接入（微信、飞书、企业微信、iMessage）

Blora Agent 内置纯 Rust 实现的 IM 渠道框架（`crates/blora-server/src/channels/`），把外部聊天消息接入与本地 TUI/Web 相同的 **Agent 模式**（`Mode::Agent`）运行时：渠道里的每条会话都会创建真实的 Blora Agent 会话，复用工具执行、权限策略、待审批确认与 `ask_user` 提问能力。

当前第一批支持四个平台，后续平台（Telegram、Discord、Slack、钉钉、QQ Bot、WhatsApp Cloud 等）可在 `crates/blora-server/src/channels/platforms/mod.rs` 工厂中按同一 `ChannelAdapter` trait 扩展：

| 平台 | 渠道 `platform` 标识 | 连接方式 | 公网入站要求 | 主要能力 |
| --- | --- | --- | --- | --- |
| 个人微信（iLink Bot） | `weixin` | 纯出站 HTTPS 长轮询 | 不需要 | 扫码登录、1v1 私聊、typing 指示、1800 字分片、失效自动重试 |
| 飞书 / Lark | `feishu` | WebSocket 长连接（`pbbp2`） | 不需要 | 扫码一键建应用或手填 App 凭证、流式编辑回复、Markdown post、卡片按钮审批、话题回复 |
| 企业微信 AI Bot | `wecom` | 官方 WebSocket（WSS）长连接 | 不需要 | `bot_id`/`secret` 订阅、Markdown 回复、被动回复优先 + 主动发送降级、限流保护 |
| iMessage | `bluebubbles` | BlueBubbles Server REST + 自动注册 webhook | BlueBubbles 所在 Mac 需能访问回调地址（本机回环即可，跨机用局域网/Tailscale 地址） | 自动注册与退出注销 webhook、气泡拆段、配对审批、可选 typing/已读回执 |

## 核心行为

### 配对与白名单（防陌生人滥用）

- 默认 `dmPolicy = "pairing"`：陌生人私聊机器人会收到一个 **8 位配对码**（1 小时有效；每渠道最多 3 个待批码；同一用户 10 分钟内只能请求一次；连续输错 5 次锁定 1 小时）。配对码落盘只存加盐哈希，永不打印到日志。
- 批准方式：管理员运行 `blora channels pairing approve <渠道ID> <配对码或用户ID>`、调用 HTTP 接口，或在 TUI `/channels` 面板“配对”页批准。
- 也可用 `allowedUsers` 白名单、`dmPolicy = "allowlist"` 限制仅白名单可用。**注意**：一旦 `allowedUsers` 非空，不在名单内的新用户会静默忽略（不发送配对码，避免向陌生人暴露机器人存在）；需要开放配对时保持 `allowedUsers` 为空或只用 `groupAllowedIds`/`dmPolicy` 配合默认空名单。
- `open` 策略必须同时显式设置 `allowAllUsers: true` 才生效，避免误把 Agent 暴露给全网。

### 权限与 IM 内审批

- 渠道 `permissionMode` 默认 `"auto"`：对应 `PermissionMode::Auto`，`auto_approve` 始终为 `false`（只有显式配置 `"yolo"` 才自动放行）。普通工作区编辑自动执行，高影响命令/不确定操作会在 IM 中推送审批提示。
- 若希望**每次写文件和 shell 命令都确认**，设置 `"permissionMode": "ask"`（或 `"default"`）。
- IM 内控制命令（忙时也立即处理，不排队）：
  - `/approve [ID]`、`/deny [ID]`：批准/拒绝工具调用（飞书也可直接点消息卡片的“批准/拒绝”按钮，按钮原地变为终态）。
  - `/new`（或 `/reset`）：结束当前上下文，开始全新会话。
  - `/stop`：取消正在运行的任务并清空排队消息。
  - `/status`：查看会话 ID、权限模式、运行/排队状态和待审批数量。
  - `/help`：命令帮助。
- Agent 调用 `ask_user` 向你提问时，直接在聊天里回复选项编号或答案文本即可继续。
- 会话隔离规则：私聊按 `(channel_id, chat_id)` 共享会话；群聊非话题按 `(chat_id, user_id)` 隔离成员；话题（`thread_id`）内共享上下文。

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

## 使用入口

### 1. CLI（`blora channels`）

daemon 在线时优先走 HTTP API 实时热生效；daemon 未运行时 `list` / `add`（非扫码）/ `start` / `stop` / `enable` / `disable` / `pairing` 直接读写本地 0600 配置并提示启动后生效。

```bash
# 查看渠道与运行状态（凭证始终脱敏显示）
blora channels list

# 微信：扫码登录（终端打印 Unicode 二维码，自动落盘并启动）
blora channels add weixin

# 飞书：扫码免填 App ID 一键创建并授权应用（推荐，自动识别 feishu / lark）
blora channels add feishu --qr

# 飞书：或使用已有自建应用的 App ID / Secret
blora channels add feishu --app-id cli_xxx --app-secret xxx --domain feishu

# 企业微信 AI Bot
blora channels add wecom --bot-id <botId> --secret <secret>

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
```

通用选项：`--id`、`--name`、`--workspace`、`--dm-policy`、`--group-policy`、`--allowed-user`（可重复或逗号分隔）、`--allow-all-users`。

### 2. TUI `/settings` 设置里的「渠道」分页

渠道配置已并入 TUI 正式的 `/settings` 多页设置弹窗，成为顶部第 7 个标签「**渠道**」（不再需要面对原来那个独立的大表单弹窗）：

- **打开方式**：输入 `/settings` 后用 `Tab` / `Shift+Tab`（或鼠标点击顶部标签）切到「渠道」；直接输入 `/channels`（别名 `/im`）会**直接打开设置并定位到「渠道」页**。
- **操作风格**：以列表 + 明确的中文操作菜单 + 分步向导为主，不堆叠快捷键：
  - **渠道列表**：每行一个渠道，显示状态标记（在线 `●`、停止 `○`、异常 `!`、连接中用星动画）、名称/平台与状态摘要。`↑↓`（或 `j`/`k`、鼠标点击）选择，`Enter` 打开该渠道的「管理菜单」，底部只显示一行当前可用的按键提示。
  - **管理菜单（`Detail`）**：上方显示脱敏摘要（平台、名称、权限模式、私聊/群策略、工作区、密钥预览），下方是纵向菜单项：「启动渠道 / 停止渠道」「编辑配置」「重新扫码 / 扫码建应用」（按平台显示）「配对与授权管理」「删除渠道」「返回列表」。删除会进入二次确认菜单，默认选中「取消」。
  - **新增渠道**：按 `a` 出现 4 个平台的简明选择页；微信直接进扫码二维码页，飞书先选「扫码一键创建（推荐）」或「手动填写凭证」，企微/iMessage 进入精简表单。
  - **精简编辑表单**：默认只显示名称、ID、工作区、权限模式、私聊策略和该平台核心凭证等少量常用字段；白名单、群策略等收在默认折叠的「高级设置」一行里（`←→` 或 `Enter` 展开）。`Enter` 编辑当前文本字段（再次 `Enter` 确认输入），`Ctrl+S` 保存并热应用。密钥留空即保持原值，绝不把掩码当新值提交。
  - **内嵌二维码**：Unicode 半块大二维码（自带白边）+ 统一星动画 `spinner(tick)` 与中文状态提示；过期自动刷新，成功后自动刷新列表并显示「渠道添加成功」。
  - **配对与授权**：分为「待批准」「已授权」两栏（`←→` 或 `b` 切换焦点分区），`Enter` 一键批准选中的待批用户（按用户 ID 批准，无需手抄配对码），`x` 撤销已授权用户，`Esc` 返回渠道列表。
  - **底部可点击快捷按钮栏**：内容区下方常驻一行药丸按钮（鼠标直接点击，悬停高亮），按钮与键盘快捷键走同一处理逻辑：
    - 列表页：`[ + 新增渠道 ] [ 配对审批 ] [ 刷新 ]`；编辑表单：`[ 保存 (Ctrl+S) ] [ 取消返回 ]`（鼠标点保存等价于 `Ctrl+S`）。
    - 二维码页：`[ 重新获取二维码 ] [ 返回列表 ]`；配对页：`[ 批准选中待批 ] [ 撤销选中授权 ] [ 刷新 ] [ 返回列表 ]`（对应列表为空时按钮自动置灰且不可点击）。

### 3. Web 图形设置界面（推荐桌面/浏览器用户使用）

Web 界面内置了正式的图形「设置」窗口（左侧分类栏 + 右侧卡片式面板），IM 渠道作为其中一个分类，全程鼠标可完成配置：

- **打开方式**（三处均可）：
  - 聊天页顶栏右侧的齿轮「**设置**」按钮（`#baSettingsBtn`）。
  - 输入框右侧 `＋`（更多操作）弹出菜单中的「**IM 渠道设置**」。
  - 斜杠命令 `/settings`（或 `/channels`、`/im`，直接进入 IM 渠道分类）。
- **渠道列表页**：每个渠道一张卡片，实时显示状态胶囊（运行中 / 启动中·带星动画 / 重连中 / 异常原因 / 已停止）、脱敏账号与密钥预览、权限与私聊/群聊策略摘要，卡片上直接提供「编辑」「启动/停止」「重启」「重新扫码」「配对」「删除」按钮。
  - **状态无感自动刷新**：列表与配对页每 5 秒后台静默拉取一次状态；当渠道卡片集合未变化时**只就地更新状态胶囊与异常文案、不重绘按钮**，且鼠标正在页面上移动/点击或窗口在后台标签页时自动暂停，不打扰操作。
- **添加渠道**：点击右上角「＋ 添加渠道」进入四平台卡片选择页（微信、飞书、企业微信、iMessage），扫码渠道一键进入二维码页，其余进入分区表单。
- **扫码二维码**：由后端用本地 `qrcode` crate 生成 **SVG** 返回（`qrSvg` 字段，附带原始 `qrUrl` 与复制链接按钮），280px 白底卡片内嵌展示，绝不经第三方二维码服务；二维码下方显示**有效期倒计时与剩余进度条**，状态每 2s 轮询更新，二维码刷新后倒计时同步重置，成功后自动刷新列表并返回。
- **编辑表单**：按「基础信息 / 接入凭证 / 权限与访问策略」三张卡片分组；密钥输入框为密码类型（可点「显示」临时查看新输入内容），编辑时占位提示已有的脱敏预览，**留空提交 null 由后端保留原密钥**，不会把掩码当新密钥写回。`open` 策略未勾选「允许所有用户」时前端会拦截并高亮该勾选框、平滑滚动到对应位置；勾选后高亮自动消除。群策略下方按平台给出策略建议提示（如微信 iLink 以私聊为主、BlueBubbles 群 GUID 需含 `;+;` 完整填写）。
- **配对审批**：支持在待批准卡片上一键「批准该用户」，或在顶部选择渠道输入 8 位配对码批准；已授权用户可随时「撤销授权」。点击某张渠道卡片的「配对」按钮会**自动按该渠道筛选配对记录**，顶部提示条可点「显示全部」一键清除筛选。
- **鉴权**：沿用页面同源会话与 CSRF 头；若 daemon 开启访问令牌且返回 401，页面会显示明确的中文登录提示。
- **星动画**：所有加载、连接中、保存中、扫码等待状态统一使用与 TUI 完全一致的 20 字符星序列（`✦ ✧ … ✽` 往返），与 `crates/blora-tui/src/view/text_helpers.rs` 的 `spinner(tick)` 同源。

### 4. HTTP 管理 API 与 Webhook

- **管理 API**（`/api/channels*`，在 `daemon_mode` 下自动受 `gateway_auth` 的 `Authorization: Bearer <control_token>` 保护；返回视图对 `token`/`appSecret`/`secret`/`password` 脱敏，更新时省略或留空密钥会自动保留原密钥）：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/channels` | 列出所有渠道配置（脱敏）与实时状态 |
| POST | `/api/channels` | 新增渠道（`ChannelConfig` JSON），校验、0600 落盘并按 `enabled` 热启动 |
| GET / PUT / DELETE | `/api/channels/{id}` | 查询 / 更新并热重启 / 停止并删除渠道 |
| POST | `/api/channels/{id}/start`、`/stop`、`/restart` | 单渠道生命周期控制 |
| GET | `/api/channels/pairing?channelId=` | 查询待批与已批准配对列表 |
| POST | `/api/channels/pairing/approve` | body `{channelId, code}` 或 `{channelId, codeOrUser}` |
| POST | `/api/channels/pairing/revoke` | body `{channelId, userId}` |
| POST / GET | `/api/channels/weixin/qr/start`、`/api/channels/weixin/qr/{loginId}` | 微信扫码登录状态机（支持 `scaned_but_redirect` 跳转、过期自动刷新二维码、超时上限） |
| POST / GET | `/api/channels/feishu/onboard/start`、`/api/channels/feishu/onboard/{loginId}` | 飞书扫码一键建应用（`init`/`begin`/`poll`，识别 `tenant_brand` 自动选 `lark`/`feishu`，自动写入扫码人 `open_id` 到初始 `allowedUsers`） |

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

## 测试与验证

所有渠道测试均离线运行，使用本地 mock HTTP / WebSocket 服务端与 `blora-model-test` 的 `ScriptedProvider`，不需要真实账号：

```bash
cargo test -p blora-types channels
cargo test -p blora-server --lib channels
cargo test -p blora-cli --bin blora channels
cargo test -p blora-tui --lib channels
```

覆盖内容包括：0600 权限与脱敏、配对限流/锁定/撤销、工具审批闭环端到端（未授权配对 → 创建 `Mode::Agent` 会话 → `write_file` 审批挂起 → `/approve` 放行写文件 → `/status`、`/new`、停止注销 webhook）、HTTP Bearer 鉴权与 webhook HMAC/1MB 限长、微信 `context_token` 失效回退与扫码状态机、飞书 protobuf 帧与卡片同步 ACK/回复降级/扫码建应用、企微订阅握手与被动回复 `req_id` 关联。

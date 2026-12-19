# Blora 权限模式实施：剩余任务清单

日期：2026-12-19

状态：已完成

范围：`main` 分支权限模式实施的收尾、验证与提交

## 约束与边界

- 保留 `PermissionMode::Auto`（自动模式）为未指定权限模式时的默认值，并保持显式 `default` / `ask` 映射到 `Ask`。
- 保持 `Shift+Tab` 循环顺序：`自动模式 → 允许编辑 → 默认确认 → 计划（只读） → 全自动 → 自动模式`。
- 保持 API 对 `bypassPermissions` 的 `confirmed: true` 安全门；TUI 显式选择全自动立即生效并显示一次非阻塞警告。
- 不实现审批框内的“本会话允许所有编辑”等会话级或永久授权；现有审批接口仍只有单次 allow/deny。
- 不修改、不暂存、不提交未跟踪的 `docs/plans/blora-permission-model.md`。
- 当前工作区包含大量并行改动，禁止使用 `git add .`，只能按文件或 hunk 精确暂存本次权限模式相关改动。

## 剩余任务

### 1. 完成弹窗与控件所有权同步

- [x] 将 `sync_control_owner_for_dialog()` 接入所有事件入口和循环准备路径，确保事件路由、快捷键判断和控件动作前所有权已同步。
- [x] `prepare_loop_permission_state_with_settings()` 在存在顶层弹窗时同步弹窗所有权，无弹窗时调用 `sync_control_owner()`。
- [x] 主界面入口打开的弹窗必须显式使用 `ControlOwner::Main`，即使侧聊当前处于聚焦状态：
  - 侧栏设置、设置对话框
  - 权限选择器 / `ToggleApprove`
  - 供应商 / 模型选择器
  - 主界面 `/settings`（无参数）
  - 主界面其它权限或设置相关弹窗
- [x] 右侧侧聊控件入口继续使用 `ControlOwner::Side(chat.id)`；侧聊失焦或关闭后，普通事件所有权回到 `ControlOwner::Main`。
- [x] 校验已关闭或失效的侧聊 ID 会回退到 `ControlOwner::Main`，不会误写到其他会话。
- [x] 确保 `sync_control_owner_for_dialog()` 的行为在动作执行前后保持一致，不会把主界面弹窗错误重定向到侧聊。

### 2. 统一 `Shift+Tab` / BackTab 路由

- [x] 终端聚焦时，`BackTab` 发送给终端，序列为 `ESC [ Z`。
- [x] 文件编辑器聚焦时，`BackTab` 执行反缩进。
- [x] 文件目录浏览、无编辑器、Info 面板以及 Agents 非捕获状态下，`BackTab` 不消费，回落主界面权限循环。
- [x] Agents 捕获输入或确认状态时仍消费 `BackTab`。
- [x] 侧聊聚焦时，`Shift+BackTab` 打开侧聊自己的权限选择器，不修改主界面模式，也不写入全局偏好。
- [x] 主界面权限循环只响应带 `Shift` 的 `BackTab`；无 `Shift` 的 `BackTab` 不切换权限。
- [x] 校验完整循环顺序：`Auto → AutoEdit → Ask → Plan → Yolo → Auto`。

### 3. 拆分并合并启动警告

- [x] 将 daemon UI 的单一 `pending_startup_status` 拆分为权限警告和 Passport 错误两个独立槽位。
- [x] 合并消费启动提示时同时保留：
  - 权限偏好读取失败或恢复全自动警告
  - Passport 登录错误
  - 中断运行的未知结果提示
- [x] 当两个待处理槽位都为空但 `interrupted == true` 时，仍返回：
  - `中断结果未知；请使用 /recovery 核对历史与外部副作用`
- [x] daemon 路径与非 daemon 路径都合并显示权限警告和 Passport 错误，不能因 `if/else` 互斥而丢失其中一项。
- [x] 启动恢复到全自动时只显示一次警告；消费后不得在后续刷新或会话切换中重复出现。

### 4. 修正 daemon 权限切换返回值与启动警告清理

- [x] `apply_daemon_permission_change()` 返回布尔值：只有主界面请求成功时返回 `true`；daemon 客户端不可用、请求失败或侧聊切换都返回 `false`。
- [x] `apply_daemon_picker_permission()` 返回同样的成功语义。
- [x] 仅在 `main_owner && changed` 时清除权限启动警告，覆盖以下入口：
  - 设置面板键盘操作
  - 设置面板鼠标操作
  - 权限选择器
  - 主界面 `Shift+Tab` 循环
  - 权限 slash 命令（`/yes`、`/no`、`/auto`、`/plan` 等）
  - `/settings permission=...`
- [x] 侧聊切换、daemon 请求失败或主界面未改变时，不得清除主界面权限启动警告。

### 5. 固化侧聊隔离行为

- [x] 侧聊 `/yes` 只把侧聊切到 `Yolo`。
- [x] 侧聊 `/no`、`/auto` 只把侧聊切到 `Auto`。
- [x] 侧聊 `/plan` 只把侧聊切到 `Plan`。
- [x] 侧聊权限选择器只修改侧聊权限和侧聊确认状态，不修改主界面权限。
- [x] 侧聊切换不调用主界面持久化写入，不修改全局偏好，不清除主界面启动警告。
- [x] 侧聊关闭后 `control_owner` 回到 `Main`。

### 6. 补齐回归测试

- [x] 弹窗所有权测试：
  - 主界面拥有弹窗时，即使侧聊聚焦仍保持 `ControlOwner::Main`
  - 侧聊弹窗在右侧失焦后仍保持 `ControlOwner::Side(chat.id)`
  - 侧聊关闭、失效 ID 回退到 `Main`
  - `sync_control_owner_for_dialog()` 持久化正确 owner
- [x] `BackTab` 测试：
  - 终端聚焦不触发主权限循环并收到 `ESC [ Z`
  - 编辑器聚焦执行反缩进
  - 目录浏览、Info、Agents 非捕获状态回落主权限循环
  - Agents 捕获状态仍消费
  - 侧聊聚焦打开侧聊选择器且主权限保持不变
  - 完整主循环与无 `Shift` 不切换
- [x] 启动警告测试：
  - 权限警告与 Passport 错误合并，且只消费一次
  - 两个 pending 都为空但 `interrupted == true` 时仍返回中断提示
  - 主界面切换成功后清除旧权限启动警告
  - 侧聊切换不影响主界面启动警告
  - daemon 切换失败保留旧警告
  - 恢复全自动只警告一次
- [x] 侧聊隔离测试：
  - `/yes`、`/no`、`/auto`、`/plan` 只修改侧聊
  - 不调用 `set_permission_mode`
  - 不修改主界面模式
  - 不清除主界面启动警告
- [x] 保留并确认已有测试覆盖：
  - `PermissionMode` 默认值、别名解析与循环顺序
  - TUI 偏好损坏时回退 Auto
  - 保存失败提示
  - SQLite 新表对旧数据库幂等
  - daemon 旧响应缺少 `permission_mode` 字段时兼容
  - API bypass `confirmed` 安全门

### 7. 更新用户文档和架构文档

- [x] 更新 `docs/operations/tui.md`：
  - 顶栏鼠标说明中的权限名称加入“自动模式”
  - 启动和恢复优先级说明改为：TUI 前台通过当前主界面模式覆盖会话旧值；API 或直接运行未显式指定时才读取会话保存模式，再回退自动模式
  - 确认 `Shift+Tab`、`/yes`、`/no`、`/auto`、侧聊隔离和保存失败说明与实现一致
- [x] 更新 `docs/architecture/overview.md` 的权限模式说明：五档模式、默认自动模式、普通工作区编辑按策略放行、高影响或不确定操作需要确认。
- [x] 清理 TUI 操作手册、架构文档和相关计划中残留的旧描述，例如“每次按 y”“重启回 default”“自动审核”“四种模式”。
- [x] 审计 `docs/plans` 中相关计划；保持 `docs/plans/blora-permission-model.md` 原样不动。
- [x] 不修改或暂存 `docs/operations/tui.md` 中由并行外部 CLI 改动引入的无关 hunk（约第 78 行）。

### 8. 验证、精确暂存并提交

- [x] 运行 `cargo fmt --all -- --check`。
- [x] 运行至少以下相关测试：
  - `cargo test -p blora-policy`
  - `cargo test -p blora-storage`
  - `cargo test -p blora-runtime`
  - `cargo test -p blora-tui`
  - `cargo test -p blora-server`
- [x] 运行 `git diff --check`。
- [x] 若自动审核器或环境仍拦截命令，记录具体限制并继续做可用静态检查；不得声称未运行或失败的检查已通过。
- [x] 按文件或 hunk 精确暂存权限模式实施相关文件；禁止暂存无关并行改动，至少包括：
  - desktop 相关文件
  - `.github/workflows/release.yml`、`.gitignore`
  - `docs/plans/harness-capabilities-implementation.md`、`docs/plans/project-review-2026-11-07.md`、`docs/research/*`
  - `materials/`、`target/`、`.blora/`、`crates/blora-runtime/.blora/`
- [x] 提交作者和提交者仅使用 `Detritalw`；提交信息不添加共同作者或 AI/工具署名。
- [x] 提交后执行并核对：
  - `git show --stat --oneline HEAD`
  - `git status --short`
  - 确认 `docs/plans/blora-permission-model.md` 未被修改且未被提交

## 完成标准

- 五项核心行为均通过回归测试：默认自动模式、显式模式兼容、弹窗所有权与 BackTab 路由一致、全自动单次警告且 API 安全门保留、侧聊隔离和偏好持久化正确。
- 文档与实现一致，不再保留旧的“每次按 y”或“四种模式”描述。
- 验证命令结果如实记录；提交仅包含权限模式实施相关文件。

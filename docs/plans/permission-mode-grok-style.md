# 权限模式重设计:学习 Grok Build 的进入体验,补齐允许编辑

2026-12-13 · 设计文档,**尚未实现**。依据 `docs/research/bypass-mode-entry-survey.md` 与 `docs/research/permission-control-pipeline-survey.md`(两家快照逐行核实)。行号基于提交 `21bed4d`。

## 0. 决定事项

| 事项 | 决定 |
|---|---|
| 进入 bypass 的方式 | **学习 grok**:移除每次的模态 y 确认弹窗;切换即生效,每次切到 bypass 显示非阻塞的 ⚠ 警告 |
| 用户选择是否记住 | **记住**:权限模式持久化,下次启动直接是上次模式(ba 现状是每次重置为 `default`,这是"每次都要确认"的根源) |
| 确认的语义 | 服务端 API 的 `confirmed: true` 门槛保留(`blora-server/src/session_controls.rs:92`),TUI 显式选择即视为授权——与 CLI `--yes`/`--permission` 同口径,确认从"每次弹窗"改为"显式选择" |
| 允许编辑 | `acceptEdits` 档已存在(`blora-policy` 的 `AutoEdit`,Shift+Tab 循环内);本轮 ①纳入持久化;②新增审批框"本会话允许所有编辑"快捷项(学习 grok `AllowEditsForSession`,不落盘) |

## 1. 目标体验(用户视角)

- 启动 ba:直接是上次选择的权限模式,不弹任何框。
- Shift+Tab 循环 `default → acceptEdits → auto` 不变;切到 bypass(权限面板/`/yes`)时不再弹 y 确认,状态栏出现一次 `⚠ 全自动已开启:所有操作免审批` 式警告,继续操作即可。
- 审批框在既有"允许一次/总是允许"之外,新增两个快捷项:
  - `本会话允许所有编辑` —— 会话级、不落盘(学习 grok `AllowEditsForSession`)
  - `总是允许(进入全自动)` —— 一步进入 bypass 并持久化(学习 grok 提示第 0 位的顺路升级选项)
- 未知/损坏的持久化值一律回退 `default`(fail-safe 方向);环境变量不得把启动模式带入 bypass(CLI 显式参数仍可)。

## 2. 改动点(文件映射)

### P0 模式持久化

存储通道复用 TUI preferences(与 `reduce_motion` / `message_roles` 同路):

1. `crates/blora-tui/src/display_preferences.rs`:trait 增加 `permission_mode() -> Result<Option<PermissionMode>, String>` 与 `set_permission_mode(&PermissionMode)`;两个默认实现(Runtime 走 `blora-runtime` 的 tui 偏好存储,daemon 走 `/api/tui/preferences`)。
2. `crates/blora-server/src/client_state_api.rs` + `crates/blora-tui/src/daemon_client.rs`:`/api/tui/preferences` GET/POST 增加 `permission_mode` 字段(daemon 无存储能力时返回 None,读取失败不阻塞启动)。
3. `crates/blora-tui/src/lib.rs:230-231`:启动时改为从偏好后端读取,`confirmed_permission` 与之同步;解析失败/未知值回退 `PermissionMode::Ask`。
4. 所有模式切换点统一写盘(经 `set_permission_mode`):
   - `main_keyboard.rs:80-88`(Shift+Tab)
   - `traffic_controls.rs:180-221`(`handle_permission_picker` Apply)
   - `settings.rs:784-806`(`/settings permission=`、auto-approve)
   - `slash_commands.rs:58-88`(`/yes` `/no` `/auto` `/plan` `/permissions`)
   - 设置面板模式行(`settings.rs:714-726`)
   - `main_daemon.rs:2835` 附近的 daemon 侧模式变更
5. 写盘失败:内存态生效、状态栏提示"模式已切换但未能保存"(学习 grok 的回滚语义,但不阻塞)。

### P1 移除模态确认

1. 删除 `guard_bypass_transition`(`slash_outcome.rs:163-173`)与 `guard_bypass_entry`(`traffic_controls.rs:10-25`)的弹窗触发;`prepare_loop_permission_state` 简化为只恢复主面板控制权。
2. `view/permission_dialog.rs`:删除 `bypass_warning()` 与 `confirm_bypass` 分支,权限面板选 bypass 直接 `Apply`。
3. 每次切到 bypass(无论从哪条路径)显示一次 ⚠ 状态文案(非阻塞,复用 `i18n::permission_changed` 的位置加警告变体);切走显示 ✓ 恢复文案(学习 grok `yolo_toast`)。
4. TUI 对服务端的 bypass 设置请求统一带 `confirmed: true`(显式选择即授权);服务端拒绝未带 `confirmed` 的行为不变(防外部程序静默抬权)。
5. 文案与文档同步:`slash_commands.rs:92` 帮助文案去掉"需确认";`docs/architecture/execution-and-permissions.md:54` 改写(顺带修正 :27 "四档"→五档的漂移);`settings.rs:805` 的"或 /yes 显式申请完全访问"改为新口径。

### P2 审批框快捷项

1. 审批选项集扩展(`blora-runtime` approvals 选项 + TUI 呈现层):
   - `AllowEditsForSession`:置会话内存的"编辑免问"标志(不落盘、不写 `PermissionMode`),仅对文件编辑类请求生效;受保护路径(.env、密钥文件)除外。
   - `AllowAlwaysIntoBypass`:语义 = 应用 bypassPermissions 并持久化;命名的授权请求本身不静默放行。
2. 老版本读到新增选项类型必须跳过而非报错(AGENTS.md:未知事件/载荷不中断重放)。
3. 两个快捷项仅在交互式审批(有人在)时出现;后台/无人值守审批不出现(防止无人值守时被抬到 bypass)。

### P3 收尾

回归测试 + 文档(见 §4/§5)。

## 3. 分阶段验收

| 阶段 | 验收 |
|---|---|
| P0 | 切模式 → 退出 → 重启,模式保持;未知持久化值回退 `default`;daemon 与本地两种后端 round-trip;`cargo test -p blora-tui -p blora-server` |
| P1 | 面板/`/yes`/Shift+Tab(可达路径)进入 bypass 无弹窗,状态栏出现 ⚠ 警告;服务端仍拒绝未带 `confirmed` 的 API 调用;新增/修改的行为测试更新 |
| P2 | 审批框出现两个快捷项;"本会话允许所有编辑"后编辑免问、重启失效、受保护路径仍问;无人值守审批无快捷项 |
| P3 | `docs/architecture/execution-and-permissions.md` 与 TUI 帮助文案一致 |

## 4. 回归场景(建议新增测试)

| 场景 | 期望 |
|---|---|
| bypass 模式下退出重启 | 仍是 bypass,无确认弹窗,有 ⚠ 提示 |
| 持久化值为乱码/旧枚举值 | 回退 `default`,不 panic |
| 审批框选"本会话允许所有编辑"后请求 shell 命令 | 仍询问(编辑授权不外溢到命令) |
| 同上,但目标是 `.env` | 仍询问(受保护路径地板) |
| 无人值守/后台 run 的审批请求 | 无"进入全自动"快捷项 |
| `confirmed: false` 的 API bypass 请求 | 拒绝(现状保持) |

## 5. 风险与取舍

- **安全权衡**:grok 无模态确认的前提是其硬地板(保护文件恒问、管理 deny 恒胜、环境变量防注入)。ba 已有硬性 Deny + 网络门 + 沙盒;移除模态确认后,最后一道软门槛只剩"显式选择"本身——服务端 `confirmed` 门槛保留即是为此。
- **`confirmed_permission` 语义变化**:该变量当前唯一作用是驱动模态确认;P1 后可删除,注意 `main_pointer.rs`/`main_keyboard.rs`/`main_daemon.rs` 三处 context 的借用清理。
- **与 `blora-permission-model.md` 的关系**:该文档的规则模型(effect/target/scope)是更长线的改造;本计划只动模式进入 UX 与持久化,不与规则层冲突,`AllowAlwaysIntoBypass` 未来可平滑映射为该模型的 catch-all allow 规则(grok 的合成规则思路)。
- **不动 `PermissionMode` 枚举**:五档与别名解析保持现状,避免破坏已存会话数据。

## 6. 待确认

1. ⚠ 警告的呈现形式:状态栏一次性文案,还是复用现有 toast/notice 机制?
2. `AllowAlwaysIntoBypass` 是否需要在设置里提供关闭开关(`remember_bypass_optin`,类似 grok `remember_tool_approvals`)?
3. P0 的持久化键放 TUI preferences(全局)还是按工作区区分?(grok 是全局;按工作区更保守)
4. 是否同步给 Web/SDK 客户端暴露模式切换 UI(现仅 TUI/CLI)?

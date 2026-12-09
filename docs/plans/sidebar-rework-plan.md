# 侧边栏会话组织重构计划

- 状态：计划中（未开工）
- 基线：`main` @ `dc4925e`，主检出工作树存在未提交的 `view.rs`/`selection.rs`/`composer.rs`/`transcript.rs` 改动，开工前须确认归属，避免互相覆盖
- 相关代码：`crates/blora-tui/src/view/sidebar.rs`、`view/frame_layout.rs`、`view/hit.rs`、`view/hit_map.rs`、`crates/blora-storage/src/sqlite/sessions.rs`、`crates/blora-storage/src/sqlite/schema.rs`、`crates/blora-server/src/session_collection.rs`、`crates/blora-tui/src/daemon_client/`

## 1. 现状

侧边栏是固定结构：品牌 → 新建/搜索 → 「项目」列表（最多 4 行）→ 「最近会话」列表（只显示当前项目的会话）→ 设置 → 用户。行位置靠硬编码偏移（`sidebar_list_heights` 中 `height - 11`），两个列表各有独立滚动偏移（`SidebarState.projects/sessions`）。没有任何会话分类。

数据层其实已有分类所需的全部信息，只是没有消费：

- `SessionSummary.latest_run_status` 由 SQL 计算，可能为 `running`/`queued`/`paused`/`compacting`/`waiting_approval`/`waiting_input`/`interrupted`/`succeeded`/`failed`/`cancelled`/`None`。
- `SessionSummary.status`：`active`/`archived`。
- `SessionSummary.parent_session_id`：非空即子代理会话（标题形如 `subagent:role`），子代理会话完成后**不会**自动归档，因此当前会一直混在「最近会话」里。
- 没有置顶/收藏字段。

问题归纳：

1. 等待审批/等待输入的会话可能在其他项目里，切换项目后就看不到了。
2. 运行中的星动画只出现在「当前选中」行，无法一眼扫到所有运行中的会话。
3. 子代理会话、已归档会话平铺混入，噪声大。
4. 行布局是硬编码偏移，增加分组标题、折叠、标签页时无法扩展。

## 2. 已确认的产品决策

| 决策点 | 结论 |
|---|---|
| 分类主线 | 同时提供三种视图，可切换：**状态优先**（默认）、**项目树**、**标签筛选** |
| 子代理 / 已归档会话 | 各自成为可折叠分组，默认收起，标题显示数量；「最近会话」只含普通活跃会话 |
| 待处理范围 | 推荐**跨项目聚合**（见 4.4），并提供「仅当前项目」设置项 |
| 置顶 | 需要。新增持久化字段与交互 |

## 3. 数据层：置顶

### 3.1 存储

- `schema.sql`：`sessions` 表新增 `pinned INTEGER NOT NULL DEFAULT 0`。
- `schema.rs`：对旧库执行 `ALTER TABLE sessions ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0`，`record_migration(25)`；新库由 `schema.sql` 建表即包含。
- `SessionSummary` 新增 `pub pinned: bool`，`list_sessions` / `list_sessions_for_user` 的 SELECT 增加该列。
- SQL 排序**保持** `updated_at DESC` 不变。置顶排序由 TUI 分组层完成，避免影响 `initialize_sessions`（`sessions.first()` 作为清理保留项）、`[`/`]` 会话切换、会话选择器 `SessionPicker`、daemon viewer 等既有顺序语义。
- 新增 `set_session_pinned(session_id, pinned)` 到 store trait 与 SQLite 实现；`Runtime` 暴露同名方法。

### 3.2 daemon 路径

- `DaemonSessionSummary`（`daemon_client/dto.rs`）新增 `#[serde(default)] pub pinned: bool`。
- `session_collection::list_sessions` 的 `SessionListItem` 增加 `pinned`。
- 新增 `POST /api/sessions/{id}/pin`，body `{"pinned": bool}`；沿用 `ensure_session` 的会话归属校验（只能置顶自己的会话），错误语义与 archive/resume 一致。
- `DaemonClient` 新增 `set_session_pinned`；mock HTTP contract 测试覆盖路径、方法、body 与 bearer。
- 简化版 `daemon attach` viewer 仅解码该字段，不做 UI（见非目标）。

### 3.3 构造点

`SessionSummary` 字面量构造点约 24 处（绝大多数在测试），全部补 `pinned: false`；生产构造点只有 `sessions.rs` 的 SQL 解码。

## 4. 分类模型

新增纯逻辑模块 `crates/blora-tui/src/session_groups.rs`（无 ratatui 依赖，便于单测）：

```rust
enum SessionBucket {
    Pinned,      // pinned，跨项目
    Attention,   // running/queued/paused/compacting/waiting_approval/waiting_input/interrupted
    Recent,      // 普通活跃会话（parent 为空、未归档）
    Child,       // parent_session_id 非空
    Archived,    // status == archived
}

struct SessionGrouping {
    buckets: Vec<(SessionBucket, Vec<usize>)>, // 值为 sessions 下标
    attention_total: usize,
}
```

规则：

- **互斥归属**：置顶会话若处于待处理状态，仍归入 Attention（状态优先），不重复出现在 Pinned；置顶分组只收「否则会进 Recent/Child/Archived」的会话。即判定顺序为 Archived → Child → Attention → Pinned → Recent。
- **Attention 判定**：`latest_run_status` ∈ 活跃集合，或 `interrupted`；已归档的不进（归档即视为用户主动收起）。
- **排序**：组内先 `pinned` 再 `updated_at DESC`；Attention 内按严重度 `waiting_approval` > `waiting_input` > `interrupted` > `running` > 其他活跃态，同级按 `updated_at DESC`。
- **空会话**：沿用 `hide_empty_sessions`，但对 Attention 不生效（进入待处理的会话必然有事件），对当前选中会话始终保留。
- **子代理标题**：Child 分组行显示 `role`（从 `subagent:` 前缀提取）并标注所属父会话标题，而不是裸的 `subagent:xxx`。
- **跨项目标注**：Attention/Pinned 中 workspace 不是当前项目的行，标题后以暗色追加项目名。

### 4.1 视图 A：状态优先（默认）

```
▾ 置顶 (2)
  ● 设计评审
  ● 发布脚本
▾ 待处理 (3)
  ? 支付回调 · api
  ⏸ 迁移排查 · infra
  ⚠ 数据清洗
▾ 最近（当前项目）
  ⌗ 侧栏重构
  ⌗ 文档梳理
▸ 子会话 (5)
▸ 已归档 (12)
```

每组标题行可点击折叠/展开（`Hit::SidebarGroup(SessionBucket)`），折叠状态存在 `SidebarState`，不持久化。「最近」仍只列当前项目（与现状一致），跨项目浏览用项目视图。

### 4.2 视图 B：项目树

```
▾ 待处理 (3)            ← 紧凑条，跨项目，始终在最上
▸ api
  ⌗ 结果追问
  ? 支付回调 · 运行中
▾ web
  ⌗ 侧栏重构
```

- 项目行可展开（复用 `914f164` 被回退方案的交互设计，不搬代码）：展开状态用 `HashSet<String>` 存于 `SidebarState`，当前会话所在项目自动展开。
- 会话行带状态标记（星动画仅限 `running`，且必须用 `spinner(tick)`）。
- 待处理条与树同时出现，保证切项目不漏状态。

### 4.3 视图 C：标签筛选

顶部一行标签 `全部 / 待处理 / 置顶 / 归档`（当前标签反色），点击切换（`Hit::SidebarTab(usize)`）；列表平铺显示该标签下的会话，排序同 4.1。子代理会话在「全部」里以分组内嵌，不单独成页。

### 4.4 待处理范围（推荐并留设置项）

**默认跨项目聚合。** 理由：待处理的全部价值是「不漏掉卡住/等待的会话」，而卡住的会话很可能在你不在的那个项目里；只显示当前项目等于默认隐藏了最需要处理的情况。跨项目行的标题后已标注项目名，点击直接切换到对应会话并切项目（现有 `commit_visible_session_selection` 已按会话索引切换，天然支持）。

设置项「待处理仅当前项目」默认关闭；打开后将 Attention 限定为当前项目的会话，且在状态视图中标题注明「(当前项目)」。

### 4.5 状态标记

| 状态 | 标记 | 颜色 |
|---|---|---|
| waiting_approval | `?` | rose |
| waiting_input | `!` | amber |
| interrupted | `⚠` | rust |
| running / queued / compacting | `spinner(tick)`（仅运行中且行可见时） | rose |
| paused | `⏸` | dim |
| 普通 | 无/`·` | — |

所有星动画统一走 `view/text_helpers.rs` 的 `spinner(tick)`，遵守项目约定。

## 5. 渲染与布局重构

`render_sidebar` 从「硬编码 y 偏移」改为「行模型」：

1. 新增 `fn sidebar_rows(...) -> Vec<SidebarRow>`，`SidebarRow` 枚举 `Group { bucket, count, collapsed } | Session { index, project_suffix } | Project { path, expanded } | Tab { selected } | Action(Hit)`。
2. `SidebarState` 保存：`mode`、各分组折叠态、每个分组/整体列表的滚动偏移（替代现在的 `projects`/`sessions` 两个字段；scroll 按当前视图的可见行列表计算 `max`）、项目展开集合。
3. 按行依次绘制，高度不足时按优先级降级：先隐藏已归档、再子会话、再压缩项目列表（现状行为），待处理与置顶始终优先保留；最低 18 行仍可用。
4. 命中：`hits.sidebar_rows` 继续作为「行 → Hit」表（`Hit::SidebarSession`、新增 `SidebarGroup`、`SidebarTab`、`SidebarProject(path)`）；`hits.sidebar_sessions`/`sidebar_projects`/`sidebar_session_max` 等字段改为对应新结构的矩形或聚合 `sidebar_list_area`。`SidebarState::scroll` 按指针所在列表滚动该列表的偏移。
5. 折叠按钮、分隔线、抽屉逻辑（`render_mobile_drawer`）不变；移动端抽屉自动获得同样的分组布局，窄高度下降级规则与桌面一致。

### 5.1 交互

- 组标题单击：折叠/展开。
- 视图切换：侧栏「最近会话」标题所在行改为当前视图名（如 `⌷ 状态 ▾`），点击循环 状态 → 项目 → 标签；同时提供 `/sidebar <status|projects|tabs>` 斜杠命令。视图写入偏好（见 6）。
- 置顶：会话行右端悬停时显示 `☆`，点击切换（`Hit::SidebarPin(usize)`）；或对当前会话执行 `/pin`（切换）。两条路径本地/daemon 后端都走 3.1/3.2 的 API。
- 置顶行显示 `★` 常亮。
- 键盘：不新增全局快捷键；`↑/↓` 已在输入历史中，避免冲突。

## 6. 偏好持久化

沿用 `tui_preferences` 表（key/value）：

- `sidebar-mode`：`status|projects|tabs`，默认 `status`。
- `sidebar-attention-scope`：`all|current-project`，默认 `all`。

改动面（照抄 reduce-motion 的既有模式）：

- storage：`tui_sidebar_mode` / `set_tui_sidebar_mode`、`tui_sidebar_attention_scope` / setter（值校验，未知值回退默认）。
- runtime：转发方法。
- server：`/api/tui/preferences` GET/PATCH 增加两个可选字段。
- TUI `display_preferences::DisplayPreferencesBackend` 扩展两个方法；`DaemonClient` 实现。
- 设置页「外观」页新增两行：「侧边栏视图」（三选一循环）、「待处理跨项目」（开关）；`settings_page_len(1)` 由 10 改为 12，相关测试同步。
- `/settings sidebar=status|projects|tabs`、`/settings attention-scope=all|project`。

## 7. 测试矩阵

单元：

- `session_groups`：pinned/attention/recent/child/archived 互斥归属；置顶与 attention 的重叠规则；严重度排序；跨项目过滤开关；hide_empty 与当前会话豁免；子代理标题解析。
- `SidebarState`：折叠切换、各视图滚动偏移独立与夹紧、项目展开集合的清理（项目消失后）。
- 布局：行模型在 18/24/40 行下不越界、降级顺序、Hit 与行一一对应。

集成（TestBackend）：

- 状态视图渲染三组的标题/计数/标记；点击组标题折叠后行消失、计数保留。
- 项目视图展开收起、自动展开当前项目；标签视图切换过滤。
- 置顶：`☆` 点击命中、`★` 渲染、排序变化；置顶不影响普通列表 SQL 顺序。
- 移动抽屉：40×24 抽屉内分组可点、可滚动；24×10 下仍可完成新建/搜索。

存储/服务端：

- 迁移：旧库加列幂等、`pinned` 默认 false；pin 持久化并出现在 `list_sessions_for_user`。
- server：pin 端点校验归属（他人会话 403/404）、list 返回 `pinned`、archive/resume 与 pin 并存。
- daemon client：mock HTTP 断言 `POST /api/sessions/{id}/pin` 方法、body、bearer。

回归：

- 更新 `scripts/sidebar-tui-test.py`（新标题「待处理」「子会话」等、视图切换与置顶点击）。
- `docs/operations/tui.md` 的「自适应侧栏」一节重写。
- 全量 `cargo test -p blora-tui -p blora-storage -p blora-server` 与 `cargo fmt --check`。

## 8. 里程碑

| 阶段 | 内容 | 出口 |
|---|---|---|
| M1 数据 | pinned 字段、迁移、store/runtime、daemon API/client、DTO 透传 | 存储/服务端/client 测试通过；TUI 编译 |
| M2 模型 | `session_groups` 纯模块 + `SidebarState` 新状态 | 单元测试通过 |
| M3 渲染 | 侧栏行模型重写、三视图、命中、移动抽屉 | 视图集成测试通过 |
| M4 交互 | 折叠/视图切换/置顶入口、偏好持久化、设置页与原 slash | 集成测试 + PTY 脚本通过 |
| M5 收尾 | 文档、fmt/clippy、全量回归 | 全 workspace 测试通过 |

M1 与 M2 可并行；M3 依赖 M2；M4 依赖 M1（置顶写路径）与 M3。

## 9. 非目标

- 简化版 `daemon attach` viewer 的列表不做分组（仅解码 `pinned`）。
- Web 侧栏（`web/index.html` 的 `blora-sidebar-nav`）本次不改；如需对齐另立计划。
- 不做多级项目树（子代理嵌套展示）、不做拖拽排序、不做自定义分组。
- 不改 `list_sessions` 的 SQL 排序与 `initialize_sessions` 的「保留首个会话」语义。

## 10. 风险

- `SessionSummary` 字段新增触及约 24 处构造点（多数为测试），编译期即可暴露，机械修复。
- 硬编码偏移改为行模型是本次最大改动，`view.rs` 中约 10 个侧栏几何测试需要重写；`sidebar_rows` 的 Hit 契约变化会触及 `input_routing`、`main_pointer`、`interaction_state`、`main_keyboard` 的白名单与路由测试，需逐个对齐。
- 移动抽屉与桌面共用渲染，降级规则必须在两种宽度下都验证。
- 偏好新增字段需要 storage/runtime/server/client 四层同步修改，任一层遗漏会导致 daemon 模式下设置不生效；以 contract 测试防回归。

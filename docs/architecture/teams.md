# 团队任务板（Team Task Board）

`team` 与 `team_task` 提供工作区级 Kanban。团队按 workspace 隔离，并记录创建团队的 owner session。认证 API 只允许该 session 的 owner 访问 board 和 task mutation。任务可被后台 worker 子代理认领，任务状态和 canonical event 在同一 SQLite 事务中提交。

## 看板与团队

`team create` 会为团队自动创建六列：Backlog、Ready、In Progress、Review、Blocked、Done。`team board` 按列输出任务；任务状态与列通过 `status` 推导（例如 `in_progress` 对应 In Progress），记录同时保存 `column_id` 以支持 UI 拖拽。

`team` 支持 create / list / board / dispatch / delete。`team delete` 逐个删除团队任务后再删除团队，不是事件化审计流程。团队 owner 为空的旧数据库记录仅保留本地未认证模式的兼容访问；认证模式下旧无主团队不可见。

## 任务字段

`format_team_task` 输出以下字段：

- `id`、`team_id`、`column_id`、`title`、`status`
- `priority`、`assignee`、`dispatch_agent_id`、`description`
- `depends_on`、`attempt`、`max_attempts`
- `blocked_reason`、`review_state`
- `heartbeat_at`、`created_at`、`updated_at`、`completed_at`

`assignee` 是任务负责人 Agent ID；`dispatch_agent_id` 是当前执行派发 worker 的 Agent ID。`attempt` 记录实际 claim 次数，`max_attempts` 默认 3，工具创建时 clamp 到 1..20。`review_state` 用于 `requested`、`changes_requested`、`approved`。评论、附件和链接保存在 SQLite 的独立表中，不产生 canonical event。

## 生命周期与状态机

`team_task` 支持以下动作：

- 生命周期：create / get / list / claim / complete / block / unblock / update / delete
- 评审：request_review / request_changes / approve
- 协作：comment / comments / attach / attachments / link / links
- 心跳：heartbeat
- 取消与重试：cancel / retry

任务状态为 `backlog`、`ready`、`in_progress`、`review`、`blocked`、`done`、`failed`、`cancelled`、`interrupted`。`team_task create` 的初始状态只允许 `backlog` 或 `ready`（默认 `ready`），其他值返回 `team_task create status must be backlog or ready`；底层 `insert_team_task` 本身保持宽松，以兼容内部恢复和测试夹具。

存储层的状态转换矩阵如下；同状态保持（`from == to`）在所有合法状态都允许：

| from | 允许的 to |
| --- | --- |
| `backlog` | `ready`、`blocked`、`cancelled`、`failed` |
| `ready` | `in_progress`、`backlog`、`blocked`、`cancelled`、`failed` |
| `in_progress` | `review`、`blocked`、`failed`、`cancelled`、`interrupted`、`ready` |
| `review` | `in_progress`、`done`、`failed`、`cancelled`、`interrupted` |
| `blocked` | `ready`、`backlog`、`in_progress`、`cancelled`、`failed` |
| `interrupted` | `ready`、`blocked`、`cancelled` |
| `failed` | `ready`、`cancelled` |
| `cancelled` | `ready` |
| `done` | 仅 `done` |

`cancel` 对 `done` 和 `cancelled` 是无操作；其他合法状态转为 `cancelled`，写入 `completed_at` 并清空 `dispatch_agent_id`。`retry`（HTTP 与 runtime 别名 `redispatch`）只接受 `failed`、`interrupted`、`cancelled` 且 `attempt < max_attempts`；它把任务放回 `ready`，更新 Ready 列，清空 `blocked_reason`、`completed_at` 和 `dispatch_agent_id`，但不增加 `attempt`。canonical event 的 `action` 始终写为 `retry`。

`claim` 使用 SQLite Immediate 事务与 compare-and-set，只允许 `ready`、`dispatch_agent_id IS NULL` 且 `attempt < max_attempts` 的任务，设置为 `in_progress` 并执行 `attempt = attempt + 1`。`depends_on` 在 create 时不校验；在 `claim`、`dispatch` 或进入 `in_progress` 时强制检查所有依赖存在且状态为 `done`。当前不要求依赖属于同一个 team。

`heartbeat` 只更新 `heartbeat_at` 和 `updated_at`，用于 liveness projection，不写 canonical event。

## 派发与 worker 结果

`team dispatch` 把 `ready` 任务派给后台 worker 子代理，并自动 claim。`record_team_task_dispatch` 要求任务为 `in_progress` 且 `dispatch_agent_id IS NULL`，并验证该 Agent 位于团队 workspace。

如果后台 worker 启动失败或 dispatch event 写入失败，事务回滚会把任务恢复为 `ready`、恢复到 Ready 列、回滚本次 `attempt` 并清空 `dispatch_agent_id`。新建的 Agent 会被取消或终止，不产生 dispatch event；worker 线程会被 join。

worker 完成映射：`completed` → `review`，`cancelled` → `cancelled`，`interrupted` → `interrupted`，其他失败 → `failed`。`review` 保留 dispatch provenance（`dispatch_agent_id`），其他终态清空；`interrupted` 同时设置 `blocked_reason='worker interrupted'` 并保留 `assignee_agent_id`。`finish_agent_and_team_task_with_events` 在单个 SQLite 事务内更新 Agent 终态、follow-up ledger/事件、Agent terminal event 以及 team task terminal projection/event。daemon 启动或 pump 时的 `reconcile_stale_agents` 会复用这一路径，将失主或崩溃的 Agent 与仍在 `in_progress`/`review` 的关联 task 原子收敛到终态，再通知两个 canonical event。

Agent roster 的 team dispatch 投影优先返回当前由该 Agent 持有 `dispatch_agent_id` 的 active task；若 dispatch 已因终态或失败恢复而清空，则回退到 `assignee_agent_id` 相同且 `dispatch_agent_id IS NULL` 的最近任务，使已结束 worker 仍能在 roster 中展示其任务状态。

## Stale dispatch 恢复

stale recovery 查询满足 `status IN ('in_progress','review')`、存在 `dispatch_agent_id` 且 `updated_at < stale_before` 的任务，将其改为 `interrupted`，清空 `dispatch_agent_id`，设置 `blocked_reason='dispatch became stale'`，并只写一次 `team.task.updated` canonical event，其 `action` 为 `stale_dispatch_recovered`。这样同一 stale dispatch 不会被重复回收，人工可通过 retry 放回 `ready`。

恢复事件的 session 选择优先使用 `teams.owner_session_id`，缺失时回退到 worker 的 `agents.parent_session_id`。该优先级也由 SQL 的 `COALESCE(teams.owner_session_id, agents.parent_session_id)` 保证。

## 事件与事务边界

团队及任务相关 canonical event 包括 `team.created` 与 `team.task.updated`。`team.task.updated` payload 包含 `task_id`、`status`、`action`，以及可选的 `agent_id`、`agent_session_id`、`attempt`、`occurred_at` 和 `result_summary`；worker summary 截断到 4000 字符。dispatch event 带 task/agent/session、attempt 与发生时间，worker 结束 event 带结果摘要。旧事件缺少这些可选字段时仍可 replay。

task projection mutation 与 canonical event append 在同一 SQLite 事务提交，通知在提交成功后发送。事件 session 规则：

- team command 优先写入 team owner session，回退调用 session。
- 跨 session 时保留 `turn_id`，不携带调用者 `run_id`；同 session 时保留 `run_id` 与 `turn_id`。
- worker completion event 优先写入 team owner session，回退 parent session；当前未显式附加 turn/run。
- HTTP 的 move / cancel / retry 不携带 caller run/turn。
- task comments、attachments 和 links 直接写 SQLite，不产生 canonical event。

## HTTP API

- `GET /api/sessions/{id}/teams` → `{"teams":[{id,name,description}]}`，只返回 `owner_session_id` 等于该 session 的团队；无 owner 的旧团队仅未认证本地模式可见。
- `GET /api/teams/{id}/board` → `columns:[{id,name,position,wip_limit}]` 与 `tasks:[{id,column_id,title,status,priority,assignee,attempt,max_attempts}]`。
- `POST /api/teams/{id}/tasks/{task}/move` body `{"column_id":"..."}` → `{"task":{id,column_id,title,status,priority}}`。
- `POST /api/teams/{id}/tasks/{task}/cancel` → `{"task_id":"...","cancelled":bool}`。
- `POST /api/teams/{id}/tasks/{task}/retry` → `{"task_id":"...","queued":bool}`。

所有 board 与 mutation 路由都校验 team owner session 归属和 team workspace 边界；认证模式下旧无主团队不可访问。

## 存储

- `teams`（含 `owner_session_id`）、`team_columns`、`team_tasks`
- `team_task_comments`、`team_task_attachments`、`team_task_links`
- `agent_follow_up_tasks`（迁移 31 的 follow-up admission/terminal ledger）

当前存储版本为 31。迁移 28 增加 team ownership 与 task retry/dispatch 元数据，迁移 30 增加 Agent 消息相关索引，迁移 31 增加 follow-up ledger；任务表保存 `attempt`、`max_attempts` 与 `dispatch_agent_id`，事件仍为 append-only canonical 事实来源。

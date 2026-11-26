# Event Stream

客户端（TUI / Web / CLI）只消费 envelope，不直接拼 Provider 消息。

- 实时：SSE，首次连接发送 `snapshot`（当前 sequence 与 run 状态）；重连可传 `?after=N`，先注册 live subscription，再发送 sequence > N 的 canonical history pages，随后接续 buffered live stream。cursor 模式 snapshot 的 sequence 保持 N、payload 带 replay 起点和 latest sequence，客户端按序去重后继续实时流。每追加一个事件推送 `{sequence,type,status,payload}`；`tool.output` 不随流发送。推送由 Runtime 订阅驱动，history 补放以 SQLite canonical log 为准。
- Web 客户端按类型增量处理：`assistant.delta` 直接追加到进行中的气泡，`user.input` / `tool.requested` 追加条目，`approval.*` 与 `task.*` 只刷新对应面板，其余事件重新拉取会话。
- `plan.updated` 覆盖 `projection.plan` / `plan_note`；`run.created.permission_mode` 记入 `projection.permission_mode`。
- 回放：`GET /api/sessions/:id/events` 按 sequence 返回。
- 投影：客户端可以自己 fold，也可以请求服务端 projection。daemon attach viewer 使用有界 SSE 队列消费事件；断线后用最后成功入队的 sequence 重连，收到 `resync_required` 后按 canonical history 补放并按 sequence 去重。队列拥塞时 reader 断开重连，不推进未成功入队事件的 cursor。主 TUI 尚未切换到 daemon event backend。
- 未知 type：显示为 generic system 项，不得断开流。
- 多客户端连接是服务端瞬态租约，不是规范会话事件；客户端应定期续租，正常退出显式释放。租约过期只代表观察窗口离线，不应取消 Agent。最后窗口退出时的取消选择由客户端正常退出流程触发；新客户端应从 snapshot sequence 开始并按事件日志补齐，不能假定 SSE 永不丢事件。
- Runtime 的有界实时订阅可能丢事件。SSE 每 1 秒比对 SQLite latest canonical sequence 和当前 cursor；发现尾部缺口时发出 `resync_required`（payload 含 `after` / `latest`），即使没有后继实时事件也能发现；无缺口则发 `heartbeat`（payload 含 `latest`）。Cursor 重连流程先 subscribe、按有界页补放 history、追到最新 sequence 后切入实时接收；切换期间落入 bounded live buffer 的事件按 sequence 去重，buffer 丢尾事件由 1 秒 sequence fallback 发现。慢客户端、缓冲溢出仍必须处理 `resync_required` 并重查 history；超过服务器 history 范围时需要显式报告不可补齐。

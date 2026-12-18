# MCP

Blora 支持多个 MCP 服务器，工具、resources 和 prompts 都可从模型侧访问。服务连接按需建立，并在运行租约归零后释放 stdio 子进程和连接。

## 配置

配置按以下顺序逐服务合并，同名服务器由优先级更高的来源整体覆盖：

1. `BLORA_MCP_CONFIG` 指向的文件
2. `<workspace>/.blora/mcp.json`
3. `$BLORA_HOME/mcp.json`（默认 `~/.blora/mcp.json`）
4. 仅当上述来源没有加载到任何 server 配置（包括被诊断保留的无效配置）时，才兼容回退到 `BLORA_MCP_COMMAND`

配置文件 schema 使用 `deny_unknown_fields`，字段为 `transport`、`command`、`args`、`env`、`cwd`、`enabled`、`read_only`、`policy`、`tools`、`effects`、`timeout_secs`、`url` 和 `headers`。重复的 server 名由自定义反序列化拒绝。server 名必须为 1..64 个 ASCII 小写字母、数字、`_` 或 `-`。未填 `transport` 时默认 `stdio`；`stdio` 必须有 `command`，不能提供 `url` 或 `headers`；`http` 必须有绝对 http(s) URL，且不能提供 `command`、`args`、`env` 或 `cwd`。`timeout_secs` 默认 30，允许范围 1..300。header 名必须是可打印 ASCII 且不含空白，header 值不得含控制字符。

示例：

```json
{
  "servers": {
    "github": {
      "transport": "stdio",
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": {"GITHUB_TOKEN": "${GITHUB_TOKEN}"},
      "cwd": ".",
      "enabled": true,
      "read_only": false,
      "policy": "ask",
      "tools": {"list_issues": "allow", "delete_issue": "deny"},
      "effects": {"list_issues": "read", "create_issue": "write", "send_message": "external"},
      "timeout_secs": 30
    },
    "remote": {
      "transport": "http",
      "url": "https://example.com/mcp",
      "headers": {"Authorization": "Bearer ${MCP_TOKEN}"}
    }
  }
}
```

`${ENV}` 会从进程环境展开；token 不写入事件或日志。`enabled=false` 的服务器仍保留在 status 列表，显示 `enabled=false`、`connected=false`、各项 count 为 0，配置本身有效时 `error=null`。这类服务器不会启动 stdio、进入工具声明、catalog、policy 或 server names；直接调用工具、resources 或 prompts 会返回明确的 disabled 错误。无效配置和无效 server 会作为 state 诊断保留，不会静默忽略。配置文件必须是普通非 symlink 文件，任何路径祖先也不能是 symlink。配置解析失败或字段校验失败的错误包含文件路径、字段名和错误类别，但不输出原始配置片段、凭据、URL userinfo、token、query 或 header 值；status 错误还会脱敏常见凭据形态。路径或 symlink 违规会报告为不安全路径类别，且不泄漏链接目标路径。

Runtime 按规范化 workspace 缓存 manager 与连接集，并按 workspace、配置源内容、`BLORA_MCP_CONFIG`、`BLORA_MCP_COMMAND` 和 `BLORA_HOME` 计算 fingerprint。下一次 run 或状态查询发现配置变化时替换缓存；已经运行的 run 继续持有它开始时取得的 manager。`server status` 与相同 workspace 的 run 共用 manager 和已打开连接。

## 连接与工具命名

服务连接是惰性的；模型请求工具目录、执行资源/提示查询或调用已启用服务的状态 API 时才建立连接。`enabled=false` 的服务器不会因 status 查询而连接或启动 stdio。状态 API 与 run 共用按 workspace 缓存的连接集。连接由运行租约共享；run 正常结束、失败或取消时释放租约，最后一个租约释放后重置连接并回收 stdio 子进程。`shutdown_mcp_managers` 会清空全部管理器缓存。

- 多服务器：`mcp__{server}__{tool}`
- 只有一个兼容服务器 `default`（来自 `BLORA_MCP_COMMAND`）：保留旧的 `mcp__{tool}`

MCP 工具默认不直接进入声明。模型调用 `tool_search`（可按 `source="mcp"` 过滤），命中的工具写入 `session_tools`，下一轮请求才带上完整 schema。设置 `BLORA_TOOL_SEARCH=0` 可恢复一次性声明。

## 权限与副作用策略

配置 `policy` 可为该服务的工具设置 `allow`、`ask`、`deny` 默认策略，省略时为 `inherit`。`tools` 按服务声明的短工具名覆盖默认策略。策略在 dispatch 前执行，工具目录隐藏 deny 项；通用 permission rule 中的 deny 始终优先，配置 allow 不能绕过通用 deny。

`effects` 由操作者按短工具名声明 `read`、`write` 或 `external`，未声明时默认 `write`。该声明是本地配置的可信元数据，不采信服务器自报的副作用标签；服务级 `read_only=true` 会把目录中的全部工具声明为只读。Plan 模式只允许操作者声明为 `read` 或 `read_only=true` 且确实出现在服务目录中的工具，不会因为服务器声称只读而信任它。声明为 `read` 的工具进入 Plan/read-only 工具目录；`write` 与 `external` 按高影响操作规则处理，Auto 模式下未归类为只读的高影响工具仍需审批。

资源配置中的显式 server `deny` 会阻止该服务器的 MCP 工具和资源/prompt 操作，`ask` 在资源/prompt 操作执行前等待批准。省略 server 列出所有服务器时，deny 优先，其次 ask；只有所有受影响服务器都显式 allow 时才按 allow 处理。无效策略值或工具名会使该 server 配置进入错误状态。

## Resources 与 Prompts

- `mcp_list_resources` / `mcp_read_resource`：列出和读取服务器资源；文本内容直接返回，二进制 blob 返回大小说明。
- `mcp_list_prompts` / `mcp_get_prompt`：列出和渲染 prompt 消息。

资源与 prompt 请求和工具调用一样经 `McpManager::run_request`，因此共享 metrics 计数、超时、session expiry 重初始化和错误分类路径。

## 传输与失败恢复

- **stdio**：行分隔 JSON-RPC；请求超时后终止该进程，之后调用重新连接；响应上限为 4 MiB。stdio 崩溃、超时或超大响应会丢弃 dead client，但不会重放失败调用，下一调用创建新进程。
- **HTTP**：JSON-RPC POST，支持 JSON 或 `text/event-stream` 响应；`Mcp-Session-Id` 会保留并在后续请求中回传。初始化后异步建立 `Accept: text/event-stream` 的 GET 通道，接收 JSON-RPC server message，并处理 `endpoint` event 提供的 client POST URI。GET EOF 或传输错误后按 250ms 到 5s 退避重连。连接 reader 对 manager/client drop 有 stop 信号并被 join，不留后台线程。GET 不受支持时继续使用 POST 通道。SSE 接收队列有界，满队列或关闭时丢弃新到消息。
- 服务端以 HTTP 404/410 结束 session 后，`with_client` 仅在 `MCP session expired` 时重建 client，并对当前 RPC 只重试一次。stdio crash/timeout/oversized、HTTP timeout 和普通 disconnect 不自动重放有副作用的工具请求；失败调用后连接状态被清理，下一调用重新 initialize。
- 发往 HTTP server 的 JSON-RPC notification 遇到 session expiry 或传输失败时返回错误、清除旧连接状态，后续操作重新 initialize；notification 本身不自动重发。MCP server 未提供 Blora 可依赖的 notification replay/ack 机制，因此调用方不能把已发 notification 视为对端已处理。
- SSE GET 的 session expiry 可重新 initialize 并对 pending RPC 单次重发，随后恢复新的 GET reader；notification 不自动重放。SSE GET 的 session expiry、其他 transport failure、invalid JSON、oversized 消息和客户端队列 drop 分别计数；`sse_dropped_messages` 只表示本地有界接收队列未能接收，不代表服务端事件丢失或可重放。

## 状态与指标

`GET /api/mcp/servers?session=...` 返回 `{"servers":[...],"tools":所有 server tool_count 之和}`。每个 server 项包含 `name`、`transport`、`enabled`、`read_only`、`connected`、`tool_count`、`resource_count`、`prompt_count`、`tools`、`resources`、`prompts` 和 `error`；`diagnostic` 仅在本地有非空 stdio stderr 缓存时出现。禁用服务器仍在响应中，`enabled=false`、`connected=false`、各项 count 为 0、列表为空且 `error` 为 null，除非该 server 的配置本身无效。读取 status 只惰性连接已启用服务并可能启动 stdio 子进程。认证 daemon 必须传入当前用户拥有的 session；未认证本地模式可省略 session 并使用启动 workspace。TUI 的 `/mcp` 与 daemon session diagnostics 使用同一目录来源。

`GET /api/mcp/metrics?session=...` 返回 workspace 范围的内存聚合指标：

- `mcp`：`calls`、`failures`、`tool_result_failures`、`rpc_failures`、`transport_failures`、`duration_total_ms`、`sse_reconnects`（GET SSE 请求次数）、`sse_messages`（收到的 JSON-RPC 消息数）、`sse_dropped_messages`（客户端有界缓冲区满或关闭时丢弃数）、`sse_session_expirations`、`sse_transport_failures`、`sse_invalid_messages` 和 `sse_oversized_messages`。`run_request` 对工具、resources 和 prompts 统计 calls/failures/duration 及三类失败。
- `agent_messages`：`queued`、`delivered`、`pending`、`failed`、`delivery_latency_total_ms`、`delivery_latency_samples` 和 `delivery_retries`。投递耗时从消息 `created_at` 到 `consumed_at` 计算；retry 数来自带 `message_id` 的 canonical `subagent.resume_failed` 事件，首次失败不算重试。
- `agent_runs`：`duration_total_ms` 与 `duration_samples`，按关联 Agent session 的终态 run 汇总。

指标不包含消息正文、工具参数或凭据。认证 daemon 无 session 时拒绝请求；带 session 时校验 ownership；未认证本地模式省略 session 时使用启动 workspace。

## TUI MCP 管理器

TUI 的 `/mcp` 与 `/mcps` 别名都解析到规范命令 `mcp`，`/mcp refresh` 及别名形式会请求刷新。管理器分别适配本地 Runtime 与 daemon 两个后端：

- 本地后端在后台 `blora-mcp-refresh` 线程调用 `Runtime::mcp_server_statuses` 与 `Runtime::mcp_metrics`，完成后通过 `WakeSender` 唤醒事件循环并更新对话框。刷新期间切换会话或关闭对话框会丢弃旧结果；等待中的再次刷新会在当前任务完成后补发。
- daemon 后端派发 `Command::McpStatus(session)`，由工作线程查询 `GET /api/mcp/servers?session=...` 和 `GET /api/mcp/metrics?session=...`。服务器列表请求失败时对话框显示错误；metrics 请求失败时保留服务器列表，只将指标标记为空或不可用。
- 在管理器按 `e` 打开 `.blora/mcp.json`。本地后端经 `RightPanel::open_local_mcp_config` 打开右侧文件面板并进入编辑器，daemon 后端经 `Command::Open` 调用 session-scoped workspace file API。两条路径都要求 `.blora` 是工作区内的普通目录、`.blora/mcp.json` 是普通文件，拒绝符号链接与无效 UTF-8，且不自动创建缺失的目录或文件。

## 当前边界

连接前服务身份审批和跨运行授权记忆仍按 [permission memory protocol](../architecture/permission-memory-protocol.md) 单独评审，当前没有实现。SSE session expiry 后的通知丢失观察仍属于待完成的运维边界。

## 手动验证

```sh
BLORA_MCP_CONFIG=/tmp/mcp.json cargo run -p blora-cli -- run --provider openai "list mcp tools"
```

仓库内 `scripts/fake_mcp_server.py` 提供 tools/resources/prompts 的最小实现：

```json
{"servers":{"fake":{"command":"python3","args":["scripts/fake_mcp_server.py"]}}}
```

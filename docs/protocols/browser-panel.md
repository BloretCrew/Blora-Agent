# 内置浏览器面板协议

本文固定 Blora Web UI 与 `blora-server` 之间、以及 `browser` 工具与共享浏览器服务之间的数据契约。

## 会话与生命周期

- 每个 Blora 会话最多一个 `BrowserSession`，键为会话 ID；Chromium 进程在首次导航/工具调用时懒启动。
- Chromium 使用独立 profile（`$BLORA_HOME/browser/<session>/profile`）和独立进程；编辑日志与轨迹写入工作区 `.blora/browser/`。
- 会话空闲 15 分钟或收到 `close` 后关闭 Chromium；编辑日志在 Blora 会话存活期间保留。

## WebSocket

端点：`GET /api/sessions/{id}/browser/ws`，复用会话认证与归属检查。文本帧为 JSON，二进制帧为页面画面。

客户端命令统一带 `id`：

```json
{"id": 12, "type": "navigate", "url": "http://localhost:5173/", "allow_private": true}
```

服务端回复：

```json
{"id": 12, "ok": true, "data": {"info": "title: ...", "url": "http://localhost:5173/"}}
{"id": 12, "ok": false, "error": "browser refuses private host: localhost"}
```

命令：

- `attach`、`open`、`navigate {url, allow_private}`、`back`、`forward`、`reload`、`close`
- `viewport {width, height, device_scale, mobile}`
- `input.mouse {kind: move|down|up|wheel, x, y, button, buttons, click_count, modifiers, delta_x, delta_y}`
- `input.key {kind: keydown|keyup|insert_text|composition, key, code, text, modifiers}`
- `select.probe {x, y}`（不记录）、`select.pick {x, y}`（记录为选择动作）
- `edit.commit {op}`、`edit.undo {op_id}`、`edit.discard {op_id}`、`edit.redo {op_id}`、`edit.reapply`（视口变化后重新应用待处理补丁）
- `tab.new {url?}`、`tab.switch {tab_id}`、`tab.close {tab_id}`、`tab.list`
- `edits.send {op_ids, instruction}`、`edits.retract {op_ids}`
- `trace.set {recording}`、`trace.clear`、`trace.query {since, limit, kinds}`、`trace.live {enabled}`（把之后的新人类操作实时注入当前会话）
- `diagnostics {since?, limit?, kinds?}`（`kinds`: `logs`/`console`/`errors`/`network`/`performance`/`all`）、`console`、`performance`
- `control.takeover`、`interaction.begin`、`interaction.end`、`dialog {accept, prompt_text}`

服务端事件（无 `id`）：

- `state {state}`：`status` 为 `idle|starting|ready|navigating|crashed|closed`，并带 `url/title/viewport/agent_busy/tabs`；`tabs` 每项为 `{tab_id, url, title, active}`。
- 二进制 `frame`：4 字节大端 header 长度 + UTF-8 JSON header `{type:"frame", seq, width, height, timestamp}` + JPEG 字节。
- `edits {ops, trace}`：完整编辑日志与轨迹快照；初始连接也可能收到 `edits {data:{pending, sent, all, trace}}`。
- `activity {id, actor, action, phase, target, target_rect, coords, summary, label}`：Agent 动作开始/结束，用于 Agent 指针、目标高亮和接管横幅。
- `dialog {id, dialog_type, message, default_prompt}`、`error {code, message}`。
- `diagnostic {entry}`：实时控制台/异常/网络日志。`entry.kind` 为 `console`、`log`、`exception`、`network`，或 `reset`（主文档导航后清空当前诊断）。

## 视觉编辑

```text
VisualOp {
  id, seq, page_key, actor: human | agent, created_at,
  kind, target: Locator, data, before, after,
  status: draft | sent | applied | rejected | stale | reverted,
  note?, source_hint?
}
```

`kind` 与 `data`：

- `style.set {property, value}`、`style.remove {property}`
- `text.set {text}`
- `attr.set {name, value}`、`attr.remove {name}`、`class.toggle {name, on}`
- `element.move {dx, dy}`（写入 CSS `translate`）
- `element.resize {width, height, translateX?, translateY?}`
- `element.delete {}`、`element.duplicate {}`、`element.reorder {before|after|direction: up|down}`、`html.set {html}`

`Locator` 包含 `selectors[]`、`tag`、`text`、`attrs`、`path`。运行时按顺序解析并校验；找不到时返回 `stale`，不会模糊匹配到其他元素。

编辑状态机：`draft → sent → applied | rejected | stale | reverted`。`applied` 会移除预览补丁，让源码修改生效；`stale` 保留记录并提示重新定位。

## 操作轨迹

```text
HumanAction {
  id, seq, tab_id, page_key, ts, actor: human | agent,
  kind: navigate | click | dblclick | type | key | scroll | select | edit | dialog | point | drag | hover,
  target?, summary, data?, redacted
}
```

- 点击按 down/up 合并；输入在 450ms 空闲或下一个动作前合并；滚动在 500ms 空闲后合并。
- 密码框输入只记录 `[redacted]`，值不进入轨迹、JSONL 或 bundle。
- 轨迹保存在内存最近 200 条，并追加到 `.blora/browser/traces/<session>.jsonl`。
- 面板“操作记录”页签可开启“实时注入”：之后产生的人类操作摘要通过会话输入链路以 `follow_up` 消息发送给 Agent，默认关闭。

## 发送给 Agent

`edits.send` 生成不可变 `EditBundle`：

```text
Bundle {
  id, session_id, created_at, page_key, url, title, viewport,
  instruction, ops[], trace[], path
}
```

bundle 写入 `.blora/browser/edits/<session>/<bundle_id>.json`；`ops` 标记为 `sent`。Web UI 随后通过现有消息链路把摘要和页面截图发送到会话。Agent 调用 `browser action=edits` 读取修改、`browser action=trace` 读取操作过程、`browser action=ack_edits` 确认落地。

## 诊断数据

`console`、`diagnostics`、`performance` 三个工具动作读取同一份 CDP 诊断缓冲：

- `Runtime.consoleAPICalled`：`console.log/info/warn/error/debug` 等，`kind=console`，带 `level`、`text`、`url`、`line`、`column`、`seq`、`epoch`。
- `Runtime.exceptionThrown`：未捕获异常，`kind=exception`，带文本与最多 5 层 `stack`。
- `Log.entryAdded`：浏览器日志（CSP 违规、网络错误、安全提示、废弃警告等），`kind=log`，带 `source`（`network`/`security`/`javascript`/`deprecation` 等）。
- `Network.requestWillBeSent/responseReceived/loadingFinished/loadingFailed`：请求状态、类型、MIME、耗时、大小、失败原因；HTTP ≥ 400 与失败请求同时写入日志。
- `Performance.getMetrics` + `performance.getEntriesByType('navigation'|'resource'|'paint'|'mark')` + `Page.getLayoutMetrics`：脚本/布局/样式耗时、JS 堆、节点数、TTFB、DOMContentLoaded、load、资源数量和列表。

每次主文档导航会清空日志与网络缓冲并递增 `epoch`；旧 `seq` 不会重复。单个缓冲上限 300 条，`limit` 默认 200、最大 500。日志文本按页面不可信数据截断到 2000 字符。

## Agent 工具动作

`browser` 动作：`open/navigate`、`snapshot`、`click`、`dblclick`、`hover`、`drag`、`type`、`press`、`scroll`、`screenshot`、`evaluate`、`console`、`diagnostics`、`performance`、`dialog`、`wait_for`、`back`、`forward`、`reload`、`list`、`close`、`set_viewport`、`point`、`edits`、`ack_edits`、`edit`、`trace`。

- `console`：返回 `{epoch, url, title, logs, errors}`，含控制台、未捕获异常、浏览器日志和网络失败。
- `performance`：返回 `{performance: {metrics, timings, layout}}`。
- `diagnostics`：返回全部诊断；`kinds` 可筛选 `logs`/`network`/`performance`，`since`/`limit` 支持增量读取。
- `tab`：`params: {op: "new"|"switch"|"close"|"list", url?, tab_id?}` 管理浏览器标签页；`new` 可带 http(s) URL，`switch`/`close` 按 `tab_id` 操作，`list` 返回标签页数组。

### 网络与安全

- 每个本地 Chromium 进程配一个仅监听回环的会话级 HTTP 代理；Chromium 使用 `--proxy-server` 与 `--proxy-bypass-list=<-loopback>`，子资源请求也经过代理。
- 代理解析目标域名并校验解析后的 IP：云元数据、链路本地和未指定地址始终拒绝；私网/回环仅允许当前会话 `allowed_private_origins` 中显式加入的 origin（或 `BLORA_BROWSER_ALLOW_PRIVATE=1`）。
- 顶层导航只允许 http(s)；`Browser.setDownloadBehavior` 设为 `deny`；Chromium 启用 `--deny-permission-prompts`、`--disable-notifications` 并禁用后台联网、扩展、同步和 QUIC。
- 本地 Chromium 在独立进程组中运行；关闭、崩溃恢复或空闲回收时终止整组进程并清理 profile。

原始 `cdp` 动作不再暴露给模型；内部运行时和测试保留直接 CDP 访问。

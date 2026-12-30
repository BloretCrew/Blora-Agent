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
- `edit.commit {op}`、`edit.undo {op_id}`、`edit.discard {op_id}`、`edit.redo {op_id}`
- `edits.send {op_ids, instruction}`、`edits.retract {op_ids}`
- `trace.set {recording}`、`trace.clear`、`trace.query {since, limit, kinds}`
- `control.takeover`、`interaction.begin`、`interaction.end`、`dialog {accept, prompt_text}`

服务端事件（无 `id`）：

- `state {state}`：`status` 为 `idle|starting|ready|navigating|crashed|closed`，并带 `url/title/viewport/agent_busy`。
- 二进制 `frame`：4 字节大端 header 长度 + UTF-8 JSON header `{type:"frame", seq, width, height, timestamp}` + JPEG 字节。
- `edits {ops, trace}`：完整编辑日志与轨迹快照；初始连接也可能收到 `edits {data:{pending, sent, all, trace}}`。
- `activity {id, actor, action, phase, target, target_rect, coords, summary, label}`：Agent 动作开始/结束，用于 Agent 指针、目标高亮和接管横幅。
- `dialog {id, dialog_type, message, default_prompt}`、`error {code, message}`。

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
- `element.delete {}`、`element.duplicate {}`、`element.reorder {before|after}`、`html.set {html}`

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

## 发送给 Agent

`edits.send` 生成不可变 `EditBundle`：

```text
Bundle {
  id, session_id, created_at, page_key, url, title, viewport,
  instruction, ops[], trace[], path
}
```

bundle 写入 `.blora/browser/edits/<session>/<bundle_id>.json`；`ops` 标记为 `sent`。Web UI 随后通过现有消息链路把摘要和页面截图发送到会话。Agent 调用 `browser action=edits` 读取修改、`browser action=trace` 读取操作过程、`browser action=ack_edits` 确认落地。

## Agent 工具动作

`browser` 动作：`open/navigate`、`snapshot`、`click`、`dblclick`、`hover`、`drag`、`type`、`press`、`scroll`、`screenshot`、`evaluate`、`console`、`dialog`、`wait_for`、`back`、`forward`、`reload`、`list`、`close`、`set_viewport`、`point`、`edits`、`ack_edits`、`edit`、`trace`。

原始 `cdp` 动作不再暴露给模型；内部运行时和测试保留直接 CDP 访问。

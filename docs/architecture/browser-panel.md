# Web 内置可视化浏览器

Blora Web UI 的会话内浏览器由服务端 Chromium 驱动，人和 Agent 共用同一个页面实例。人可以直接在画面上选择、拖动、缩放、改文字和样式，把结构化修改发送给 Agent；Agent 用 `browser` 工具操作同一页面、读取人的操作轨迹并落到源码。

## 组件

- `crates/blora-browser`：共享浏览器服务。
  - `service.rs`：按 Blora 会话管理 `BrowserSession`，每个会话一个 actor 线程和命令通道；处理编辑日志、轨迹、bundle、工具动作和 Agent 指针活动事件。
  - `cdp.rs`：同步 CDP 驱动。启动 headless Chromium（或通过 `BLORA_BROWSER_CDP` 连接已有调试端点），接收 screencast JPEG 帧，派发可信鼠标/键盘/IME 输入，执行截图、快照和运行时调用；同时启用 `Runtime`/`Log`/`Network`/`Performance` 域，维护控制台、未捕获异常、浏览器日志、网络请求与性能指标缓冲。
  - `runtime/editor.js`：注入 CDP 隔离世界的页面运行时，负责元素描述、定位器、补丁应用/撤销/清理、快照与 ref 解析。样式通过 `document.adoptedStyleSheets` 注入，不依赖页面 CSP，也不会被框架重渲染覆盖。
  - `policy.rs`：URL 与私网策略。只允许 http(s)，拒绝云元数据地址，私网/回环需要会话级显式允许。
  - `state.rs`：会话状态、编辑日志、轨迹与持久化结构。
- `crates/blora-server/src/browser_api.rs`：WebSocket 桥与状态端点。二进制帧转发给面板，文本消息转发状态、编辑、轨迹、活动与错误；复用现有会话认证。
- `crates/blora-automation/src/browser.rs`：旧浏览器 API 的门面，委托 `blora-browser`，让现有工具调用继续工作。
- `crates/blora-tools`：`browser` 工具按会话 ID 调用共享浏览器，新增 `edits`、`ack_edits`、`edit`、`trace`、`point` 等动作。
- `web/ba-browser.js` + `web/ba-browser.css`：右侧面板中的浏览器界面：画面流、输入、选择/拖动/缩放、文本编辑、检查器、修改列表、操作记录、控制台/性能诊断、Agent 指针、发送面板与展开模式。

## 数据流

```mermaid
flowchart LR
  UI["Web 面板<br/>canvas + overlay"] -->|"WS 命令"| API["browser_api"]
  API --> SVC["BrowserService"]
  SVC --> CDP["CDP Actor"]
  CDP --> CHROME["Chromium"]
  CHROME --> RT["隔离世界运行时"]
  CHROME -->|"screencast"| API
  API -->|"二进制帧"| UI
  TOOL["browser 工具"] --> SVC
  SVC -->|"edits / trace / 活动"| API
  UI -->|"bundle 摘要 + 截图"| AGENT["会话消息 / Agent"]
```

## 编辑模型

视觉改动是预览补丁，不直接修改源码。每个 `VisualOp` 保存语义类型、目标定位器、操作数据和前后值。拖动使用 CSS `translate`，缩放使用 `width/height`（必要时叠加 `translate` 保持对边锚定），由 Agent 决定最终用 margin、flex、grid 还是尺寸类名实现。

页面重新加载后，服务端把未完成补丁重新应用到匹配页面；元素找不到时标记 `stale`。Agent 修改源码并重新加载后，调用 `ack_edits applied` 会清理对应预览规则，让源码修改接管；`rejected` 保留页面现状并记录原因。

## 操作轨迹与 Agent 指针

- 人点击/输入/滚动/选择/编辑通过运行时与面板命令记录为 `HumanAction`，敏感输入脱敏，轨迹写入 `.blora/browser/traces/`。
- Agent 用 `browser action=console` / `diagnostics` / `performance` 读取页面控制台、未捕获异常、浏览器日志、HTTP 失败和性能数据；面板“控制台”页签显示同一份实时数据与性能摘要。
- 发送 bundle 时附带最近 30 条轨迹；Agent 也可用 `browser action=trace` 查询。
- Agent 每次工具动作广播 `activity` 事件。面板据此显示活动横幅、目标高亮、Agent 指针（移动、点击涟漪、停留淡出）和“接管”按钮。接管后 Agent 的下一步返回 `preempted`。
- `browser action=point` 允许 Agent 显式指向某个元素并显示标签，不点击、不修改页面。

## 安全

- 浏览器页面在独立 Chromium 进程和 profile 中运行，无法访问 Blora 源、cookie、本地文件或桌面。
- 顶层导航只允许 http(s)，默认拒绝私网/回环和云元数据地址；人在 URL 栏显式打开本地地址时，仅把该来源加入当前会话的允许列表。
- 禁用扩展、同步、默认应用、组件更新、QUIC 和 WebRTC 非代理 UDP；下载与文件选择器不在 v1 范围内。
- 原始 `cdp` 工具动作不再暴露给模型。
- 页面文本、元素描述、轨迹摘要、控制台/错误文本和源码提示按不可信字符串渲染，使用 `textContent`；日志与网络缓冲有上限并在导航时清空。
- 单会话编辑日志最多 500 条、轨迹最多 200 条；空闲 15 分钟关闭 Chromium。

## 已知边界

- v1 编辑主文档 DOM；跨域 iframe 内部、Canvas/WebGL 像素和页面 JS 行为修改由 Agent 改源码。
- 复制元素使用 `cloneNode(true)`，不复制事件监听，作为视觉副本供 Agent 实现。
- 诊断目前只覆盖主 frame：Worker、跨域 iframe 内部的控制台与网络事件不会进入面板；Core Web Vitals（LCP/CLS/长任务）尚未安装 PerformanceObserver，只有按需的 navigation/resource/paint/metrics 快照。
- 控制台与网络缓冲在每次主文档导航时清空，不跨页面保留历史；单页最多 300 条、文本截断到 2000 字符。
- 当前没有内建每会话 HTTP 代理；顶层导航和工具动作受策略约束，但页面子资源仍可能访问私网地址。需要更严格的子资源隔离时，应在 `cdp.rs` 启动参数中接入会话级代理并做 CONNECT/域名校验。
- 面板 v1 只展示单活动标签页；多标签页的数据模型已保留，UI 尚未开放。
- 检查器暂未提供属性/class 批量编辑、元素重排和响应式补丁作用域；这些已记录为后续阶段。

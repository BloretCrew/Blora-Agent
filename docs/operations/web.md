# Web 界面说明

Web 页面沿用 CrewRouter 的 Blora Agent 页面，并由 `web/index.html` 加载本地静态资源。页面负责会话、模型选择、连接器管理和恢复流程，本地适配由 `web/blora-local-adapter.js` 处理。

## 资源加载

- 入口 `web/index.html` 引用 `/blora-agent.js`、`/blora-agent.css`、`/blora-agent-watch.js`、`/blora-agent-watch.css` 及页面所需的本地脚本和样式。
- `crates/blora-server/src/assets.rs` 使用 `include_str!` 将上述资源嵌入服务端，`crates/blora-server/src/app_routes.rs` 提供对应静态路由。
- 通用筛选器由 `web/model-library-filter-bar.js` 和 `web/model-library-filter.css` 提供，模型库弹窗通过 `window.PageFilterBar` 使用它。
- 设计系统资源位于 `web/vendor/design`，通过 `/vendor/{path}` 提供；图标和 Markdown 解析依赖也位于 `web/vendor`。
- 本机模式所需的 `window.app`、`window.BloraStepUp` 及本机 API 兼容层由 `web/blora-local-adapter.js` 提供。

## 主要模块

- `web/blora-agent.js` 实现 Blora Agent 页面状态、会话、聊天记录、模型库和连接器交互。
- `web/blora-foundation.js`、`web/blora-dialog.js`、`web/blora-select-icons.js` 和 `web/dom.js` 提供页面基础组件与 DOM 工具。
- `web/ba-right-panel.js` 和 `web/i18n.js` 分别负责右侧面板与界面文案。
- `web/blora-agent-watch.js`、`web/liquid-glass.css` 和 `web/themes.css` 提供页面适配与主题样式。

## 验证

可使用 `node --check` 检查静态 JavaScript 语法。服务端资源嵌入与路由通过 `cargo check -p blora-server` 和 `cargo test -p blora-server` 验证。浏览器端交互仍需在真实服务上验证。

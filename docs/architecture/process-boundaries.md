# 进程边界

## 第一阶段

`blora` CLI 与 Runtime、SQLite 运行在同一进程。数据文件默认 `~/.blora/state.sqlite`。

## 当前进程

```text
blora                 有 daemon 时附着有限 viewer；无 daemon 时暂仍内嵌 Runtime 启动完整 TUI
blora daemon start    前台 loopback daemon；Unix 可选 --background，单独持有 Runtime/SQLite
blora daemon attach   有限 session viewer（列表/搜索/创建/快照/run/审批/input/SSE/lease），不是完整 TUI
blora --web / web     原有本地 Web 进程
```

Web 不得直接访问工作区文件、密钥或 Provider。工具执行始终发生在 Runtime 进程（或未来的 Execution Backend 进程）中。

## 后台会话与客户端（设计目标）

本机 daemon 应是 Runtime、会话执行和 SQLite 的唯一所有者。终端/Web 作为客户端附着同一会话，关闭一个客户端只释放其连接租约，不自动取消 Agent。最后一个客户端通过正常退出路径时可询问是否取消运行；异常断连默认继续工作。客户端重连依靠规范事件日志的 sequence 补齐状态。

daemon start 以 `BLORA_HOME/daemon.lock` 独占 advisory lock；更新后的 CLI 普通 Runtime 打开路径持有同一文件的共享 lock，因此 daemon 运行时拒绝第二个 CLI Runtime/SQLite owner，daemon 启动也拒绝已有共享 owner。该互斥只覆盖采用此 lock protocol 的新版本 CLI；旧版或其他直接打开 SQLite 的进程不受它保护。

当发现 daemon 时，`blora` 默认入口会使用 HTTP client 附着有限 viewer；没有 daemon 时暂保留旧的进程内完整 TUI。本地完整 TUI 的全部 Runtime 操作尚未迁移到 HTTP；viewer 覆盖 session 列表/搜索/摘要、快照、mock/real run、审批/input/steer、SSE 事件订阅、按 cursor 断线重连与 bounded canonical history 补放，以及 lease 心跳/原子退出。Git/文件/设置等完整主 TUI 操作仍未迁移。daemon 支持前台生命周期及 Unix 显式 detached 启动，stop 会等待最多 35 秒确认 discovery 清除；Windows 当前用户专属 DACL 已实现但尚待 Windows runner 验收，Windows 后台启动仍未支持；macOS lifecycle 尚未 runner 验收。这不表示跨平台 service management 或 daemon 自动重启已交付。

# SDK 本地嵌入与多宿主接入计划

## 目标与已确认决策

目标是让应用项目能够接入完整 Blora Agent，而不是把 Agent 限定为用户预先安装并单独操作的 CLI，同时保留连接已经运行的本机 Blora daemon 的路径。

已确认的要求：

- 支持 Node/TypeScript、Python、浏览器应用和 Rust 宿主。
- Node/Python 的完整 SDK 优先采用 SDK 托管配套 CLI 子进程的方式；本轮没有获准将 Rust GPL runtime 通过 N-API/PyO3 链接进宿主进程。
- Agent 至少要提供流式对话、取消、完整文件/进程工具能力、审批回调和可持久化会话/恢复。
- Node/Python 托管 CLI 与连接现有 daemon 是两种不同的运行模式，不自动发现 daemon、不自动切换。新统一入口必须显式选择模式。
- 保留现有 Node `Agent.start()`、`DaemonAgent.connect()`、remote gateway、restricted worker 和 SDK stdio 协议；本机连接功能不能被替换或移除。
- Python 本轮需要既能启动托管 Agent，也能显式连接本机 daemon。
- 浏览器 Agent 运行在用户自己的后端；浏览器 SDK 只调用应用后端，不运行本机二进制、不直连本机 daemon、不持有模型密钥或 daemon bearer。
- Provider 保持通用，不将 SDK 改成 Anthropic 专用。

## 当前架构事实

- `crates/blora-sdk` 已提供 Rust 宿主可直接调用的进程内 Agent facade；核心运行时包含本地工具、审批、事件流、取消以及内存/SQLite 存储。
- Node/Python 完整 SDK 通过 `blora sdk --stdio` JSON-RPC 使用完整 Rust runtime，但目前依赖用户提供 CLI（显式路径、`BLORA_BIN` 或 `PATH`）。
- Node 已有 HTTP/SSE daemon 和 remote gateway client，以及 Linux x64/arm64 的受限 worker。该 worker 没有完整 harness 的文件/shell/SQLite 能力，不能作为完整 SDK 的替代物。
- Python 已加入本机 daemon client，但托管 stdio 同样仍依赖外部 CLI。
- 仓库尚无可供浏览器使用的完整后端 API 实现。SDK-only gateway 是受限、只读 Plan 的专用接口，不等同于通用浏览器应用后端。
- CLI 安装器会在安装时下载对应 Release 二进制；不能因此宣称 SDK 已内含完整 CLI，也不能在没有验证平台、来源校验、安装行为与许可证提供方式时把自动下载描述为已完成。

## 已完成

截至 2026-11-28：

- 提交 `221db9a`：Node `openAgent()` 强制显式选择 `managed`、`local`、`remote` 或 `embedded`；原有 Node daemon client 保留。
- 提交 `221db9a`：Python 新增 `open_agent()` 与本机 daemon 的基础 HTTP/SSE client，覆盖显式 loopback 连接、健康检查、会话创建/打开、run request ID、状态查询/等待和 SSE sequence/history 补放；新增基础测试。
- 未提交的后续工作区改动（本计划记录，不代表已提交）：新增 Node `@bloret-crew/blora-agent-sdk/browser` 同源 Fetch/SSE 入口、会话/run/取消/状态接口和测试；补了 Python daemon 输入/审批接口与事件 gap recovery、类型 stubs；更新 Node/Python 文档、SDK 包导出及 Node/Python 检查脚本、发布说明。
- 定向验证曾通过：Node SDK 测试 11 项通过、1 项因 worker 测试环境跳过；Python unittest 4 项通过；browser tests 2 项通过；Python wheel 构建成功并包含 `__init__.pyi` / `local.pyi`。

## 未完成工作（按优先级）

### P0：恢复干净基线并完成当前改动审查

- 当前工作区还包含 SDK 任务之外的未提交 Runtime/CLI/server/storage/TUI 改动，另有未跟踪 `.main-review/`、`.subagent-migration/` worktree 目录。不得覆盖、重置或一并提交；先由维护者确认归属并隔离后，再对 SDK 改动做完整审查。
- Python `local.py` 最近还经过安全/验证调整，需要重新检查格式、异常路径、SSE 帧行为和测试；尤其需检查连接超时/关闭、HTTP 错误传播、超限响应处理及 server history 分页一致性。
- 上一次 Node 项目级脚本 `sh scripts/check-sdk-node.sh` 未通过：构建 CLI 被共享工作区 `crates/blora-server` 错误阻断，报告 `future cannot be sent between threads safely`，与 SDK 改动无关。需在干净或隔离环境重跑，不能把它记为 SDK 通过。
- 修正 Python 检查脚本对新增类型 stub 的 wheel 检查并验证整个 `scripts/check-sdk-python.sh`。现有完整测试曾在设置 `BLORA_BIN` 时通过。

### P1：Node SDK 安装即用的完整 CLI 分发

- 建立独立于现有 restricted worker 的 CLI 平台产物/包。首批目标平台按 CLI Release 矩阵：Linux x64、macOS x64/arm64、Windows x64。
- 明确平台包选择、版本同步、架构校验、可执行权限、启动参数、资源清理与缺失/不支持平台错误。保留 `binaryPath`、`BLORA_BIN`、PATH 覆盖与现有 `Agent.start()` 语义。
- 为 SDK 托管完整 CLI 增加安装后消费者 smoke test，验证实际调用 `sdk --stdio`，而不是只验证 restricted worker。
- 决定是否将完整 CLI 二进制按平台 optional dependency 发布或采用经过校验的延迟下载。若采用下载，需实现 HTTPS 来源固定/摘要或签名验证、失败处理、缓存目录与可重现安装；不能依赖 CLI installer postinstall 而不作明确披露。
- 核算 npm 包/安装体积、平台支持矩阵和运行时最低版本；确保 GPL-3.0-or-later 对应源码可获得，并在 Release 文档说明。
- 托管模式只启动 SDK 所属子进程；不得隐式附着已有 daemon。连接已有 daemon 继续走显式 `mode: "local"`。

### P2：Python SDK 安装即用的完整 CLI 分发

- 为 Python 确定可维护的发布格式：按支持平台构建 wheel 并携带对应 CLI，或建立可验证的平台 binary dependency。不要让纯 Python sdist 安装时静默下载并执行未经校验的二进制。
- 首批验证 Linux/macOS/Windows Python ABI/架构组合；不支持平台明确给出 `binary_path`、`BLORA_BIN` 或 PATH 覆盖方式。
- 保持 `Agent.start()` 兼容，新托管模式继续复用 stdio 协议，明确 mode，不自动发现或切换本机 daemon。
- 更新 PyPI build/publish workflow，检查 wheel 内 binary 架构、完整 CLI 启动、协议兼容版本和 GPL 对应源码；同时验证 sdist 行为。
- Python daemon adapter需补齐稳定的类型声明及 API parity：健康能力协商、session list/create/open/snapshot、run submit/status/wait/cancel、SSE 断线重连与 history gap 补放、审批/input 列表/动作。明确 daemon 缺少能力时 fail closed。

### P3：浏览器端 SDK 与可用后端集成

- 当前 browser-safe 入口是应用后端 client，不是 Blora server。实现与测试后端适配器（可由 Node/Python SDK 托管 stdio Agent 或由 Rust `blora-sdk` 驱动），定义认证、会话创建/读取、run submit、request status、取消、事件 SSE、审批/input 往返协议。
- 处理运行时并发、会话/用户隔离、run request ID 幂等、SSE sequence/replay、断线恢复、取消语义、审批拒绝默认值及中断 run 的人工核查流程。
- 加入浏览器 client 的类型声明、真实浏览器/Fetch/SSE contract 测试与打包 smoke；确保 browser 子路径及其依赖树不含 Node 内置模块。
- 后端必须负责鉴权、CSRF/Origin 校验、workspace/provider/凭据管理和工具授权。浏览器入口不接受本机 daemon control token，不允许跨源重定向，不暴露 shell/文件权限或模型 key。
- 文档明确 SDK-only gateway 目前采用受限工具策略，不能直接满足完整工具后端；要么实现应用专属后端适配，要么单独评估服务器权限边界，禁止默认把 loopback daemon 当浏览器远端 API。

### P4：Rust SDK 发布与统一验收

- Rust SDK 已是进程内核心；补充独立发布可行性与宿主示例，不重写 Runtime。
- 核实 `docs/sdk/quickstart-rust.md` 对自定义 Store 接入状态的说明与当前 `AgentBuilder::store` 实际实现一致。
- 建立跨 SDK conformance：模式必须显式、stdio protocol negotiation、通用 Provider、流式事件、取消、完整工具与审批、SQLite session 重启恢复、本机 daemon 连续事件/补放、interrupted 安全语义、browser backend contract。
- CI 使用平台矩阵验证 binary 包和安装产物，不只验证 Linux restricted worker。对 npm/PyPI 消费者包进行干净目录安装与真实协议 smoke。
- 只有当所有目标平台和模式通过之后，才可在 README/Release 文档宣称“安装 SDK 即可运行完整 Agent”。

## 关键文件

- Node：`sdks/node/index.js`、`index.d.ts`、`local.js`、`package.json`、`browser.js`、`browser.d.ts`、`test/`、`scripts/`。
- Python：`sdks/python/blora_agent/client.py`、`local.py`、`__init__.py` 与 `.pyi` 类型声明、`pyproject.toml`、`tests/`。
- Runtime/protocol：`crates/blora-sdk/`、`crates/blora-sdk-protocol/src/lib.rs`、`crates/blora-cli/src/main.rs`、`crates/blora-server/src/sdk.rs`。
- 发布/文档：`.github/workflows/sdk-package.yml`、`pypi.yml`、`sdk.yml`、`release.yml`、`scripts/check-sdk-node.sh`、`scripts/check-sdk-python.sh`、`docs/protocols/sdk-protocol.md`、`docs/protocols/local-api.md`、`docs/operations/release.md`、两个 SDK README。

## 建议验收命令

```sh
BLORA_BIN="$PWD/target/debug/blora" BLORA_DAEMON_BIN="$PWD/target/debug/blora" node --test sdks/node/test/*.test.js
BLORA_BIN="$PWD/target/debug/blora" PYTHONPATH="$PWD/sdks/python" python3 -m unittest discover -s sdks/python/tests -v
(cd sdks/node && npm pack --dry-run)
python3 -m pip wheel --no-deps --wheel-dir target/python-wheel sdks/python
cargo test -p blora-sdk -p blora-sdk-protocol -p blora-agent-worker
```

上述项目级 Cargo/完整检查必须在干净工作树或已确认的合并基线上执行。浏览器端验收还需真实应用后端 contract 测试；当前没有可直接复用的完整后端实现。

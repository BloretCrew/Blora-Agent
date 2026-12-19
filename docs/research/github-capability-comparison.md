# Blora Agent 与 opencode 的 GitHub 能力对比

日期：2026-12-19

## 结论摘要

Blora Agent 当前实现的是一个可运行的 GitHub Actions 评论代理，并已把标准提交、推送和同仓库 Pull Request 创建收敛到编排器。它覆盖事件解析、触发词匹配、协作者权限校验、Issue/PR 上下文加载、分支准备、模型执行、工作流结果评论、eyes reaction、遗留改动自动提交推送、Pull Request 创建或更新、附件下载、基础分页和限流重试。Action 也已按 Release 归档格式下载二进制，并上传会话 artifact。

它还没有达到“完整 GitHub 平台集成”的程度。Issue 修复已能跨运行复用已有 Blora 分支和 PR，评论运行具备基于标记的去重和机器人评论过滤；`schedule` 和 `workflow_dispatch` 已接入 `GITHUB_RUN_ID` 幂等标记与稳定分支。认证模块已有 GitHub App JWT、installation token 查询、Actions OIDC 校验和 token 解析原语，`blora-server` 也已提供 `POST /exchange_github_app_token`，包含 JWKS 缓存、白名单、限流、`jti` 重放保护和 installation token 刷新。除此之外，模型侧仍缺少内置 GitHub 工具，仓库级并发锁、持久化运行 claim、部分生命周期操作和持续事件 watch 尚未补齐。

opencode 的 v1 文档展示了更完整的 GitHub Action 使用方式，包括 GitHub App 安装引导、OIDC 换取 App token、自动开 PR、Continue 修改 PR 等。但当前 `materials/opencode` 源码快照（2.4.3）中能找到的是 V1 legacy 服务的 OIDC token exchange 及其测试、Console event watch、GitHub Copilot provider 和仓库维护工具；`anomalyco/opencode/github@latest` 的 Action 与 `opencode github` CLI 实现不在该快照内。因此对比时应把 opencode 的“文档声明能力”和“源码确认能力”分开。

## Blora Agent 当前已实现

| 能力 | 当前状态 | 源码依据 |
| --- | --- | --- |
| CLI 安装 | `blora github install` 生成 `.github/workflows/blora.yml`，支持 `--force`、`--provider`、`--model`、`--permission`、`--mentions`，以及 `--use-oidc`、`--oidc-exchange-url`、`--oidc-audience`、`--use-github-token`、`--app-id`、`--app-private-key-secret` | `crates/blora-cli/src/github.rs`，`crates/blora-github/src/workflow.rs` |
| 默认工作流 | 订阅 `issue_comment` 和 `pull_request_review_comment`，默认触发词 `/blora,/ba,@blora`，默认 `permission: auto`，默认权限为 `contents/issues/pull-requests: write`；OIDC 模式按需增加 `id-token: write` | `crates/blora-github/src/workflow.rs` |
| 事件解析 | 支持 `issue_comment`、`pull_request_review_comment`、`issues`、`pull_request`、`schedule`、`workflow_dispatch`；未知事件报错 | `crates/blora-github/src/event.rs:126-139` |
| 触发规则 | 评论触发词大小写不敏感并按词边界匹配；只有触发词时只做总结或行内审查，不主动改文件；`issues`、`schedule`、`workflow_dispatch` 必须有 `prompt`；单独的 `pull_request` 无 `prompt` 时默认审查 | `crates/blora-github/src/mention.rs:29-68`，`crates/blora-github/src/prompt.rs:17-61` |
| GitHub API 读取 | REST 封装覆盖仓库、协作者权限、Issue/PR 读取与列表、分支、Checks、Commit Statuses、Actions Runs、Search、Contents 和 Releases；多页列表支持 `Link` 分页并拒绝跨 origin 链接 | `crates/blora-github/src/api.rs:30-210`，`crates/blora-github/src/api.rs:408-450` |
| GitHub 写操作（编排器） | 对触发对象添加和删除 `eyes` reaction，发布 Issue/PR 评论；同仓库改动自动创建 Pull Request，已存在同分支 PR 时更新标题和正文。`GithubApi` 还封装了 Issue 创建更新、标签、指派、milestone、PR 状态/draft、review/review comment、分支 ref、commit status 和 repository dispatch，但当前执行链路尚未调用这些操作 | `crates/blora-github/src/api.rs:107-377`，`crates/blora-github/src/run/preserve.rs:24-110` |
| HTTP 传输 | 保留响应头，支持 429、限流 403、5xx 重试和 `Retry-After`/`x-ratelimit-reset` 等待，并已抽象可注入 `RetryRuntime`；生产运行时仍使用阻塞式 `thread::sleep`，未接入取消 token | `crates/blora-github/src/http.rs:18-84`，`crates/blora-github/src/api.rs:269-374` |
| 认证链路 | 已有 GitHub App RS256 JWT、installation token 查询、OIDC JWT/JWKS 校验、trust policy 和解析优先级；`blora-server` 提供 `POST /exchange_github_app_token`，支持 Bearer/JSON assertion、白名单、`jti` 重放保护、限流和 token 缓存刷新；Action 支持 App、OIDC 与 `use_github_token` 输入；`run` 会把解析出的 token 注入模型子进程的 `GH_TOKEN`、`GITHUB_TOKEN` 和 `GIT_ASKPASS`，且不修改父进程环境 | `crates/blora-github/src/auth.rs`，`crates/blora-github/src/exchange.rs`，`crates/blora-server/src/github_oidc_api.rs`，`crates/blora-cli/src/github.rs`，`github/action.yml` |
| 诊断 | `blora github doctor` 检查认证来源、token 类型与已知过期时间、API/Git 主机、仓库读权限、可选 `GITHUB_ACTOR` 权限和本地 workflow 文件 | `crates/blora-cli/src/github.rs`，`crates/blora-github/src/api.rs` |
| 协作权限 | 通过 collaborators permission API 校验 `write` 或 `admin`；`schedule` 没有触发者时跳过，其余没有 actor 的事件失败 | `crates/blora-github/src/run/notifications.rs:12-29` |
| 分支准备 | Issue、schedule、dispatch 创建 `blora/...` 非默认分支；同仓库 PR 检出 head 分支；fork PR 创建本地 `blora/pr...` 分支并指向 fork remote | `crates/blora-github/src/run/branch.rs:18-67` |
| 上下文组装 | 将 Issue/PR 标题、正文、评论、文件、reviews 和行内评论的文件/行号/`diff_hunk` 拼进提示词 | `crates/blora-github/src/prompt.rs:73-131`，`crates/blora-github/src/prompt.rs:134-220`，`crates/blora-github/src/event.rs:255-265` |
| 附件处理 | 下载 `github.com/user-attachments` 附件到本地并改写为路径；当前文档说明模型不能直接看图片像素 | `crates/blora-github/src/attach.rs:12-35`，`github/README.md:101` |
| 提交与推送 | 自动提交模型留下的脏改动并排除 `.blora/`、`.env`、`.env.local`、`.env.*.local`；拒绝推送默认分支；push 使用一次性 `http.extraheader` | `crates/blora-github/src/run/preserve.rs:12-50` |
| 提交身份 | 固定为 `Blora Agent <blora-agent@users.noreply.github.com>`，非 schedule 事件可把触发者写入 `Co-authored-by` | `crates/blora-github/src/git.rs:171-214` |
| Action 安装与可观测性 | 按平台选择 `tar.gz` 或 Windows `.zip`，校验 Release 的 `SHA256SUMS.txt` 或显式 `checksum`，PATH 已有 `blora` 且指定 `version` 时校验版本；评论末尾附 Actions run 链接，会话 JSON 作为 artifact 上传并保留 14 天 | `github/action.yml`、`.github/workflows/release.yml`、`scripts/test-github-action-install.sh` |
| 错误处理 | GitHub 异常和模型失败会脱敏后写回评论，推送失败会包含 diff stat | `crates/blora-github/src/run/execute.rs:48-62`，`crates/blora-github/src/run/preserve.rs:46-49` |

`cargo test -p blora-github --lib --no-fail-fast --offline` 在本轮核对时 55 个测试全部通过。

## Blora Agent 已确认的缺口和文档偏差

### 1. 跨运行 Issue PR 复用已落地，并发幂等仍需加强

`crates/blora-github/src/prompt.rs` 已改为由编排器自动提交、推送并创建或更新 Pull Request，默认 `permission: auto` 下不再要求模型自己执行 `git commit`、`git push` 和 `gh pr create`。`preserve_edits` 会在非默认分支上提交并推送，同仓库场景下创建或更新 PR。

Issue 评论和 `issues` 事件现在会先查找同一仓库、同一目标分支下 head 分支以 `blora/issue{编号}-` 开头的开放 PR，找到后直接检出该分支并在推送后更新原 PR。PR 查询会核对 `head.repo.full_name`，避免误用 fork 中的同名分支，并支持分页。

当前限制是查找和创建 PR 之间没有仓库级锁，两个并发运行仍可能同时创建新分支和 PR。`schedule` 和 `workflow_dispatch` 现在会用仓库、计划/工作流、输入和 `GITHUB_RUN_ID` 生成稳定标记与分支，能避免同一 run 重试重复执行，并能区分不同 run；若要保证严格并发幂等，仍需持久化运行记录或仓库级串行化，并在创建后检查是否出现重复 PR。

### 2. `yolo`/`bypassPermissions` 文档已修正

`github/README.md` 和 `docs/operations/github.md` 已说明：`yolo`/`bypassPermissions` 会跳过确认，包括危险命令。当前策略仍按 `Dangerous` 在 `Yolo` 下允许执行，因此需要保留审批边界时不能使用 `yolo`。

如果产品目标是“CI 中即使 `yolo` 也禁止 force push 和递归删除”，需要在策略层增加硬限制，不能只靠文档。

### 3. GitHub Action 自动下载、平台选择和校验已落地

`.github/workflows/release.yml` 发布的是归档文件，例如 `blora-${version}-linux-x86_64.tar.gz`、`blora-${version}-macos-x86_64.tar.gz`、`blora-${version}-macos-aarch64.tar.gz` 和 `blora-${version}-windows-x86_64.zip`，并为各归档生成 SHA-256，最终汇总为 Release 资产 `SHA256SUMS.txt`。`github/action.yml` 按同一平台命名下载并解压，支持 `version`、`checksum` 输入，未显式提供 checksum 时从 `SHA256SUMS.txt` 读取并强制校验；PATH 中已有 `blora` 且指定 `version` 时，只有版本一致才直接复用，否则下载指定版本。Windows 优先使用 `unzip`，不可用时回退到 PowerShell `Expand-Archive`。

安装脚本的本地契约和下载测试在 `scripts/test-github-action-install.sh`，由 `.github/workflows/ci.yml` 的 `action` job 执行。当前仍以 Release 资产存在为前提：如果历史 Release 没有 `SHA256SUMS.txt`，调用方需要显式传入 `checksum`。

### 4. 仍需补齐的缺失或未闭环部分

- 认证链路已接入 Action、工作流生成、`blora github run` 子进程环境、`blora-server` 交换端点和 `doctor` 基础检查；服务端已支持 installation token 缓存和过期前刷新，客户端每个 job 仍会重新解析一次 token。`doctor` 已能打印 token 类型和已知过期时间，但仍未验证 App installation、fork 写权限、OIDC endpoint 可达性、workflow `permissions` 或缺失的 App 权限。
- `POST /exchange_github_app_token` 已接入 `blora-server`，但需要部署方配置 App ID、私钥和 OIDC 白名单；它没有持久化运行状态或仓库级并发锁，`jti`、限流和 installation token 缓存只在单进程内存中，多实例部署需要共享状态。
- `GithubApi` 已有较完整的 REST 封装，覆盖仓库、Issue/PR、评论、标签、指派、milestone、review/review comment、draft、Branches、Checks、Commit Statuses、Actions Runs、Search、Contents、Releases 和 repository dispatch；仍未覆盖移除 assignee、PR merge、编辑/删除 Issue 评论、labels/milestones 列表、Actions workflow dispatch/cancel、创建 check run、创建/编辑 Release、通用仓库搜索，且这些封装尚未暴露给模型。
- 没有 GitHub 专用工具集。`crates/blora-tools/src/lib.rs:203-207` 只有通用 git 工具 `git_status`、`git_diff`、`git_log`、`git_branch`、`git_worktree`；模型需要通过 shell 自行调用 `git`/`gh`。
- 运行去重和机器人防循环已完成基础版本：评论运行优先使用 GitHub delivery ID，其次评论 ID，标记保存在回复正文中，默认忽略 `blora-agent[bot]` 并支持 `BLORA_IGNORE_BOTS`。`schedule`/`workflow_dispatch` 使用仓库、计划/工作流、输入和 `GITHUB_RUN_ID` 生成稳定标记与分支，同一 run 重试会在 PR 存在时跳过；并发运行仍可能同时通过检查，评论发布失败后的重试没有可靠的持久化 claim，标记扫描也依赖评论可见性。
- 没有类似 opencode Console event watch 的主动唤醒机制，也不能在 job 结束后继续跟踪 PR/Issue/commit/Actions run 的新事件。
- HTTP 重试层已支持基础 429/403/5xx、`Link` 分页、可注入 `RetryRuntime`、按状态码分类的 `GithubErrorKind` 和 GitHub Enterprise API/Git 主机配置；生产运行时仍使用阻塞式 `thread::sleep`，没有接入取消 token，统一分页和 `X-GitHub-Request-Id` 上下文尚未覆盖所有端点。
- 仓库内的 `.github/workflows/opencode.yml` 是仓库自身维护流程，引用外部 Action，不是 Blora 产品实现的 GitHub 功能，不能算作 Blora 能力。

## opencode 源码快照中的 GitHub 能力

当前 `materials/opencode` 目录版本为 `2.4.3`。这里将“当前源码确认存在”和“v1 文档描述但快照未找到实现”分开列出。

### 源码确认存在

| 能力 | 当前状态 | 源码依据 |
| --- | --- | --- |
| GitHub Actions OIDC token exchange | `POST /exchange_github_app_token`，校验 GitHub Actions OIDC JWT 的 issuer/audience/JWKS，使用 `@octokit/auth-app` 查询仓库安装并返回 installation access token | `materials/opencode/services/legacy/src/api.ts:17-83` |
| Repository claim 解析 | 从 OIDC payload 的 `repository` 和可选 `repository_id` 解析 owner/repo/id | `materials/opencode/services/legacy/src/github.ts:3-16` |
| App 未安装和异常响应 | 未安装返回 404 和 App 安装链接；GitHub 异常返回 502；有对应单元测试 | `materials/opencode/services/legacy/src/api.ts:61-81`，`materials/opencode/services/legacy/test/api.test.ts:37-57` |
| Console event watch | 通过 OpenCode Console 监听 GitHub PR、Issue、commit、Actions run、workflow job 等事件并在变化时唤醒 session；包含 WebSocket/轮询、去重、settle、唤醒窗口和频率限制 | `materials/opencode/packages/core/src/plugin/provider/opencode-watches.ts:143-180`，`282-330` |
| 自动识别 GitHub shell 结果 | 解析 `gh pr create` 输出的 PR URL、`git push` 输出的仓库和分支，并据此创建 watch | `materials/opencode/packages/core/src/plugin/provider/opencode-watches.ts:746-785` |
| GitHub Copilot provider | OAuth/企业域名/`COPILOT_GITHUB_TOKEN` 以及 Copilot API 访问；属于模型 provider，不是 Issue/PR 自动化 | `materials/opencode/packages/core/src/plugin/provider/github-copilot.ts:160-205` |
| 项目专属 PR 搜索工具 | 使用 `GITHUB_TOKEN` 调 GitHub Search API 搜索 `anomalyco/opencode` 的开放 PR | `materials/opencode/.opencode/tool/github-pr-search.ts:3-63` |
| 项目和技能级 GitHub CLI 用法 | `review` 命令通过 `gh pr view`/`gh pr diff` 审查 PR；`report` skill 通过 `gh issue list`/`gh release view`/`gh issue create` 搜索和创建 Issue | `materials/opencode/packages/core/src/plugin/command/review.txt:24-26`，`materials/opencode/packages/core/src/plugin/skill/report.md:18-32` |
| 仓库自身 triage 自动化 | 使用 `actions/github-script` 做标签、评论、关闭等维护动作，并显式豁免 `opencode-agent[bot]` 等机器人 | `materials/opencode/.github/workflows/triage-pr-standards.yml:29-34` |

### v1 文档声明但当前源码快照未找到的内容

`materials/opencode/services/site/src/docs/v1/content/zh-cn/github.mdx` 描述了 GitHub App 安装引导、`opencode github install`、`opencode github run`、Workflow 输入和事件行为，但当前目录中未找到 `anomalyco/opencode/github@latest` 对应的 `action.yml` 或 `opencode github` CLI 实现。文档声明包括：

- 触发词 `/opencode`、`/oc`。
- 支持 `issue_comment`、`pull_request_review_comment`、`issues`、`pull_request`、`schedule`、`workflow_dispatch`。
- 输入 `model`、`agent`、`prompt`、`token`、`github_token`、`use_github_token`、`oidc_base_url` 等。
- Issue 修复时自动在新分支工作并创建 PR；PR review 可继续修改该 PR；`schedule` 和 `workflow_dispatch` 的输出写入日志和 PR。
- 默认通过 Actions OIDC 换取 OpenCode GitHub App installation token；`use_github_token: true` 时回退到调用方的 `GITHUB_TOKEN`，也支持 PAT。

这些属于文档描述能力。当前源码快照可以确认 OIDC exchange 服务与测试存在，但无法据此确认 Action 的执行封装、自动开 PR 逻辑或 `opencode github` CLI 已在本快照中实现。

## 两者对比

| 维度 | Blora Agent | opencode（当前材料） |
| --- | --- | --- |
| 认证 | 已有 App JWT、installation token、OIDC 校验和解析原语；`blora-server` 交换端点、Action、工作流、CLI 子进程凭证和 `doctor` 基础校验已接通 | `services/legacy` 确认存在 OIDC 换 GitHub App installation token；v1 文档声明 `use_github_token` 回退 |
| 安装体验 | `blora github install` 只写工作流，不安装 App、不配置 secrets | v1 文档称 `opencode github install` 引导 App/workflow/secrets；当前快照未找到 CLI 实现 |
| 产品 Action 源码 | `github/action.yml` 和 `crates/blora-github` 均在仓库内 | 当前快照未找到 `anomalyco/opencode/github@latest` Action 源码 |
| 事件与触发 | 支持六类事件；评论需命中触发词；`schedule`/`workflow_dispatch`/`issues` 需 `prompt` | v1 文档支持六类事件和 `/opencode`/`/oc`；另有 Console event watch 可在会话中主动监听 GitHub 变化 |
| 自动创建 PR/Issue | 同仓库改动已自动提交、推送，按 Issue 编号复用已有 Blora PR，并创建其他新 PR；`schedule`/`workflow_dispatch` 使用 run 级稳定分支；自动创建 Issue 和严格并发幂等仍缺失 | v1 文档称会自动建分支并开 PR；源码中另有 `report` skill 的 `gh issue create` 用法规约 |
| GitHub API 操作面 | 已有较完整 REST 封装，覆盖 Issue/PR、评论、标签、指派、milestone、review、Branches、Checks、Commit Statuses、Actions Runs、Search、Contents、Releases 和 repository dispatch；执行链路实际用到 reaction、评论和 PR 创建/更新；模型侧尚未提供内置 GitHub 工具，部分生命周期操作仍缺失 | 当前源码确认的通用 API 能力主要是 OIDC exchange；PR 搜索是项目专属工具；没有看到通用完整 GitHub REST 封装 |
| 行内审查 | 支持 `pull_request_review_comment`，将文件、行号和 `diff_hunk` 加入提示词 | v1 文档声明支持同一事件；当前快照可从 `review` 命令看到 `gh pr view`/`gh pr diff` 审查流程 |
| 权限 | 协作者必须 `write` 或 `admin`；`schedule` 跳过；标准提交和 PR 流程已由编排器执行，不再依赖模型在 `auto` 下自行运行 `git push` | 文档主要依赖 GitHub App 权限和 workflow `permissions`；当前源码未见同等协作者检查逻辑 |
| 附件/图片 | 下载 user-attachments 并改写为本地路径，当前模型不能读取图片像素 | 当前快照未找到 GitHub Action 附件处理实现；通用产品具备图片输入能力 |
| 持续观察/唤醒 | 单次 Actions job，结束后不能继续跟踪事件；session 已上传 artifact | 源码确认 Console watch 可跟踪 PR、Issue、commit、Actions run、workflow job 并唤醒 session |
| 周边 GitHub 能力 | 只有通用 git 工具，无 GitHub Copilot provider，无 PR 搜索工具 | 有 GitHub Copilot provider、项目专属 PR 搜索、review/report 技能，以及仓库自身 triage workflows |

## 最终判断

Blora Agent 的 GitHub 功能已经具备“可运行的评论代理”闭环，适合在 Issue/PR 评论中让模型读取上下文、回复、修改当前分支，并在非默认分支上自动提交、推送、按 Issue 复用或创建 PR。它已经支持评论级运行去重、机器人过滤和 run 级自动化去重，但实现重点仍是一次 GitHub Actions 事件处理，尚未覆盖持续事件观察、托管认证部署、严格并发幂等、模型侧 GitHub 工具和剩余生命周期操作。

与 opencode 对比时，Blora 当前明确少于 opencode v1 文档目标和源码确认能力的是 App 安装引导、事件 watch 和模型侧 GitHub 工具；服务端 token exchange 和跨运行 Issue PR 复用已经有基础实现，但严格并发幂等仍不完整。当前 opencode 快照并没有提供 Action/CLI 源码作为直接对照，因此不能据此断言 opencode 当前版本已经把文档中的所有能力完整实现。

## 完整实现路线图

这里把“完整”定义为达到 opencode v1 文档描述的 GitHub Action 体验，并补齐平台化运行所需的安全性、认证、API、事件监听和可观测性。当前 opencode 快照只确认了 OIDC 交换服务和 Console watch 的实现，Action 与 CLI 以 v1 文档作为产品目标。

### P0：让默认 Action 形成无人值守闭环

标准主链路已经落地：默认 `permission: auto` 下，模型修改当前非默认分支后，由编排器自动提交、推送，并在同仓库场景创建或更新 PR；Action 也能按 Release 归档下载 `blora` 并上传 session artifact。当前只剩下面这些收尾项：

1. `github/action.yml` 已支持 Windows 归档下载、checksum 校验，以及 PATH 已有 `blora` 且指定 `version` 时的版本一致性检查；发布前补一次真实 Windows runner 端到端验证。
2. 为并发运行增加仓库级幂等保护，避免两个 Issue 评论运行在“查 PR—建分支—建 PR”窗口内同时创建重复 PR；`schedule`、`workflow_dispatch` 的 run 级幂等键已落地，但仍需持久化 claim 和仓库级串行化。
3. 补齐推送、建 PR、评论三类失败路径的结构化报告和回归测试；建 PR 成功后保留 PR URL 已在标准输出和 job summary 落地。
4. 为 PR 评论和 review comment 流程补 fork PR 写权限错误提示和回归测试，明确 `GITHUB_TOKEN`、PAT、GitHub App token 的差异。
5. 如果产品要求“CI 中即使 `yolo` 也禁止 force push 和递归删除”，在策略层增加独立硬限制；否则保持当前文档说明。

验收标准：同一 Issue 连续两次修复请求复用同一 PR，并发请求也不会创建重复 PR；默认分支仍被拒绝；Linux/macOS runner 在无预装 `blora` 时能安装并运行；评论失败时 PR URL 仍可在 job summary 查到。

### P1：补齐认证和安装体验

`crates/blora-github/src/auth.rs` 已提供 GitHub App RS256 JWT、installation token 查询、Actions OIDC JWT/JWKS 校验、trust policy 和解析优先级；`crates/blora-github/src/exchange.rs` 与 `crates/blora-server/src/github_oidc_api.rs` 已接通仓库内 `POST /exchange_github_app_token`。Action 输入、工作流生成、CLI 子进程凭证注入和 `doctor` 基础仓库检查也已经接通；剩余工作是：

1. 将现有交换服务的 `jti`、限流和 installation token 缓存升级为多实例持久化状态，并补充部署级端到端测试；当前实现已包含 OIDC/JWKS 校验、repository/ref/workflow/subject/event 白名单、`jti` 重放保护、限流、installation 查询、未安装 App 的 404 安装链接和异常 502。
2. 完善 `blora github doctor`：检查 token 类型与过期时间、App installation、fork 写权限、OIDC endpoint 可达性，以及 workflow 文件中的 `permissions` 和认证配置。
3. 为客户端 `blora github run` 增加跨 job 复用或本地持久化缓存；当前每个 job 会重新解析一次 token，服务端交换缓存和客户端进程内 `TokenCache` 已实现。
4. 将凭据脱敏扩展到 API 错误、git 错误、会话导出、artifact 和评论内容的全部路径，并增加泄露回归测试。
5. 为 `blora github install` 增加交互式 App 安装和 secrets 引导，或明确输出需要人工完成的 App 注册与权限配置步骤。

验收标准：App 模式能在同仓库和 fork PR 上完成读取、评论、推送和建 PR。未安装 App 时 `doctor` 给出安装链接和缺失权限。token 不会出现在 git 配置、日志、评论和会话 artifact 中。

### P2：补齐 PR 和 Issue 生命周期

`GithubApi` 已覆盖多数 Issue/PR 生命周期操作，执行链路已能读取上下文、加 reaction、发评论、按 Issue 复用已有 PR、创建/更新 PR，并支持基础链接分页。完整生命周期还需要：

1. 补齐 `GithubApi` 剩余操作：移除 assignee、PR merge、编辑/删除 Issue 评论、labels/milestones 列表、Actions workflow dispatch/cancel、创建 check run、创建/编辑 Release、通用仓库搜索。
2. 将 Issue PR 复用扩展为严格并发幂等：在仓库级锁或持久化 claim 下完成分支/PR 检查与创建，处理重复 PR 收敛和 stale head 分支回收。
3. 将评论标记去重扩展为持久化运行去重：使用 `GITHUB_RUN_ID`、delivery ID、comment ID 和 PR 编号记录已处理状态，覆盖并发、失败重试、评论不可见和 reaction 重复等场景。
4. 完善机器人防护：支持组织级配置和通配规则，记录被忽略的原因，并验证 Blora 自身评论、已删除评论和 edited 评论不会造成循环或重复唤醒。
5. 规范失败路径。推送失败、建 PR 失败和评论失败要分别报告，保留本地 diff 摘要；建 PR 成功后保留 PR URL 已在标准输出和 job summary 落地，仍需补回归测试。

验收标准：同一 Issue 连续两次修复请求不会创建重复 PR。PR 评论修改会推到现有 head 分支。fork PR 在 token 不足时有明确的失败原因。机器人自身评论不会再次触发任务。

### P3：补齐 GitHub HTTP 层和完整 API 封装

`GithubApi` 已保留响应头，支持 `Link` 分页、429/限流 403/5xx 重试、可注入 `RetryRuntime` 和按状态码分类的 `GithubErrorKind`，并已提供 GitHub Enterprise API/Git 主机配置。仍需要：

1. 为事件分页、检查项分页、搜索分页和 Actions 分页补统一分页器，确认 `Link` 跨主机拒绝和 `X-GitHub-Request-Id` 可追踪。
2. 将生产运行时阻塞的 `thread::sleep` 接入可取消运行时；测试覆盖 429、限流 403、5xx 指数退避、超时、最大重试次数和不重试普通 403。
3. 扩大 `GithubErrorKind` 在全部端点和上游交换客户端中的覆盖，确保对外错误不包含原始响应中的敏感内容，并增加脱敏回归测试。
4. 补齐 `GithubApi` 剩余操作并统一分页/错误语义：移除 assignee、PR merge、编辑/删除 Issue 评论、labels/milestones 列表、Actions workflow dispatch/cancel、创建 check run、创建/编辑 Release 和通用仓库搜索。
5. 校验 GitHub Enterprise 的 API base、Git host 和 OIDC JWKS 地址配置，补端到端测试，并确保所有 URL 由统一配置派生，禁止把用户输入直接拼进主机地址。
6. 增加 GitHub 专用内置工具，用单个 `github` 工具承载查询和执行动作，在读操作和写操作上明确分类。工具服务通过配置注入 token 和 API base，工具执行不打印 token。
7. 为工具补充 `catalog`、`mode_policy`、`registry`、`text_dispatch`、`outcome_dispatch` 和权限规则测试。写操作在 `auto` 下进入审批，在 GitHub 自动化场景中由编排器或显式 allow 规则授权。

验收标准：存在超过 100 条评论、文件和 review 的 PR 时上下文完整分页。触发限流和 5xx 时按响应头重试并最终成功。GitHub Enterprise 地址、错误分类和凭据脱敏有测试覆盖。

### P4：补齐持续事件和主动唤醒

当前每个 Actions job 只处理一个事件，job 结束后无法继续观察 PR、Issue、commit、Actions run 或 workflow job。opencode 源码中的 Console watch 可以跟踪这些变化并唤醒 session，Blora 需要提供等价机制。

可选实现路径有两类：

1. 托管 webhook 服务。验证 `X-Hub-Signature-256`，按仓库和事件去重，保存 delivery，使用队列调度 Blora，支持并发组、退避、取消和运行状态查询。
2. Actions 轮询或 `repository_dispatch`。在没有托管服务时，用定时工作流轮询目标 PR 或 workflow 状态，通过 `repository_dispatch` 启动后续任务。轮询需要保存上次观察位置并做去重。

同时扩展事件解析和上下文：

1. 支持 `push`、`pull_request_review`、`workflow_run`、`check_run`、`workflow_job`、`merge_group`、`repository_dispatch` 和 `issue_comment` 的 edited 事件。
2. 为每种事件定义是否可读上下文、是否需要触发词、是否允许改代码、默认提示词和权限检查方式。
3. 增加 `blora github watch` 或等价服务入口，展示已观察对象、最近事件、唤醒原因和失败状态。
4. 控制成本。watch 必须支持关注窗口、事件合并、settle 延迟、每仓库和每会话频率上限，以及用户显式停止。

验收标准：PR 新提交、review 变化、checks 完成和 workflow run 失败能触发配置好的后续任务，同一事件不会重复唤醒。watch 在会话结束后能明确显示停止状态，超过频率上限时合并事件并记录原因。

### P5：补齐外围能力和差异项

这些能力不属于最小主链路，但属于和 opencode 当前产品面保持接近所需的差异项：

1. 审查模板和 `review` 技能，使用结构化 PR 上下文输出可提交的 review。
2. 用内置 `github` 工具暴露 Issue/PR 搜索、release 查询和报告类技能，同时保留 `gh` 作为人工调试入口。
3. 将 GitHub Copilot 作为独立模型 provider 评估。它解决模型调用来源，不替代 Issue/PR 自动化。
4. 支持仓库自身 triage workflow 模板，覆盖标签、指派、检查、评论和机器人豁免。
5. 改善附件体验。若模型需要读取图片像素，需要把 GitHub 附件纳入现有的图片输入媒体链路，并限制下载大小和类型。

### 测试和发布门槛

每个阶段的交付都需要补充对应测试，不能只修改实现：

1. `blora-github` 单元测试覆盖事件解析、工作流渲染、Action 资产选择、分支准备、自动提交、PR 幂等、评论去重、OIDC 交换缓存/重放/限流和凭据脱敏。
2. 使用本地假 GitHub HTTP 服务完成集成测试，覆盖分页、限流重试、5xx、权限不足、fork PR 和 GitHub Enterprise。
3. 在真实 GitHub 测试仓库里运行 Linux runner 的端到端测试，至少覆盖 Issue 修复自动开 PR、PR 评论更新 head、无权限触发者被拒绝和 fork PR 认证失败。
4. 发布前验证 Release 资产命名和 Action 下载逻辑一致。Release 现在会生成 SHA-256 并汇总 `SHA256SUMS.txt`，Action 下载后会强制校验 checksum。
5. 每次修改 GitHub 主链路后运行 `cargo test -p blora-github --lib --no-fail-fast`。修改策略、运行时、CLI 或工具时，同时运行对应 crate 测试和 `cargo test --workspace`。

### 建议实施顺序

先完成 P0 的跨运行幂等和失败路径收尾，确保默认配置能稳定完成评论修复和 PR 生命周期。随后完成 P1，解决 App 安装引导、多实例交换状态、doctor 诊断和 fork PR 权限。P2 与 P3 可并行推进，P2 的剩余缺口主要是模型侧工具和严格并发幂等，P3 的剩余缺口是传输层收尾。P4 需要单独的服务部署和队列设计，适合在主链路稳定后实施。P5 根据产品优先级逐项安排。

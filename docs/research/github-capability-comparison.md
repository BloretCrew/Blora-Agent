# Blora Agent 与 opencode 的 GitHub 能力对比

日期：2026-12-17

## 结论摘要

Blora Agent 当前实现的是一个可运行的 GitHub Actions 评论代理基础版。它已经覆盖事件解析、触发词匹配、协作者权限校验、Issue/PR 上下文加载、分支准备、模型执行、工作流结果评论、eyes reaction、遗留改动自动提交推送和附件下载等主链路。

它还没有达到“完整 GitHub 平台集成”的程度。主要缺口是没有 GitHub App/OIDC 托管令牌交换、没有自动创建 PR 或 Issue 的产品能力、没有事件 watch、没有标签/checks/Actions API/搜索/分页封装，并且 Action 默认的 `permission: auto` 与非交互执行会阻断模型自行执行 `git commit`、`git push` 和 `gh pr create`。此外，Action 的自动下载 URL 尚未匹配仓库当前的 release 归档格式。

opencode 的 v1 文档展示了更完整的 GitHub Action 使用方式，包括 GitHub App 安装引导、OIDC 换取 App token、自动开 PR、Continue 修改 PR 等。但当前 `materials/opencode` 源码快照（2.4.3）中能找到的是 V1 legacy 服务的 OIDC token exchange 及其测试、Console event watch、GitHub Copilot provider 和仓库维护工具；`anomalyco/opencode/github@latest` 的 Action 与 `opencode github` CLI 实现不在该快照内。因此对比时应把 opencode 的“文档声明能力”和“源码确认能力”分开。

## Blora Agent 当前已实现

| 能力 | 当前状态 | 源码依据 |
| --- | --- | --- |
| CLI 安装 | `blora github install` 生成 `.github/workflows/blora.yml`，支持 `--force`、`--provider`、`--model`、`--permission`、`--mentions` | `crates/blora-cli/src/github.rs:17-39`，`crates/blora-github/src/workflow.rs:121-135` |
| 默认工作流 | 订阅 `issue_comment` 和 `pull_request_review_comment`，默认触发词 `/blora,/ba,@blora`，默认 `permission: auto`，权限为 `contents/issues/pull-requests: write` | `crates/blora-github/src/workflow.rs:78-116` |
| 事件解析 | 支持 `issue_comment`、`pull_request_review_comment`、`issues`、`pull_request`、`schedule`、`workflow_dispatch`；未知事件报错 | `crates/blora-github/src/event.rs:126-139` |
| 触发规则 | 评论触发词大小写不敏感并按词边界匹配；只有触发词时只做总结或行内审查，不主动改文件；`issues`、`schedule`、`workflow_dispatch` 必须有 `prompt`；单独的 `pull_request` 无 `prompt` 时默认审查 | `crates/blora-github/src/mention.rs:29-68`，`crates/blora-github/src/prompt.rs:17-61` |
| GitHub API 读取 | 查询协作者权限、仓库默认分支、Issue 及评论、PR 及文件/评论/review comments/reviews | `crates/blora-github/src/api.rs:30-106` |
| GitHub 写操作（编排器） | 对触发对象添加和删除 `eyes` reaction，发布 Issue/PR 评论 | `crates/blora-github/src/api.rs:107-137`，`crates/blora-github/src/run/notifications.rs:35-72` |
| 协作权限 | 通过 collaborators permission API 校验 `write` 或 `admin`；`schedule` 没有触发者时跳过，其余没有 actor 的事件失败 | `crates/blora-github/src/run/notifications.rs:12-29` |
| 分支准备 | Issue、schedule、dispatch 创建 `blora/...` 非默认分支；同仓库 PR 检出 head 分支；fork PR 创建本地 `blora/pr...` 分支并指向 fork remote | `crates/blora-github/src/run/branch.rs:18-67` |
| 上下文组装 | 将 Issue/PR 标题、正文、评论、文件、reviews 和行内评论的文件/行号/`diff_hunk` 拼进提示词 | `crates/blora-github/src/prompt.rs:73-131`，`crates/blora-github/src/prompt.rs:134-220`，`crates/blora-github/src/event.rs:255-265` |
| 附件处理 | 下载 `github.com/user-attachments` 附件到本地并改写为路径；当前文档说明模型不能直接看图片像素 | `crates/blora-github/src/attach.rs:12-35`，`github/README.md:101` |
| 提交与推送 | 自动提交模型留下的脏改动并排除 `.blora/`、`.env`、`.env.local`、`.env.*.local`；拒绝推送默认分支；push 使用一次性 `http.extraheader` | `crates/blora-github/src/run/preserve.rs:12-50` |
| 提交身份 | 固定为 `Blora Agent <blora-agent@users.noreply.github.com>`，非 schedule 事件可把触发者写入 `Co-authored-by` | `crates/blora-github/src/git.rs:171-214` |
| 可观测性 | 评论末尾附 Actions run 链接；会话导出到 `$RUNNER_TEMP/blora-session.json`，但 Action 没有上传 artifact 的步骤 | `crates/blora-github/src/run/execute.rs:107-112`，`github/action.yml:73-110` |
| 错误处理 | GitHub 异常和模型失败会脱敏后写回评论，推送失败会包含 diff stat | `crates/blora-github/src/run/execute.rs:48-62`，`crates/blora-github/src/run/preserve.rs:46-49` |

`cargo test -p blora-github --lib --no-fail-fast` 在本轮核对时 25 个测试全部通过。

## Blora Agent 已确认的缺口和文档偏差

### 1. 默认 `permission: auto` 与非交互执行冲突

`github/action.yml:16-19` 将 Action 的默认权限设为 `auto`。`crates/blora-cli/src/github.rs:204-223` 会以 `interactive: false`、`can_ask: false` 启动运行时。

在 `auto` 模式下，`crates/blora-policy/src/rules.rs:489-507` 把 `git commit`、`git push` 以及 `gh pr create`/`gh issue create` 归为需要人工确认的命令，`crates/blora-policy/src/rules.rs:587-605` 也把 `git push` 列为高影响命令。`crates/blora-policy/src/lib.rs:503-530` 对高影响命令和需要人工确认的命令返回 `Ask`。运行时的非交互路径在无法询问用户时返回 `AwaitingApproval`，见 `crates/blora-runtime/src/coordinator/auto_review.rs:433-438`、`519-521`。

结果是，模型按提示词自行执行 `git commit`、`git push` 或 `gh pr create` 时，默认配置下可能直接以“需要人工批准”失败。要让模型在 GitHub Actions 中独立完成提交、推送和开 PR，通常需要显式设置 `permission: bypassPermissions`，或通过未来增加的权限规则配置放行这些命令。编排器自身的遗留改动提交/推送由 `CommandRepo` 直接执行，不经过模型 shell 策略，因此这两条路径的行为要区分看待。

### 2. `yolo`/`bypassPermissions` 行为与文档矛盾

`github/README.md:102` 和 `docs/operations/github.md:40` 声称危险命令在 `yolo` 下仍然会失败，但 `crates/blora-policy/src/lib.rs:541-545` 对 `Dangerous` 在 `Yolo` 下返回 `Decision::Allow`，测试在 `crates/blora-policy/src/lib.rs:1395-1400` 也明确断言 `rm -rf x` 和 `git push --force` 被允许。

当前文档已经过期。如果继续保持这一安全预期，需要修改执行策略并增加硬限制；如果以现有策略为准，则应修正文档。

### 3. GitHub Action 自动下载逻辑与 Release 资产不匹配

`.github/workflows/release.yml:51-67` 发布的是归档文件，例如 `blora-${version}-linux-x86_64.tar.gz`、`blora-${version}-macos-x86_64.tar.gz`、`blora-${version}-macos-aarch64.tar.gz` 和 `blora-${version}-windows-x86_64.zip`。`npm/blora-agent/bin/install.js:21-31` 使用相同的平台归档命名规则并负责解压。

`github/action.yml:61-71` 则直接查找名为 `blora-x86_64-unknown-linux-gnu` 的单个文件并执行 `curl -o .../blora`，没有把 tar.gz/zip 解压为可执行文件。使用当前 Release 产物时，若 PATH 中没有预装的 `blora`，Action 的自动下载步骤会失败。因此现阶段 Action 实际上依赖 PATH 中已有的 `blora`，除非另行发布未归档的裸二进制资产。

### 4. 其他缺失或未闭环部分

- 没有 GitHub App 安装、应用权限管理或 Actions OIDC token exchange 服务。
- 没有自动创建 PR、Issue、标签、checks/status、Actions API、Search API 和分页处理。`crates/blora-github/src/api.rs` 仅封装当前事件上下文和评论所需的接口。
- 没有 GitHub 专用工具集。`crates/blora-tools/src/lib.rs:203-207` 只有通用 git 工具 `git_status`、`git_diff`、`git_log`、`git_branch`、`git_worktree`；模型需要通过 shell 自行调用 `git`/`gh`。
- 没有类似 opencode Console event watch 的主动唤醒机制，也不能在 job 结束后继续跟踪 PR/Issue/commit/Actions run 的新事件。
- 会话 JSON 虽然导出到 `$RUNNER_TEMP/blora-session.json`，但 `github/action.yml` 没有 `actions/upload-artifact` 步骤，runner 清理后不会保留。
- `github/README.md` 未在安装步骤明确提示：无人工交互的 Action 若需要模型自行提交、推送和开 PR，通常要设置 `permission: bypassPermissions`。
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
| 认证 | Action 直接使用 `GITHUB_TOKEN` 或 `BLORA_GITHUB_TOKEN`；没有 App/OIDC 托管交换 | `services/legacy` 确认存在 OIDC 换 GitHub App installation token；v1 文档声明 `use_github_token` 回退 |
| 安装体验 | `blora github install` 只写工作流，不安装 App、不配置 secrets | v1 文档称 `opencode github install` 引导 App/workflow/secrets；当前快照未找到 CLI 实现 |
| 产品 Action 源码 | `github/action.yml` 和 `crates/blora-github` 均在仓库内 | 当前快照未找到 `anomalyco/opencode/github@latest` Action 源码 |
| 事件与触发 | 支持六类事件；评论需命中触发词；`schedule`/`workflow_dispatch`/`issues` 需 `prompt` | v1 文档支持六类事件和 `/opencode`/`/oc`；另有 Console event watch 可在会话中主动监听 GitHub 变化 |
| 自动创建 PR/Issue | 工作流不自动创建 PR；模型需自行调用 `gh pr create`，且默认 `auto` 会被策略阻断 | v1 文档称会自动建分支并开 PR；源码中另有 `report` skill 的 `gh issue create` 用法规约 |
| GitHub API 操作面 | 读取 Issue/PR 上下文、协作者权限、默认分支，发布评论和 eyes reaction；缺标签、checks、Actions、搜索和分页 | 当前源码确认的通用 API 能力主要是 OIDC exchange；PR 搜索是项目专属工具；没有看到通用完整 GitHub REST 封装 |
| 行内审查 | 支持 `pull_request_review_comment`，将文件、行号和 `diff_hunk` 加入提示词 | v1 文档声明支持同一事件；当前快照可从 `review` 命令看到 `gh pr view`/`gh pr diff` 审查流程 |
| 权限 | 协作者必须 `write` 或 `admin`；`schedule` 跳过；默认 `auto` 与非交互操作冲突 | 文档主要依赖 GitHub App 权限和 workflow `permissions`；当前源码未见同等协作者检查逻辑 |
| 附件/图片 | 下载 user-attachments 并改写为本地路径，当前模型不能读取图片像素 | 当前快照未找到 GitHub Action 附件处理实现；通用产品具备图片输入能力 |
| 持续观察/唤醒 | 单次 Actions job，结束后不能继续跟踪事件；session 导出但未上传 artifact | 源码确认 Console watch 可跟踪 PR、Issue、commit、Actions run、workflow job 并唤醒 session |
| 周边 GitHub 能力 | 只有通用 git 工具，无 GitHub Copilot provider，无 PR 搜索工具 | 有 GitHub Copilot provider、项目专属 PR 搜索、review/report 技能，以及仓库自身 triage workflows |

## 最终判断

Blora Agent 的 GitHub 功能已经具备“可运行的评论代理”闭环，适合在 Issue/PR 评论中让模型读取上下文、回复、修改当前分支，并在非默认分支上保存改动。它的实现重点是一次 GitHub Actions 事件处理，尚未覆盖持续事件观察、GitHub App 托管认证、原生 PR/Issue 管理和完整 GitHub API 操作面。

与 opencode 对比时，Blora 当前明确少于 opencode v1 文档目标的是 App/OIDC 安装体验、自动创建 PR、事件 watch 和更丰富的 GitHub 操作能力；另一方面，当前 opencode 快照并没有提供 Action/CLI 源码作为直接对照，因此不能据此断言 opencode 当前版本已经把文档中的所有能力完整实现。

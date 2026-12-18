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

## 完整实现路线图

这里把“完整”定义为达到 opencode v1 文档描述的 GitHub Action 体验，并补齐平台化运行所需的安全性、认证、API、事件监听和可观测性。当前 opencode 快照只确认了 OIDC 交换服务和 Console watch 的实现，Action 与 CLI 以 v1 文档作为产品目标。

### P0：让默认 Action 形成无人值守闭环

这是当前最优先的工作。默认工作流在 `permission: auto` 下仍会阻断模型自行执行的 `git commit`、`git push` 和 `gh pr create`，所以当前产品还不能稳定完成“评论要求修复，代理改代码，然后创建 PR”的主流程。

建议把 GitHub 自动化中的提交、推送和建 PR 收敛到编排器，模型只负责修改文件并回复结果。这样既能保留 `auto` 权限模式对任意 `git push` 的限制，也能让默认分支保护、路径排除和幂等逻辑由可信代码控制。具体工作包括：

1. 扩展 `BloraGitHub::Repo` 和运行状态，让编排器记录基线、当前分支、是否有改动、是否已推送，以及目标仓库和分支。
2. 在 Issue、`schedule`、`workflow_dispatch` 产生改动时，自动提交非默认分支，通过 GitHub API 创建 Pull Request。已存在同分支 PR 时更新 PR，避免重复创建。
3. 在 PR 评论和 review comment 流程中继续修改当前 PR 的 head 分支。同仓库 PR 直接推送。fork PR 只有认证 token 具备 fork 写权限时才推送，否则返回明确的可操作错误。
4. 调整提示词，默认不再要求模型自己执行 `git` 和 `gh` 完成标准 PR 流程。保留“仅解释、总结、审查”时不提交也不开 PR 的规则。
5. 修复 `github/action.yml` 的安装逻辑。发布资产当前命名为 `blora-${version}-${platform}.tar.gz`，Action 需要解析 release tag、下载正确归档、解压到临时目录并加入 `GITHUB_PATH`。安装失败信息要包含期望资产名和仓库地址。
6. 在 Action 中增加 `actions/upload-artifact`，会话 JSON 使用固定 artifact 名和合理保留期。artifact 中不得包含 token、环境变量或完整私有请求头。
7. 修正文档中 `yolo` 仍会拒绝危险命令的错误描述。要么保持策略与文档一致，要么把“GitHub 自动化使用的命令白名单”做成独立能力，避免通过 `bypassPermissions` 解决主链路问题。

验收标准：默认 `permission: auto` 的 Issue 评论要求修复后能成功提交非默认分支、推送并创建 PR，评论中包含 PR 链接。默认分支、force push、递归删除和受保护路径仍然失败或被拒绝。Action 在没有预装 `blora` 的 Linux runner 上能自动安装并运行。

### P1：补齐认证和安装体验

当前只支持 `BLORA_GITHUB_TOKEN` 或 `GITHUB_TOKEN`，没有 GitHub App 安装与令牌交换。为了支持 fork PR、跨仓库操作和更细粒度权限，需要增加认证层：

1. 新建 `blora-github` 认证模块，封装 GitHub App 的 RS256 JWT 生成、installation 查询和 installation access token 请求。JWT 使用短过期时间，installation token 按仓库缓存并在过期前刷新。
2. 实现 GitHub Actions OIDC 客户端。Action 请求 `id-token: write`，向可配置的交换端点提交 OIDC JWT，换取当前仓库的 GitHub App installation token。交换服务必须校验 issuer、audience、签名 JWKS、`repository`、`repository_id`、`ref` 和 `workflow_ref` 白名单，并做重放保护和限流。
3. 定义认证优先级：显式 `BLORA_GITHUB_TOKEN`、App installation token、OIDC exchange、`GITHUB_TOKEN`。记录实际采用的认证来源，但日志只显示来源名称。
4. 增加 `blora github doctor`，检查 token 类型与过期时间、App 是否安装、仓库权限、fork 写权限、OIDC endpoint 可达性和工作流 `permissions`。
5. 扩展 `blora github install`，可选生成 GitHub App 模式的工作流，包含 `id-token: write` 和所需最小权限。Secret 与变量保持显式，不把私钥写入仓库或 workflow 文件。
6. 统一实现凭据脱敏，覆盖 API 错误、git 错误、会话导出、artifact 和评论内容。测试中注入唯一 token 字符串并断言所有输出都不包含它。

验收标准：App 模式能在同仓库和 fork PR 上完成读取、评论、推送和建 PR。未安装 App 时 `doctor` 给出安装链接和缺失权限。token 不会出现在 git 配置、日志、评论和会话 artifact 中。

### P2：补齐 PR 和 Issue 生命周期

当前 API 只能读取上下文、加 reaction 和发评论。完整生命周期还需要：

1. 扩展 `GithubApi`，加入 Issue 和 PR 的创建、查询、更新、关闭、重新打开、评论、标签、指派、review、review comment 和 draft 状态操作。
2. 实现自动 PR 的幂等策略。优先按 head 分支和 base 分支查找已存在 PR。分支已存在时更新现有 PR 的标题、正文和提交，避免因为重复评论创建多个 PR。
3. 增加运行去重。解析并记录 `GITHUB_RUN_ID`、delivery ID、comment ID 和 PR 编号，持久化已处理记录，至少在仓库 scope 内阻止重复执行和机器人自触发。
4. 补充机器人循环保护。忽略 Blora 自身账号和配置的 bot 账号评论，限制同一评论的重复 reaction，并在失败重试时避免重复发布完整错误评论。
5. 规范失败路径。推送失败、建 PR 失败和评论失败要分别报告，保留本地 diff 摘要。建 PR 成功后即使评论发布失败，也要在 job summary 和标准输出中暴露 PR URL。

验收标准：同一 Issue 连续两次修复请求不会创建重复 PR。PR 评论修改会推到现有 head 分支。fork PR 在 token 不足时有明确的失败原因。机器人自身评论不会再次触发任务。

### P3：补齐 GitHub HTTP 层和完整 API 封装

`GithubApi` 当前缺少响应头、分页、限流和重试，无法支撑大规模 Issue、PR、files、checks 和 Actions 数据。需要先完善传输层，再扩展端点：

1. 扩展 `HttpResponse`，保留状态码、关键响应头和 body，至少包括 `Link`、`X-RateLimit-*`、`Retry-After`、`X-GitHub-Request-Id`。
2. 实现统一请求器，支持 Link 分页、事件分页参数、429 和限流 403 的等待、5xx 指数退避、超时、最大重试次数和取消。测试使用可控时钟，避免真实等待。
3. 对 4xx 做结构化错误分类，区分认证失败、权限不足、资源不存在、校验失败、限流和次要速率限制。对外错误不包含原始响应中的敏感内容。
4. 增加完整端点封装，包括 Issues、Pull Requests、Reviews、Labels、Assignees、Milestones、Branches、Checks、Commit Statuses、Actions Runs 与 Workflows、Search、Repository Contents 和 Releases。
5. 支持 GitHub Enterprise API 主机和 Git 主机配置，所有 URL 由统一配置派生，禁止把用户输入直接拼进主机地址。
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
2. Issue 搜索、PR 搜索、release 查询和报告类技能，优先通过 `github` 工具完成，同时保留 `gh` 作为人工调试入口。
3. 将 GitHub Copilot 作为独立模型 provider 评估。它解决模型调用来源，不替代 Issue/PR 自动化。
4. 支持仓库自身 triage workflow 模板，覆盖标签、指派、检查、评论和机器人豁免。
5. 改善附件体验。若模型需要读取图片像素，需要把 GitHub 附件纳入现有的图片输入媒体链路，并限制下载大小和类型。

### 测试和发布门槛

每个阶段的交付都需要补充对应测试，不能只修改实现：

1. `blora-github` 单元测试覆盖事件解析、工作流渲染、Action 资产选择、分支准备、自动提交、PR 幂等、评论去重和凭据脱敏。
2. 使用本地假 GitHub HTTP 服务完成集成测试，覆盖分页、限流重试、5xx、权限不足、fork PR 和 GitHub Enterprise。
3. 在真实 GitHub 测试仓库里运行 Linux runner 的端到端测试，至少覆盖 Issue 修复自动开 PR、PR 评论更新 head、无权限触发者被拒绝和 fork PR 认证失败。
4. 发布前验证 Release 资产命名和 Action 下载逻辑一致。建议为归档生成校验和，并在 Action 下载后验证 checksum。
5. 每次修改 GitHub 主链路后运行 `cargo test -p blora-github --lib --no-fail-fast`。修改策略、运行时、CLI 或工具时，同时运行对应 crate 测试和 `cargo test --workspace`。

### 建议实施顺序

先完成 P0，确保默认配置可以稳定完成评论修复和开 PR。随后完成 P1，解决 fork PR 和跨仓库权限。P2 与 P3 可并行推进，P2 依赖 P3 的 HTTP 重试和 API 封装完成基础部分。P4 需要单独的服务部署和队列设计，适合在主链路稳定后实施。P5 根据产品优先级逐项安排。

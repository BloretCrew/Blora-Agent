# GitHub

协作者在 Issue 或 Pull Request 评论里写 `/blora`、`/ba` 或 `@blora`，Actions 会在该仓库的 runner 上运行 Blora Agent。触发词按词边界匹配，大小写不敏感，所以 `foo/blora` 和 `a@blora.com` 不会触发。

评论内容决定结果。解释、总结和审查只回复评论。对方明确要求修改时，代理改当前分支；工作流会在非默认分支自动提交、推送，并在同仓库的 Issue 修复场景创建或更新 Pull Request。

## 接入

```bash
blora github install
```

命令把 `.github/workflows/blora.yml` 写到当前工作区。文件已存在时需要 `--force`。`--provider` 和 `--model` 会写进工作流；省略时沿用 runner 上的 `BLORA_PROVIDER` 和 `BLORA_MODEL`。

仓库 Actions secrets 至少要有 `BLORA_API_KEY`。默认工作流沿用 `GITHUB_TOKEN`，需要访问 fork 或更高权限时另加 secret `BLORA_GITHUB_TOKEN`。也可以生成 App 或 OIDC 模式工作流：

```bash
# CrewRouter：一次浏览器授权绑定仓库到本人 API Key 并生成 OIDC 工作流（推荐）
blora github setup

# 仅生成 CrewRouter OIDC 工作流，稍后到 CrewRouter 控制台绑定仓库
blora github install --crewrouter-oidc https://你的CrewRouter地址

# 显式使用调用方的 GITHUB_TOKEN
blora github install --use-github-token

# GitHub App 私钥由仓库 secret 注入
blora github install --app-id 123456 --app-private-key-secret BLORA_APP_PRIVATE_KEY

# GitHub Actions OIDC 交换短时 installation token
blora github install \
  --use-oidc \
  --oidc-exchange-url https://blora.example.com/exchange_github_app_token \
  --oidc-audience blora-agent
```

工作流权限是 `contents: write`、`issues: write`、`pull-requests: write`，OIDC 模式另加 `id-token: write`。checkout 使用 `persist-credentials: false`。Action 和 `blora github run` 会准备 `GH_TOKEN`、`GITHUB_TOKEN` 和 `GIT_ASKPASS`，代理自己执行的 `git push` 与 `gh` 用这套凭证。编排器代为推送时，token 只出现在当次 git 命令的 `http.extraheader` 里，不写入 `.git/config`。

`blora-server` 已提供 `POST /exchange_github_app_token`，可以把 GitHub Actions OIDC assertion 换成 GitHub App installation access token。服务端需要配置 `BLORA_GITHUB_APP_ID` 和 `BLORA_GITHUB_APP_PRIVATE_KEY`，也可通过 `BLORA_GITHUB_API_BASE`、`BLORA_GITHUB_HOST`、`BLORA_GITHUB_APP_INSTALL_URL` 适配 GitHub Enterprise 和安装引导地址。

交换端点支持 Bearer OIDC JWT 和兼容的 JSON `{"assertion":"..."}` 两种调用方式。它会校验 issuer、audience、JWKS、仓库、ref、workflow、subject 和 event 白名单（对应 `BLORA_GITHUB_OIDC_REPOSITORIES`、`BLORA_GITHUB_OIDC_REFS`、`BLORA_GITHUB_OIDC_WORKFLOWS`、`BLORA_GITHUB_OIDC_SUBJECTS`、`BLORA_GITHUB_OIDC_EVENTS`），按仓库限流（`BLORA_GITHUB_OIDC_RATE_LIMIT`、`BLORA_GITHUB_OIDC_RATE_WINDOW_SECS`），记录 `jti` 防止重放，并缓存 JWKS（`BLORA_GITHUB_OIDC_JWKS_CACHE_SECS`）和 installation token，在过期前刷新。未安装 App 返回 404 和安装链接，GitHub 上游失败返回 502。`jti`、限流和 installation token 缓存目前只在单个服务进程内，多实例部署需要共享状态。

`blora github doctor --repository owner/name` 会解析认证来源，打印 token 类型和已知过期时间，调用 GitHub API 确认仓库可读，并在 `GITHUB_ACTOR` 存在时检查协作者权限。当前仍没有 App installation、fork 写权限、OIDC 端点可达性和 workflow permissions 的完整诊断。

触发者必须通过协作者权限接口被判定为 `write` 或 `admin`。`schedule` 没有触发者，跳过这步。

## 事件

`install` 只订阅 `issue_comment` 和 `pull_request_review_comment`。runner 另外接受 `issues`、`pull_request`、`schedule` 和 `workflow_dispatch`。后三者里，`issues`、`schedule`、`workflow_dispatch` 必须由 action 输入 `prompt` 提供任务；单独的 `pull_request` 事件在没有 prompt 时只做审查，不改文件。

Issue 会先切到 `blora/issue{编号}-{时间}`，避免直接改默认分支。同仓库 PR 检出 head 分支。fork PR 检出到本地 `blora/pr{编号}-{时间}`，推送目标是 fork。

评论的运行去重优先使用 GitHub delivery ID，其次是评论 ID。`schedule` 和 `workflow_dispatch` 没有 Issue 或 PR 编号时，会用仓库、计划/工作流、输入和 `GITHUB_RUN_ID` 组成稳定标记和分支名，因此同一 Actions run 的重试会跳过，不同 run 仍能继续执行。同仓库 `schedule` 产生的 PR 会在标准输出和 job summary 中保留 URL，即使评论发布失败也能找回。

行内 review 评论会把文件、行号和 diff 放进提示词。评论只有触发词时，默认是总结或审查，不改文件。

## 试跑

```bash
GITHUB_RUN_ID=dummy \
  blora github run --event ./event.json --dry-run
```

事件文件可以是 webhook 原文，也可以是带 `eventName`、`repo`、`actor`、`payload` 的包装 JSON。`--dry-run` 不调用模型，也不推送。

## 限制

没有托管 GitHub App，也没有公开的会话分享页。`blora-server` 的交换端点需要自行部署和配置 App 凭证；`jti`、限流和 installation token 缓存只在单进程内存中，多实例部署需要共享状态。仓库级并发锁和持久化运行 claim 仍未实现。fork 上的推送失败会写进评论，作业失败。图片附件保存为本地文件，`read_file` 只返回类型和尺寸。`yolo` 会跳过确认，包括危险命令，因此需要保留人工审批边界时不要使用该模式。提交时排除 `.blora/`、`.env`、`.env.local` 和 `.env.*.local`。

Action 定义在仓库的 `github/action.yml`。它按 Release 的平台资产下载，并强制校验 Release 的 `SHA256SUMS.txt` 或显式传入的 `checksum`；如果指定 `version` 且 PATH 中已有 `blora`，版本不一致时会改为下载指定版本。发布物还没准备好时，先把同版本的 `blora` 放进 PATH。

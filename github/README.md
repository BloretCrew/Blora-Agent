# 在 GitHub 里调用 Blora Agent

仓库协作者在 Issue 或 Pull Request 里写下 `/blora`、`/ba` 或 `@blora` 后，GitHub Actions 会在这个仓库的 runner 上启动 Blora Agent。

评论里的原话决定它做什么。只要求解释或审查时，它回复评论，不改文件。明确要求修复或修改时，它改代码；当前分支的改动会在非默认分支自动提交、推送，并在同仓库的 Issue 修复场景创建或更新 Pull Request。

## 安装

在目标仓库里运行：

```bash
blora github install
```

然后：

1. 提交并推送 `.github/workflows/blora.yml`
2. 在仓库的 Actions secrets 里添加 `BLORA_API_KEY`
3. 用有写权限的账号评论，例如 `/blora 总结这个问题` 或 `@blora 修好登录失败`

使用 CrewRouter 时，推荐一次 OAuth 授权完成仓库绑定并生成工作流（不需要把 `BLORA_API_KEY` 放进仓库 Secrets）：

```bash
blora github setup
```

命令会读取本地已登录的 CrewRouter 地址和当前仓库的 `git origin`（也可用 `--server`、`--repository` 指定），打开浏览器授权页：确认仓库、你的 GitHub 用户名并选择本人名下的一把 API Key 后，仓库就绑定到你本人。随后它会生成带 `BLORA_CREWROUTER_OIDC_BASE` 的 `.github/workflows/blora.yml`。只有你本人账号在该仓库发表的触发评论才会使用你的 Key 计费，其他协作者的评论不会消耗你的额度。管理员需要在 CrewRouter 管理后台「系统设置 → 认证 → GitHub Actions OIDC」开启按用户绑定开关（旧版 `config.json` 的 `githubActionsOidc` 全局模式仍兼容）。

也可以只生成工作流，稍后在 CrewRouter 控制台「安全设置 → GitHub Actions 模型绑定」或再次运行 `blora github setup` 完成绑定：

```bash
blora github install --crewrouter-oidc https://你的CrewRouter地址
```

这个模式生成的 `.github/workflows/blora.yml` 会：
- 在 `jobs.blora.permissions` 加上 `id-token: write`（同时保留 `contents` / `issues` / `pull-requests` 的写权限），并写入 `BLORA_PROVIDER: "crewrouter"` 和 `BLORA_CREWROUTER_OIDC_BASE`。
- 不写入 `BLORA_API_KEY`。Blora 先确认评论者有仓库写权限（`write` / `admin`），再向 `<CrewRouter地址>/oauth/github-actions` 换取 `crh_` token；运行中在 token 临近过期或收到 401 时会自动重新换取，因此 10 分钟有效期不影响长任务。模型留空时默认使用 CrewRouter 的 Key 模型队列（`auto`）。

服务端 CrewRouter 的按用户绑定模式由管理后台开关控制（存于数据库，即时生效，无需重启）。换 token 时会用 GitHub OIDC 中的 `(repository, actor_id)` 匹配绑定，未绑定的评论者会收到 403 并提示先绑定。旧的 `config.json` 模式需要配置 `githubActionsOidc`（`eventName` 设为 `issue_comment`，或用 `eventNames` 包含 `issue_comment`），并在 `repositories` / `refs` / `workflows` / `subjects` 精确配置本仓库和默认分支对应的 claim 值。具体配置格式见 CrewRouter 仓库 `docs/github-actions-oidc.md`。

注意：CrewRouter OIDC 不支持 `pull_request` / `pull_request_target` 和 `pull_request_review_comment` 事件。请从 Issue 或 Pull Request 的 **Conversation** 评论区触发（在那里评论 PR 也是 `issue_comment` 事件），不要在 Files 页对单行代码评论触发。

也可以指定供应商：

```bash
blora github install --provider openai --model gpt-4o-mini
```

认证默认使用 GitHub Actions 自动提供的 `GITHUB_TOKEN`。直接沿用调用方 token 时可以显式写入工作流：

```bash
blora github install --use-github-token
```

使用 GitHub App 私钥直连时，把私钥放进仓库 secret，再生成对应工作流：

```bash
blora github install \
  --app-id 123456 \
  --app-private-key-secret BLORA_APP_PRIVATE_KEY
```

使用 Actions OIDC 交换短时 installation token 时，`blora-server` 已提供 `POST /exchange_github_app_token`，部署时需要设置 `BLORA_GITHUB_APP_ID` 和 `BLORA_GITHUB_APP_PRIVATE_KEY`，再在仓库里生成工作流：

```bash
blora github install \
  --use-oidc \
  --oidc-exchange-url https://blora.example.com/exchange_github_app_token \
  --oidc-audience blora-agent
```

交换服务会验证 GitHub Actions OIDC 的 issuer、audience 和 JWKS，支持仓库、ref、workflow、subject、event 白名单，按仓库限流并拒绝 `jti` 重放。客户端会同时发送 `Authorization: Bearer` 和兼容的 JSON `assertion`。服务端还可通过 `BLORA_GITHUB_OIDC_REPOSITORIES`、`BLORA_GITHUB_OIDC_REFS`、`BLORA_GITHUB_OIDC_WORKFLOWS`、`BLORA_GITHUB_OIDC_SUBJECTS`、`BLORA_GITHUB_OIDC_EVENTS`、`BLORA_GITHUB_OIDC_RATE_LIMIT`、`BLORA_GITHUB_OIDC_RATE_WINDOW_SECS` 和 `BLORA_GITHUB_OIDC_JWKS_CACHE_SECS` 调整策略。`jti`、限流和 installation token 缓存保存在单个服务进程内，多实例部署需要接入共享存储。

## 评论示例

解释一个 Issue，不改代码：

```text
/blora 解释一下这个问题
```

按你的要求修：

```text
@blora 修好这个问题，并打开 Pull Request
```

在 PR 的 Files 页对某几行评论：

```text
/ba 给这里补上错误处理
```

触发者必须是仓库的 `write` 或 `admin`。

## 手动工作流

Action 位于 `bloret-crew/blora-agent/github`：

```yaml
name: blora

on:
  issue_comment:
    types: [created]
  pull_request_review_comment:
    types: [created]

jobs:
  blora:
    if: |
      contains(github.event.comment.body, '/blora') ||
      contains(github.event.comment.body, '/ba') ||
      contains(github.event.comment.body, '@blora')
    runs-on: ubuntu-latest
    permissions:
      contents: write
      issues: write
      pull-requests: write
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 1
          persist-credentials: false
      - uses: bloret-crew/blora-agent/github@main
        env:
          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          BLORA_API_KEY: ${{ secrets.BLORA_API_KEY }}
          BLORA_NETWORK: "1"
```

`schedule`、`workflow_dispatch` 和 `issues` 没有评论正文，要在 action 的 `prompt` 输入里写任务。`blora github install` 默认不订阅这三类事件。

同一评论或 delivery 重试时，运行会扫描已有 Blora 标记并跳过。`schedule` 和 `workflow_dispatch` 使用 `GITHUB_RUN_ID` 和输入生成稳定标记及分支，所以同一个 run 重试不会重复执行，不同 run 仍会运行；PR 创建成功后，即使评论发布失败，标准输出和 job summary 也会保留 PR URL。

## 本地试跑

```bash
GITHUB_RUN_ID=dummy GITHUB_TOKEN=... \
  blora github run --event ./event.json --dry-run
```

`--dry-run` 只打印将要送给模型的提示词。

非 dry-run 时，`blora github run` 会先按显式 token、GitHub App、Actions OIDC、`GITHUB_TOKEN` 的顺序解析凭证，再把它注入模型子进程的 `GH_TOKEN`、`GITHUB_TOKEN` 和 `GIT_ASKPASS`。token 不会写进 `.git/config`，也不会打印到日志。

Action 会按 runner 平台下载 Release 归档：Linux/macOS 使用 `.tar.gz`，Windows 使用 `.zip`，并从 Release 的 `SHA256SUMS.txt` 读取 SHA-256 后校验；也可以通过 `checksum` 输入显式指定。若 PATH 中已有 `blora` 且设置了 `version`，版本不一致时会下载指定的 Release 版本。

## 限制

- 支持 `GITHUB_TOKEN`、`BLORA_GITHUB_TOKEN`、GitHub App 私钥和 Actions OIDC token exchange。`blora-server` 已提供 `/exchange_github_app_token`，但没有公开托管服务，OIDC 模式需要自行部署并配置 App 凭证。
- `jti` 防重放、仓库级限流和 installation token 缓存目前只保存在单个 `blora-server` 进程内；多实例部署前需要接入共享存储。仓库级并发锁和持久化运行 claim 仍未实现，同一 Issue 的并发运行仍可能竞争创建 PR。
- `GITHUB_TOKEN` 通常推不回 fork。需要改 fork 上的 PR 时，换成对那个 fork 有写权限的 token。
- 不会把改动推送到仓库的默认分支。
- `--crewrouter-oidc` 模式下，Pull Request 的 Files 行内评论（`pull_request_review_comment`）会因 CrewRouter 的 OIDC 事件策略拒绝签发 token 而失败并回复原因；请在 Conversation 页评论。
- 图片附件会保存成文件。当前模型输入看不到像素，`read_file` 只描述类型和尺寸。
- `yolo`/`bypassPermissions` 会跳过确认，包括危险命令。CI 默认使用 `auto`，不要在没有独立隔离时改用 `yolo`。
- Release 需要包含对应平台资产和 `SHA256SUMS.txt`；如果历史 Release 没有校验文件，需要在 Action 输入中显式提供 `checksum`。

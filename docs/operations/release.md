# Release

当前测试版为 `27.0.0-beta.1`（Python 包版本按 PEP 440 标记为 `27.0.0b1`）。GitHub Release 由 `v*` 标签触发，提供 Linux、macOS 和 Windows CLI 二进制；npm 包 `@bloret-crew/blora-agent@27.0.0-beta.1` 安装时下载对应版本的 Release 资产。Python SDK 版本随本仓库发布，wheel 可从 `sdks/python` 构建；推送 `py-v*` 标签后由 `Python SDK` 工作流经 PyPI Trusted Publishing 发布。

Node SDK `@bloret-crew/blora-agent-sdk` 独立于 CLI 安装器版本。`SDK package` 工作流会分别构建并验证 Linux x64、arm64 静态 worker，然后打包并做离线安装测试，通过后经 npm Trusted Publishing 发布到 `beta` 标签。CLI 安装器由 `Release` 工作流在 Release 资产上传后以同样方式发布，同样只更新 `beta`，不替换 `latest`。

发布物必须包含对应源码，满足 GPL-3.0-or-later。二进制分发需提供 Corresponding Source 获取方式。

升级：打开已有 `state.sqlite` 时会按 `schema_migrations` 补齐数据库结构；备份先运行 `blora backup`。

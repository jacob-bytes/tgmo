# 发布流程

> 适用于当前的二进制 + systemd 部署（见 [ADR 0007](adr/0007-binary-systemd-deployment.md) 和 [ADR 0008](adr/0008-github-release-install.md)）。Release 由 `.github/workflows/release.yml` 构建。

## 1. 版本与 tag

- 版本号来自根 [Cargo.toml](../Cargo.toml) 的 `[workspace.package] version`。
- tag 使用 `vX.Y.Z`；预发布版本使用 `vX.Y.Z-rc.1`、`vX.Y.Z-beta.1` 等带连字符的形式。
- tag 必须等于工作区版本，或由工作区版本加 `-` 后缀；`.github/workflows/release.yml` 会拒绝不匹配的 tag。
- 带 `-` 的 tag 创建 GitHub pre-release，其他 tag 创建普通 release。`/releases/latest/download/...` 只指向最新普通 release；安装预发布版本时用 `--version <tag>`。
- 已公开发布的 tag 不应移动。如果 release 构建失败且尚未产生可用资产，可以删除该失败 tag（或改用新的补丁版本号），修复后重新触发；一旦 release 已有可用资产，不要再移动该 tag。

## 1.1 提交与 Release 条目规范

从上一个 tag 到目标 tag 的非合并提交必须使用以下前缀之一，Release 的 `### Changes` 直接由这些提交生成：

- `feat:` 新增功能；
- `fix:` 修复问题；
- `perf:` 性能优化。

例如：

```text
fix: 修复频道失权后的通知恢复
feat: 增加管理员数据源管理
perf: 减少状态查询的数据库往返
```

不合规的前缀（如 `docs:`、`ci:`、`chore:`）会让 `scripts/release-changes.sh` 返回非零，Release 工作流在创建或更新 GitHub Release 之前失败。文档、测试和 CI 变更应跟随相应的 `feat:`、`fix:` 或 `perf:` 提交一起提交。Release workflow 在 `publish` job 使用完整历史（`fetch-depth: 0`）生成条目。

## 2. 发布步骤

1. 确认 `main` 上的 CI 通过，工作区干净。
2. 如需新版本号，修改根 `Cargo.toml` 的版本并提交；需要时更新 `Cargo.lock`。
3. 创建并推送 tag：

   ```bash
   git tag -a v0.1.5 -m "TGMO v0.1.5"
   git push origin main
   git push origin v0.1.5
   ```

4. 打开 GitHub Actions 的 `release` 工作流，确认测试、两个架构的构建和 `publish` job 都成功。
5. 在 GitHub Release 页面确认资产存在、校验和一致，并在 Linux/systemd 主机上按 [M1 运行说明](operations-m1.md#41-一键安装推荐) 的步骤检查实际安装。

发布工作流在 Ubuntu 22.04 的 x86_64 和 arm64 runner 上构建。arm64 runner 依赖仓库为公开仓库；如果仓库改为私有，需要相应可用的 arm64 runner 或调整构建矩阵。二进制需要 glibc 2.35 或更新版本。

## 3. Release 资产

- `tgmo-linux-x86_64.tar.gz`
- `tgmo-linux-aarch64.tar.gz`
- `install.sh`
- `sbom.cdx.json`（CycloneDX 1.5 SBOM，由 `Cargo.lock` 生成）
- `SHA256SUMS`

每个 tarball 包含：

- `tgmo` 可执行文件
- `install.sh`
- `.env.example`
- `VERSION`（tag）
- `systemd/tgmo-*.service` 与 `systemd/tgmo-prune.timer`

## 4. 发布后验证

最少检查下载和校验路径：

```bash
base=https://github.com/jacob-bytes/tgmo/releases/download/v0.1.5
mkdir /tmp/tgmo-release-check
cd /tmp/tgmo-release-check
curl -fsSLO "$base/tgmo-linux-x86_64.tar.gz"
curl -fsSLO "$base/tgmo-linux-aarch64.tar.gz"
curl -fsSLO "$base/install.sh"
curl -fsSLO "$base/sbom.cdx.json"
curl -fsSLO "$base/SHA256SUMS"
sha256sum -c SHA256SUMS
tar -tzf tgmo-linux-x86_64.tar.gz
```

Release 还会为 tarball、`install.sh` 和 SBOM 生成 GitHub artifact attestation（构建来源证明）。安装 GitHub CLI 后可以验证：

```bash
gh attestation verify tgmo-linux-x86_64.tar.gz --repo jacob-bytes/tgmo
```

然后在 Linux/systemd 主机上按 [M1 运行说明](operations-m1.md#41-一键安装推荐) 安装，检查迁移、Bot/Worker 状态和 `journalctl` 日志。当前发布用于环境验证，仍需完成真实 Telegram 端到端验收和许可证选择；release notes 会明确标为开发预览。

## 5. 尚未自动化

- systemd 单元、HTTPS 反向代理、真实 Telegram 和管理员频道验证。
- 独立的 GPG/cosign 签名密钥；目前使用 SHA-256 校验和、SBOM 和 GitHub artifact attestation。
- x86_64/aarch64 之外的平台和更旧 glibc 的构建。

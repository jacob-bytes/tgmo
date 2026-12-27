# ADR 0008：用 GitHub Release 发布 Linux 二进制并提供 systemd 一键安装脚本

- 状态：已接受
- 日期：2026-12-27
- 决策人：项目维护者

## 背景

ADR 0007 确定了单二进制 + systemd 的部署方式，但首次安装仍需要 Rust 工具链、手工构建二进制、复制 systemd 单元和逐项编辑配置。要在真实 Linux 环境验证部署，需要可下载的发布产物；重复的手工步骤也容易遗漏环境文件权限、迁移顺序和启动检查。

## 决定

- 推送 `v*` tag 触发 `.github/workflows/release.yml`；工作流先运行 Rust 测试，再构建和发布。tag 必须匹配工作区版本，或为该版本加预发布后缀。带 `-` 的 tag 创建 GitHub pre-release，其余创建普通 release。
- Release 在 Ubuntu 22.04 的 Linux x86_64 和 arm64 runner 上分别原生构建 `tgmo` 二进制，目标系统需要 glibc 2.35 或更新版本。构建由 GitHub Actions 完成，部署仍不使用容器。
- Release 资产为：
  - `tgmo-linux-x86_64.tar.gz`
  - `tgmo-linux-aarch64.tar.gz`
  - `install.sh`
  - `SHA256SUMS`
- 每个 tarball 包含 `tgmo` 二进制、systemd 单元、`.env.example`、`install.sh` 和 `VERSION`，可用于离线安装。
- `install.sh` 是官方 systemd 安装入口，同时出现在 tarball 和独立 release 资产中：
  - 只支持 Linux + systemd、x86_64/aarch64，必须以 root 运行；
  - 下载并校验 `SHA256SUMS`，或从已解压的发布包本地安装；
  - 创建 `tgmo` 系统用户，安装 `/usr/local/bin/tgmo` 和 systemd 单元；
  - 若 `/etc/tgmo/tgmo.env` 不存在，从 `/dev/tty` 交互读取 Bot Token、管理员数字用户 ID 和 `DATABASE_URL`，写入权限为 `0600` 的文件；已有 env 文件不覆盖；
  - 停止已有 TGMO 服务，安装新二进制，重启迁移服务；迁移成功后启动 Bot 与 Worker。`--with-web`、`--with-prune` 可选启用 Mini App 和每日清理，重复运行时保留已启用的 Web/prune 状态；
  - 校验必要配置，隐藏 Token 与数据库 URL 的终端输入；不安装 PostgreSQL，不代替 BotFather、HTTPS 反向代理或 Bot 管理操作。
- 现有的 CI PostgreSQL 测试服务容器继续用于测试；它不是生产部署产物，也不随 release 发布。
- `.env.example` 中的管理员 ID 使用故意非数字的占位符，避免复制示例后把示例数字误当成真实管理员。

## 后果

- 发布需要维护 tag 与工作区版本一致，并在 GitHub Actions 完成后确认资产和校验和。发布流程见 [发布流程](../release-process.md)。
- Linux 二进制依赖 runner 的 glibc 基线；较旧发行版需要从源码构建或以后增加兼容构建目标。x86_64 和 aarch64 之外的架构暂不提供预构建包。
- 一键安装需要网络下载（或先取得发布 tarball），并且是拥有 root 权限的脚本。下载的发布 tarball 会校验 SHA-256，但直接执行的 `install.sh` 本身没有签名；应先检查脚本，未来可增加签名或来源证明。
- 交互式安装会读取终端输入并写入受保护的 env 文件；非交互安装需要预先准备 `/etc/tgmo/tgmo.env`。部署者仍需要提供 PostgreSQL、Telegram Bot Token 和管理员数字 ID。
- 自动化测试覆盖应用和安装脚本的部分静态检查，不覆盖真实 systemd 安装、真实 Telegram 或发布签名；这些仍需在目标环境验证。

# ADR 0007：采用单二进制 + systemd 部署，暂不提供容器部署

- 状态：已接受
- 日期：2026-12-27
- 决策人：项目维护者

> 后续（2026-12-27）：ADR 0008 增加 tag 触发的 GitHub Release 构建和 `install.sh` 一键安装；仍保持本 ADR 的单二进制 + systemd 部署方式。

## 背景

此前仓库提供了 `Dockerfile`、`.dockerignore` 和 `compose.yaml`，部署文档以 Docker Compose 为主要方式，并在同一个 Compose 项目里运行 PostgreSQL、迁移、Bot、Worker 和可选的 Web 服务。

维护者决定近期不需要 Docker，当前只考虑单个 `tgmo` 二进制部署到 Linux 主机并由 systemd 管理。部署资料需要与这个决定一致，不能继续把 Compose 描述成默认安装路径。

## 决定

- 从仓库移除 `Dockerfile`、`.dockerignore` 和 `compose.yaml`；不提供容器镜像或 Compose 部署文件。
- 部署方式为构建一个 `tgmo` 二进制，安装到 `/usr/local/bin/tgmo`，再用 systemd 管理各个子命令。
- `deploy/systemd/` 提供 `tgmo-migrate.service`、`tgmo-bot.service`、`tgmo-worker.service`、可选的 `tgmo-web.service`，以及由 timer 触发的 `tgmo-prune.service`/`tgmo-prune.timer`。
- `tgmo-migrate.service` 是 oneshot 服务，完成后保持 active；常驻服务通过 systemd 依赖在迁移成功后启动。一次性迁移不会被其他服务在每次启动时重复执行。
- 配置从权限受限的 `/etc/tgmo/tgmo.env` 通过 `EnvironmentFile=` 注入。该文件由部署者维护，不进入仓库；仓库只提供 `.env.example` 模板。
- PostgreSQL 由主机或外部服务提供，tgmo 的 systemd 单元不安装或管理数据库。默认仍只允许一个 Bot 轮询实例和一个 Worker/Notifier 实例。
- 仓库仍保留 GitHub Actions 的 PostgreSQL 测试服务，用于运行 `sqlx::test`；它只是 CI 测试基础设施，不是生产部署方式。

## 后果

- 部署目标需要 Linux 和 systemd；macOS/Windows 上的开发仍可用 Cargo 本地运行，但 systemd 单元只能在 Linux 上安装验证。
- 升级需要替换二进制并依次停止服务、运行迁移、重新启动服务，具体步骤见 [M2 运行说明](../operations-m2.md)。不再有镜像构建和 Compose 的启动编排来代劳这些步骤。
- 配置和密钥由部署者以 root 保护的 env 文件管理；系统日志和重启策略由 systemd/journald 提供。
- 不再提供容器隔离、镜像分发和 Compose 一键部署；如果以后需要这些能力，应单独写 ADR，并保持现有 systemd 部署仍可用。
- 本次变更不改变进程角色、数据库模型、Telegram 投递语义或单实例约束。

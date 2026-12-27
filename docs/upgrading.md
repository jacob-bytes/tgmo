# 升级指南

本文说明如何把已有的 TGMO 部署升级到推送的新版本，以及直接跨多个版本升级的边界。维护者发布版本的步骤见 [发布流程](release-process.md)。

## 1. 升级能力概览

- 项目使用版本 tag 和 GitHub Release 发布 Linux 二进制。新版本发布后，旧部署通过**重新运行新版本的 `install.sh --upgrade`** 升级。
- `install.sh` 同时承担安装和升级，没有单独的 `tgmo upgrade` 子命令；`--upgrade` 要求目标版本严格高于已安装版本。
- 升级会保留 `/etc/tgmo/tgmo.env`，以及之前已启用的 `tgmo-web.service` 和 `tgmo-prune.timer` 状态。
- 升级会替换二进制和 systemd 单元，停止旧服务，执行数据库迁移，然后启动 Bot、Worker 及已启用的可选服务。
- 当前只支持向前升级；不保证可以降级，也没有自动备份、自动回滚或蓝绿部署。
- 升级期间 Bot、Worker、Web 和清理定时器会短暂停止服务；数据库迁移耗时取决于 PostgreSQL 和迁移内容。

## 2. 升级前检查

1. 阅读目标版本的 release notes，确认是否有新的环境变量、配置变化、迁移或行为变化。
2. 记录当前版本：

   ```bash
   tgmo --version
   ```

3. 备份 PostgreSQL，并保护 `/etc/tgmo/tgmo.env`：

   ```bash
   # 连接参数和数据库名按实际部署调整
   pg_dump -h 127.0.0.1 -U tgmo --format=custom \
     --file=tgmo-before-upgrade.dump tgmo
   ```

4. 确认目标版本支持当前主机的架构和 glibc：`x86_64`/`aarch64`、glibc 2.35 或更新版本、Linux + systemd。

## 3. 推荐方式：用新版安装器升级

**请使用目标版本 Release 中的 `install.sh`**，不要依赖很久以前下载的旧脚本。

升级到最新普通版本：

```bash
curl -fsSL https://github.com/jacob-bytes/tgmo/releases/latest/download/install.sh \
  -o /tmp/tgmo-install.sh
# 建议先检查脚本内容
sudo bash /tmp/tgmo-install.sh --upgrade
```

升级到指定版本：

```bash
curl -fsSL \
  https://github.com/jacob-bytes/tgmo/releases/download/vX.Y.Z/install.sh \
  -o /tmp/tgmo-install.sh
sudo bash /tmp/tgmo-install.sh --upgrade --version vX.Y.Z
```

也可以解压目标版本的 Linux tarball 后，在包目录执行其中的 `install.sh --upgrade`。本地包模式使用包内二进制和 systemd 单元，不重新下载；如果包内有 `VERSION` 文件，指定的 `--version` 必须与它一致。

### 版本约束

- `--upgrade` 需要系统中已存在可执行的 `/usr/local/bin/tgmo`；否则安装器会退出，不会把升级误当成全新安装。
- 不指定 `--version` 时，`--upgrade` 默认选择 GitHub 的最新普通 release；指定 `--version <tag>` 时安装该版本，预发布版本必须显式指定。
- 安装器会读取当前 binary 的 `tgmo --version`，并与目标包的 `VERSION` 比较。目标必须**严格高于**当前版本；同版本重装和降级都会在停止服务前被拒绝。
- 版本比较要求 `X.Y.Z` 或 `X.Y.Z-prerelease` 形式；同核心版本中，正式版高于其预发布版（例如 `0.1.2` 高于 `0.1.2-rc.1`）。
- 如果当前已经是最新版本，`--upgrade` 会报告目标版本不够新并退出；它不会静默地重新安装同版本。

### 安装器会做什么

1. 在 `--upgrade` 模式下读取当前 `/usr/local/bin/tgmo --version`，确认已有安装并取得当前版本。
2. 下载目标版本 tarball，用 `SHA256SUMS` 校验；本地包模式则使用已解压的包。
3. 在 `--upgrade` 模式下比较目标版本和当前版本，要求目标严格更高；检查发生在替换二进制和停止服务之前。
4. 读取已有 `/etc/tgmo/tgmo.env`（不会覆盖），必要时收紧为 `root:root`、`0600`。
5. 记录当前已启用的 Web/prune 状态。
6. 安装新二进制和 systemd 单元，执行 `systemctl daemon-reload`。
7. 停止 `tgmo-bot`、`tgmo-worker`、`tgmo-web`、`tgmo-prune.timer` 和 `tgmo-prune.service`。
8. 替换 `/usr/local/bin/tgmo`。
9. 重启 `tgmo-migrate.service`，执行内嵌数据库迁移。
10. 迁移成功后启动 Bot、Worker 以及升级前已启用的 Web/prune。

`--with-web` 和 `--with-prune` 在升级时也可以用于额外启用对应服务；不带这些参数时，已启用的服务状态会被保留。

### 迁移失败时

安装器会在迁移失败时退出，并打印 `tgmo-migrate` 的最近日志。此时：

- 新二进制**已经**被安装到 `/usr/local/bin/tgmo`；
- Bot、Worker 和 Web 等服务处于停止状态；
- 不会自动恢复旧二进制或数据库。

正确处理方式是先修复数据库连接、权限或迁移问题，再重新执行迁移并启动服务；如果需要回到升级前的数据，应使用升级前的备份恢复。详见 [M2 升级步骤](operations-m2.md#2-升级已有-m1-数据库)。

## 4. 手工升级

不使用 `install.sh` 时，可以按 [M2 升级步骤](operations-m2.md#2-升级已有-m1-数据库) 操作。必要顺序是：

1. 备份数据库。
2. 停止 Bot、Worker 和启用的 Web：`systemctl stop tgmo-web tgmo-bot tgmo-worker`。
3. 安装新版 `tgmo` 二进制。
4. 安装新版 systemd 单元并执行 `systemctl daemon-reload`。
5. 执行 `systemctl restart tgmo-migrate.service` 或 `tgmo migrate`。
6. 迁移成功后重新启动 Bot、Worker 和 Web。

停止服务的命令必须覆盖 upgrade 期间所有写入和通知进程；不要同时运行旧的 systemd 服务和手工启动的新进程。

## 5. 是否支持跨多个版本直接升级（断代升级）

**按当前设计，支持直接跨过中间版本升级到新版本。** 原因如下：

- 所有数据库迁移都以 SQL 文件保存在 `crates/tgmo-core/migrations/`，并在编译时内嵌进 `tgmo` 二进制。
- 迁移文件按文件名前缀排序，sqlx 通过数据库中的 `_sqlx_migrations` 记录已应用的版本。
- 升级到新版本后，新的二进制会找出所有尚未应用的迁移并按顺序执行；不需要先安装中间版本，也不要求每个版本都启动一次。

但必须满足以下前提：

- 已发布版本的迁移文件不能被改写或删除；改写会触发 sqlx 迁移校验失败。迁移和唯一约束变更必须先更新文档，新修复只能追加迁移或发布新版本。
- 如果新版本需要新增环境变量、修改配置语义或补充数据，升级前必须阅读 release notes 并手工处理；升级器不会合并已有 env 文件。
- 迁移必须能处理旧版本已有的数据和约束；必要时在迁移中回填数据。
- 大跨度升级前仍应备份数据库，并在预生产环境验证。

当前正式发布历史有 `v0.1.0`、`v0.1.1` 和 `v0.1.2`，三个版本的迁移文件相同，`v0.1.1` 和 `v0.1.2` 没有新增迁移。因此现有发布之间直接升级没有 schema 变化。项目目前**没有**针对多个历史正式版本组合的自动化升级测试；以上跨版本能力来自迁移机制和 append-only 约束，未来版本仍需通过实际发布流程验证。

## 6. 降级与回滚

- 安装器的 `--upgrade` 模式会比较版本并拒绝同版本重装和降级；不带 `--upgrade` 的 `--version` 重装路径没有这个保护。
- 安装器没有自动回滚。即使 `--upgrade` 校验通过，也不能在已应用新迁移的数据库上直接安装旧二进制；回滚需要同时恢复数据库。
- 数据库迁移一般不可逆。回滚程序版本不等于回滚数据库；应从升级前的备份恢复数据库。
- 需要回滚时，先停止 Bot/Worker/Web，恢复升级前的数据库备份，再手工安装旧版本二进制和对应的 systemd 单元，重新启动服务。不要只替换二进制后直接启动。
- 当前没有自动数据库备份、自动恢复、滚动升级或多实例零停机升级能力。

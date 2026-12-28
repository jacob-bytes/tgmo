# M1 实现与运行说明

> 状态：M1 纵向切片已实现，2026-12-27 通过自动化测试。该阶段只有 Bot 私信投递，频道发布在 M2 加入。
>
> 本文保留为 M1 基础安装与历史记录。频道、管理员告警和 5,000 条队列测试见 [M2 实现与运行说明](operations-m2.md)；当前 Mini App 的部署与 HTTPS 说明见 [M3 实现与运行说明](operations-m3.md)；独立管理后台见 [Admin Web 运行说明](operations-admin.md)。

## 1. M1 已实现

- Rust Cargo workspace：`tgmo-core`（领域、抓取、存储、监控、投递）和 `tgmo`（CLI、teloxide Bot、Worker、真实 Telegram Sender）。
- 单二进制子命令：`tgmo migrate`、`tgmo bot`、`tgmo worker`、`tgmo prune`、`tgmo web`、`tgmo admin-web`、`tgmo doctor`、`tgmo metrics`。
- PostgreSQL 初始迁移：商家、数据源、商品、商品状态、用户、订阅、补货事件、投递和后台审计。
- `whmcs` 适配器，支持样例站点使用的 `.tt-single-product` / `.qty` 列表结构；未知页面结构是解析失败，缺库存字段是 `unknown`。
- 共享抓取调度：到期领取、数据源租约、失败退避、成功后的间隔与抖动、每域名请求间隔、robots.txt 检查、手动重定向和 SSRF 防护。
- 库存状态机：首次基线、未知不改状态、缺货/有货去重、可配置确认次数和补货冷却。
- Bot 私信订阅、暂停、恢复、取消、删除资料；管理员添加、启用和停用受支持的商家。
- 持久化投递队列：全局限速、单聊间隔、`429 retry_after`、有限重试、不可达用户处理、租约恢复、发送前订阅复核。
- 发送前过期判断；同一商品的较新补货会取代同一目的地尚未发送的旧补货。
- 管理诊断：`/admin merchants`、`/admin sources`、`/admin queue`、`/admin status`、`/admin test_source`；`/admin web` 可生成一次性 Admin Web 登录链接。命令行诊断使用 `tgmo doctor`，Prometheus 文本指标使用 `tgmo metrics`。
- systemd 部署单元（[deploy/systemd](../deploy/systemd/)）、环境变量样例和 CI 配置。
- GitHub Release 发布工作流与 `install.sh` systemd 安装脚本。

真实站点方面，已用公开的 BOIL 台湾住宅 VPS 列表页做过一次本地 live smoke test，适配器能解析出多个商品；该测试被标记为 ignored，不会让 CI 依赖真实站点。

自动化测试不连接真实 Telegram：通过 `MessageSender` 边界使用内存模拟实现，覆盖限速、重试、封禁、取消和租约恢复。真实 Bot Token 仍需要维护者做一次手工联调。

## 2. M1 明确尚未包含

- Telegram 频道绑定、频道发布、频道失权诊断（M2）。
- 数据源或频道异常时主动私信提醒管理员（M2；目前管理员主动查看诊断）。
- Mini App（M3 已加入用户端，见 [operations-m3.md](operations-m3.md)）。独立 Admin Web 已在后续切片加入，见 [operations-admin.md](operations-admin.md)；M1 当时不包含管理后台。
- 浏览器抓取。当前只支持普通 HTTP/HTML 适配器。
- 每用户命令速率限制、分布式多 Notifier 限速。
- 许可证选择。

## 3. 前置条件

- PostgreSQL 16 或更新版本，由主机或外部服务提供。
- 一个从 @BotFather 获取的 Telegram Bot Token。
- 运营者自己的 Telegram 数字用户 ID。用户名会变化，不能用于管理员鉴权。
- 带 systemd 的 Linux 主机；安装部署账号需要 root/sudo 权限。
- 预构建发布包支持 `x86_64` 和 `aarch64`；其他架构需要从源码构建。使用一键安装需要能访问 GitHub；离线安装需先取得 release tarball。
- 构建二进制时使用 Rust 1.85 或更新版本（本仓库使用 Rust 2024 edition）；也可以在构建机生成同架构二进制后复制到目标主机。

## 4. 用二进制和 systemd 部署

当前仓库不提供容器部署。可以使用 4.1 的一键安装脚本，或从 4.2 开始手工安装。以下示例假设二进制安装到 `/usr/local/bin/tgmo`、配置位于 `/etc/tgmo/tgmo.env`、服务用户为 `tgmo`；systemd 单元位于 [deploy/systemd](../deploy/systemd/)。如果你的路径或用户名不同，需要同步修改单元文件和配置路径。

### 4.1 一键安装（推荐）

发布包由 GitHub Actions 在 Ubuntu 22.04 runner 上构建，支持 Linux `x86_64` 和 `aarch64`，需要 glibc 2.35 或更新版本。目标机需要 Linux + systemd、可连接的 PostgreSQL（准备示例见 4.3）以及可访问 GitHub。脚本不会安装 PostgreSQL。

下载并检查脚本后执行：

```bash
curl -fsSL https://github.com/jacob-bytes/tgmo/releases/latest/download/install.sh -o /tmp/tgmo-install.sh
# 先检查 /tmp/tgmo-install.sh 的内容
sudo bash /tmp/tgmo-install.sh
```

脚本会下载并校验 `SHA256SUMS`，创建 `tgmo` 用户，安装二进制和 systemd 单元。首次运行且 `/etc/tgmo/tgmo.env` 不存在时，它会从终端读取 Bot Token、管理员数字 Telegram 用户 ID 列表和 `DATABASE_URL`，写入权限为 `0600` 的 env 文件；管理员列表可以留空，但此时 `/admin` 命令和频道管理不可用。已有 env 文件不会被覆盖；如果其所有者或权限不是 `root:root`、`0600`，脚本会收紧权限。随后脚本停止已有 TGMO 服务，安装新二进制、重启迁移服务，并在迁移成功后启动 Bot 与 Worker。

可选参数：

```bash
sudo bash /tmp/tgmo-install.sh --with-web --with-prune
sudo bash /tmp/tgmo-install.sh --with-web --web-port 18080
sudo bash /tmp/tgmo-install.sh --with-admin-web --admin-web-url https://admin.example.com
sudo bash /tmp/tgmo-install.sh --version v0.1.5   # 替换为实际 tag
sudo bash /tmp/tgmo-install.sh --upgrade
sudo bash /tmp/tgmo-install.sh --upgrade --version vX.Y.Z
```

- `--upgrade`：显式升级已有安装，默认升级到最新普通 release，也可以配合 `--version <tag>` 指定目标；目标版本必须严格高于当前已安装版本，同版本重装和降级会被拒绝，见 [升级指南](upgrading.md)。
- `--with-web`：启用 `tgmo-web.service`。Mini App 的 HTML/JS/CSS 已嵌入同一个 `tgmo` 二进制，此参数只启用并启动服务，不会安装额外的 Web 文件；还需要 HTTPS 反向代理和 BotFather 配置，见 [operations-m3.md](operations-m3.md)。
- `--web-port <port>`：把 `TGMO_WEB_BIND` 设置为 `127.0.0.1:<port>`，范围 1024–65535，默认 8080。首次交互安装且启用 Web 时会提示输入端口；对已有 env 文件只有显式传入该参数才会更新，并会检查该 loopback 端口是否已被占用。修改后需要同步更新反向代理。
- `--with-admin-web`：启用并启动独立的 `tgmo-admin-web.service`。Admin Web 需要 `TGMO_ADMIN_WEB_URL`；首次交互安装且启用时会提示输入，已有安装缺少该值时也会要求填写。部署和安全边界见 [operations-admin.md](operations-admin.md)。
- `--admin-web-port <port>`：把 `TGMO_ADMIN_WEB_BIND` 设置为 `127.0.0.1:<port>`，范围 1024–65535，默认 8081，并检查 loopback 端口占用。
- `--admin-web-url <url>`：设置 `TGMO_ADMIN_WEB_URL`。非回环主机必须使用 https，不能包含路径、查询或 fragment；Bot 的 `/admin web` 使用同一地址生成登录链接。
- `--with-prune`：启用每天运行的 `tgmo-prune.timer`。
- `--version <tag>`：安装指定 release；默认使用 GitHub 的最新普通 release，预发布 tag 需要显式指定。
- 升级已有安装推荐使用 `--upgrade`；它会保留 `/etc/tgmo/tgmo.env` 以及已启用的 Web、Admin Web 和 prune 状态。不带 `--upgrade` 的重复运行仍按安装/重装处理，不执行严格升级版本比较。没有终端且 env 文件不存在时，脚本在修改系统前退出。完整说明见 [升级指南](upgrading.md)。

离线或先校验再安装：

```bash
curl -fsSLO https://github.com/jacob-bytes/tgmo/releases/latest/download/tgmo-linux-x86_64.tar.gz
curl -fsSLO https://github.com/jacob-bytes/tgmo/releases/latest/download/SHA256SUMS
grep 'tgmo-linux-x86_64.tar.gz$' SHA256SUMS | sha256sum -c -
tar -xzf tgmo-linux-x86_64.tar.gz
sudo bash tgmo-linux-x86_64/install.sh
```

`aarch64` 机器替换为 `tgmo-linux-aarch64.tar.gz`。解压包内的 `install.sh` 使用本地二进制和 systemd 单元，不再联网下载。发布与版本流程见 [release-process.md](release-process.md)。

安装后检查：

```bash
sudo systemctl status tgmo-migrate.service tgmo-bot.service tgmo-worker.service
sudo journalctl -u tgmo-worker.service -f
```

### 4.2 手动构建二进制

在目标主机或同架构构建机执行（需要 Rust 1.85 或更新版本）：

```bash
cargo build --locked --release -p tgmo
```

产物为 `target/release/tgmo`。如果构建机架构或系统库与目标主机不同，应使用兼容的构建环境；不要在不匹配的 glibc 版本上直接复制可执行文件。

### 4.3 准备 PostgreSQL

PostgreSQL 不由 tgmo 安装或管理，可以使用本机服务或外部数据库。下面只是示例，请按发行版、认证方式和实际账号调整：

```bash
sudo systemctl enable --now postgresql
sudo -u postgres createuser --pwprompt tgmo
sudo -u postgres createdb --owner=tgmo tgmo
```

把连接串写入 `DATABASE_URL`，例如：

```text
DATABASE_URL=postgres://tgmo:change-me-please@127.0.0.1:5432/tgmo
```

数据库账号需要能连接目标库并执行迁移；不需要数据库超级用户。

### 4.4 安装服务用户和配置

```bash
sudo useradd --system --user-group --home-dir /var/lib/tgmo \
  --shell /usr/sbin/nologin tgmo
sudo install -m 0755 target/release/tgmo /usr/local/bin/tgmo
sudo install -d -m 0750 /etc/tgmo
sudo install -m 0600 .env.example /etc/tgmo/tgmo.env
sudoedit /etc/tgmo/tgmo.env
```

替换 `TELEGRAM_BOT_TOKEN` 和 `DATABASE_URL`，并把 `TGMO_ADMIN_IDS` 改成实际的数字 Telegram 用户 ID 列表；如果确定不需要管理员，可以把它设为空。`.env.example` 中的管理员 ID 故意使用非数字占位符，不替换会让配置解析失败，而不会把示例 ID 当成真实管理员。`/etc/tgmo/tgmo.env` 由 systemd 以 root 读取后注入进程，必须保持 `root:root` 和 `0600`；不要把它放进仓库或允许普通用户读取。`EnvironmentFile` 只接受 `KEY=value` 赋值，不要写 `export`，也不要依赖 shell 的变量展开或命令替换。

`/var/lib/tgmo` 由单元里的 `StateDirectory=tgmo` 自动创建并归 `tgmo` 所有，不需要手工存放配置。

### 4.5 安装并启动 systemd 单元

```bash
sudo install -m 0644 deploy/systemd/*.service deploy/systemd/*.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable tgmo-migrate.service
sudo systemctl start tgmo-migrate.service
sudo systemctl enable --now tgmo-bot.service tgmo-worker.service
```

`tgmo-migrate.service` 是 oneshot 服务，成功后保持 active；`bot`、`worker` 和可选的 `web` 通过 `Requires=` 依赖它，不会在每次启动时重复执行迁移。首次启动或升级后如果迁移失败，先修复数据库连接/权限并重新执行迁移，再启动其他服务。

检查状态和日志：

```bash
sudo systemctl status tgmo-migrate.service tgmo-bot.service tgmo-worker.service
sudo journalctl -u tgmo-bot.service -n 50 --no-pager
sudo journalctl -u tgmo-worker.service -f
```

可选检查单元语法（实际启用前仍建议在目标主机执行）：

```bash
sudo systemd-analyze verify /etc/systemd/system/tgmo-*.service \
  /etc/systemd/system/tgmo-prune.timer
```

M1 只需要一个 `tgmo-bot` 和一个 `tgmo-worker`。不要在 systemd 之外再通过 Cargo 或手工命令启动同 Token 的第二个 `bot`/`worker`。

当前 `bot` 和 `worker` 启动时还会分别获取 PostgreSQL session advisory lock；如果同一数据库上已有对应实例在运行，新进程会退出并报错。这个锁不能替代多实例设计，只用于防止误启动重复进程。

单元按 `network-online.target`、可选的本地 `postgresql.service`、`tgmo-migrate.service` 的顺序启动；`After=postgresql.service` 在数据库不在本机时只是无效的顺序约束，不会要求安装 PostgreSQL 单元。Bot、Worker、Mini App Web 和 Admin Web 异常退出会自动重启。

`tgmo-web.service`（Mini App）、`tgmo-admin-web.service`（桌面管理后台）和 `tgmo-prune.timer`（定期清理）也已随单元文件安装，但上面的命令不会启用它们；使用方式分别见 [operations-m3.md](operations-m3.md)、[operations-admin.md](operations-admin.md) 和 [operations-m2.md](operations-m2.md#31-数据保留与定期清理)。单元启用了只读系统文件、私有临时目录等基本隔离；如某个组件需要额外可写路径，应通过 systemd drop-in 调整，而不是取消用户隔离。

### 4.6 诊断与指标

安装包还会安装 `tgmo-doctor.service`（不默认启用）。在目标机手动触发完整诊断：

```bash
sudo systemctl start tgmo-doctor.service
sudo journalctl -u tgmo-doctor.service -n 100 --no-pager
```

它会检查 PostgreSQL、迁移状态、队列、数据源、频道发帖权限、Bot Token、Web/Admin Web 配置和 `/etc/tgmo/tgmo.env` 权限；有失败项时服务以非零状态退出。也可以在加载相同环境变量后直接运行 `tgmo doctor`。

`tgmo metrics` 输出 Prometheus 文本格式的队列/数据源/频道指标。配置了 `TGMO_METRICS_TOKEN` 时，`tgmo web` 还会提供受 Bearer Token 保护的 `GET /metrics`；未配置 Token 时该路径返回 404。

自动化测试和 CI 覆盖 Rust 逻辑、Node/jsdom 前端交互和安装脚本（版本比较、端口、升级备份/回滚）检查，不会在 CI 中安装或启动这些 systemd 单元，也不会执行 release 下载安装流程；首次部署应在目标 Linux 主机上执行本节的状态、日志和可选 `systemd-analyze verify` 检查。

## 5. 用 Cargo 本地运行

本地开发可以直接运行二进制；systemd 部署不需要项目目录。先准备可连接的 PostgreSQL 并创建数据库/角色，然后复制环境变量模板：

```bash
cp .env.example .env
# 编辑 .env：替换 TELEGRAM_BOT_TOKEN 和 DATABASE_URL，并把 TGMO_ADMIN_IDS 改为实际管理员 ID 或空
cargo run -p tgmo -- migrate
```

然后分别启动（建议使用不同终端）：

```bash
cargo run -p tgmo -- bot
cargo run -p tgmo -- worker
# 可选 Mini App
cargo run -p tgmo -- web
```

应用会用 `dotenvy` 读取项目根目录的 `.env`。`migrate`、`bot`、`worker` 和 `web` 都需要可连接的 PostgreSQL；`bot`、`worker` 和 `web` 需要 `TELEGRAM_BOT_TOKEN`。

如果 PostgreSQL 不在本机，修改 `.env` 的 `DATABASE_URL`。数据库用户需要能执行初始迁移；应用运行账号不需要数据库超级用户权限。systemd 部署使用 `/etc/tgmo/tgmo.env`，不要把生产环境的 env 文件复制到仓库；也不要同时运行 systemd 服务和另一个 Cargo 启动的 `bot`/`worker` 实例。

## 6. 首次使用

1. 用配置进 `TGMO_ADMIN_IDS` 的 Telegram 账号私聊 Bot，发送 `/start`。
2. 发送 `/admin add_whmcs boil https://cloud.boil.network/store/taiwan-home-broadband BOIL`。只有已注册的 `whmcs` 适配器可用于新商家。
3. 发送 `/admin sources` 查看数据源健康和最近成功时间。
4. Worker 领取到期数据源后，匹配的补货事件会进入投递队列；发送前再次确认用户仍订阅且目的地可达。
5. 用户发送 `/browse`，通过按钮订阅商家、品类或商品；也可以使用 `/subscribe`、`/subscriptions`、`/pause`、`/resume` 和 `/unsubscribe`。
6. 管理员使用 `/admin queue` 查看 pending / sending / dead / canceled 数量。

管理命令：

```text
/admin add_whmcs <slug> <url> <显示名称...>
/admin source_add <slug> <url> [标签...]
/admin source_enable <数据源ID>
/admin source_disable <数据源ID>
/admin source_interval <数据源ID> <秒数>
/admin source_url <数据源ID> <URL>
/admin source_remove <数据源ID> confirm
/admin enable <slug>
/admin disable <slug>
/admin merchant_remove <slug> confirm
/admin merchants
/admin sources
/admin status
/admin test_source <url>
/admin queue
```

`/admin disable` 会停止监控并停止创建新投递；历史订阅保留，重新启用后可恢复匹配。它不等同于删除订阅。

添加商家的参数规则、当前支持的 WHMCS 商品列表 HTML 结构、默认抓取设置和常见错误见 [添加商家与数据源](adding-merchants.md)。

## 7. 关键环境变量

systemd 从 `/etc/tgmo/tgmo.env` 读取这些变量；本地 Cargo 从项目根目录的 `.env` 读取。

| 变量 | 默认值 | 说明 |
|---|---|---|
| `DATABASE_URL` | 无，必填 | PostgreSQL 连接串 |
| `TELEGRAM_BOT_TOKEN` | 无，`bot`/`worker`/`web` 必填 | 不写入仓库；生产环境用权限受限的 env 文件注入。Admin Web 可选读取它用于频道绑定/重新启用的 Telegram 验证 |
| `TGMO_ADMIN_IDS` | 空 | 逗号分隔的数字 Telegram 用户 ID；空表示没有管理员，不会被猜测为“所有人都是管理员” |
| `TGMO_ADMIN_WEB_BIND` | `127.0.0.1:8081` | 可选 Admin Web 监听地址；默认仅回环 |
| `TGMO_ADMIN_WEB_URL` | 无 | Admin Web 浏览器基地址；`admin-web` 启动必填，Bot `/admin web` 也用它生成登录链接。非回环主机必须 https |
| `TGMO_ADMIN_LOGIN_TTL_SECONDS` | `300` | 一次性管理员登录链接有效期，60–3600 秒 |
| `TGMO_ADMIN_SESSION_TTL_SECONDS` | `43200` | 管理员浏览器会话绝对有效期，300–604800 秒 |
| `TGMO_ADMIN_MAX_SESSIONS` | `5` | 每个管理员保留的浏览器会话上限，1–50 |
| `TGMO_ADMIN_LOGIN_RATE_LIMIT` | `20` | 登录兑换接口每 60 秒的全局尝试上限，1–600 |
| `TGMO_FETCH_TIMEOUT_SECONDS` | 25 | 单次 HTTP 请求超时 |
| `TGMO_MAX_RESPONSE_BYTES` | 2097152 | 响应体上限 |
| `TGMO_FETCH_DOMAIN_INTERVAL_MS` | 1000 | 同一 host 的请求最小间隔 |
| `TGMO_RESPECT_ROBOTS` | true | 是否检查 robots.txt |
| `TGMO_ROBOTS_TTL_SECONDS` | 3600 | robots.txt 缓存时长 |
| `TGMO_ALLOW_PRIVATE_FETCH_HOSTS` | false | **仅用于本地测试**；设为 true 会允许访问回环、内网和链路本地目标，生产环境不要开启 |
| `TGMO_NOTIFIER_MIN_INTERVAL_MS` | 40 | 全局发送间隔；低于 Telegram 实际限制会被 429 纠正 |
| `TGMO_NOTIFIER_PER_CHAT_INTERVAL_MS` | 1100 | 同一私聊的最小发送间隔 |
| `TGMO_NOTIFIER_LEASE_SECONDS` | 120 | 发送中投递的租约 |
| `TGMO_NOTIFIER_MAX_ATTEMPTS` | 6 | 包括 429 和普通失败的总尝试上限 |
| `TGMO_NOTIFIER_MAX_AGE_SECONDS` | 1800 | 超过此年龄的未发送补货直接取消（0 表示关闭年龄检查） |
| `TGMO_RETRY_BASE_SECONDS` | 2 | 可重试失败的指数退避基数 |
| `TGMO_NOTIFIER_IDLE_MS` | 500 | 队列为空时的轮询等待 |
| `TGMO_SOURCE_LEASE_SECONDS` | 300 | 数据源抓取租约，用于崩溃恢复 |
| `TGMO_WORKER_IDLE_MS` | 1000 | 没有到期数据源时的轮询等待 |
| `TGMO_DEFAULT_INTERVAL_SECONDS` | 60 | 新数据源检查间隔 |
| `TGMO_DEFAULT_JITTER_SECONDS` | 15 | 新数据源抖动；必须不大于间隔 |
| `TGMO_DEFAULT_CONFIRMATIONS` | 1 | 新数据源状态切换所需连续确认次数（1–5） |
| `TGMO_DEFAULT_COOLDOWN_SECONDS` | 300 | 新数据源补货通知冷却时间 |
| `TGMO_USER_AGENT` / `TGMO_ROBOTS_AGENT` | 内置值 | 抓取 User-Agent 和 robots agent 名 |

运行期修改默认轮询参数不会自动改写已存在数据源。管理员可以用 `/admin source_interval <数据源ID> <秒数>` 或 Admin Web 修改单个数据源的检查间隔；修改会写入管理员审计。

## 8. 队列和重试语义

- 监控与发送都在 `worker` 进程中，但共享 PostgreSQL 持久队列；Bot 进程不发送补货通知。
- 发送器逐个领取并发送，不创建无界内存任务队列。同一时刻只有一个默认 Notifier 实例。
- 补货事件与投递记录在同一事务提交。同一事件对同一目的地有唯一约束。
- 同商品有更新补货时，较旧且尚未发送的投递会被标记为 `superseded`；超过最大年龄的投递在发送前标记为 `stale_event`。
- 用户暂停/取消订阅、删除资料、目标被停用后，发送前复核会阻止旧通知送达。
- 遇到 `429` 时按 `retry_after` 重新排期；普通失败按指数退避，达到最大尝试次数后进入 `dead`。
- Telegram 返回用户已屏蔽、Chat 不存在或用户停用时，当前投递标记为 dead、目的地标记为不可达，并取消该 Chat 的其他待发送投递。用户发送 `/start` 后恢复可达性；被取消的旧事件不会补发。
- 通知是至少一次语义：Telegram 已接受但本地尚未记录成功时崩溃，可能产生重复。数据库不会创建两条逻辑投递。

## 9. 测试

测试需要可创建临时数据库的 PostgreSQL 连接（`sqlx::test`）：

```bash
export DATABASE_URL=postgres://tgmo:change-me-please@127.0.0.1:5432/tgmo
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
```

M1 当时的 45 项自动化测试全部通过，另有 1 项 ignored live smoke test。当前仓库包含 M1 + M2 + M3 和 Admin Web 切片，共 112 项 Rust 测试通过，见 [M3 实现与运行说明](operations-m3.md#9-测试与验证) 与 [Admin Web 运行说明](operations-admin.md)。测试覆盖基线、状态转换、冷却、确认次数、缺货/有货去重、非权威来源不改状态、抓取失败不改库存、SSRF、robots.txt、429、重试、封禁、立即退订取消、队列取代、租约恢复、数据源管理、诊断、单实例锁、商品历史、Telegram `initData` 校验、Mini App 搜索/分页/历史、Admin Web 会话/CSRF/频道操作/限流、Bot 列表分页与回复限速、消息长度边界等路径。

真实站点 smoke test（会产生一次公网请求并遵守 robots.txt）：

```bash
cargo test -p tgmo-core live_sample_store_page_still_parses -- --ignored
```

真实 Telegram 联调需要自己的 Token；自动化测试不记录或使用真实 Token。

CI 还会执行 `bash -n install.sh`、`./install.sh --help`、安装器版本/备份测试和 `npm run test:web`；systemd 单元、Release 下载安装流程和真实 Telegram 联调不在 CI 中执行。

## 10. 数据、隐私与安全

- 数据库保存 Telegram 数字身份、私信 Chat ID、订阅、事件和投递诊断；不要求手机号、邮箱或通讯录。
- `/delete_me` 删除用户、订阅及该 Chat 的投递记录；发送该命令不需要用户已注册。删除后，非 `/start` 的命令和旧按钮不会重新创建资料；只有 `/start` 会重新注册。
- 原始商家 HTML 默认不保存；数据库保存归一化商品、确认状态、事件和摘要健康信息。
- 管理员身份来自启动配置中的数字用户 ID；按钮可见性不是权限边界。
- 添加数据源时拒绝回环、私有、链路本地、保留地址、URL 凭据和非 HTTP(S) 协议；重定向的每一跳和连接到的对端地址会再次检查。
- 商家文本在进入 HTML 通知前转义，只有 HTTP(S) 商品链接会渲染为锚点。
- 不要把 `.env`、`/etc/tgmo/tgmo.env`、Bot Token、数据库密码、Cookie 或真实用户数据提交到仓库或日志。生产环境使用权限受限的 `/etc/tgmo/tgmo.env`，由 systemd `EnvironmentFile` 注入。
- 备份 PostgreSQL 数据库（例如 `pg_dump`）并保护 env 文件；M1 没有内置备份命令。恢复前先停止写入进程，并验证迁移版本。
- CI 会运行 `cargo audit`。当前 `.cargo/audit.toml` 记录了 3 条仅通过未启用的可选依赖进入 `Cargo.lock` 的告警（`libsqlite3-sys` via optional `sqlx-sqlite`、`rsa` via optional `sqlx-mysql`、`time` via optional `serde_with`）；`cargo tree` 不会在当前特性组合中选中它们。另有 `chrono` 和 `proc-macro-error2` 的未维护警告。启用新的 sqlx/teloxide 特性或升级这些依赖时，必须重新评估这些例外。

## 11. 适配器范围

- M1 的 `whmcs` 解析器针对公开的 hostlar 风格列表：`.tt-single-product` 内 `.tt-product-name h5`、`.qty`、`.price`、`a.btn-order-now`。
- `.qty` 的明确数字是库存依据：缺少 `.qty` 或文本无数字时为 `unknown`，不会当作缺货。
- 其他 WHMCS 主题、登录后页面、JavaScript 动态渲染、Cloudflare 挑战页不会自动获得支持。遇到 403/挑战页时只记录 blocked 并退避，不尝试绕过。
- 需要访问官方 API 或正常浏览器才可读取的新站点，应通过新适配器/ADR 和固定脱敏样例接入，而不是提交任意 URL。

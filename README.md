# TGMO

> 工作名，最终项目名称待定。

TGMO 是一个自托管的 **IDC 库存监控与 Telegram 通知引擎**：持续检查商家公开的商品页，识别明确确认的“缺货 → 有货”变化，通过 Telegram Bot 私信或频道通知订阅者；可选 Mini App 用户端用于浏览当前确认库存和管理订阅，可选 Admin Web 管理面板用于商家、数据源、频道和队列管理。

> **当前状态：0.1.5 早期版本。** 本版本加入 Admin Web 频道绑定/解绑/启停、会话上限与撤销全部、登录兑换限流和审计详情展示。自动化测试覆盖监控、库存状态机、投递队列、限速与重试、管理员告警、Mini App `initData` 校验、目录检索、商品历史、Admin Web 登录/会话/CSRF、频道操作以及安装器升级回滚（112 项 Rust 测试通过，另有 1 项默认忽略的实时站点 smoke test；另有 4 项 Node/jsdom 前端测试和安装器脚本测试）。真实 Telegram 客户端、真实 Bot Token、Telegram Web iframe 嵌入和真实 Linux/systemd 安装仍需人工验证；许可证尚未确定。

## Mini App 截图

| 商家目录 | 当前库存 | 我的订阅 | 深色主题 |
|---|---|---|---|
| ![商家目录](docs/screenshots/mini-app-merchants.png) | ![当前库存](docs/screenshots/mini-app-stock.png) | ![我的订阅](docs/screenshots/mini-app-subscriptions.png) | ![深色主题](docs/screenshots/mini-app-dark.png) |

截图来自本仓库 Mini App 的本地实际运行，使用合成测试数据（用户名 “Lin”，商家 **Kumo Cloud / Northstar Host / Harbor VPS**）和 Telegram WebApp 测试桩；不是对真实 Telegram 客户端、真实商家或真实在售库存的验证。

## Admin Web 截图

![Admin Web 桌面管理界面](docs/screenshots/admin-web.png)

Admin Web 是独立于 Mini App 的桌面浏览器管理面板。截图来自本地真实运行的 Admin Web 进程，登录使用合成管理员和合成数据（`Browser Smoke Merchant`、`TGMO Test Channel`），不是真实 Telegram 账号或真实商家验证。

## Admin Web 管理面板

Admin Web 默认不启用，也不会随 `--with-web` 或 `--with-prune` 一起启动。它使用独立进程 `tgmo admin-web`、独立回环端口（默认 `127.0.0.1:8081`）和独立浏览器登录，不复用 Mini App 的 Telegram `initData`。

启用方式：

```bash
sudo bash /tmp/tgmo-install.sh \
  --with-admin-web \
  --admin-web-url https://admin.example.com
```

启用后：

1. 在 Bot 私聊发送 `/admin web`；
2. Bot 返回短时效、一次性的登录链接；
3. 在桌面浏览器打开链接，兑换管理员会话；
4. 管理商家、数据源、频道绑定、队列和审计记录。

画面包含商家/数据源管理、`test_source` 试运行、频道绑定/解绑/启停、队列概览和最近管理员审计详情。频道绑定和重新启用需要 Admin Web 进程可选读取 `TELEGRAM_BOT_TOKEN` 做 Telegram 权限验证；未配置时仍可查看、解绑和停用频道。

Admin Web 使用独立会话、CSRF、会话数量上限、撤销全部会话和登录兑换限流。生产环境必须通过独立 HTTPS 域名反向代理访问，不要把回环端口直接暴露到公网。完整配置、反向代理、API 和排错见 [Admin Web 运行说明](docs/operations-admin.md)。

## 能做什么

- **共享监控**：按商家数据源轮询公开页面，不按订阅人数重复抓取；当前提供 WHMCS 商品列表解析器。
- **明确库存转换**：首次发现只建立基线；`unknown` 和抓取失败不会当作缺货；只有确认的“缺货 → 有货”才生成补货事件，并遵守确认次数和冷却时间。
- **双通道通知**：私信提供精确订阅，频道提供一对多发布；同一事件对同一目的地只生成一条投递。
- **可靠投递**：事件与待投递记录在同一事务中写入；使用持久化队列、全局与单 Chat 限速、429 等待与抖动、有限重试和死信聚合告警。补货通知在商品 URL 有效且不过长时附带“查看商品”URL 按钮。暂停、退订、删除资料或解绑频道会立即取消不再需要的待发送投递，发送前还会再次复核。
- **管理员工具**：通过 Bot 管理商家、多个数据源、频道绑定和队列；可以单独启停数据源、调整检查间隔、修改 URL，并按明确确认删除商家/数据源。商家、数据源和频道列表支持按页码翻阅；用户浏览菜单也支持上一页/下一页并优先编辑原消息。支持 `/admin status`、`/admin test_source` 和 `tgmo doctor` 诊断。频道绑定前通过 Telegram 验证 Bot 是否具备发帖权限，失权时自动暂停并告警。
- **Mini App**：每个 API 请求校验 Telegram `initData` 的签名和时效；支持商家/商品搜索、库存筛选、排序、分页、订阅搜索/筛选、取消订阅撤销以及商品库存/价格变化历史；允许从 Telegram Web 的 iframe 打开。
- **Admin Web**：独立的浏览器管理界面，与 Mini App 分开运行；管理员通过 Bot `/admin web` 获取一次性登录链接，使用服务器会话、会话上限、撤销全部会话和 CSRF 校验。支持查看状态、`test_source` 试运行、添加/启停/删除商家、管理多个数据源的间隔和 URL、频道绑定/解绑/启停，并查看最近管理员审计详情。频道绑定/启用需要 Admin Web 进程可选配置 Bot Token 做 Telegram 权限验证。
- **部署与发布**：单个 `tgmo` 二进制，支持 `migrate`、`bot`、`worker`、`prune`、`web`、`admin-web`、`doctor`、`metrics` 子命令；可选启用受 Bearer Token 保护的 `/metrics`，提供 Prometheus 文本指标。GitHub Release 提供 Linux `x86_64`/`aarch64` 包、systemd 单元、`install.sh` 和 CycloneDX SBOM。

## 安装

需要 Linux + systemd、可连接的 PostgreSQL 16、Telegram Bot Token。管理员数字 Telegram 用户 ID 列表可以留空，但留空时无法使用 Bot 的 `/admin` 命令和频道管理。发布包不会安装 PostgreSQL。

```bash
curl -fsSL https://github.com/jacob-bytes/tgmo/releases/latest/download/install.sh -o /tmp/tgmo-install.sh
# 建议先检查脚本内容
sudo bash /tmp/tgmo-install.sh
```

脚本会下载并校验发布包，创建 `tgmo` 系统用户，安装二进制和 systemd 单元，执行数据库迁移，并启动 `tgmo-bot.service` 与 `tgmo-worker.service`。首次运行且 `/etc/tgmo/tgmo.env` 不存在时，脚本会询问：

- **Telegram Bot Token**：从 BotFather 获取的完整 Token，输入时不回显。
- **管理员数字 Telegram 用户 ID**：逗号分隔的数字 ID 列表，可以留空；留空时 Bot 的 `/admin` 命令和频道管理不可用。用户名（`@name`）不能用于管理员配置。
- **PostgreSQL `DATABASE_URL`**：`postgres://` 或 `postgresql://` 连接串，输入时不回显。

配置写入 `/etc/tgmo/tgmo.env`（`root:root`、`0600`）。已有 env 文件不会被覆盖；如果它的所有者或权限更宽松，安装器会收紧权限。重复运行脚本会保留已启用的 Web、Admin Web 和清理定时器状态。

### 安装参数

| 参数 | 作用 | 默认行为 |
|---|---|---|
| 无参数 | 下载并校验最新普通 release，安装/升级 Bot 与 Worker | 必须提供 Postgres、Token 和 env 配置；迁移成功后启动核心服务 |
| `--upgrade` | 显式升级已有安装；默认升级到最新普通 release，也可配合 `--version` 指定目标 | 目标版本必须严格高于已安装版本；同版本重装和降级会被拒绝；需已有安装 |
| `--with-web` | 额外启用并启动 `tgmo-web.service`，提供 Mini App 页面和 API | 默认不启用；需要另行配置 HTTPS 反向代理和 BotFather |
| `--web-port <port>` | 将 Mini App 的本地监听地址设为 `127.0.0.1:<port>`，范围 1024–65535 | 默认 `8080`；首次交互安装且带 `--with-web` 时会提示输入，已有 env 只有在显式传参时才更新 |
| `--with-admin-web` | 额外启用并启动 `tgmo-admin-web.service`，提供独立的桌面管理界面 | 默认不启用；需要 `TGMO_ADMIN_WEB_URL` 和 HTTPS 反向代理 |
| `--admin-web-port <port>` | 将 Admin Web 的本地监听地址设为 `127.0.0.1:<port>`，范围 1024–65535 | 默认 `8081` |
| `--admin-web-url <url>` | 设置 `TGMO_ADMIN_WEB_URL`，同时也是 Bot `/admin web` 生成登录链接的基地址 | 非回环主机必须是 https；不能带路径、查询或 fragment；首次交互启用时会提示输入 |
| `--with-prune` | 额外启用并启动 `tgmo-prune.timer`，每天按保留期清理终态历史 | 默认不启用 |
| `--version <tag>` | 安装指定发布版本，例如 `v0.1.5`；不带 `v` 会自动补上 | 默认使用 GitHub 最新普通 release；预发布版本必须显式指定 |
| `-h`、`--help` | 显示安装器帮助并退出 | 不修改系统 |

例如，同时启用 Mini App 和每日清理：

```bash
sudo bash /tmp/tgmo-install.sh --with-web --with-prune
```

自定义 Mini App 本地端口：

```bash
sudo bash /tmp/tgmo-install.sh --with-web --web-port 18080
```

启用独立 Admin Web：

```bash
sudo bash /tmp/tgmo-install.sh \
  --with-admin-web \
  --admin-web-url https://admin.example.com
```

指定版本安装或重装：

```bash
sudo bash /tmp/tgmo-install.sh --version v0.1.5
```

### 关于 `--with-web`：Mini App 页面在哪里？

Mini App 的 HTML、JavaScript 和 CSS 位于仓库的 [crates/tgmo/web/](crates/tgmo/web/)，在编译时通过 `include_str!` **嵌入到 `tgmo` 二进制中**。所以：

- 发布包和本机不需要另外安装前端文件，也没有 Node 构建步骤或独立的静态站点目录。
- 同一个 `tgmo` 二进制除了 `bot`、`worker`、`migrate`、`prune`，还提供 `web` 子命令。
- `--with-web` 只做一件事：安装器启用并启动 `tgmo-web.service`，由系统运行 `/usr/local/bin/tgmo web`。
- `tgmo web` 默认监听 `127.0.0.1:8080`。安装器可用 `--web-port <端口>` 修改（范围 1024–65535），交互式首次安装且启用 Web 时也会提示输入端口；写入的值是 `TGMO_WEB_BIND=127.0.0.1:<端口>`。它**不会**自动配置公网 HTTPS、证书或反向代理，修改端口后反向代理也必须指向新端口。
- 要在 Telegram 中打开，还需要按 [M3 运行说明](docs/operations-m3.md) 配置 HTTPS 反向代理，并在 BotFather 中设置 Mini App/菜单按钮的 URL。

因此，`--with-web` 不是“自动生成一个可访问的网站”，而是“启用发布二进制中已经内置的 Mini App 服务”。Web 进程只读取 PostgreSQL 中的目录和订阅，并校验 Telegram `initData`；它不抓取商家页面，也不代替 Bot/Worker 发送通知。

Admin Web 同样内嵌在二进制中，但由独立的 `tgmo admin-web` 进程提供，监听默认 `127.0.0.1:8081`，需要单独的 `--with-admin-web` 才会启用。它不使用 Mini App 的 `initData` 登录，而是由 Bot `/admin web` 发放一次性链接并在服务端建立会话；只需为它配置独立的 HTTPS 域名。完整部署、频道验证 Token、会话管理和排错见 [Admin Web 运行说明](docs/operations-admin.md)。

离线包、手工安装、升级与排错见 [M1 运行说明](docs/operations-m1.md#4-用二进制和-systemd-部署)。

## 升级

`install.sh` 同时提供升级能力：重新运行**新版本 Release 中的安装器**，并加上 `--upgrade`，不需要单独的升级命令。`--upgrade` 会要求目标版本严格高于已安装版本，不能升级到更低版本或同版本重装。

升级到最新普通版本：

```bash
curl -fsSL https://github.com/jacob-bytes/tgmo/releases/latest/download/install.sh \
  -o /tmp/tgmo-install.sh
sudo bash /tmp/tgmo-install.sh --upgrade
```

升级到指定版本：

```bash
sudo bash /tmp/tgmo-install.sh --upgrade --version vX.Y.Z
```

升级会保留 `/etc/tgmo/tgmo.env` 以及已启用的 Web、Admin Web 和 prune 状态。带 `--upgrade` 时，安装器要求先提供 `pg_dump`/`pg_restore`，会在停服务前自动备份数据库、旧二进制、systemd 单元和 env 到 `/var/backups/tgmo`；迁移失败会自动恢复备份和升级前的服务状态。备份文件会保留，便于人工恢复。

数据库迁移文件随二进制内嵌，升级时 sqlx 会按顺序补齐缺失的迁移，因此设计上可以直接跨过中间版本升级；前提是已发布迁移不被改写。当前正式版本有 `v0.1.0`、`v0.1.1`、`v0.1.2`、`v0.1.3`、`v0.1.4` 和 `v0.1.5`；前三个版本迁移文件相同，`v0.1.3` 新增了 `offer_history` 迁移，`v0.1.4` 新增 Admin Web 登录 token/会话迁移，`v0.1.5` 没有新增数据库迁移。尚无多个历史版本组合的自动化升级验证。完整步骤、迁移失败处理、手工升级、断代升级前提和降级限制见 [升级指南](docs/upgrading.md)。

## Telegram Bot 与频道配置

安装器只负责在服务器上安装和启动程序；创建 Bot、让 Bot 有权限在频道发帖，需要在 Telegram 中完成。

### 1. 用 BotFather 创建 Bot

1. 在 Telegram 中打开官方账号 `@BotFather`（注意核对官方账号，不要把 Token 发给其他账号）。
2. 发送 `/newbot`，按提示设置 Bot 的显示名称和用户名。用户名必须唯一，并以 `bot` 结尾。
3. 创建成功后，BotFather 会返回类似 `123456789:AA...` 的 Token。这个值就是安装时要求的 `TELEGRAM_BOT_TOKEN`。
4. 可选：用 `/setdescription` 设置说明、用 `/setuserpic` 设置头像，用 `/setcommands` 给用户展示常用命令，例如：

   ```text
   start - 开始使用
   browse - 浏览商家和商品
   subscriptions - 管理订阅
   help - 查看帮助
   ```

5. 用有管理权限的 Telegram 账号私聊这个新 Bot，发送 `/start`。只有发送过 `/start` 的账号才会注册为 TGMO 用户；管理员还需要在 `TGMO_ADMIN_IDS` 中配置，才能使用 `/admin` 命令。

Bot Token 等同于 Bot 的控制密码：不要提交到 Git、不要截图，也不要发给第三方 Bot。若 Token 泄露，在 BotFather 中用 `/revoke` 重置，然后更新 `/etc/tgmo/tgmo.env` 并重启 `tgmo-bot`、`tgmo-worker`，以及启用了 Mini App 时的 `tgmo-web`。`tgmo-web` 也使用同一个 Token 校验 `initData`。

### 2. 配置管理员数字 ID

TGMO 只接受**数字 Telegram 用户 ID**，不接受 `@username`。请用可信方式取得自己的数字 ID；若使用第三方 ID 查询 Bot，请了解其隐私政策，并且绝不要把 TGMO 的 Bot Token 发给它。

把多个管理员 ID 用英文逗号分隔，写入 `TGMO_ADMIN_IDS`，例如：

```text
TGMO_ADMIN_IDS=123456789,987654321
```

安装器首次运行时会询问该值，也可以手工编辑 `/etc/tgmo/tgmo.env` 后重启服务。管理员账号必须先私聊 Bot 发送 `/start`；配置在 `TGMO_ADMIN_IDS` 中但未 `/start` 的账号不会收到管理员告警，也无法使用管理员命令。

### 3. 把 Bot 拉入频道并设为管理员

1. 在 Telegram 中创建频道（或使用已有频道）。频道是通知目的地，不是管理员控制台；`/admin` 命令只在私聊中处理。
2. 进入频道的 **Administrators / 管理员** 设置，选择 **Add Admin / 添加管理员**，搜索并选择刚刚创建的 Bot。
3. 至少开启 **Post messages / 发布消息** 权限。仅把 Bot 加为普通成员，或只授予其他权限而没有发帖权限，TGMO 都无法把通知发布到频道。
4. 用管理员账号私聊 Bot 发送 `/start`，然后绑定频道。绑定前 TGMO 会通过 Telegram 验证目标确实是频道且 Bot 有发帖权限；验证失败不会写入绑定。

频道数字 Chat ID 通常是 `-100` 开头的负数，不是频道 `@username`，也不是邀请链接。可以用你信任的 Telegram 客户端或 API 查询：

- 公开频道带有 `@username` 时，可在服务器上用 Telegram Bot API 的 `getChat` 查询：`chat_id` 传入 `@频道用户名`，读取返回 JSON 中的 `id`。不要把包含 Token 的完整请求 URL 写入命令历史、聊天或日志。
- 私有频道没有公开用户名，需要通过可信的 Telegram 客户端、API 或查询工具取得数字 ID；如果使用第三方查询 Bot，请只转发非敏感信息。

绑定命令示例：

```text
/admin merchants
/admin sources
/admin bind_channel -1001234567890 merchant 1
/admin channels
```

其中 `merchant 1` 表示绑定 ID 为 1 的商家；也可以绑定 `category <数据源ID>` 或 `offer <商品ID>`。一个频道可以绑定多个目标，但同一补货事件对同一频道只发布一次。绑定后可用 `/admin unbind <绑定ID>` 解除绑定。

如果 Bot 之后失去频道发帖权限，TGMO 会暂停该频道、取消尚未发送的频道投递并告警。修复 Telegram 中的管理员权限后，由管理员私聊 Bot 执行：

```text
/admin enable_channel -1001234567890
```

Bot 重新通过验证后才会恢复发布。频道成员由 Telegram 管理，TGMO 不保存频道订阅者名单。

如果启用了 `--with-web`，Mini App 的 BotFather 配置（`/newapp`、菜单按钮等）见 [M3 运行说明](docs/operations-m3.md#5-botfather-配置)。

## 添加商家

商家通过管理员 Bot 私聊添加。当前只支持 `whmcs` 适配器，并且只接受公开、无需登录、符合支持结构的商品列表页面。

1. 确认你是 `TGMO_ADMIN_IDS` 中的管理员，并已私聊 Bot 发送 `/start`。
2. 找到包含商品列表的公开页面，例如 `https://shop.example.com/store`。
3. 发送添加命令：

   ```text
   /admin add_whmcs <slug> <url> <显示名称...>
   ```

   例如：

   ```text
   /admin add_whmcs kumo https://shop.example.com/store Kumo Cloud
   ```

   `slug` 是唯一的短标识（小写字母、数字、连字符，1–63 个字符），`url` 必须是公网 `http://` 或 `https://` 地址，显示名称可以包含空格。

4. 查看结果：

   ```text
   /admin merchants
   /admin sources
   ```

   添加命令只创建商家和一个初始数据源，不会同步抓取页面；Worker 首次轮询后才知道页面是否能解析。第一次成功轮询只建立库存基线，不会发送补货通知。

5. 需要频道通知时，用商家 ID 绑定频道：

   ```text
   /admin bind_channel -1001234567890 merchant <商家ID>
   ```

停用和重新启用商家：

```text
/admin disable <slug>
/admin enable <slug>
```

当前没有通过 Bot 修改 URL、删除商家或为同一商家添加第二个数据源的命令。完整的参数规则、支持的 WHMCS HTML 结构、默认轮询设置和失败排查见 [添加商家与数据源](docs/adding-merchants.md)。

## 开发与测试

需要 Rust 1.85+、PostgreSQL 16 和 `DATABASE_URL`；前端测试需要 Node.js 24+。测试使用独立的 PostgreSQL 测试数据库，不访问真实 Telegram 或第三方商家站点（实时 WHMCS smoke test 默认忽略）。

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --bins --lib
cargo test --locked --workspace --all-targets
bash -n install.sh
bash -n scripts/release-changes.sh
bash tests/install_version_compare.sh
bash tests/install_upgrade_backup.sh
bash tests/release_changes_prefix.sh
python3 scripts/generate-sbom.py /tmp/tgmo-sbom.cdx.json
npm ci
npm run test:web
```

## 文档

| 文档 | 内容 |
|---|---|
| [升级指南](docs/upgrading.md) | 新版安装器升级、备份、迁移失败、跨版本升级和回滚限制 |
| [添加商家与数据源](docs/adding-merchants.md) | `/admin add_whmcs` 参数、WHMCS 页面结构、验证与排错 |
| [M1 运行说明](docs/operations-m1.md) | 一键安装、二进制构建、systemd、Bot 命令、环境变量和排错 |
| [M2 实现与运行说明](docs/operations-m2.md) | 频道、管理员告警、升级、测试和已知限制 |
| [M3 Mini App 实现与运行说明](docs/operations-m3.md) | Mini App、HTTPS 反向代理、BotFather、API 和安全边界 |
| [Admin Web 运行说明](docs/operations-admin.md) | 独立管理后台、一次性登录链接、会话/CSRF、反向代理、API 和排错 |
| [发布流程](docs/release-process.md) | 版本 tag、GitHub Actions 构建、Release 资产与发布后校验 |
| [产品需求与范围](docs/requirements.md) | 角色、功能需求、非功能需求和 MVP 验收条件 |
| [系统架构](docs/architecture.md) | 组件、运行形态、数据流和系统不变量 |
| [数据模型](docs/data-model.md) | 核心实体、库存状态机和一致性约束 |
| [Telegram 投递规范](docs/telegram-delivery.md) | 订阅语义、限速、重试、消息规则和投递约束 |
| [架构决策记录](docs/adr/README.md) | 已接受的架构决策及权衡 |
| [待确认问题](docs/open-questions.md) | 许可证、项目名等尚未决定的事项 |
| [AGENTS.md](AGENTS.md) | 贡献者和 AI 编码助手必须遵守的规则 |

## 已知限制

- 只支持公开、普通 HTTP/HTML 页面；不会绕过 Cloudflare、验证码或其他访问控制，也不提供自动购买或下单。
- Bot 的命令和回调回复使用进程内限速器和有界并发，但不进入持久 `deliveries` 队列；发送失败或 429 时当前回复可能丢失，需要用户重试。补货通知和管理员告警仍走持久队列。
- 默认只支持一个 Bot 轮询实例和一个 Worker；Bot/Worker 启动时会获取 PostgreSQL advisory lock，防止误启动重复实例，但仍没有 Redis 或多实例分布式协调。
- 真实 Telegram 客户端、Telegram Web、真实频道验证、真实 Linux/systemd 主机安装和 HTTPS 反向代理尚未完成自动化端到端验证。
- 当前只有一个 WHMCS 商品列表适配器，且不解析 JavaScript 动态渲染的商品库存。
- 界面和 Bot 文案目前以中文为主，尚未提供完整 i18n；Release 目前提供 SHA-256 校验和、SBOM 与 GitHub artifact attestation，尚未使用独立的加密签名密钥。
- Admin Web 不包含用户资料/私聊内容、库存手改、多角色权限、SSO 或任意 SQL；频道绑定/启用需要 Admin Web 进程配置 `TELEGRAM_BOT_TOKEN`，未配置时仍可查看、解绑和停用频道。

## 许可证

尚未确定。当前不应把本项目描述为已经采用某一 OSI 开源许可证，也不宜开始接受外部代码贡献；许可证和商业使用限制由维护者决定。参见[待确认问题](docs/open-questions.md)。

# M3 实现与运行说明（Mini App 用户端）

> 状态：M3 首个切片已实现，2026-12-27 通过自动化测试和本地 HTTP/浏览器流程验证。尚未使用真实 Telegram 客户端和真实 Bot Token 做端到端验证；许可证也尚未确定。
>
> M1 的二进制 + systemd 基础安装见 [operations-m1.md](operations-m1.md)，M2 的频道和管理员告警见 [operations-m2.md](operations-m2.md)。本文覆盖可选的 Telegram Mini App 用户端。

## 1. 本次范围

- 新增可选子命令 `tgmo web`，使用 axum 提供 Mini App 页面和 JSON API。
- `deploy/systemd/tgmo-web.service` 提供可选的 systemd 服务；生产环境通过 HTTPS 反向代理访问。
- 提供 `/healthz` 进程存活检查和 `/readyz` PostgreSQL 就绪检查；两者都不代表商家数据源健康。
- 每个 API 请求验证 Telegram `initData` 的 HMAC 签名与 `auth_date` 时效；不信任 URL 查询参数或客户端提交的用户 ID。
- 已注册用户可浏览已启用的商家、品类和商品，查看当前确认库存状态、库存数量（若有）、最近确认时间和数据源健康。
- 已注册用户可查询自己的订阅，并添加、暂停、恢复或取消订阅。
- 内置原生 HTML/CSS/JS 前端，支持 Telegram 主题、返回按钮、加载/空态/错误提示和取消确认；没有 Node 构建步骤。
- Mini App 本身不包含 Web 管理后台、管理员 Web 操作、价格/计费周期/地区展示、自动刷新、完整多语言和自动购买；独立 Admin Web 另见 [operations-admin.md](operations-admin.md)。后续已补充商家/商品的搜索、筛选、排序、分页，以及订阅搜索/筛选和取消撤销。

M3 初始切片不新增数据库迁移或表；后续商品历史新增迁移 `20261227000003_offer_history.sql`。Mini App 复用 M2 的 `subscriptions`、目录和库存表，不改变抓取、事件、投递和限速语义。

## 2. 运行前提

- 已有可用的 PostgreSQL，并已执行 `tgmo migrate`（M2 数据库可直接使用）。
- 有效的 `TELEGRAM_BOT_TOKEN`。`tgmo web` 用它验证 `initData`，必须与 Bot 进程使用同一个 Token。
- 用户必须先在 Bot 私聊中发送 `/start` 完成注册；Mini App 不会创建用户。
- 生产环境需要一个指向本服务的 HTTPS 域名和反向代理。Telegram 只通过 HTTPS 打开 Mini App；本服务不终止 TLS。
- 只有 Bot 管理员可以在 Bot 命令中管理商家和频道；Mini App 登录用户不能执行管理员操作，即使 `/api/me` 返回 `is_admin: true`。

## 3. 配置与运行

### 3.1 systemd

通用安装步骤（构建二进制、创建用户、安装 `/etc/tgmo/tgmo.env` 和 `deploy/systemd` 单元）见 [M1 运行说明](operations-m1.md#4-用二进制和-systemd-部署)。`web` 是可选的 systemd 服务：

```bash
sudo systemctl enable --now tgmo-web.service
sudo systemctl status tgmo-web.service
sudo journalctl -u tgmo-web.service -f
curl -fsS http://127.0.0.1:8080/healthz
curl -fsS http://127.0.0.1:8080/readyz
```

`tgmo-web.service` 从 `/etc/tgmo/tgmo.env` 读取配置；默认 `TGMO_WEB_BIND=127.0.0.1:8080`，只监听本机回环地址。安装器可用 `--web-port <port>`（1024–65535）设置其他 loopback 端口并在安装前检查占用；它依赖已成功执行的 `tgmo-migrate.service`，异常退出会由 systemd 重启。

如果使用 GitHub Release 的 `install.sh` 安装，可加 `--with-web` 在首次安装时一并启用该服务；也可在安装后执行上面的 `systemctl enable --now`。首次交互安装且启用 Web 时，安装器会提示输入 Mini App 端口（默认 8080）；非交互场景可传 `--with-web --web-port 18080`。重复运行安装脚本时，已启用的 Web 服务会被保留，未显式传 `--web-port` 时也会保留已有端口。

不需要 Mini App 时不要启用该服务；已经启用时：

```bash
sudo systemctl disable --now tgmo-web.service
```

`web`、`bot` 和 `worker` 是独立子命令，各自由单独的 systemd 服务管理。不要在 systemd 之外再启动第二个 `bot` 或 `worker`。

### 3.2 Cargo 本地运行

下面的方式只用于本地开发或调试，不是 systemd 生产部署。

```bash
cp .env.example .env
# 编辑 .env：TELEGRAM_BOT_TOKEN、DATABASE_URL 等
cargo run -p tgmo -- migrate
cargo run -p tgmo -- web
```

默认只监听 `127.0.0.1:8080`。开发者可以直接访问 `http://127.0.0.1:8080/healthz`，但在普通浏览器中打开 `/` 会因为没有 Telegram 提供的 `WebApp.initData` 而显示“无法获取登录信息”。要测试真实界面，需要通过 Telegram 打开，或使用测试挂具注入签名测试数据。

### 3.3 环境变量

| 变量 | 默认值 | 说明 |
|---|---|---|
| `TELEGRAM_BOT_TOKEN` | 无 | `web` 进程必填，用于验证 `initData`。必须与 `bot` 相同；为空时 `web` 拒绝启动。更换 Token 后需重启所有使用它的进程。 |
| `TGMO_WEB_BIND` | `127.0.0.1:8080` | `web` 进程监听地址；不能为空。默认只监听回环地址。安装器可用 `--web-port` 只修改端口部分。 |
| `TGMO_WEB_INIT_DATA_MAX_AGE_SECONDS` | `86400` | `initData` 最大有效年龄，允许 60–604800 秒。超出范围时 `web` 拒绝启动。 |
| `TGMO_METRICS_TOKEN` | 空 | 可选；非空时启用 `GET /metrics`，要求 `Authorization: Bearer <token>`。为空时该路径返回 404。 |
| `TGMO_ADMIN_IDS` | 空 | `web` 不要求配置；只影响 `/api/me` 的 `is_admin` 标志，当前没有管理员 Web 功能。 |
| `DATABASE_URL` | 无 | PostgreSQL 连接串；systemd 和本地 Cargo 都使用该变量。 |

systemd 从 `/etc/tgmo/tgmo.env` 读取这些变量，本地 Cargo 从项目根目录的 `.env` 读取。这仍然不替代 M1/M2 的抓取、通知和频道相关配置。

## 4. HTTPS 反向代理

公开 Mini App 前，必须让 HTTPS 域名通过反向代理指向 `127.0.0.1:8080`（如果通过 `--web-port` 或 `TGMO_WEB_BIND` 修改了端口，则替换为实际端口），并使用受 Telegram 客户端信任的证书。推荐反向代理与 `tgmo-web` 运行在同一台主机；不要直接把后端端口暴露到公网。

### 4.1 Caddy

```caddyfile
tgmo.example.com {
    encode gzip
    reverse_proxy 127.0.0.1:8080
}
```

Caddy 会自动申请和续期证书。反向代理需要把 `X-Telegram-Init-Data` 请求头原样转发，不能剥离或改写。

### 4.2 Nginx

```nginx
server {
    listen 443 ssl http2;
    server_name tgmo.example.com;

    ssl_certificate     /etc/letsencrypt/live/tgmo.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/tgmo.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }
}
```

证书路径、域名和 TLS 参数需要按实际环境替换；HTTP 端口应重定向到 HTTPS。若反向代理运行在另一台主机，应让 `TGMO_WEB_BIND` 只绑定受防火墙保护的私网地址，并确保代理到 `web` 的明文 HTTP 链路处于可信网络或额外加密之下。

`X-Telegram-Init-Data` 是持有者凭据。不要配置反向代理把该请求头写入访问日志或错误日志；如果怀疑泄露，应通过 BotFather 重置 Bot Token 并重启 Bot、Worker 和 Web。API 响应带 `Cache-Control: no-store`，反向代理也不应缓存 `/api/`。

页面允许被本站和 Telegram 官方域名通过 iframe 嵌入：响应发送 CSP `frame-ancestors` 允许 `https://web.telegram.org`、`https://telegram.org` 及其子域和 `https://t.me` 及其子域，不再发送 `X-Frame-Options: DENY`。Telegram Web 正是在 iframe 中显示 Mini App；移除冲突响应头是兼容性要求，取舍记录在 [ADR 0009](adr/0009-telegram-web-iframe.md)。静态页面和资源发送 `Cache-Control: no-cache`，升级后浏览器会重新验证。

## 5. BotFather 配置

BotFather 的 Mini App 和菜单按钮需要管理员手工配置，本仓库的 Bot 不会自动调用接口修改菜单。

1. 先部署可通过 HTTPS 访问的站点，并在 Telegram 之外确认证书有效。
2. 在 BotFather 中用 `/newapp`（或 `/myapps` 管理已有应用）创建 Mini App：选择对应的 Bot，填写标题、说明、图片、HTTPS URL（使用域名根路径，例如 `https://tgmo.example.com/`）和短名称。创建后可得到 `https://t.me/<bot_username>/<short_name>` 形式的直接链接。
3. 如需把 Mini App 放到 Bot 菜单，使用 BotFather 的 `/mybots` → 选择 Bot → Bot Settings → Menu Button（也可使用 `/setmenubutton`），设置按钮标题和同一个 HTTPS URL。
4. 使用 Mini App 的用户必须先与该 Bot 私聊并发送 `/start`；首次打开时如果尚未注册，会看到“先在 Bot 里发送 /start”的提示。

BotFather 的菜单名称和交互可能随 Telegram 更新而变化；以当前 BotFather 界面为准。以后更换域名或路径时，需要重新更新 Mini App 和菜单按钮的 URL。

## 6. 身份校验与访问控制

前端从 Telegram 官方 WebApp SDK 取得 `Telegram.WebApp.initData`，并在每次 API 请求中放在 `X-Telegram-Init-Data` 请求头。服务端：

1. 解析 URL 编码字段，拒绝重复字段。
2. 取除 `hash` 外的所有字段（`signature` 必须保留在 data-check-string 中），按 key 排序后用 `\n` 连接成 `key=value`。
3. 用 Bot Token 计算 `secret = HMAC-SHA256("WebAppData", token)`，再计算 `HMAC-SHA256(secret, data-check-string)`，以常量时间比较 `hash`。
4. 检查 `auth_date`：超过 `TGMO_WEB_INIT_DATA_MAX_AGE_SECONDS` 或处于未来 60 秒以上则拒绝。
5. 只从验证后的 `user` JSON 中取数字用户 ID。`first_name` 只用于展示，用户名不作为身份依据。

服务端不设置 cookie、不保存服务器会话、不启用 CORS；每个 API 请求都独立验证。`/api/me` 用这个身份检查用户是否已注册，但不会创建用户；目录和订阅 API 对未注册用户返回 `not_registered`。

打开 Mini App 也不会更新 `dm_reachable` 或 Bot 资料，不把用户屏蔽过的 Bot 重新标记为可达；只有用户再次在 Bot 中发送 `/start` 才恢复私信可达状态。

Mini App 没有管理员操作。`/api/me` 的 `is_admin` 仅供显示或后续扩展，不是 Web 管理入口。服务端会拒绝任何试图把客户端 ID 当作身份凭据的请求。

由于没有一次性 nonce，合法的 `initData` 在有效期内可以被同一持有者重放；因此必须使用 HTTPS、避免把请求头写入日志，并保持较小的 `TGMO_WEB_INIT_DATA_MAX_AGE_SECONDS`。调整有效期后需重启 `web`。

业务处理返回的错误使用 JSON `{ "code": "...", "message": "..." }`：

| HTTP 状态 | 典型 `code` | 含义 |
|---|---|---|
| 401 | `unauthorized` | 缺少 `initData`、签名无效、格式错误或已过期。 |
| 403 | `not_registered` | 身份有效，但尚未在 Bot 中 `/start`。 |
| 400 | `bad_request` | 目标类型、ID 或订阅 ID 非法。 |
| 404 | `not_found` | 目标未启用/不存在，或订阅不属于当前用户。 |
| 500 | `internal` | 数据库或未预期错误；细节只写服务端日志。 |

请求体不是合法 JSON、`Content-Type` 不正确等提取器错误可能由 axum 直接返回其默认的 400/415 响应，而不使用上表格式；界面自己的请求始终发送合法 JSON。

## 7. API

静态页面和 `/healthz` 不需要 API 认证；`/api/*` 的认证要求如下：

| 方法与路径 | 认证 | 说明 |
|---|---|---|
| `GET /healthz` | 无 | 进程存活探测，返回 `{"status":"ok"}`；不检查数据库，也不代表目录数据可读。 |
| `GET /readyz` | 无 | PostgreSQL 连通性探测：可用时返回 200 和 `{"status":"ready"}`，数据库不可用时返回 503 和 `{"status":"unavailable"}`；不检查数据源或 Telegram。 |
| `GET /metrics` | Bearer Token | 仅当配置 `TGMO_METRICS_TOKEN` 时启用；返回 Prometheus 文本格式的队列、数据源和频道绑定数量。Token 错误返回 401，未配置返回 404，响应使用 `no-store`。 |
| `GET /`、`GET /app.js`、`GET /styles.css` | 无 | 内嵌页面与静态资源。 |
| `GET /api/me` | 有效 `initData` | 返回 `registered`、`is_admin`、`user_id`、`first_name`、`username`；不创建用户。 |
| `GET /api/catalog/merchants` | 已注册 | 已启用的商家列表（`id`、`slug`、`name`）。支持 `q` 搜索、`limit`（默认 50，最大 200）和 `offset`，仍返回数组。 |
| `GET /api/catalog/merchants/{id}` | 已注册 | 已启用商家及其已启用品类列表。 |
| `GET /api/catalog/sources/{id}` | 已注册 | 已启用品类及其可见、启用商品；包含数据源健康、最近成功时间、当前确认库存状态、数量、价格、最近确认时间。支持 `q`、`status`（`all`、`in_stock`、`out_of_stock`、`unknown`）、`sort`（`recent`、`name`、`name_desc`、`stock`、`quantity`）、`limit` 和 `offset`。 |
| `GET /api/catalog/offers/{id}` | 已注册 | 当前可见、启用商品的 DTO，以及最多 100 条 `offer_history` 库存/价格变化时间线。 |
| `GET /api/subscriptions` | 已注册 | 当前用户的订阅列表，包含目标类型、目标 ID、标题、启用状态和可用状态。 |
| `POST /api/subscriptions` | 已注册 | 请求体 `{"target_kind":"merchant|source|offer","target_id":123}`；返回 `{"id": ...}`。重复添加同一目标返回已有订阅 ID。 |
| `PATCH /api/subscriptions/{id}` | 已注册 | 请求体 `{"enabled": true|false}`；只能修改当前用户自己的订阅；成功返回 204。 |
| `DELETE /api/subscriptions/{id}` | 已注册 | 只能删除当前用户自己的订阅；成功返回 204，不删除用户资料。 |

`target_kind` 也接受 `category` 作为 `source` 的别名。`target_id` 必须为正整数；目标必须已启用且属于当前用户可订阅的范围。列表只读取数据库，不触发抓取或 Telegram 调用。商品页链接只在用户主动点击时打开商家的 HTTP(S) 页面；在 Telegram 中优先调用 `WebApp.openLink`，普通浏览器回退到带 `noopener noreferrer` 的链接。目录分页接口返回数组，不返回总数字段；前端通过多取一条判断是否还有下一页。

## 8. 界面与数据语义

- 页面按“商家 → 品类 → 商品”浏览；商品卡片显示“有货/缺货/未知”、库存数量（若有）和最近确认时间。未知不会被显示为缺货。
- 数据源健康不是 `healthy` 时，商品页会提示以下状态可能已过期；没有成功检查时也会明确提示。
- “我的订阅”页支持搜索、按启用状态筛选、单条暂停/恢复、批量暂停/恢复和取消；取消前使用 Telegram 原生确认框，取消后的 6 秒内可以在提示条上撤销。批量操作只修改状态需要变化的订阅，不改变订阅目标。订阅目标被停用或删除时显示不可用，不会假装仍在监控。
- 商品历史页按时间倒序显示最多 100 条已记录变化；相邻记录会显示“库存 缺货 → 有货”这类状态转换和“价格 $9 → $10”这类前后值。完整的首条记录标记为“基线”；达到 100 条截断时不把最后一条误标为基线。前端只展示数据库返回的值，不推断价格涨跌方向，也不生成价格通知。
- Bot 私信与 Mini App 操作同一个 `subscriptions` 表，没有订阅副本。暂停、取消或 `/delete_me` 时，不再被任何启用订阅覆盖的待发送通知会在同一数据库事务中立即取消；重新订阅不会让旧事件复活。Worker 在限速等待之后、真正发送之前还会再次复核，作为第二道保护。Mini App 的取消订阅不等于删除资料。
- Mini App 只提供现有库存状态和最近确认时间，不保证下单时仍有货，也不提供购买、加购物车或下单能力。
- 页面在打开、导航和操作后查询 API，不会自动轮询刷新；需要最新状态时重新打开或切换页面。商家和商品列表支持分页，旧分页在筛选或重新加载后被新结果取代。

请求和响应模型由 `tgmo-core` 的领域/存储层提供；数据库约束、事件、投递和去重规则与 M1/M2 相同。Mini App 不改变抓取频率、频道发布、管理员告警或保留期清理。

## 9. 测试与验证

本地或 CI：

需要 PostgreSQL 16、Rust 1.85+；前端测试需要 Node.js 24+。

```bash
export DATABASE_URL=postgres://tgmo:change-me-please@127.0.0.1:5432/tgmo
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
bash tests/install_version_compare.sh
bash tests/install_upgrade_backup.sh
npm ci
npm run test:web
```

当前 112 项 Rust 测试通过，另有 1 项默认 ignored 的实时站点 smoke test；此外还有 4 项 Node/jsdom 前端交互测试和安装器脚本测试。M3 初始切片包含：

- 4 项 `telegram_auth` 单元测试：包含 `signature` 字段的正确签名、逐字段篡改、缺失 hash、重复字段、过期时间和未来时间。
- 1 项 Mini App API 集成测试：无 header、错误 Token、过期 `initData` 返回 401；未注册用户的 `/api/me` 不创建用户且目录返回 403；已注册用户的目录、订阅新增/查询/暂停/删除、`/healthz`/`/readyz` 和 CSP 响应头。

后续自检和加固补充了：

- `initData` 的合成签名向量已全部改为虚构用户数据；新增缺失/非数字 `auth_date`、可选 `signature`、篡改 `signature`、未来时间边界、空 `first_name` 和非正用户 ID 测试。
- Mini App API 的跨用户 PATCH/DELETE 返回 404 且数据不变、重复 POST 幂等、`category` 别名、未知/停用目标、API `no-store`、静态资源 `no-cache`、数据库关闭后 `/readyz` 503。
- 响应头回归测试断言允许 Telegram Web iframe、不再发送 `X-Frame-Options`；静态页面和资源使用 `no-cache`。
- 发送链路新增或更新测试覆盖：无效 Token 不消耗尝试次数、不退化为死信；管理员屏蔽后取消其余告警并标记不可达；发送前重新确认管理员仍有效；暂停/删除/解绑立即取消且重新订阅/重新绑定不能复活旧投递；多订阅并集保留；限速等待期间暂停仍能阻止发送；429 同时冷却其他目的地；重试计划包含响应完成时间和有界抖动。
- 抓取器新增宿主名解析到回环地址时在连接前拒绝、以及 chunked 响应超过上限时边读边失败、不等待整个响应体的测试；IPv6 分类补充 NAT64、6to4、Teredo、IPv4-compatible、基准测试、ORCHID 和文档地址等特殊范围。
- WHMCS 适配器新增标准 `cart.php?...pid=` 链接、`product_id`、`data-product-id`、缺少稳定 ID 的脚本链接不合并、文本库存标签测试；消息渲染新增超长/高转义文本和超长 URL 的最终长度上限测试。
- Bot 交互回复的进程级限速器新增同 Chat 间隔测试；消息渲染测试同时验证 HTML 标签闭合。
- 管理员数据源管理测试覆盖新增/重复 URL/标签校验、单独启停、间隔调整、URL 更新和冲突、审计、活跃租约保护、删除数据源/商家级联；诊断相关测试覆盖单实例 advisory lock、迁移状态和 `/admin test_source` 格式化。
- Mini App API 测试覆盖商家搜索、offset 分页、商品状态筛选、排序、limit 和商品历史接口；监控集成测试覆盖价格变化与库存变化历史、重复观测不重复写入、历史不重复生成事件。
- 投递测试断言补货通知会传递“查看商品”URL 按钮；按钮构造单元测试覆盖合法 HTTP(S) URL、非 HTTP(S) 协议和超过 256 字节 URL 时省略按钮，不改变投递结果。
- 可选 `/metrics` 测试覆盖未配置时 404、Bearer Token 错误时 401、正确 Token 返回 Prometheus 文本、`no-store` 和不泄露数据库连接串。
- 前端 jsdom 测试覆盖启动、商家分页、搜索、状态筛选、商品历史（包括库存转换和价格前后值差值提示）、订阅搜索/状态筛选/取消撤销以及订阅批量暂停/恢复；安装器测试覆盖版本比较、端口校验、升级备份和失败回滚文件操作。
- Bot 回调测试覆盖带页码的浏览/订阅回调、页码必须是正整数以及旧回调默认第 1 页；管理员列表测试覆盖每页数量、上一页/下一页提示和超范围页码夹取；前端测试同时覆盖订阅批量暂停/恢复。
- Admin Web 测试覆盖一次性登录 token 的哈希/过期/重复兑换、管理员被移除后的会话拒绝、会话上限/撤销全部/会话撤销、登录兑换限流、Cookie 属性、未登录/错误 CSRF、添加/停用/删除商家与数据源、频道绑定/解绑/启停与验证不可用路径、管理员审计、`test_source` 不写入数据库，以及登录页和 Admin Web 页面的 jsdom 交互。部署说明见 [operations-admin.md](operations-admin.md)。

本次实现还用真实本地 HTTP 进程做了手工冒烟：使用合成测试 Token、独立 PostgreSQL 数据库和签名测试数据验证了健康检查、静态资源、安全响应头、`/api/me`、目录、未注册 403、订阅全生命周期和 204 响应。随后用无头 Chrome 和 Telegram SDK 测试桩走通了商家、品类、商品浏览，订阅、暂停、取消，未注册提示页，返回导航，390px 和 320px 宽度及深色主题；测试中没有页面异常、控制台错误或横向溢出。该浏览器测试使用注入的测试 `initData`，不是真实 Telegram 客户端。

未验证的部分：

- 没有真实 Telegram 客户端、BotFather 和真实 Bot Token 的端到端测试；原生弹出确认框、Telegram 返回按钮的真实行为、真实 `initData` 注入和菜单按钮仍需人工确认。
- 仓库没有在真实 Linux/systemd 主机上自动安装并启动 systemd 单元的测试；需要按 [M1 运行说明](operations-m1.md#4-用二进制和-systemd-部署) 在目标主机验证 `systemd-analyze verify`、服务状态和日志。
- 真实 HTTPS 反向代理和证书签发没有在仓库自动化测试中覆盖，需要部署时验证。

## 10. 故障排查

- **所有 API 都返回 401：** 从 Telegram 重新打开 Mini App；检查 `tgmo web` 与 Bot 是否使用同一个 `TELEGRAM_BOT_TOKEN`，确认没有在 BotFather 更换 Token 后忘记重启 `web`；确认反向代理没有剥离 `X-Telegram-Init-Data`；检查系统时钟和 `TGMO_WEB_INIT_DATA_MAX_AGE_SECONDS`。
- **看到“先在 Bot 里发送 /start”：** 该 Telegram 用户尚未注册。先在 Bot 私聊发送 `/start`，再点重试或重新打开。
- **页面打不开或一直加载：** 本地先访问 `http://127.0.0.1:8080/healthz` 和 `/readyz`（自定义端口时替换 8080）；确认 `systemctl status tgmo-web.service` 正常、数据库可用、`/etc/tgmo/tgmo.env` 中 `TGMO_WEB_BIND` 与反向代理转发一致。查看 `journalctl -u tgmo-web.service -f`。HTTPS 证书必须受 Telegram 客户端信任。
- **Telegram 拒绝 Mini App URL：** 确认 URL 使用 HTTPS、可从手机网络访问，并与 BotFather 中填写的一致；确认菜单按钮 URL 已保存。
- **目录为空：** 商家或数据源未启用，或商品未建立可见关联；Mini App 只读取数据库。检查管理员 Bot 的 `/admin merchants` 和 `/admin sources`，并确认 Worker 正在运行。
- **状态时间看起来过期：** 页面会在数据源异常时保留并标注上次确认状态；检查 Worker 和 `/admin sources`。页面本身不会自动刷新。
- **Token 或 `initData` 泄露：** 立即停止使用该 Token，通过 BotFather 重置并更新所有进程的环境变量；清理或限制代理访问日志。不要把 `X-Telegram-Init-Data` 或包含它的 HAR、日志提交到仓库。
- **管理员在 Mini App 中没有管理功能：** 这是当前设计。管理员继续使用 Bot 的 `/admin` 命令。

## 11. 已知限制

- 真实 Telegram 端到端和真实频道/菜单验证未完成；自动化以合成 Token、测试签名和模拟 Telegram 身份为主。
- 仓库当前不提供容器部署；systemd 单元需要 Linux/systemd 主机，首次安装前应验证。
- Mini App 没有 Web 管理后台或管理员 Web 操作（独立 Admin Web 见 [operations-admin.md](operations-admin.md)）；没有价格/计费周期/地区高级筛选、自动刷新或完整多语言；价格变化只进入商品历史，不生成降价通知。
- `/healthz` 只表示进程可响应；依赖可用性看 `/readyz`，但它也只检查数据库连通性，不代表商家数据源可解析。
- Web API 没有独立的用户限流；依赖 Telegram `initData` 校验和合理部署，建议在反向代理层配置请求速率限制。Bot 命令的节流不会自动限制 Mini App 请求。
- 商家和商品目录已支持搜索、筛选、排序和分页；订阅列表仍一次返回当前用户全部订阅，数量很大时响应会变大。
- 前端和 API 都按域名根路径（`/`、`/app.js`、`/styles.css`、`/api/...`）提供，当前不支持部署在子路径下；若需要子路径前缀，必须先修改资源与 API 路径。
- 没有服务器会话或一次性 nonce；合法 `initData` 在一定有效期内可被持有者重放。必须依靠 HTTPS、日志保护和较短的时效控制风险。
- 许可证仍未确定，公开部署前仍需完成真实端到端验收。

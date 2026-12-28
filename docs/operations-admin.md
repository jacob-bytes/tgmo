# Admin Web 运行说明

> 状态：首个管理后台切片已随 `v0.1.4` 发布，使用独立 `tgmo admin-web` 进程。部署、真实 Telegram 登录链接和真实 Linux/systemd 主机仍需人工验证。

Admin Web 是面向管理员的桌面浏览器界面，与 Telegram Mini App 用户端分开运行。它用于添加商家、管理数据源、查看队列/频道状态和试运行 WHMCS 解析，不提供用户资料、密钥查看、任意 SQL、库存手工修改或自动购买。

实现决策见 [ADR 0010](adr/0010-admin-web.md)。

## 1. 运行前提

- 已完成数据库迁移；新增迁移为 `20261228000001_admin_web.sql`。
- `TGMO_ADMIN_IDS` 至少包含一个数字 Telegram 用户 ID，并且该管理员已私聊 Bot 发送 `/start`。
- 在 `/etc/tgmo/tgmo.env` 中设置浏览器可访问的 `TGMO_ADMIN_WEB_URL`。Bot 的 `/admin web` 命令和 `tgmo admin-web` 都使用这个值。
- Admin Web 自身不需要 `TELEGRAM_BOT_TOKEN`；Bot 仍然需要该 Token。`test_source` 使用 `TGMO_FETCH_*` 的抓取约束。

## 2. 环境变量

| 变量 | 默认值 | 说明 |
|---|---|---|
| `TGMO_ADMIN_WEB_BIND` | `127.0.0.1:8081` | Admin Web 监听地址；默认仅回环。不要直接暴露到公网 |
| `TGMO_ADMIN_WEB_URL` | 无 | 浏览器访问 Admin Web 的精确基地址；`admin-web` 启动必填，`http` 只允许回环主机，非回环主机必须 `https`。不能包含路径、查询、fragment 或用户名密码 |
| `TGMO_ADMIN_LOGIN_TTL_SECONDS` | `300` | Bot 发放的一次性登录链接有效期，60–3600 秒 |
| `TGMO_ADMIN_SESSION_TTL_SECONDS` | `43200` | 浏览器会话绝对有效期，300–604800 秒（默认 8 小时） |
| `TGMO_ADMIN_IDS` | 空 | 管理员的数字 Telegram 用户 ID；每次管理 API 请求都会重新确认 |

示例（通过独立 HTTPS 域名暴露）：

```dotenv
TGMO_ADMIN_WEB_BIND=127.0.0.1:8081
TGMO_ADMIN_WEB_URL=https://admin.example.com
TGMO_ADMIN_LOGIN_TTL_SECONDS=300
TGMO_ADMIN_SESSION_TTL_SECONDS=43200
```

本地只在本机测试时可以使用：

```dotenv
TGMO_ADMIN_WEB_BIND=127.0.0.1:8081
TGMO_ADMIN_WEB_URL=http://127.0.0.1:8081
```

非回环监听地址必须配合 https 的 `TGMO_ADMIN_WEB_URL`；配置不满足时 `tgmo admin-web` 拒绝启动。修改环境变量后需要重启 `tgmo-admin-web.service` 和 `tgmo-bot.service`。

## 3. 启动与 systemd

安装器可按需启用：

```bash
sudo bash /tmp/tgmo-install.sh \
  --with-admin-web \
  --admin-web-url https://admin.example.com \
  --admin-web-port 8081
```

`--admin-web-url` 在首次交互式安装且启用 Admin Web 时可以交互输入；已有安装缺少该值时，安装器会提示填写。`--admin-web-port` 只修改回环端口，默认 8081。

已有部署也可以手动启用：

```bash
sudo systemctl enable --now tgmo-admin-web.service
sudo systemctl status tgmo-admin-web.service
sudo journalctl -u tgmo-admin-web.service -n 100 --no-pager
```

升级时安装器会备份旧的 systemd 单元，并在迁移失败时恢复 Bot、Worker、Mini App、Admin Web 和 prune 的启用/运行状态。Admin Web 不是 Bot、Worker 或 Mini App 的启动依赖。

## 4. 登录流程

1. 管理员在 Telegram 私聊 Bot 中发送 `/admin web`。
2. Bot 为该数字管理员 ID 创建一次性 token，返回 `${TGMO_ADMIN_WEB_URL}/login#token=<token>`。
3. 浏览器打开链接；登录页从 URL fragment 读取 token，并立即用 `POST /api/admin/auth/exchange` 兑换会话。token 不会发送到页面请求的 URL、Referer 或代理访问日志。
4. 服务端将 token 的 SHA-256 哈希与数据库记录比对，确认未过期、未使用后创建 PostgreSQL 会话，设置 `HttpOnly`、`SameSite=Strict` 的 Cookie；通过 https 公开时同时带 `Secure`。
5. 之后的每个管理 API 请求都从 Cookie 解析会话、查表并重新确认管理员数字 ID 仍在 `TGMO_ADMIN_IDS` 中。所有写操作还要求页面发送 `X-CSRF-Token`。
6. 管理员点击页面右上角“退出”会撤销当前服务器端会话并清除 Cookie。退出或会话过期后，需要重新在 Bot 中发送 `/admin web`。

登录链接默认 5 分钟有效且只能使用一次。不要把链接转发给别人；Bot 私聊、token 和会话 Cookie 都是管理员凭据。管理员从配置中移除后，旧会话在下一次请求时会被拒绝并撤销。

## 5. HTTPS 反向代理

生产环境为 Admin Web 使用独立域名，并让 HTTPS 反向代理指向 `127.0.0.1:8081`（或 `TGMO_ADMIN_WEB_BIND` 中的实际端口）。不要把它挂到 Mini App 的根路径下，也不要直接公开后端端口。

### 5.1 Caddy

```caddyfile
admin.example.com {
    encode gzip
    reverse_proxy 127.0.0.1:8081
}
```

### 5.2 Nginx

```nginx
server {
    listen 443 ssl http2;
    server_name admin.example.com;

    ssl_certificate     /etc/letsencrypt/live/admin.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/admin.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8081;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }
}
```

管理员站点应设置 HTTPS 重定向、访问控制和合理的请求速率限制。响应已经带 CSP、`frame-ancestors 'none'`、`X-Frame-Options: DENY`、`Referrer-Policy: no-referrer` 和 `Cache-Control: no-store`；反向代理不应缓存 `/api/` 或 Admin Web 页面，也不应把 `Cookie`/`Set-Cookie` 请求头写入访问日志。`TGMO_ADMIN_WEB_URL` 必须与浏览器地址完全一致（协议、主机和端口），否则登录链接或 `Secure` Cookie 的配置可能与实际访问不一致。

## 6. 操作范围

页面提供：

- 管理概览：商家、数据源、异常数据源、队列和频道绑定数量；
- 商家列表：启停、删除（需要输入完整 slug 确认）；
- 数据源列表：启停、修改间隔、修改 URL、删除（需要明确确认）；
- 添加商家和添加数据源表单；
- `test_source` 试运行预览：显示前 20 个识别到的商品、库存状态、价格和警告；不写入数据库；
- 队列、频道绑定只读列表；
- 最近 50 条管理员审计记录。

首版不支持：

- 频道绑定/解绑/启用操作（继续使用 Bot 管理员命令）；
- 用户资料、私聊内容或通知投递文本；
- 库存/价格手工修改；
- 多角色权限、密码登录、SSO/OIDC；
- 任意 SQL、日志下载或敏感配置查看。

所有修改都调用与 Bot 相同的 `AccountsService` 管理员方法，保留 URL/SSRF、活跃租约、重复 URL、冷却/订阅和审计规则。

## 7. API 与认证摘要

| 方法和路径 | 认证 | 用途 |
|---|---|---|
| `POST /api/admin/auth/exchange` | 一次性 token | 兑换管理员会话并设置 HttpOnly Cookie |
| `GET /api/admin/me` | 会话 | 返回当前管理员 ID、CSRF token 和会话过期时间 |
| `POST /api/admin/logout` | 会话 + CSRF | 撤销当前会话并清除 Cookie |
| `GET /api/admin/status` | 会话 | 商家、数据源、频道、队列、最近审计 |
| `POST /api/admin/test-source` | 会话 + CSRF | 只读试运行 WHMCS 解析 |
| `POST /api/admin/merchants` | 会话 + CSRF | 添加商家及初始数据源 |
| `POST /api/admin/merchants/{slug}/enabled` | 会话 + CSRF | 启用/停用商家 |
| `POST /api/admin/merchants/{slug}/sources` | 会话 + CSRF | 为已有商家添加数据源 |
| `DELETE /api/admin/merchants/{slug}` | 会话 + CSRF | 删除商家；请求体需 `confirm_slug` 匹配 |
| `POST /api/admin/sources/{id}/enabled` | 会话 + CSRF | 启用/停用数据源 |
| `POST /api/admin/sources/{id}/interval` | 会话 + CSRF | 修改检查间隔 |
| `POST /api/admin/sources/{id}/url` | 会话 + CSRF | 修改数据源 URL |
| `DELETE /api/admin/sources/{id}` | 会话 + CSRF | 删除数据源；请求体需 `confirm: true` |

成功写操作返回 `204` 或 `{"id": ...}`；错误使用 `400`（参数）、`401`（会话/登录失败）、`403`（管理员或 CSRF）、`404`（目标不存在）、`409`（冲突）或 `500`。API 响应带 `Cache-Control: no-store`。

## 8. 安全与数据

- 数据库只保存登录 token 和会话 token 的 SHA-256 哈希；原始 token 不写入日志或审计。
- 会话 Cookie 为 `HttpOnly`、`SameSite=Strict`，https 的公开 URL 自动设置 `Secure`。页面及 API 响应禁止 iframe 嵌入。
- Admin Web 不需要 Bot Token；Bot Token 仍由 Bot、Worker 和 Mini App Web 使用。管理员 ID 变化需要同时更新配置并重启相关进程。
- 登录 token、会话 token 在过期后会失效；创建新登录/会话时会清理过期记录。当前 `tgmo prune` 不处理这两张表。
- `test_source` 和 Bot 的 `/admin test_source` 共享 HttpFetcher 的协议、SSRF、域名限速和 robots 约束，不创建商家、数据源、商品、事件或投递。
- 商家/数据源删除、停用和 URL 修改仍会受 Worker 活跃租约保护；管理员操作写入 `admin_audit`。

## 9. 验证与排错

本地或 CI 验证包括：

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
npm run test:web
bash tests/install_version_compare.sh
bash tests/install_upgrade_backup.sh
```

自动化覆盖：登录 token 哈希/一次性/过期、会话撤销与管理员移除、Cookie 属性、未登录/错误 CSRF、管理 API 添加/停用/删除/审计、`test_source` 不写数据库，以及 Admin Web 登录页和页面的 jsdom 交互。真实 Telegram 登录链接、真实反向代理和 Linux/systemd 服务仍需人工验收。

常见问题：

- **Bot 提示 Admin Web 未启用：** 检查 Bot 进程环境中的 `TGMO_ADMIN_WEB_URL`，修改后重启 `tgmo-bot.service`。
- **服务启动失败：** 查看 `journalctl -u tgmo-admin-web.service`；确认 `TGMO_ADMIN_WEB_URL` 是合法的 http(s) 基础地址，非回环地址使用 https，且端口未被占用。
- **链接打开后显示登录失败：** 链接可能已过期、已使用或不是最新；重新发送 `/admin web`。不要把 token 放到查询参数或自行改写链接。
- **登录后马上回到登录页：** 检查浏览器是否允许 Cookie、反向代理是否保留 `Set-Cookie`/`Cookie`，以及 `TGMO_ADMIN_WEB_URL` 是否与浏览器协议/主机一致。
- **保存数据源 URL 失败：** 检查 URL 是否为公开 HTTP(S)、是否触发 SSRF/DNS 规则、是否有重复 URL，或 Worker 是否持有该数据源的活跃租约。

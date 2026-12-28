# ADR 0010：独立 Admin Web 进程与 Bot 一次性登录链接

- 状态：已接受
- 日期：2026-12-28
- 决策人：项目维护者
- 后续更新：[ADR 0011](0011-admin-web-channel-operations.md) 增加频道绑定/启停与会话加固；Admin Web 可在配置了 `TELEGRAM_BOT_TOKEN` 时执行频道验证，未配置时其他管理功能仍可用。

## 背景

管理员目前只能在 Telegram Bot 私聊中使用 `/admin` 命令添加商家、管理数据源和查看状态。命令行式的长 URL、多字段输入不适合批量接入和可视化排查，需要在 Bot 之外提供一个可选的桌面浏览器管理界面。

现有 Mini App 是面向订阅者的用户端：它在 Telegram WebView 中运行，每个请求使用 Telegram `initData` 验签，明确不使用 cookie、服务器会话或管理员操作。管理员页面需要浏览器登录、持久会话、CSRF 防护和管理审计，不能复用 Mini App 的信任模型。原需求把运营 Web 管理后台列为 MVP 之外；本 ADR 将其作为独立的可选增强纳入范围。

## 决定

- 新增可选子命令 `tgmo admin-web`，与 Mini App 的 `tgmo web` 分开运行、分开监听。默认监听 `127.0.0.1:8081`，生产环境必须通过独立域名的 HTTPS 反向代理访问，不能由 Mini App 路由代为提供。
- 管理员在 Bot 私聊发送 `/admin web`。Bot 只为配置中的数字管理员 ID 生成一次性登录 token，并返回 `${TGMO_ADMIN_WEB_URL}/login#token=<token>`。token 在数据库中只保存 SHA-256 哈希，默认 5 分钟过期，只能兑换一次。
- 浏览器加载登录页后通过 fragment 读取 token，并用同源 `POST /api/admin/auth/exchange` 交换会话；token 不进入请求 URL、Referer 或访问日志。服务端创建 PostgreSQL 会话，返回 `HttpOnly`、`SameSite=Strict` 的 Cookie；通过 HTTPS 反向代理公开时同时设置 `Secure`。
- 每个管理 API 请求都重新校验会话中的管理员数字 Telegram ID 是否仍在 `TGMO_ADMIN_IDS` 中。会话有绝对过期时间，注销会撤销服务器端会话。所有写操作还要求与会话绑定的 CSRF token。
- 管理 API 复用 `AccountsService` 的既有管理员方法，不直接写 SQL。商家/数据源校验、URL/SSRF 防护、活跃租约保护、删除确认、审计和队列/频道复核规则保持与 Bot 命令一致。
- 首个切片提供：管理状态、数据源健康、队列、频道绑定只读列表、`test_source` 试运行、添加商家、添加/启停/调间隔/改 URL/删除数据源、启停/删除商家和最近管理员审计。`test_source` 只由管理员请求触发，使用与 Worker 相同的 `HttpFetcher`/WHMCS 适配器，不写入数据库，不运行定时抓取或通知发送。
- Admin Web 不暴露 Bot Token、数据库连接串、用户私聊内容或任意 SQL。它不提供库存手工修改、自动购买、频道绑定操作或多角色权限；这些不在本切片范围。
- Bot 的现有管理员命令继续保留，与 Admin Web 共用数据库和同一套业务规则。

## 后果

- 新增 `admin_login_tokens` 和 `admin_sessions` 两张表，以及新的 systemd 单元、环境变量和运维文档。
- 增加登录、会话、CSRF、Cookie 和反向代理相关的安全测试与部署要求。首个切片不需要向 Admin Web 提供 Bot Token；后续频道验证扩展见 ADR 0011。泄露的管理员会话仍可在数据库中撤销。
- 管理页面是独立的前端资源，和 Mini App 一样编译进二进制，不引入独立 Node 构建或外部 CDN。
- 真实 Telegram 客户端和真实 Linux/systemd 主机仍需人工端到端验证；自动化测试使用虚构管理员 ID、一次性 token 和测试数据库。

## 未采用

- **把管理功能放进 Mini App**：混用 `initData` 用户端和管理员会话，会扩大 Mini App 的攻击面，且 Telegram WebView 不适合桌面管理操作。
- **用户名密码或共享 Basic Auth**：需要新增密码存储和找回流程，无法自然对应现有数字 Telegram 管理员 ID 与审计。
- **直接写 SQL 或让页面自行校验**：会绕过既有 service 校验、租约保护、SSRF 防护和管理员审计。
- **首版就做频道绑定和完整运维后台**：频道操作涉及 Telegram 外部权限验证；先聚焦最常用的商家/数据源接入，再逐步扩展。

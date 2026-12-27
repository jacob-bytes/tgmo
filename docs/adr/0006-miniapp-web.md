# ADR 0006：Mini App 用户端使用独立 web 进程与每请求 initData 校验

- 状态：已接受
- 日期：2026-12-27
- 决策人：项目维护者

## 背景

M1、M2 已覆盖单 Bot 私信、频道发布、管理员告警和 MVP 可靠性要求。M3 需要在 Bot 菜单之外提供更完整的浏览和订阅管理界面。Telegram Mini App 能提供这种界面，但会引入 HTTPS、Telegram 身份校验、浏览器安全边界和额外运行进程。

ADR 0005 曾把 Mini App 后置。现在进入 M3，Mini App 的用户端范围已经明确，同时 M2 的核心推送可靠性已经落地。

## 决定

- 新增可选子命令 `tgmo web`，使用 axum 提供静态页面和同源 JSON API。它是同一二进制中的独立进程，只通过 PostgreSQL 读取目录与订阅。
- Web 进程不抓取商家、不调用 Telegram 发送消息、不运行监控或 Notifier，也不创建用户。Bot 仍是唯一接收 Telegram 更新的进程，Notifier 仍是唯一发送进程。
- 前端使用编译进二进制的原生 HTML/CSS/JS，不引入 Node 构建链、SPA 框架或外部 CDN；Telegram 官方 WebApp SDK 是唯一的第三方脚本。
- 每个 API 请求都验证 `X-Telegram-Init-Data`：按 Bot Token 派生 HMAC 密钥，验证除 `hash` 外所有字段（包含 `signature`）的 data-check-string，并检查 `auth_date` 时效。身份仅取签名数据中的数字用户 ID。
- 不使用 cookie 或服务器会话，不启用 CORS；`/api/me` 不创建用户，目录和订阅 API 只允许已通过 Bot `/start` 注册的用户访问。
- 生产环境由 HTTPS 反向代理对外暴露；`tgmo web` 默认只监听回环地址的 HTTP。BotFather 的 Mini App 或菜单按钮需要管理员手工配置。
- Mini App 读写现有订阅表，复用既有的事件与投递语义；不新增独立推送通道。

## 后果

- 需要维护 Web 进程、静态前端和安全响应头；新增 axum、hmac、sha2、hex 依赖。
- Web 进程需要 Bot Token 来验证 `initData`，因此 Token 的暴露面从一个进程扩大到 Web 进程；它仍只能通过环境变量注入，不能写入日志或仓库。
- 生产部署需要公开的 HTTPS 域名和反向代理，自托管门槛高于仅运行 Bot 和 Worker。不使用 Mini App 时可以只启动其他进程。
- 管理后台、高级筛选、分页、自动刷新和多语言界面不在本次范围内。
- 仍需要用真实 Telegram 客户端和真实 Bot Token 验证原生确认框、返回按钮、`initData` 注入和 BotFather 配置；自动化测试使用合成 Token 与测试签名数据。
- ADR 0005 的“Mini App 后置”部分由本 ADR 更新；Bot 优先、频道发布和可靠性不变量继续有效。

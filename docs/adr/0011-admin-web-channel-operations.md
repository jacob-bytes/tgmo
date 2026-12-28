# ADR 0011：Admin Web 频道操作与会话加固

- 状态：已接受
- 日期：2026-12-28
- 决策人：项目维护者

## 背景

[ADR 0010](0010-admin-web.md) 的首个切片只提供商家、数据源、队列、频道只读列表和管理员审计，并明确 Admin Web 自身不需要 Bot Token。后续需要把最常用的频道操作放入 Admin Web：绑定、解绑、启停，以及管理员会话的撤销全部、会话数量上限、登录链接兑换限流和审计详情展示。

频道绑定和重新启用必须通过 Telegram Bot API 验证目标确实是频道且 Bot 具备发帖权限；仅仅对数据库写一条记录会绕过 [ADR 0002](0002-bot-and-channel-delivery.md) 和现有管理员命令的安全验证。

## 决定

- Admin Web 可选读取同一份 `TELEGRAM_BOT_TOKEN` 环境变量。配置时使用 `TeloxideChannelVerifier` 的延迟解析构造：只在管理员实际绑定或重新启用频道时联系 Telegram 获取 Bot 用户 ID，不在进程启动时做网络请求。
- 未配置 Token 时，`tgmo admin-web` 仍可启动并提供商家/数据源管理、状态查看、`test_source`、解绑频道和停用频道；绑定频道和重新启用频道会返回明确的 503，页面禁用相应控件。Token 不返回浏览器，不写入日志、审计或页面。
- 新增管理员“停用频道”操作：需要管理员权限和 CSRF；停用将频道设为不可发布，取消该频道所有待发送投递并写入审计，不伪造一次 Telegram 失败，也不产生 `channel_unavailable` 告警。重新启用仍必须通过 Telegram 验证。
- 解绑和绑定沿用现有 Bot 服务的 `admin_unbind_channel` / `admin_bind_channel` 校验与审计；绑定/解绑/启停的 HTTP 层继续要求 CSRF。
- 管理员会话增加可配置上限（`TGMO_ADMIN_MAX_SESSIONS`，默认 5，范围 1–50），创建新会话时在同一事务中淘汰最旧会话。新增“退出全部会话”，删除当前管理员的全部会话并写管理员审计；当前 Cookie 同时清除。
- 登录兑换接口增加进程内滑动窗口限流（`TGMO_ADMIN_LOGIN_RATE_LIMIT`，默认每 60 秒 20 次，范围 1–600），超过后返回 429。反向代理仍应配置自己的限流和访问控制；全局限制用于避免无限随机 token 兑换请求占用数据库。
- Admin Web 的管理 API 继续返回审计 `details`，页面以可展开的 JSON 详情显示；所有渲染仍使用文本节点和经过限制的展示，不执行商家内容。

## 后果

- 配置了 Bot Token 的 Admin Web 扩大 Token 使用面；它始终只通过环境变量读取，不向浏览器返回。Bot、Worker、Mini App Web 和 Admin Web 仍共用同一 Token。
- 未配置 Token 的部署不会失去商家/数据源管理能力，但不能从 Admin Web 新建频道绑定或重新启用频道；操作员仍可在 Bot 中执行。
- 新增系统变量 `TGMO_ADMIN_MAX_SESSIONS` 和 `TGMO_ADMIN_LOGIN_RATE_LIMIT`，需要补充安装/运维文档和测试。
- 频道停用会在同一事务中取消待发送频道投递，行为与现有目标停用/解绑的取消语义一致；管理员应在页面重新启用前确认 Bot 权限。
- 登录限流是单进程全局窗口，不用于区分真实攻击者；多实例部署前仍应先解决 Admin Web 会话/限流共享问题，当前默认部署仍为单实例。

## 未采用

- **让 Admin Web 通过 Bot 的本地进程/HTTP 接口请求验证**：需要新增进程间协议、重试和权限边界，当前单机部署不引入新的控制通道。
- **在管理员密码或共享 Basic Auth 下实现频道操作**：与现有数字 Telegram 管理员 ID、会话和审计模型不一致。
- **停用频道时产生 Telegram 失败告警**：停用是管理员明确操作，不是平台故障；保留审计即可。

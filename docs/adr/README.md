# 架构决策记录

架构决策记录（ADR）保存已经接受、会影响后续实现的选择。改变已接受决策时新增一条 ADR，而不是改写历史记录。

| 编号 | 决策 | 状态 |
|---|---|---|
| [0001](0001-rust-backend.md) | 后端使用 Rust | 已接受 |
| [0002](0002-bot-and-channel-delivery.md) | Bot 私信 + 频道发布 | 已接受 |
| [0003](0003-postgres-only-infrastructure.md) | PostgreSQL 同时承担任务队列与 Outbox | 已接受 |
| [0004](0004-monitoring-access-policy.md) | 适配器边界与不绕过访问控制 | 已接受 |
| [0005](0005-bot-first-ui.md) | Bot 命令优先，Mini App 后置 | 已接受（界面范围由 0006 扩展） |
| [0006](0006-miniapp-web.md) | Mini App 用户端使用独立 web 进程与每请求 initData 校验 | 已接受 |
| [0007](0007-binary-systemd-deployment.md) | 采用单二进制 + systemd 部署，暂不提供容器部署 | 已接受 |
| [0008](0008-github-release-install.md) | 用 GitHub Release 发布 Linux 二进制并提供 systemd 一键安装脚本 | 已接受 |
| [0009](0009-telegram-web-iframe.md) | 允许 Telegram Web 通过 iframe 嵌入 Mini App | 已接受 |
| [0010](0010-admin-web.md) | 独立 Admin Web 进程，使用 Bot 一次性登录链接与服务器会话 | 已接受 |
| [0011](0011-admin-web-channel-operations.md) | Admin Web 频道操作可选复用 Bot Token 验证，并加固管理员会话 | 已接受 |

待决定事项见 [open-questions.md](../open-questions.md)，不属于已接受决策。

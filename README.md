# TGMO

> 工作名，最终项目名称待定。

TGMO 是一个开源的 **IDC 库存监控与 Telegram 通知引擎**：持续检查商家公开的商品页或接口，识别“缺货 → 有货”的变化，并通过 Telegram Bot 私信和频道触达订阅者。

> **当前状态：M1 纵向切片已实现。** 目前只有 Bot 私信通知；Telegram 频道发布、Mini App 与 M2 加固尚未实现。产品边界、架构和不可违反的约束见下方文档。

## 要做的事

- 运营管理员添加、启用、停用商家及其监控数据源。
- 用户通过 Bot 订阅商家、品类或具体商品。
- 系统发现明确的补货变化后，向 Bot 私信或 Telegram 频道发送通知。
- 在几千名订阅者的规模下稳定运行，热门通知优先通过频道一对多发布。
- 默认自托管只需要一个应用镜像和 PostgreSQL。

## 明确不做

- 不自动购买、加购物车、下单或绕过库存限制。
- 不绕过 Cloudflare、验证码或其他访问控制。
- 不为每个用户单独抓取商家页面。
- 不承诺“页面有货就一定能买到”，也不保证所有人都在数秒内收到私信。
- 第一版不做 Telegram Mini App、付费广播或多租户 SaaS。

## 文档

| 文档 | 内容 |
|---|---|
| [M1 实现与运行说明](docs/operations-m1.md) | 本地/Docker Compose 运行、命令、环境变量、测试和已知限制 |
| [产品需求与范围](docs/requirements.md) | 角色、功能需求、非功能需求和 MVP 验收条件 |
| [系统架构](docs/architecture.md) | 组件、运行形态、数据流和系统不变量 |
| [数据模型](docs/data-model.md) | 核心实体、库存状态机和一致性约束 |
| [Telegram 投递规范](docs/telegram-delivery.md) | Bot、频道、订阅语义、限速和消息规则 |
| [路线图](docs/roadmap.md) | 从文档基线到 MVP 的阶段和退出条件 |
| [待确认问题](docs/open-questions.md) | 许可证、项目名等尚未决定的事项 |
| [架构决策记录](docs/adr/README.md) | 已接受的架构决策及权衡 |
| [AGENTS.md](AGENTS.md) | 人类贡献者与 AI 编码助手都必须遵守的规则 |

## 已确定的技术方向

- 后端：Rust，Tokio；Bot 使用 teloxide，Web/API 使用 axum，数据库访问使用 sqlx。
- 存储：PostgreSQL 是唯一的事实来源，同时承担任务队列和事件 Outbox。
- 抓取：优先 HTTP 与 HTML 解析；确有必要的动态页面才使用浏览器自动化。
- Telegram：Bot 私信承担精确订阅，频道承担一对多发布；不使用多个 Bot Token 规避限速。
- MVP 不引入 Redis；默认只运行一个 Bot 轮询实例和一个通知发送实例。

## M1 当前能力

- `tgmo migrate`、`tgmo bot`、`tgmo worker` 三个子命令。
- 共享监控、WHMCS 样例适配器、库存状态机、Bot 私信订阅和持久化投递队列。
- PostgreSQL 迁移、Docker Compose 骨架和自动化测试。
- 运行方法、环境变量和未完成项见 [M1 实现与运行说明](docs/operations-m1.md)。

## 许可证

尚未确定。开源许可证、是否限制商业使用由维护者决定；在决定前不应把本项目描述为已经采用某一许可证，也不宜开始接受外部代码贡献。参见[待确认问题](docs/open-questions.md)。

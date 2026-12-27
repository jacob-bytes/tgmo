# TGMO

> 工作名，最终项目名称待定。

TGMO 是一个开源的 **IDC 库存监控与 Telegram 通知引擎**：持续检查商家公开的商品页或接口，识别“缺货 → 有货”的变化，并通过 Telegram Bot 私信和频道触达订阅者；可选 Mini App 用户端用于浏览当前确认库存和管理订阅。

> **当前状态：M3 首个切片已实现并通过自动化测试。** 在 M2 的 Bot 私信、Telegram 频道发布、管理员告警、发送前复核和 5,000 条队列验证之上，新增可选的 Telegram Mini App 用户端：`initData` 校验、商家/品类/商品与当前确认库存浏览、订阅管理。仓库提供由 tag 触发的 GitHub Release 构建，产出 Linux `x86_64`/`aarch64` 二进制、systemd 单元、校验和与 `install.sh`；这些发布目前用于实机部署验证，尚不是公开发布的 MVP：真实 Telegram Bot Token/客户端的端到端联调和许可证选择仍未完成。产品边界、架构和不可违反的约束见下方文档。

## 安装

需要 Linux + systemd、可连接的 PostgreSQL 16、Telegram Bot Token 和至少一个管理员数字 Telegram 用户 ID。发布包不会安装 PostgreSQL。

```bash
curl -fsSL https://github.com/jacob-bytes/tgmo/releases/latest/download/install.sh -o /tmp/tgmo-install.sh
sudo bash /tmp/tgmo-install.sh
```

建议先检查脚本再执行。首次安装且 `/etc/tgmo/tgmo.env` 不存在时，脚本会询问 Token、管理员 ID 和 `DATABASE_URL`，然后安装 systemd 服务、执行数据库迁移并启动 Bot 与 Worker。可选参数：`--with-web`、`--with-prune`、`--version <tag>`。离线包、手动构建、升级与排错见 [M1 运行说明](docs/operations-m1.md#41-一键安装推荐)。

## 要做的事

- 运营管理员添加、启用、停用商家及其监控数据源。
- 用户通过 Bot 或 Mini App 订阅商家、品类或具体商品；在 Mini App 中浏览当前确认库存。
- 系统发现明确的补货变化后，向 Bot 私信或 Telegram 频道发送通知。
- 可选的 Telegram Mini App 用户端复用同一订阅与投递语义，不承担独立推送通道。
- 在几千名订阅者的规模下稳定运行，热门通知优先通过频道一对多发布。
- 默认自托管只需要一个 `tgmo` 二进制和 PostgreSQL，由 systemd 管理。

## 明确不做

- 不自动购买、加购物车、下单或绕过库存限制。
- 不绕过 Cloudflare、验证码或其他访问控制。
- 不为每个用户单独抓取商家页面。
- 不承诺“页面有货就一定能买到”，也不保证所有人都在数秒内收到私信。
- 不做运营 Web 管理后台、高级筛选、付费广播或多租户 SaaS。

## 文档

| 文档 | 内容 |
|---|---|
| [M3 Mini App 实现与运行说明](docs/operations-m3.md) | 当前版本的 Mini App、HTTPS 反向代理、BotFather 配置、API 与测试 |
| [M2 实现与运行说明](docs/operations-m2.md) | 频道设置、管理员告警、升级、测试和已知限制 |
| [M1 实现与运行说明](docs/operations-m1.md) | 一键安装、二进制构建、systemd 安装、M1 命令、环境变量和故障排查 |
| [发布流程](docs/release-process.md) | 版本 tag、GitHub Actions 构建、Release 资产与发布后验证 |
| [产品需求与范围](docs/requirements.md) | 角色、功能需求、非功能需求和 MVP 验收条件 |
| [系统架构](docs/architecture.md) | 组件、运行形态、数据流和系统不变量 |
| [数据模型](docs/data-model.md) | 核心实体、库存状态机和一致性约束 |
| [Telegram 投递规范](docs/telegram-delivery.md) | Bot、频道、订阅语义、限速和消息规则 |
| [路线图](docs/roadmap.md) | 从文档基线到 MVP 的阶段和退出条件 |
| [待确认问题](docs/open-questions.md) | 许可证、项目名等尚未决定的事项 |
| [架构决策记录](docs/adr/README.md) | 已接受的架构决策及权衡 |
| [AGENTS.md](AGENTS.md) | 人类贡献者与 AI 编码助手都必须遵守的规则 |

## 已确定的技术方向

- 后端：Rust，Tokio；Bot 使用 teloxide，Web/API 使用 axum，数据库访问使用 sqlx。Mini App 前端是编译进二进制的原生 HTML/CSS/JS，没有 Node 构建步骤。
- 存储：PostgreSQL 是唯一的事实来源，同时承担任务队列和事件 Outbox。
- 抓取：优先 HTTP 与 HTML 解析；确有必要的动态页面才使用浏览器自动化。
- Telegram：Bot 私信承担精确订阅，频道承担一对多发布；不使用多个 Bot Token 规避限速。
- 部署：单个 `tgmo` 二进制 + systemd 单元；当前不提供容器或 Compose 部署。
- 发布：推送 `v*` tag 触发 GitHub Actions，构建 Linux `x86_64`/`aarch64` 二进制、systemd 单元和 `SHA256SUMS`；`install.sh` 负责校验下载、安装和升级。
- MVP 不引入 Redis；默认只运行一个 Bot 轮询实例和一个通知发送实例。

## 当前能力（M1 + M2 + M3 Mini App 用户端）

- `tgmo migrate`、`tgmo bot`、`tgmo worker`、`tgmo prune`、`tgmo web` 五个子命令。
- 共享监控、WHMCS 样例适配器、库存状态机、Bot 私信订阅和持久化投递队列。
- 管理员绑定频道并通过 Telegram 验证发帖权限；频道按事件去重发布，失权时自动暂停并告警。
- 数据源持续失败/访问受限、解析降级、频道失权和投递死信进入管理员告警队列。
- 解绑、退订、暂停、删除资料后的发送前复核；较新补货取代旧待发送补货；过期待发送通知取消。
- PostgreSQL 迁移、systemd 单元、CI 和自动化测试（含 5,000 条私信队列验证）。
- GitHub Release 工作流（tag 触发）提供 Linux `x86_64`/`aarch64` 发布包、systemd 单元、校验和与 `install.sh`；CI 会检查安装脚本语法和 `--help` 入口。
- [deploy/systemd/](deploy/systemd/) 提供 migrate、bot、worker、可选 web 与 prune 定时器；当前不提供容器部署。
- 可配置保留期的 `tgmo prune` 清理终态历史；`/delete_me` 立即删除个人资料和订阅。
- 可选 `tgmo web` 提供内置 Telegram Mini App 用户端：每个 API 请求校验 Telegram `initData` 的签名与时效；只查询 PostgreSQL 中的目录和订阅，不抓取商家、不发送 Telegram 消息；未注册用户会看到先发送 `/start` 的提示。
- 自动化测试覆盖 `initData`、目录与订阅 API、未注册门禁、CSP 和原有 M1/M2 行为（共 62 项通过，另有 1 项 ignored 实时站点 smoke test）。
- Mini App 部署、HTTPS 反向代理、BotFather 配置、API 和已知限制见 [M3 实现与运行说明](docs/operations-m3.md)；频道设置、升级、测试和未完成项见 [M2 实现与运行说明](docs/operations-m2.md)。

## 许可证

尚未确定。开源许可证、是否限制商业使用由维护者决定；在决定前不应把本项目描述为已经采用某一许可证，也不宜开始接受外部代码贡献。参见[待确认问题](docs/open-questions.md)。

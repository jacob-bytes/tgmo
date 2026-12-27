# TGMO

> 工作名，最终项目名称待定。

TGMO 是一个自托管的 **IDC 库存监控与 Telegram 通知引擎**：持续检查商家公开的商品页，识别明确确认的“缺货 → 有货”变化，通过 Telegram Bot 私信或频道通知订阅者；可选 Mini App 用户端用于浏览当前确认库存和管理订阅。

> **当前状态：0.1.1 早期版本。** 自动化测试覆盖监控、库存状态机、投递队列、限速与重试、管理员告警、Mini App `initData` 校验和订阅 API（89 项通过，另有 1 项默认忽略的实时站点 smoke test）。真实 Telegram 客户端、真实 Bot Token、Telegram Web iframe 嵌入和真实 Linux/systemd 安装仍需人工验证；许可证尚未确定。

## Mini App 截图

| 商家目录 | 当前库存 | 我的订阅 | 深色主题 |
|---|---|---|---|
| ![商家目录](docs/screenshots/mini-app-merchants.png) | ![当前库存](docs/screenshots/mini-app-stock.png) | ![我的订阅](docs/screenshots/mini-app-subscriptions.png) | ![深色主题](docs/screenshots/mini-app-dark.png) |

截图来自本仓库 Mini App 的本地实际运行，使用合成测试数据（用户名 “Lin”，商家 **Kumo Cloud / Northstar Host / Harbor VPS**）和 Telegram WebApp 测试桩；不是对真实 Telegram 客户端、真实商家或真实在售库存的验证。

## 能做什么

- **共享监控**：按商家数据源轮询公开页面，不按订阅人数重复抓取；当前提供 WHMCS 商品列表解析器。
- **明确库存转换**：首次发现只建立基线；`unknown` 和抓取失败不会当作缺货；只有确认的“缺货 → 有货”才生成补货事件，并遵守确认次数和冷却时间。
- **双通道通知**：私信提供精确订阅，频道提供一对多发布；同一事件对同一目的地只生成一条投递。
- **可靠投递**：事件与待投递记录在同一事务中写入；使用持久化队列、全局与单 Chat 限速、429 等待与抖动、有限重试和死信聚合告警。暂停、退订、删除资料或解绑频道会立即取消不再需要的待发送投递，发送前还会再次复核。
- **管理员工具**：通过 Bot 管理商家、数据源、频道绑定和队列；频道绑定前通过 Telegram 验证 Bot 是否具备发帖权限，失权时自动暂停并告警。
- **Mini App**：每个 API 请求校验 Telegram `initData` 的签名和时效；支持商家 → 品类 → 商品浏览、当前确认库存展示和订阅管理；允许从 Telegram Web 的 iframe 打开。
- **部署与发布**：单个 `tgmo` 二进制，支持 `migrate`、`bot`、`worker`、`prune`、`web` 子命令；GitHub Release 提供 Linux `x86_64`/`aarch64` 包、systemd 单元和 `install.sh`。

## 安装

需要 Linux + systemd、可连接的 PostgreSQL 16、Telegram Bot Token。管理员数字 Telegram 用户 ID 列表可以留空，但留空时无法使用 Bot 的 `/admin` 命令和频道管理。发布包不会安装 PostgreSQL。

```bash
curl -fsSL https://github.com/jacob-bytes/tgmo/releases/latest/download/install.sh -o /tmp/tgmo-install.sh
# 建议先检查脚本内容
sudo bash /tmp/tgmo-install.sh
```

首次运行且 `/etc/tgmo/tgmo.env` 不存在时，脚本会询问 Bot Token、管理员 ID 和 `DATABASE_URL`，写入 `0600` 的 env 文件，然后创建服务用户、安装 systemd 单元、执行迁移并启动 Bot 与 Worker。已有 env 文件不会被覆盖，但会收紧为 `root:root` + `0600`。

可选参数：

```bash
sudo bash /tmp/tgmo-install.sh --with-web --with-prune
sudo bash /tmp/tgmo-install.sh --version v0.1.1
```

- `--with-web`：启用 Mini App Web 服务；还需要 HTTPS 反向代理和 BotFather 配置。
- `--with-prune`：启用每日保留期清理定时器。
- `--version <tag>`：安装指定 release，默认使用最新普通 release。

离线包、手工安装、升级与排错见 [M1 运行说明](docs/operations-m1.md#4-用二进制和-systemd-部署)。

## 开发与测试

需要 Rust 1.85+、PostgreSQL 16 和 `DATABASE_URL`。测试使用独立的 PostgreSQL 测试数据库，不访问真实 Telegram 或第三方商家站点（实时 WHMCS smoke test 默认忽略）。

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
bash -n install.sh
```

## 文档

| 文档 | 内容 |
|---|---|
| [M1 运行说明](docs/operations-m1.md) | 一键安装、二进制构建、systemd、Bot 命令、环境变量和排错 |
| [M2 实现与运行说明](docs/operations-m2.md) | 频道、管理员告警、升级、测试和已知限制 |
| [M3 Mini App 实现与运行说明](docs/operations-m3.md) | Mini App、HTTPS 反向代理、BotFather、API 和安全边界 |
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
- 默认只支持一个 Bot 轮询实例和一个 Worker；没有引入 Redis 或多实例分布式协调。
- 真实 Telegram 客户端、Telegram Web、真实频道验证、真实 Linux/systemd 主机安装和 HTTPS 反向代理尚未完成自动化端到端验证。
- 当前只有一个 WHMCS 商品列表适配器，且不解析 JavaScript 动态渲染的商品库存。

## 许可证

尚未确定。当前不应把本项目描述为已经采用某一 OSI 开源许可证，也不宜开始接受外部代码贡献；许可证和商业使用限制由维护者决定。参见[待确认问题](docs/open-questions.md)。

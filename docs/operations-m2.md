# M2 实现与运行说明

> 状态：M2 功能已实现，2026-12-27 通过自动化测试。M2 仍没有使用真实 Telegram Bot Token 做人工端到端联调；公开 MVP 发布还受真实联调和许可证选择约束。
>
> M1 的二进制 + systemd 基础安装、环境变量和故障排查见 [operations-m1.md](operations-m1.md)。本文覆盖 M2 新增能力、升级步骤和已知限制。
>
> 当前 M3 已增加可选的 Mini App 用户端，部署与 HTTPS 说明见 [operations-m3.md](operations-m3.md)。

## 1. M2 新增能力

- 新增 `channels`、`channel_subscriptions`、`admin_alerts` 表，并将投递目的地扩展为 `user_dm` 与 `channel`。
- 管理员可先手动创建 Telegram 频道并把 Bot 设为具有发帖权限的管理员，然后在 Bot 中绑定频道与订阅目标。
- 绑定频道时通过 Telegram 验证：目标必须是频道，Bot 必须可发帖；验证失败不会写入频道或绑定。
- 一个频道可以绑定商家、品类或商品中的多个目标；同一补货事件对同一频道最多生成一条投递。
- 频道消息与私信共用持久队列、全局/单聊限速、429 重试、发送前复核和至少一次语义。
- 管理员解绑后，不再被任何启用频道绑定覆盖的待发送投递在同一事务中立即取消，重新绑定不能复活旧事件；频道失权后立即暂停频道、取消其待发送投递并通知管理员。
- 管理员告警进入独立的持久队列 `admin_alerts`，由同一个 Notifier 限速发送，告警发送失败不会递归产生更多告警。
- 数据源连续失败达到阈值、进入访问受限状态、解析不完整，以及补货投递进入死信时，都会通知管理员。
- Bot 对每个用户的命令和按钮回调分别做内存级节流；所有交互回复还共用进程级全局/单 Chat 限速器和最多 4 个并发发送。它们不进入 `deliveries` 持久队列，具体限制见 [Telegram 投递规范](telegram-delivery.md#52-发送器)。
- 增加 5,000 条逻辑私信投递的自动化验证，包含排队、实际发送间隔、退订取消、429 重试和最终状态统计。
- 增加按保留期执行的 `tgmo prune`，用于清理终态投递、终态管理员告警和旧管理员审计。

## 2. 升级已有 M1 数据库

新增迁移是追加式的：

```text
20261227000002_channels_and_alerts.sql
```

它新增频道、频道订阅和管理员告警表，并扩展投递表的目的地类型约束。M1 的商家、数据源、商品、用户、私信订阅、事件和已有投递记录保留。

升级应用时先构建或复制新二进制，再按以下顺序操作（systemd 安装与路径见 [operations-m1.md](operations-m1.md#4-用二进制和-systemd-部署)）：

```bash
# 1. 备份数据库；连接参数按实际部署调整
pg_dump -h 127.0.0.1 -U tgmo --format=custom --file=tgmo-backup.dump tgmo

# 2. 停止写入进程；未启用 Mini App 时可跳过 web
sudo systemctl stop tgmo-web.service
sudo systemctl stop tgmo-bot.service tgmo-worker.service

# 3. 安装新二进制
sudo install -m 0755 target/release/tgmo /usr/local/bin/tgmo

# 4. 重新执行迁移（oneshot 服务处于 active 时必须 restart）
sudo systemctl restart tgmo-migrate.service

# 5. 确认迁移成功后启动服务
sudo systemctl start tgmo-bot.service tgmo-worker.service
sudo systemctl start tgmo-web.service  # 可选，仅启用 Mini App 时
```

如果迁移失败，不要继续启动服务；先修复数据库连接或权限，再重新执行 `sudo systemctl restart tgmo-migrate.service`。

也可以重新运行新版 Release 的 `install.sh --upgrade` 升级：它要求目标版本严格高于当前版本，在校验发布包后自动备份数据库、旧二进制、systemd 单元和 env，再停止已有 TGMO 服务、替换二进制、重启迁移服务，并在成功后恢复 Bot/Worker 以及之前已启用的 Web/prune 状态；已有 `/etc/tgmo/tgmo.env` 不会被覆盖，迁移失败会自动恢复备份。维护者发布步骤见 [release-process.md](release-process.md)，升级前检查、版本规则、跨版本升级和回滚限制见 [升级指南](upgrading.md)。

本地 Cargo 运行时使用：

```bash
cargo run -p tgmo -- migrate
```

不要把含真实 Token、频道 ID 或数据库内容的备份提交到仓库。恢复时应先停止 `bot`、`worker`（以及可选的 `web`），确认空白/目标数据库后再导入备份并再次运行迁移。

## 3. 设置频道

1. 在 Telegram 中手动创建频道。
2. 将 Bot 加入频道并设为管理员，授予发帖/编辑消息所需权限（至少需要发帖权限）。
3. 以可信方式取得频道的数字 Chat ID，通常以 `-100` 开头。
4. 管理员账号先私聊 Bot 并发送 `/start`。
5. 绑定一个目标：

```text
/admin bind_channel -1001234567890 merchant 1
/admin bind_channel -1001234567890 category 1
/admin bind_channel -1001234567890 offer 12
```

绑定成功后，Bot 会返回绑定 ID。查看和解除：

```text
/admin channels
/admin unbind <绑定ID>
```

管理员命令只接受数字频道 ID，不接受 `@channel` 用户名或普通群组。绑定操作会检查 Bot 是否具备发帖权限；失败的绑定不会留下半成品记录。

一个频道绑定多个目标时，关注者会在同一频道看到这些目标的补货通知。用户加入或退出频道完全由 Telegram 管理，Bot 不读取成员名单。频道消息是公共内容，不包含任何订阅者的私密信息。

### 频道失权与恢复

如果 Bot 被移出频道管理员、被踢出频道或失去发帖权限：

1. Worker 收到 Telegram 的不可发布错误。
2. 当前频道投递进入 dead，频道被标记为 `enabled=false`、`permission_ok=false`。
3. 该频道其他尚未发送的投递被取消；已取消的历史补货不会在恢复后补发。
4. 管理员告警进入队列，通过 Bot 私信发送给 `TGMO_ADMIN_IDS`。
5. 管理员修复 Bot 的频道权限后发送：

```text
/admin enable_channel -1001234567890
```

该命令会再次通过 Telegram 验证频道类型和发帖权限。验证失败时频道保持暂停；验证成功后频道恢复，既有绑定保留。恢复后的新补货事件才会重新生成频道投递。

## 3.1 数据保留与定期清理

M2 增加 `tgmo prune`，按 `TGMO_RETENTION_DAYS`（默认 90 天，允许 1–36500）清理：

- 已发送、已取消、已死信的旧投递（pending/sending 永不清理）；
- 已发送、已取消、已死信的旧管理员告警（pending/sending 永不清理）；
- 超过保留期的管理员审计行。

不会删除用户、订阅、频道、频道绑定、商品、库存状态、补货事件或当前未完成的任务。`/delete_me` 仍会立即删除该用户的资料、私信订阅、投递及相关管理员告警，不等待保留期。

仓库提供 `deploy/systemd/tgmo-prune.service` 和 `tgmo-prune.timer`。启用后默认每天运行一次并带随机延迟：

```bash
sudo systemctl enable --now tgmo-prune.timer
sudo systemctl start tgmo-prune.service   # 立即执行一次
sudo journalctl -u tgmo-prune.service -n 20 --no-pager
```

也可以只手动执行一次（systemd 部署），或本地使用 Cargo：

```bash
sudo systemctl start tgmo-prune.service
cargo run -p tgmo -- prune
```

日志会记录清理截止时间和各表删除行数。保留期设置只在下一次执行 `tgmo prune` 时生效；启用 `tgmo-prune.timer` 时由该 timer 每天触发，不是 `worker` 进程内的后台任务。

## 4. 管理员告警

管理员需要通过 `TGMO_ADMIN_IDS` 配置，并且必须先私聊 Bot 发送 `/start`。只有已注册且可达的管理员私聊才会收到告警入队；未 `/start`、已执行 `/delete_me` 或已不可达的管理员不会被入队。每次告警发送前还会重新确认接收 Chat 仍属于配置中的管理员且可达；否则该告警标记为 canceled。若发送时 Telegram 报告管理员屏蔽了 Bot，当前告警标记为 dead，该 Chat 被标为不可达，其余待发送告警取消，但不会递归产生新告警；管理员重新 `/start` 后恢复。

告警类型：

| 类型 | 触发 | 抑制方式 |
|---|---|---|
| `source_failure` | 连续失败达到 `TGMO_SOURCE_FAILURE_ALERT_THRESHOLD`；首次进入访问受限（blocked）状态时立即提醒 | 同一失败连击只提醒一次；恢复成功后重新计数 |
| `source_degraded` | 一次成功抓取出现缺库存字段、部分解析异常等降级 | 从非 degraded 进入 degraded 时提醒；持续 degraded 不重复，恢复后再次发生才重新提醒 |
| `channel_unavailable` | Worker 发现 Bot 无法向频道发帖 | 频道由可发状态进入暂停时提醒；恢复后再次失权才再次提醒 |
| `delivery_dead` | 订阅者/频道投递在普通错误、429 或封禁后进入 dead | 同一目的地类型和错误类型按 5 分钟聚合；管理员主动屏蔽 Bot 也会触发死信统计 |

`TGMO_SOURCE_FAILURE_ALERT_THRESHOLD=0` 会关闭数据源失败和访问受限告警；`source_degraded`、频道失权和投递死信告警仍会按各自条件产生。告警队列只向配置的管理员发送；发送失败不会回告警，需通过 `/admin queue` 查看 `admin_alerts_dead`。

告警与普通通知共用同一个单实例发送器和限速器，不会因为告警而新开无限并发任务。它们的处理顺序优先于普通补货通知。

## 5. 新增或变化的配置

M1 的配置仍适用；新增变量：

| 变量 | 默认值 | 说明 |
|---|---|---|
| `TGMO_SOURCE_FAILURE_ALERT_THRESHOLD` | 3 | 连续失败多少次后提醒管理员；0 关闭数据源失败/blocked 告警（解析降级告警另算） |
| `TGMO_RETENTION_DAYS` | 90 | `tgmo prune` 清理终态投递、终态管理员告警和管理员审计的保留天数；范围 1–36500 |

M1 中已有的以下语义在 M2 保持不变：

- `TGMO_NOTIFIER_MAX_AGE_SECONDS` 控制未发送补货的过期取消；
- 同一商品较新的补货会取代同一目的地尚未发送的旧补货；
- 只有 `TELEGRAM_BOT_TOKEN` 的一个 Bot 轮询实例；
- 默认只有一个 Worker/Notifier，全局限速在进程内完成。

管理员命令节流目前固定为：私聊命令 500 ms/用户，按钮回调 250 ms/用户。它只防短时间连点，不是持久化的用户级配额。

## 6. 管理命令速查

管理员先 `/start` 后可使用：

```text
/admin add_whmcs <slug> <url> <显示名称...>
/admin source_add <slug> <url> [标签...]
/admin source_enable <数据源ID>
/admin source_disable <数据源ID>
/admin source_interval <数据源ID> <秒数>
/admin source_url <数据源ID> <URL>
/admin source_remove <数据源ID> confirm
/admin enable <slug>
/admin disable <slug>
/admin merchant_remove <slug> confirm
/admin merchants [页码]
/admin sources [页码]
/admin status
/admin test_source <url>
/admin web
/admin channels [页码]
/admin bind_channel <频道数字ID> <merchant|category|offer> <目标ID>
/admin unbind <绑定ID>
/admin enable_channel <频道数字ID>
/admin queue
```

`/admin queue` 现在同时显示普通投递和 `admin_alerts` 的待发送、发送中、死信数量。`/admin status` 汇总商家、数据源健康、队列和频道绑定；`/admin test_source <url>` 只试运行 WHMCS 解析，不写入数据库。`/admin merchants`、`/admin sources` 和 `/admin channels` 每页分别显示 30、20、20 条，可附加页码；超出末页会显示实际末页，并在有下一页时给出可直接发送的分页命令。`/admin web` 在配置了 `TGMO_ADMIN_WEB_URL` 时生成一次性登录链接；Admin Web 的频道绑定/启用复用相同的 Telegram 验证，停用频道会取消该频道待发送投递。部署与权限说明见 [operations-admin.md](operations-admin.md)。

## 7. 测试与验证

自动化测试需要 PostgreSQL（`sqlx::test`）：

```bash
export DATABASE_URL=postgres://tgmo:change-me-please@127.0.0.1:5432/tgmo
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets
```

M2 当时 57 项测试通过，另有 1 项 ignored live smoke test。M3、Admin Web 和后续开发后当前共 112 项通过，见 [M3 实现与运行说明](operations-m3.md#9-测试与验证)。与 M2 直接相关的覆盖：

- 频道验证、管理员鉴权、重复绑定、解绑；
- 同频道多层级绑定但每事件只发一次；
- 解绑时立即取消待发送投递、重新绑定不复活旧事件，以及发送前再次复核；
- 频道失权后暂停、取消其他待发送投递、管理员告警入队和恢复；
- 管理员告警的 429 重试与 HTML 转义；
- 数据源失败阈值告警、blocked 告警、解析降级告警不重复；
- 5,000 条逻辑私信在 1 ms 全局间隔下的排队、限速、取消和 429 重试；
- 保留期清理只删除旧的终态投递/告警和旧审计，不删除 pending、事件或当前数据；
- M1 已有的状态机、权威来源、SSRF、robots、私信去重、重试、封禁和 `/delete_me` 测试继续通过。

真实站点 smoke test（可选）：

```bash
cargo test -p tgmo-core live_sample_store_page_still_parses -- --ignored
```

真实 Telegram 频道验证和真实消息发送需要自己的 Token、真实频道和管理员账号，当前未纳入自动化测试。

## 8. 运行与故障排查

- **服务状态与日志：** 使用 `sudo systemctl status tgmo-bot tgmo-worker tgmo-web` 和 `sudo journalctl -u tgmo-worker -f` 查看；安装和升级步骤见 [operations-m1.md](operations-m1.md#4-用二进制和-systemd-部署)。
- **频道绑定失败：** 确认 ID 是负数数字 Chat ID、Bot 是频道管理员且有发帖权限。
- **频道显示“已暂停”：** 修复 Telegram 权限后执行 `/admin enable_channel <频道ID>`；取消的旧补货不会补发。
- **收不到管理员告警：** 确认 `TGMO_ADMIN_IDS` 是正确的数字用户 ID，管理员已 `/start`、未被屏蔽且没有执行 `/delete_me`，`worker` 正在运行；查看 `/admin queue` 和 Worker 日志。
- **某个数据源告警后仍不恢复：** `/admin sources` 查看健康、连续失败和最近错误；blocked 状态需要先解决商家页面的访问/适配问题。
- **私信队列积压：** 优先改用频道订阅；不要增加第二个 Bot Token 或直接复制 Notifier 实例，除非先完成共享限速设计。
- **备份恢复：** 先停止 `bot`、`worker`，恢复 PostgreSQL，确认迁移版本，再启动单 Bot/单 Worker。

## 9. 已知限制

- 真实 Telegram 端到端未自动验证；尤其是频道权限验证和频道错误类型映射，需要在使用真实 Token 时手工确认。
- 许可证尚未决定，因此仍不能公开宣称项目已采用某一许可证或开始接受外部代码贡献。
- 管理员入口包括 Bot 管理员命令和后续加入的独立 Admin Web；Mini App 用户端在 M3 加入，但不能执行管理员操作，见 [operations-m3.md](operations-m3.md) 和 [operations-admin.md](operations-admin.md)。
- 管理员已可管理多个数据源、启停数据源、修改间隔/URL 和带确认删除；配置每管理员告警偏好、自定义适配器参数等仍需后续版本或受审计的管理脚本。
- 只支持普通 HTTP/HTML 适配器；Cloudflare 挑战页不会尝试绕过。
- 不支持多租户、付费广播或多 Bot Token；扩展发送实例前必须先设计分布式全局限速和更新领取互斥。
- Bot 的交互回复没有持久化重试队列：发送遇到网络故障或 429 时，当前回复可能丢失；429 会用于暂停该进程后续发送，但不会补发已失败的回复。补货通知和管理员告警仍走持久队列。

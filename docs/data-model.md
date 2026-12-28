# 数据模型

> 状态：基线，M1 + M2 已落地。本文是逻辑模型与必须保持的数据约束，不规定最终 SQL 列名、枚举实现或 ID 生成方式。

> 落地说明（M2，2026-12-27）：用户私信订阅存于 `subscriptions`（`user_id` 加三类目标外键）；频道订阅存于 `channel_subscriptions`（`channel_chat_id` 加三类目标外键）；两者共同实现第 2.7 节的逻辑订阅模型。`deliveries.destination_kind` 为 `user_dm` 或 `channel`。管理员告警存于 `admin_alerts`，与订阅者投递分开但共用发送限速器；详见第 2.10 节。

> 落地说明（M3，2026-12-27）：Mini App 用户端不新增表或迁移。它读取现有商家、数据源、商品和库存状态，读写现有 `subscriptions`，不建立独立的 Mini App 身份、会话或订阅副本；用户注册仍由 Bot `/start` 完成。
>
> 落地说明（后续开发）：新增 `offer_history` 迁移，为 Mini App 商品时间线记录权威数据源的已确认库存状态和 `price_text` 变化；它不改变事件、订阅和投递语义。
>
> 落地说明（2026-12-28）：新增 Admin Web 的一次性登录 token 和管理员会话表 `admin_login_tokens`、`admin_sessions`；token 只保存哈希，管理员身份仍来自配置中的数字 Telegram ID。详见第 2.11 节。

## 1. 建模原则

- PostgreSQL 是状态、订阅、事件和投递的唯一事实来源。
- 库存状态属于商品（offer），不属于某个页面。数据源用于发现商品和读取库存，但只有每个商品的权威数据源能改变它的库存状态。
- 所有时间以 UTC 保存；对外显示时明确标注时区。Telegram ID（尤其是频道 Chat ID）使用有符号 64 位整数，不使用 32 位整数。
- 外部标识、库存状态、订阅目标等使用结构化字段或有约束的类型，不能只靠无法校验的文本约定。
- 事件是已经发生的业务事实，生成后不随订阅变化而改写。投递是面向目的地的发送意图，可以取消、重试或失败。

## 2. 核心实体

### 2.1 商家 `merchants`

| 字段 | 含义与约束 |
|---|---|
| id | 内部标识 |
| slug | 稳定、唯一的短标识，用于导航和配置 |
| name | 显示名称，来自管理员配置 |
| adapter_key | 适配器标识，必须存在于已注册适配器集合中 |
| enabled | 停用后不调度其数据源，不产生新的用户通知 |
| created_at / updated_at | UTC 时间 |

商家的适配器配置可以包含公开的页面结构参数；密钥类配置只保存对部署环境变量的引用，不能直接保存 Token 或 Cookie。

删除商家在 MVP 中是停用并从公开列表移除，历史事件保留。订阅记录不级联删除；目标不可用时应显示为停用而不是伪造“继续监控”。

### 2.2 数据源 `sources`

| 字段 | 含义与约束 |
|---|---|
| id | 内部标识 |
| merchant_id | 所属商家 |
| kind | 品类/列表页、商品详情页或其他受支持类型 |
| url | 受适配器支持的公开 HTTP(S) 地址 |
| label | 管理显示名称 |
| enabled | 停用后不调度 |
| interval_seconds / jitter_seconds | 正常检查间隔和随机抖动配置 |
| next_check_at | 下次可调度时间 |
| health | 数据源运行健康，而不是库存状态 |
| last_attempt_at / last_success_at | 最近一次尝试和成功时间 |
| consecutive_failures | 连续失败次数 |
| last_error_kind | 超时、HTTP 错误、访问受限、解析失败等分类；不保存敏感响应 |
| last_check_summary | 可选：最近一次的观测数量等诊断摘要 |

数据源生命周期与商品库存状态分离。抓取失败只写入这些诊断字段，不改变商品库存状态。

`health` 的建议取值为 `unknown`、`healthy`、`degraded`、`blocked`。`blocked` 表示站点明确拒绝/要求额外验证等访问受限情况，仍不得尝试绕过。具体值可以在实现时调整，但必须能区分“正常运行”“暂时异常”和“访问受限”。

可以保留有限期限的数据源运行历史用于诊断，但它不是正确性所必需；若保留，必须设置保留期和清理任务。

### 2.3 商品 `offers`

一个商品是库存监测的最小可购买单位。若同一 VPS 的不同配置或计费周期有独立库存，应拆成不同商品；若页面只给出产品级库存，则保持产品级，不编造更细粒度。

| 字段 | 含义与约束 |
|---|---|
| id | 内部标识 |
| merchant_id | 所属商家 |
| external_id | 适配器提供的稳定外部标识 |
| authoritative_source_id | 对本商品库存有决定权的数据源 |
| canonical_url | 规范化后的商品链接 |
| name | 当前展示名称，可随商家更新 |
| attributes | 可选的结构化属性，例如地区、配置、计费周期、价格与币种 |
| first_seen_at / last_seen_at | UTC 时间 |
| active | 当前是否仍从监测页面中被发现 |

- `(merchant_id, external_id)` 必须唯一。名称变化不能创建新商品。
- 每个商品必须且只能有一个权威数据源。只有该数据源的明确观测可以改变库存状态；其他数据源可以用于发现商品、建立品类归属或展示辅助信息。
- 一个商品可以出现在多个数据源中，通过 `source_offers(source_id, offer_id, ...)` 关联。关联关系用于“订阅了哪个品类包含哪些商品”，不能把同一商品变成多个库存状态。
- 一个成功的品类页检查不再发现某商品，不能据此断言它缺货。应更新关联的可见性或 `last_seen_at`，由管理员决定是否停用；库存状态保持上次确认值，直到权威数据源给出明确状态或管理员停用商品/数据源。

### 2.4 商品状态 `offer_state`

每个商品恰好一行当前状态：

| 字段 | 含义与约束 |
|---|---|
| offer_id | 主键，关联商品 |
| stock_state | 已确认状态：`unknown`、`in_stock` 或 `out_of_stock` |
| stock_quantity | 可选，仅当来源明确给出时保存 |
| price / currency | 可选，仅用于展示 |
| last_observed_at | 最近一次收到该商品可解析观测的时间 |
| last_verified_at | 最近一次获得明确库存状态的时间 |
| state_changed_at | 已确认状态最近一次变化的时间 |
| state_version | 每次有效状态变化递增，用于并发控制和事件唯一性 |
| pending_confirmation_count | 可选，去抖所需的连续观测计数 |
| last_restock_event_at | 最近一次生成补货事件的时间，用于冷却 |

约束：

- `stock_state = unknown` 表示尚未获得有效库存状态，不表示缺货。
- 失败或未知观测不修改 `stock_state`、`state_changed_at` 或 `state_version`；可以更新诊断信息。
- 库存数量的变化在同一已确认有货状态内不改变 `state_version`，也不生成补货事件。

### 2.4.1 商品历史 `offer_history`

商品历史是只追加的展示用变更日志，不替代 `offer_state` 或 `events`：

| 字段 | 含义与约束 |
|---|---|
| id | 内部标识 |
| offer_id | 关联商品；商品删除时级联删除 |
| observed_at | UTC 观测时间 |
| stock_state | 该次记录时的已确认库存状态（`unknown`/`in_stock`/`out_of_stock`） |
| stock_quantity | 可选库存数量 |
| price_text | 可选的展示价格文本，来自商品 `attributes.price_text` |

- 只有权威数据源且商品仍为 active 时记录；观测到已确认状态变化，或价格文本变化时追加一行。仅数量变化不单独追加，除非同时发生状态或价格变化。
- 历史不是事件：价格变化和状态变化的展示不生成补货事件、投递或管理员告警。
- 首次迁移会为已有商品回填一行基线；新商品在首次确认状态或价格变化时开始记录。
- `tgmo prune` 当前不删除 `offer_history`，长期运行时应结合数据库容量和保留策略评估。
- `last_verified_at` 和 `last_observed_at` 分开，便于区分“仍然有货”与“已经很久无法确认”。
- 页面/接口在价格或说明中使用空值或特殊值时，不得将缺失库存字段解释为有货或缺货。

### 2.5 用户 `users`

| 字段 | 含义与约束 |
|---|---|
| telegram_user_id | 主键，来自 Telegram 的数字 ID |
| dm_chat_id | 与 Bot 的私聊 Chat ID，用于发送私信 |
| username | 可选，仅用于管理诊断；不能用于鉴权 |
| language_code | 可选，用于消息本地化 |
| created_at / last_seen_at | UTC 时间 |
| deleted_at | 可选；用户请求删除后停止发送并清理可识别资料 |

管理员身份来自部署配置中的数字 Telegram 用户 ID 允许列表，不来自用户名、数据库中的可编辑字段或客户端传入的数据。

### 2.6 频道 `channels`

| 字段 | 含义与约束 |
|---|---|
| telegram_chat_id | 主键，Telegram 频道 Chat ID |
| title | 显示名称 |
| enabled | 是否允许发布 |
| permission_ok | 最近一次确认 Bot 是否具备发帖权限 |
| last_verified_at | 最近一次通过 Telegram 验证频道与权限的时间 |
| last_error_kind / last_error_at | 最近一次频道不可发布错误 |
| created_at / updated_at | UTC 时间 |

频道必须先通过 Telegram 验证频道类型和 Bot 发帖权限才会被管理员绑定写入。系统不保存频道订阅者名单。频道关注者在 Telegram 内加入或退出，成员关系由 Telegram 管理。发布失败时频道进入暂停（`enabled=false`、`permission_ok=false`），取消待发送频道投递并产生管理员告警；修复权限后需重新验证并启用，已取消的历史补货不会补发。

### 2.7 订阅 `subscriptions`

订阅表达“这个目的地希望收到哪些目标的补货事件”。M2 中私信订阅和频道订阅分别存于 `subscriptions` 与 `channel_subscriptions`，但逻辑语义一致：

| 字段 | 含义与约束 |
|---|---|
| id | 内部标识 |
| destination_kind | `user_dm` 或 `channel` |
| destination_chat_id | 私聊 Chat ID 或频道 Chat ID |
| target_kind | `merchant`、`source`（品类）或 `offer`（商品） |
| target_id | 对应目标标识 |
| enabled | 暂停/恢复状态 |
| created_at | UTC 时间 |

约束：

- 管理员创建频道订阅；普通用户的管理员操作不能修改频道订阅。
- 每个订阅只能有一个目的地和一个目标。同一目的地对同一目标必须有唯一约束，暂停通过 `enabled` 控制，不能靠创建重复订阅来实现。
- 目标必须真实存在；实现必须用外键或等价机制避免悬空目标，不能只存无法校验的多态 ID。
- 停用商家/数据源后，匹配结果不再包含它；恢复后已有订阅可继续生效。管理员删除频道订阅后，必须取消尚未发送的相关投递。
- 一个目的地可以同时订阅多个层级。事件匹配时先取并集，按目的地去重，不能因为多个订阅规则而重复生成投递。
- Mini App 与 Bot 私聊读写同一 `subscriptions` 表；暂停、恢复和取消的语义与发送前复核规则一致。Mini App 的取消订阅操作不删除用户资料。

### 2.8 补货事件 `events`

| 字段 | 含义与约束 |
|---|---|
| id | 内部标识 |
| offer_id | 发生状态变化的商品 |
| kind | MVP 只有 `restock`，保留扩展空间 |
| from_state / to_state | 确认后的前一状态和新状态 |
| transition_version | 对应的商品状态版本 |
| occurred_at | 观测/确认时间，不是生成通知的时间 |
| created_at | 事件提交时间 |

- MVP 只记录 `out_of_stock → in_stock` 的补货事件。缺货事件、仅价格变化和库存数量变化不是补货事件。
- 首次基线和冷却期内被抑制的补货不生成事件，但商品状态和版本仍要更新。
- 同一商品、同一状态转换版本最多一个事件；事件与投递在同一事务中写入。
- 事件内容不可被后续订阅变更改写；后来订阅的用户不会补收过去的事件。

### 2.9 投递 `deliveries`

投递是一次事件对一个目的地的发送意图，也是 PostgreSQL 中的持久队列：

| 字段 | 含义与约束 |
|---|---|
| id | 内部标识 |
| event_id | 来源事件 |
| destination_kind / destination_chat_id | 接收目的地 |
| status | `pending`、`sending`、`sent`、`canceled`、`dead` 等 |
| attempts | 已尝试次数 |
| next_attempt_at | 下次可尝试时间，包含退避和 `retry_after` |
| locked_until | Worker 领取租约，用于崩溃恢复 |
| last_error_kind | 可重试/不可重试等分类，不存敏感响应 |
| telegram_message_id | 成功后记录的消息 ID，可用于诊断 |
| created_at / sent_at | UTC 时间 |

约束：

- `(event_id, destination_kind, destination_chat_id)` 必须唯一。这是同一事件对同一目的地最多一次的硬约束。
- 同一用户同时订阅商家、品类和商品时，事件匹配只产生一条私信投递。
- 用户私信和频道帖子是不同目的地；用户同时订阅频道并开启私信时，收到两份是预期行为。
- 用户取消订阅、暂停订阅或执行 `/delete_me`，以及管理员解绑频道时，必须在同一数据库事务中立即取消不再被任何启用订阅或频道绑定覆盖的 `pending` 投递；一个目的地同时有多个订阅时按并集判断。之后重新订阅、恢复或重新绑定频道不能让已取消的旧投递复活。
- Worker 在领取后、限速等待前复核一次，并在限速等待之后、真正发送之前再次复核目的地和订阅；用户在上述窗口内暂停、取消或删除资料时，投递仍必须取消，不能继续送达。已被新补货取代的旧 `pending` 投递同样在写入新事件的事务中取消。
- 事件提交后新增的订阅不生成针对旧事件的投递。
- 发送重试重用同一条投递记录，不能新建第二条逻辑投递。
- Bot API 没有端到端幂等键，因此“Telegram 已接受但本地尚未提交成功状态”时崩溃可能导致重复发送；数据约束只保证不产生两条逻辑投递，不能保证物理上的严格恰好一次。
- 已用目的地退订/删除后，投递历史按保留策略脱敏或删除。

### 2.10 管理员告警 `admin_alerts`

管理员告警是一次面向运维管理员的独立通知，不是补货事件，也不属于订阅者投递：

| 字段 | 含义与约束 |
|---|---|
| id | 内部标识 |
| recipient_chat_id | 管理员私聊 Chat ID，来自部署配置的 `TGMO_ADMIN_IDS` |
| kind | `source_failure`、`source_degraded`、`channel_unavailable`、`delivery_dead` 等 |
| dedupe_key | 可选的聚合键；投递死信按目的地类型、错误类型和 5 分钟时间桶聚合 |
| message | 已渲染为纯文本的告警正文；发送时作为 HTML 转义 |
| status | `pending`、`sending`、`sent`、`canceled`、`dead` |
| attempts / next_attempt_at / locked_until | 重试、退避与进程崩溃恢复租约，语义同投递 |
| telegram_message_id / sent_at / last_error_kind / last_error_at | 发送与诊断信息 |

约束：

- 告警只发给配置中、已注册且可达的管理员私聊；管理员必须先主动私聊 Bot。未注册或不可达的管理员不会被入队；`/delete_me` 会删除该 Chat 的待发送/历史管理员告警并阻止后续入队。Worker 在每次发送前重新确认接收 Chat 仍属于配置中的管理员且 `dm_reachable=true`；不再满足时把该告警标记为 `canceled`，原因写入 `last_error_kind`，不消耗发送次数。
- 告警发送失败进入 `dead`，不会递归产生新的管理员告警。用户屏蔽 Bot 等不可达错误会同时把该 Chat 标记为不可达，并取消其余待发送告警，直到用户重新 `/start`。
- 告警和订阅者投递共用同一个单实例发送器及全局/单聊限速；在 Worker 循环中优先处理告警。
- 数据源连续失败阈值、解析降级进入/退出、频道失权和投递死信都有告警去重或聚合规则，避免每个轮询周期重复提醒。连续失败告警的入队去重键使用数据源 ID 与最近成功时间：同一次失败连击内即使健康在 `degraded` 与 `blocked` 间变化也只提醒一次，成功恢复后下一段失败才使用新键。
- 频道不可发布的当前投递记录为 dead，其余待发送频道投递被取消；这类失败由 `channel_unavailable` 告警覆盖，避免重复死信告警。

### 2.11 Admin Web 登录 token 与会话 `admin_login_tokens` / `admin_sessions`

Admin Web 不建立独立管理员身份，只把配置中的数字 Telegram 管理员 ID 换成浏览器会话：

| 表 | 字段 | 含义与约束 |
|---|---|---|
| `admin_login_tokens` | id | 内部标识 |
| | admin_user_id | 必须是配置中的管理员数字 Telegram ID；不是用户外键 |
| | token_hash | 一次性登录 token 的 SHA-256 哈希，唯一；原始 token 不落库 |
| | created_at / expires_at / used_at | 创建、绝对过期和一次性消费时间；过期或已用 token 不能再次兑换 |
| `admin_sessions` | id | 内部标识 |
| | admin_user_id | 会话所属管理员数字 Telegram ID |
| | session_hash | 浏览器会话 token 的 SHA-256 哈希，唯一；原始会话 token 只存在于 HttpOnly Cookie |
| | csrf_token | 与该会话绑定、用于写操作校验的随机 token |
| | created_at / expires_at | 会话创建和绝对过期时间 |

约束：

- 登录 token 默认 5 分钟过期、只能使用一次；创建时清理过期记录，数据库不保存明文 token。
- 管理员会话默认 8 小时绝对过期；每个管理请求都从 Cookie 解析原始 token，哈希后查表，并重新确认 `admin_user_id` 仍在 `TGMO_ADMIN_IDS` 中。
- 每个管理员默认最多保留 5 个并发会话（`TGMO_ADMIN_MAX_SESSIONS` 可配置）；创建新会话时同事务淘汰最旧会话。“退出全部会话”删除该管理员的全部会话并写入 `admin.sessions.revoke_all` 审计。
- 注销删除当前会话记录并清除 Cookie；管理员从配置中移除后，既有会话不能再访问管理 API。
- Admin Web 不读取用户私聊内容，不保存 Telegram 用户资料副本，也不在数据库中保存 Bot Token、数据库连接串或密钥。
- `tgmo prune` 当前不删除这两张表；过期会话和登录 token 在后续登录/创建时清理，长期运行应结合会话量和保留策略评估。

## 3. 目的地与身份

- **用户私聊目的地**由用户的 `dm_chat_id` 标识。必须确认该用户已主动与 Bot 对话；Bot 不能向未启动它的用户发私信。
- **频道目的地**由频道 Chat ID 标识。只有管理员能把频道绑定到目标，并且在绑定前确认 Bot 具备发帖权限。
- 管理员允许列表属于部署配置。Bot 命令和回调查看管理员状态时必须重新校验。
- 频道成员身份与 Bot 订阅是两套关系：加入频道由 Telegram 记录，Bot 私信订阅由系统记录。不能把频道成员推断为某个具体商品订阅者。

## 4. 库存状态机

```text
unknown
  │  首次明确观测到有货或缺货：只建立基线
  ├──────────────────────────────► in_stock
  └──────────────────────────────► out_of_stock

in_stock
  │  明确观测到缺货：更新状态，不产生补货事件
  └──────────────────────────────► out_of_stock

out_of_stock
  │  明确观测到有货，且不在补货冷却期：生成 restock 事件
  └──────────────────────────────► in_stock

任何状态
  │  抓取失败、挑战页、解析失败、字段缺失
  └──────────────────────────────► 已确认状态不变，仅更新数据源健康/诊断
```

- 观测必须来自商品的权威数据源，或者由适配器明确指定为可替代的权威观测，不能由任意页面推断。
- 从 `unknown` 首次直接观测到有货只建立基线；之后必须先确认缺货，再确认有货才会产生补货事件。
- 冷却只抑制事件与用户通知，不阻止状态更新。冷却结束后，下一次确认的缺货再补货可以正常产生事件。
- 同一数据源或不同来源并发观测同一商品时，对商品状态行加锁/比较版本，确保状态转换与事件生成串行化。

## 5. 一致性事务

以下步骤必须在同一个数据库事务内完成：

1. 根据权威观测确认商品状态确实发生有效转换并递增版本。
2. 若转换、冷却和基线条件允许，写入 `restock` 事件。
3. 解析此刻匹配的订阅（目的地并集）。
4. 为每个唯一目的地插入一条 `pending` 投递记录。

抓取结果、适配器解析和网络请求在此之前完成，不能占用上述事务。通知发送在事务提交后由 Worker 异步完成。

## 6. 保留与删除

- 订阅、启用状态和未发送投递必须保留到处理完成或取消。
- 已发送投递、管理员审计和数据源运行历史的保留期可配置，但必须在部署文档中说明。
- M2 的 `tgmo prune` 按 `TGMO_RETENTION_DAYS` 删除终态的旧投递、旧管理员告警和旧管理员审计；pending/sending 投递与告警、用户、订阅、频道、商品、库存状态和事件不会被该命令删除。
- 用户请求删除资料时：删除或匿名化用户身份，删除/停用其私聊订阅，取消未发送投递，并按保留策略清理或脱敏历史投递。
- 频道 Chat ID 不是个人身份，但频道内容、标题和管理审计同样不应无限期未经考虑地保存。
- 原始完整响应默认不长期保存。固定测试夹具必须来自脱敏后的样例，不能包含生产 Cookie、Token 或真实用户数据。

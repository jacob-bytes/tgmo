# 添加商家与数据源

本文说明管理员如何接入一个受支持的 WHMCS 商品列表页面。入口可以是 Telegram Bot 私聊，也可以是可选桌面 Admin Web；两者共用同一套校验和审计。当前只支持 `whmcs` 适配器。Admin Web 的部署和登录方式见 [Admin Web 运行说明](operations-admin.md)。

## 1. 前置条件

- 已完成部署，`tgmo-bot`、`tgmo-worker` 正在运行，数据库迁移成功。
- 你的数字 Telegram 用户 ID 已写入 `TGMO_ADMIN_IDS`，并且你已经私聊 Bot 发送 `/start`。
- 目标页面是公开可访问的普通 HTTP/HTTPS 页面，不需要登录。
- 目标页面使用本文第 4 节列出的 WHMCS 商品列表结构。
- 目标站点没有 Cloudflare 挑战页、验证码或其他访问控制；TGMO 不会绕过这些限制。

## 2. 添加命令

管理员在 Bot 私聊中发送：

```text
/admin add_whmcs <slug> <url> <显示名称...>
```

示例：

```text
/admin add_whmcs kumo https://shop.example.com/store Kumo Cloud
```

在 Admin Web 中也可以使用同一组表单字段添加商家：先“试运行解析”查看商品和警告，再点击“添加商家”。页面不会绕过 URL、SSRF、slug 或管理员权限校验。

其中：

| 参数 | 规则 |
|---|---|
| `<slug>` | 唯一的短标识，1–63 个字符，只能包含小写英文字母、数字和连字符 `-`，必须以字母或数字开头；会转换为小写 |
| `<url>` | 必须是以 `http://` 或 `https://` 开头的公开 URL；不能包含用户名/密码；长度不能超过 2048 个字符 |
| `<显示名称...>` | 显示名称，1–200 个字符；命令中剩余的整行文本都会作为名称，可以包含空格 |

命令成功后会返回商家 ID，并创建 **一个** 初始数据源（标签为“主商品列表”）。添加前可先预览页面解析结果：

```text
/admin test_source https://shop.example.com/store
```

`/admin test_source` 会按当前 WHMCS 适配器抓取并显示识别到的前 5 个商品和警告，不创建商家、数据源或投递。

误添加的商家可以先停用：

```text
/admin disable kumo
```

停用会停止监控并停止创建新投递，但历史记录和订阅仍保留；重新启用使用：

```text
/admin enable kumo
```

## 2.1 管理已有数据源

管理员可以使用以下命令管理同一商家下的多个数据源：

```text
/admin source_add <商家slug> <url> [标签...]
/admin sources
/admin source_enable <数据源ID>
/admin source_disable <数据源ID>
/admin source_interval <数据源ID> <秒数>
/admin source_url <数据源ID> <URL>
/admin source_remove <数据源ID> confirm
/admin merchant_remove <商家slug> confirm
```

- `source_add` 使用与初始数据源相同的 URL 规则和 `whmcs` 解析规则；同一商家的 URL 不能重复。
- `source_interval` 允许 1–86400 秒，修改后会把该数据源的 `jitter` 收敛到不超过新间隔。
- `source_url` 会重置该数据源的健康为 `unknown`，让 Worker 尽快重新检查；如果数据源正在被检查（租约未过期），命令会被拒绝。
- `source_remove` 和 `merchant_remove` 必须带字面量 `confirm`；它们会按外键级联删除关联商品、事件、投递、订阅和频道绑定，无法撤销。数据库仍认为数据源正在被检查时也会拒绝删除。
- 数据源停用只停止后续轮询和事件生成；用户对商家的其他订阅与历史记录仍保留。

所有管理操作都会写入 `admin_audit`。

## 3. 添加后验证

添加命令只校验参数、重名和 URL，**不会同步抓取页面**。实际页面请求由 Worker 按计划执行：

1. 发送命令后先查看商家：

   ```text
   /admin merchants
   ```

2. 查看数据源健康、最近成功时间和最近错误：

   ```text
   /admin sources
   ```

   管理员也可以发送 `/admin status` 查看商家、数据源、队列和频道绑定的汇总，或运行 `tgmo doctor` 检查数据库、迁移、Token、频道权限和 Web 配置。

3. 第一次成功轮询只建立库存基线，不会生成补货通知。之后只有明确确认的“缺货 → 有货”才会生成事件。商品每次确认状态或价格变化都会写入历史，可在 Mini App 的商品历史页查看。

4. 用户可以用 `/browse` 浏览商家、品类和商品；管理员可以用商家 ID 绑定频道：

   ```text
   /admin bind_channel -1001234567890 merchant <商家ID>
   ```

数据源默认每 60 秒检查一次，附加最多 15 秒抖动，需要 1 次确认，补货冷却时间为 300 秒。新数据源使用以下环境变量指定的默认值：

| 变量 | 默认值 |
|---|---:|
| `TGMO_DEFAULT_INTERVAL_SECONDS` | 60 |
| `TGMO_DEFAULT_JITTER_SECONDS` | 15 |
| `TGMO_DEFAULT_CONFIRMATIONS` | 1 |
| `TGMO_DEFAULT_COOLDOWN_SECONDS` | 300 |

## 4. 当前支持的页面结构

当前解析器针对公开的 WHMCS/hostlar 风格商品列表。页面必须包含商品卡片：

| 内容 | 选择器或规则 |
|---|---|
| 商品卡片 | `.tt-single-product` |
| 商品名称 | `.tt-product-name h5`，不能为空 |
| 库存文本 | `.qty`；读取第一个整数，或识别明确的文本标签 |
| 价格（可选） | `.price` |
| 下单链接 | `a.btn-order-now`，链接必须在同一商家主机上 |
| 稳定商品 ID | 优先读取 `id="productNNNN"`；其次读取 `data-product-id`、`data-product`、`data-pid`；再读取 URL 查询参数 `pid`、`product_id`、`productid`；最后才使用不含 `.` 的路径段 |

可以识别的明确库存标签包括：

- 缺货：`Out of stock`、`Sold out`、`Not in stock`、`Not available`、`Unavailable`、`缺货`、`售罄`、`无货`。
- 有货：`In stock`、`Available`、`有货`、`现货`、`在售`。

例如 `2 available`、`0 available` 会按数字解析。没有库存字段或无法识别的库存文本会记为 `unknown`，不会被当作缺货；同一页面出现重复商品 ID 时，该商品库存会被标记为未知。没有任何可识别商品卡片的页面会得到解析错误。

当前**不支持**：

- 需要登录、付费或邀请才能看到的页面；
- JavaScript 动态渲染、滚动加载或只在浏览器中出现的库存；
- Cloudflare 挑战页、验证码或其他访问控制；
- 其他 WHMCS 主题或依赖不同商品卡片/库存字段的页面；
- 需要提交表单、自动加购物车或自动下单的页面。

遇到不支持的结构、重定向到非公开地址或访问受限时，Worker 会记录解析/抓取失败并按退避重试；不会绕过访问控制。需要支持新的页面结构时，应先添加脱敏固定样例和适配器测试，再发布新版本，见 [AGENTS.md](../AGENTS.md)。

## 5. 常见问题

| 现象 | 处理方式 |
|---|---|
| `已存在：merchant slug already exists` | 换一个唯一的 `slug`，或直接使用已有商家 |
| `输入有误：merchant name must be between 1 and 200 characters` | 把显示名称控制在 1–200 个字符 |
| `输入有误：invalid source URL` 或 URL 被拒绝 | 检查协议是否为 `http://`/`https://`、是否包含用户名/密码、长度是否超过 2048 个字符、域名是否能解析到公网地址 |
| 数据源删除被拒绝 | 数据源正在被 Worker 检查（租约未过期）时不能删除；等租约过期或 Worker 完成后再试 |
| 添加成功，但 `/admin sources` 的健康为 `degraded`、错误为 `parse_error` | 页面可能不是支持的 WHMCS 列表结构，或页面结构已变化；需要检查选择器并补适配器测试，不能只靠重试解决 |
| `/admin sources` 显示 `blocked` | 页面返回 403、Cloudflare 挑战或其他访问控制；TGMO 不会绕过。需要解决访问条件或停用数据源 |
| 页面正常但没有任何通知 | 先确认用户已 `/start` 并订阅目标，再等待一次真实的确认补货；首次观测只建立基线，历史缺货不会补发 |
| Worker 没有开始抓取 | 检查 `tgmo-worker.service` 是否在运行：`sudo systemctl status tgmo-worker.service`，并查看 `journalctl -u tgmo-worker.service -f` |

管理员的数字 ID、Bot Token 和数据库连接配置见 [M1 运行说明](operations-m1.md)；频道绑定和权限恢复见 [M2 实现与运行说明](operations-m2.md) 与 README 的“Telegram Bot 与频道配置”章节。

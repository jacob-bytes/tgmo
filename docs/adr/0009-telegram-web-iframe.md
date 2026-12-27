# ADR 0009：允许 Telegram Web 通过 iframe 嵌入 Mini App

- 状态：已接受
- 日期：2026-12-27
- 决策人：项目维护者

## 背景

Telegram Web 会在 iframe 中显示 Mini App；原生移动端和桌面端使用 WebView，不受浏览器 iframe 限制。早期的 `tgmo web` 同时发送 `X-Frame-Options: DENY` 和 CSP `frame-ancestors 'none'`，导致从 Telegram Web 打开时页面被浏览器拒绝显示。仅用独立无头浏览器测试无法发现这个问题。

## 决定

- 移除 `X-Frame-Options: DENY`。该响应头不能表达允许列表，保留它会与 Telegram Web 的嵌入方式冲突。
- CSP 使用 `frame-ancestors 'self' https://web.telegram.org https://telegram.org https://*.telegram.org https://t.me https://*.t.me`，只允许本站和 Telegram 官方域名作为嵌入祖先。
- 其他安全响应头保持不变：`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`，以及限制脚本、样式、图片和请求来源的 CSP 指令。
- 内嵌的 HTML、JavaScript 和 CSS 使用 `Cache-Control: no-cache`，避免升级后继续使用旧资源；`/api/`、`/healthz`、`/readyz` 继续使用 `no-store`。
- Mini App 中的商品链接优先通过 Telegram `WebApp.openLink` 打开外部页面；保留带 `target="_blank"` 的普通链接作为非 Telegram 浏览器回退。

## 后果

- 允许 Telegram 官方域名嵌入会扩大可被其 frame 加载的范围。这里接受该风险，因为 Telegram Web 是官方支持的打开方式；其他站点仍无法嵌入。
- CSP 只限制允许的祖先来源，不等于对嵌入方完全可信。Mini App 仍不把 URL 参数当作身份，所有 API 请求继续校验 `initData` 签名和时效。
- 自动化测试可以断言响应头允许 Telegram Web 且不再发送冲突的 `X-Frame-Options`；真实 Telegram Web、移动端 `openLink` 和原生返回按钮行为仍需要在真实客户端人工验证。

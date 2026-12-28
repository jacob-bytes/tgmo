use std::{
    collections::HashMap,
    error::Error,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use teloxide::{
    dptree,
    payloads::{EditMessageTextSetters, SendMessageSetters},
    prelude::*,
    types::{CallbackQuery, InlineKeyboardButton, InlineKeyboardMarkup, MessageId},
};
use tgmo_core::{
    accounts::{AccountsService, ServiceError},
    adapters::{AdapterOutput, SourceAdapter, whmcs::WhmcsAdapter},
    config::{FetchConfig, NotifierConfig},
    domain::SubscriptionTarget,
    http::HttpFetcher,
    notify::SendRateLimiter,
    store::{OfferOption, SubscriptionItem},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use url::Url;

use crate::verifier::TeloxideChannelVerifier;

type HandlerResult = Result<(), Box<dyn Error + Send + Sync>>;

const BOT_INSTANCE_LOCK: i64 = 0x5447_4d4f_0000_0002;

const HELP_TEXT: &str = "\
TGMO 库存监控

命令：
/browse — 浏览商家、品类和商品，点击按钮订阅
/subscriptions — 查看、暂停、恢复或取消订阅
/subscribe <merchant|category|offer> <ID> — 通过命令订阅
/pause <订阅ID> — 暂停订阅
/resume <订阅ID> — 恢复订阅
/unsubscribe <订阅ID> — 删除订阅
/delete_me — 删除我的资料和订阅
/help — 显示本帮助

说明：
只有明确确认的“缺货 → 有货”变化才会触发通知；首次发现只建立基线。
监控只反映轮询时页面信息，不保证下单时仍有货。
频道通知由管理员维护；加入或退出频道由你在 Telegram 中操作，Bot 不读取频道成员名单。
本 Bot 只在私聊中处理命令。";

const ADMIN_HELP: &str = "\
管理员命令（仅私聊、仅管理员）：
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
/admin queue
/admin status
/admin test_source <url>
/admin web — 生成一次性 Admin Web 浏览器登录链接
/admin bind_channel <频道数字ID> <merchant|category|offer> <目标ID>
/admin unbind <绑定ID>
/admin channels [页码]
/admin enable_channel <频道数字ID>

示例：
/admin add_whmcs example https://cloud.example/store Example Cloud
/admin bind_channel -1001234567890 merchant 1
只允许添加已受支持的 whmcs 适配器；非公开目标会被拒绝。
绑定频道前，必须先把 Bot 设为该频道的管理员并授予发帖权限。";

struct AppState {
    accounts: AccountsService,
    bot_username: Option<String>,
    source_fetcher: Arc<HttpFetcher>,
    admin_web_url: Option<String>,
    admin_login_ttl_seconds: u64,
    message_gate: UpdateRateGate,
    callback_gate: UpdateRateGate,
}

/// Bot command and callback replies are interactive, so they keep their own
/// process-wide pacing gate rather than entering the persistent notification
/// queue. The gate bounds concurrent Telegram requests and applies the same
/// global + per-chat intervals as the notifier.
static BOT_SEND_GATE: OnceLock<Arc<BotSendGate>> = OnceLock::new();

struct BotSendGate {
    limiter: AsyncMutex<SendRateLimiter>,
    concurrency: Arc<Semaphore>,
}

impl BotSendGate {
    fn new(config: &NotifierConfig) -> Arc<Self> {
        Arc::new(Self {
            limiter: AsyncMutex::new(SendRateLimiter::new(
                Duration::from_millis(config.min_interval_ms),
                Duration::from_millis(config.per_chat_interval_ms),
            )),
            concurrency: Arc::new(Semaphore::new(4)),
        })
    }

    async fn enter(&self, chat_id: i64) -> OwnedSemaphorePermit {
        let permit = self
            .concurrency
            .clone()
            .acquire_owned()
            .await
            .expect("Bot send semaphore must not be closed");
        let mut limiter = self.limiter.lock().await;
        limiter.wait(chat_id).await;
        permit
    }

    async fn penalize(&self, chat_id: i64, delay: Duration) {
        let mut limiter = self.limiter.lock().await;
        limiter.penalize(chat_id, delay);
    }
}

struct UpdateRateGate {
    minimum_interval: Duration,
    last_seen: Mutex<HashMap<i64, Instant>>,
}

impl UpdateRateGate {
    fn new(minimum_interval: Duration) -> Self {
        Self {
            minimum_interval,
            last_seen: Mutex::new(HashMap::new()),
        }
    }

    fn allow(&self, user_id: i64) -> bool {
        let now = Instant::now();
        let mut last_seen = self.last_seen.lock().expect("update rate gate poisoned");
        if last_seen
            .get(&user_id)
            .is_some_and(|last| now.duration_since(*last) < self.minimum_interval)
        {
            return false;
        }
        last_seen.insert(user_id, now);
        if last_seen.len() > 5_000 {
            last_seen.retain(|_, last| now.duration_since(*last) < Duration::from_secs(600));
        }
        true
    }
}

pub async fn run(
    accounts: AccountsService,
    notifier: &NotifierConfig,
    fetch_config: &FetchConfig,
) -> anyhow::Result<()> {
    let instance_lock = accounts
        .store()
        .try_acquire_advisory_lock(BOT_INSTANCE_LOCK)
        .await?
        .ok_or_else(|| anyhow::anyhow!("another tgmo bot instance is already running"))?;
    let token = std::env::var("TELEGRAM_BOT_TOKEN")
        .map_err(|_| anyhow::anyhow!("TELEGRAM_BOT_TOKEN is required for the bot process"))?;
    if token.trim().is_empty() {
        return Err(anyhow::anyhow!("TELEGRAM_BOT_TOKEN must not be empty"));
    }

    let bot = Bot::new(token);
    let me = bot.get_me().await?;
    tracing::info!(bot_username = ?me.username, "starting Telegram Bot");
    let _ = BOT_SEND_GATE.set(BotSendGate::new(notifier));
    let source_fetcher = Arc::new(HttpFetcher::new(fetch_config.clone())?);
    let accounts =
        accounts.with_channel_verifier(Arc::new(TeloxideChannelVerifier::new(bot.clone(), me.id)));
    let admin_web_url = crate::admin_web::admin_web_public_url_from_env()?;
    let admin_login_ttl_seconds = crate::admin_web::admin_login_ttl_from_env()?;

    let state = Arc::new(AppState {
        accounts,
        bot_username: me.username.clone(),
        source_fetcher,
        admin_web_url,
        admin_login_ttl_seconds,
        message_gate: UpdateRateGate::new(Duration::from_millis(500)),
        callback_gate: UpdateRateGate::new(Duration::from_millis(250)),
    });
    let handler = dptree::entry()
        .branch(Update::filter_message().endpoint(handle_message))
        .branch(Update::filter_callback_query().endpoint(handle_callback));

    Dispatcher::builder(bot, handler)
        .dependencies(dptree::deps![state])
        .enable_ctrlc_handler()
        .build()
        .dispatch()
        .await;
    instance_lock.release().await?;
    Ok(())
}

async fn handle_message(bot: Bot, msg: Message, state: Arc<AppState>) -> HandlerResult {
    if !msg.chat.is_private() {
        return Ok(());
    }
    let Some(from) = msg.from.as_ref() else {
        return Ok(());
    };
    let Some(text) = msg.text() else {
        return Ok(());
    };
    let user_id = i64::try_from(from.id.0)?;
    let chat_id = msg.chat.id;
    if !state.message_gate.allow(user_id) {
        return Ok(());
    }

    let Some((command, args)) = parse_command(text, state.bot_username.as_deref()) else {
        send_plain(&bot, chat_id, "发送 /browse 浏览商家，或 /help 查看命令。").await?;
        return Ok(());
    };

    if command == "start" {
        state
            .accounts
            .store()
            .ensure_user(
                user_id,
                chat_id.0,
                from.username.as_deref(),
                from.language_code.as_deref(),
                Utc::now(),
            )
            .await?;
        send_plain(
            &bot,
            chat_id,
            "欢迎使用 TGMO 库存监控。\n使用 /browse 选择商家和商品；/subscriptions 管理订阅；/help 查看全部命令。",
        )
        .await?;
        return Ok(());
    }
    if command == "help" {
        send_plain(&bot, chat_id, HELP_TEXT).await?;
        return Ok(());
    }
    if command == "delete_me" {
        match state.accounts.delete_user(user_id).await {
            Ok(true) => {
                send_plain(
                    &bot,
                    chat_id,
                    "已删除你的私信资料、订阅和投递记录。再次发送 /start 可重新开始。",
                )
                .await?;
            }
            Ok(false) => {
                send_plain(
                    &bot,
                    chat_id,
                    "当前没有保存你的资料。发送 /start 可重新开始。",
                )
                .await?;
            }
            Err(error) => {
                send_plain(&bot, chat_id, service_error_text(error)).await?;
            }
        }
        return Ok(());
    }

    // Only /start creates a profile (or restores one). Other commands refresh
    // an existing profile but never resurrect one removed by /delete_me.
    let registered = state
        .accounts
        .store()
        .touch_user(
            user_id,
            chat_id.0,
            from.username.as_deref(),
            from.language_code.as_deref(),
            Utc::now(),
        )
        .await?;
    if !registered {
        send_plain(
            &bot,
            chat_id,
            "请先发送 /start 注册（或恢复）后再使用此命令。",
        )
        .await?;
        return Ok(());
    }

    match command.as_str() {
        "browse" => {
            show_browse_root(&bot, chat_id, &state, 1, None).await?;
        }
        "subscriptions" => {
            show_subscriptions(&bot, chat_id, user_id, &state, 1, None).await?;
        }
        "subscribe" => {
            let Some(target) = parse_target_args(args) else {
                send_plain(
                    &bot,
                    chat_id,
                    "用法：/subscribe <merchant|category|offer> <ID>。先在 /browse 中查看可选目标。",
                )
                .await?;
                return Ok(());
            };
            match state.accounts.subscribe(user_id, target, Utc::now()).await {
                Ok(_) => {
                    send_plain(
                        &bot,
                        chat_id,
                        format!(
                            "已订阅{}。\n补货时会通过私信通知，可用 /subscriptions 管理。",
                            target_label(target)
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "unsubscribe" => {
            let Some(subscription_id) = parse_single_id(args) else {
                send_plain(&bot, chat_id, "用法：/unsubscribe <订阅ID>。").await?;
                return Ok(());
            };
            match state
                .accounts
                .delete_subscription(user_id, subscription_id, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(&bot, chat_id, format!("已取消订阅 #{subscription_id}。")).await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "pause" => {
            let Some(subscription_id) = parse_single_id(args) else {
                send_plain(&bot, chat_id, "用法：/pause <订阅ID>。").await?;
                return Ok(());
            };
            match state
                .accounts
                .set_subscription_enabled(user_id, subscription_id, false, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(&bot, chat_id, format!("已暂停订阅 #{subscription_id}。")).await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "resume" => {
            let Some(subscription_id) = parse_single_id(args) else {
                send_plain(&bot, chat_id, "用法：/resume <订阅ID>。").await?;
                return Ok(());
            };
            match state
                .accounts
                .set_subscription_enabled(user_id, subscription_id, true, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(&bot, chat_id, format!("已恢复订阅 #{subscription_id}。")).await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "admin" => {
            handle_admin(&bot, chat_id, user_id, args, &state).await?;
        }
        _ => {
            send_plain(&bot, chat_id, "未知命令。发送 /help 查看可用命令。").await?;
        }
    }
    Ok(())
}

async fn handle_admin(
    bot: &Bot,
    chat_id: ChatId,
    actor_user_id: i64,
    args: &str,
    state: &AppState,
) -> HandlerResult {
    if !state.accounts.is_admin(actor_user_id) {
        send_plain(bot, chat_id, "你没有权限执行管理员操作。").await?;
        return Ok(());
    }

    let mut parts = args.split_whitespace();
    let subcommand = parts.next().unwrap_or("");
    match subcommand {
        "" | "help" => {
            send_plain(bot, chat_id, ADMIN_HELP).await?;
        }
        "add_whmcs" => {
            let Some(slug) = parts.next() else {
                send_admin_usage(bot, chat_id, "add_whmcs").await?;
                return Ok(());
            };
            let Some(url) = parts.next() else {
                send_admin_usage(bot, chat_id, "add_whmcs").await?;
                return Ok(());
            };
            let name = parts.collect::<Vec<_>>().join(" ");
            if name.is_empty() {
                send_admin_usage(bot, chat_id, "add_whmcs").await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_add_whmcs(actor_user_id, slug, &name, url, None, Utc::now())
                .await
            {
                Ok(merchant_id) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!(
                            "已添加商家 #{merchant_id}（{slug}）。初始数据源已创建，Worker 会按计划检查；使用 /admin sources 查看健康状态。"
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "source_add" => {
            let Some(slug) = parts.next() else {
                send_admin_usage(bot, chat_id, "source_add").await?;
                return Ok(());
            };
            let Some(url) = parts.next() else {
                send_admin_usage(bot, chat_id, "source_add").await?;
                return Ok(());
            };
            let label = parts.collect::<Vec<_>>().join(" ");
            let label = (!label.is_empty()).then_some(label.as_str());
            match state
                .accounts
                .admin_add_source(actor_user_id, slug, url, label, Utc::now())
                .await
            {
                Ok(source_id) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!(
                            "已为商家 {slug} 添加数据源 #{source_id}；使用 /admin sources 查看健康状态。"
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "source_enable" | "source_disable" => {
            let enabled = subcommand == "source_enable";
            let Some(source_id) = parts.next().and_then(parse_positive_id) else {
                send_admin_usage(bot, chat_id, subcommand).await?;
                return Ok(());
            };
            if parts.next().is_some() {
                send_admin_usage(bot, chat_id, subcommand).await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_set_source_enabled(actor_user_id, source_id, enabled, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!(
                            "已{}数据源 #{source_id}。",
                            if enabled { "启用" } else { "停用" }
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "source_interval" => {
            let Some(source_id) = parts.next().and_then(parse_positive_id) else {
                send_admin_usage(bot, chat_id, "source_interval").await?;
                return Ok(());
            };
            let interval = parts
                .next()
                .and_then(|raw| raw.parse::<i32>().ok())
                .filter(|value| *value > 0);
            let Some(interval) = interval else {
                send_admin_usage(bot, chat_id, "source_interval").await?;
                return Ok(());
            };
            if parts.next().is_some() {
                send_admin_usage(bot, chat_id, "source_interval").await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_set_source_interval(actor_user_id, source_id, interval, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!("已将数据源 #{source_id} 的检查间隔设置为 {interval} 秒。"),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "source_url" => {
            let Some(source_id) = parts.next().and_then(parse_positive_id) else {
                send_admin_usage(bot, chat_id, "source_url").await?;
                return Ok(());
            };
            let Some(url) = parts.next() else {
                send_admin_usage(bot, chat_id, "source_url").await?;
                return Ok(());
            };
            if parts.next().is_some() {
                send_admin_usage(bot, chat_id, "source_url").await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_set_source_url(actor_user_id, source_id, url, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!("已更新数据源 #{source_id} 的 URL；健康状态已重置为 unknown。"),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "source_remove" => {
            let Some(source_id) = parts.next().and_then(parse_positive_id) else {
                send_admin_usage(bot, chat_id, "source_remove").await?;
                return Ok(());
            };
            let confirmed = parts.next() == Some("confirm") && parts.next().is_none();
            if !confirmed {
                send_admin_usage(bot, chat_id, "source_remove").await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_delete_source(actor_user_id, source_id, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!(
                            "已删除数据源 #{source_id}；其关联数据已按外键级联清理，无法撤销。"
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "merchant_remove" => {
            let Some(slug) = parts.next() else {
                send_admin_usage(bot, chat_id, "merchant_remove").await?;
                return Ok(());
            };
            let confirmed = parts.next() == Some("confirm") && parts.next().is_none();
            if !confirmed {
                send_admin_usage(bot, chat_id, "merchant_remove").await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_delete_merchant(actor_user_id, slug, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!(
                            "已删除商家 {slug}；其数据源、商品、事件、投递和订阅已按外键级联清理，无法撤销。"
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "enable" | "disable" => {
            let enabled = subcommand == "enable";
            let Some(slug) = parts.next() else {
                send_admin_usage(bot, chat_id, subcommand).await?;
                return Ok(());
            };
            match state
                .accounts
                .admin_set_merchant_enabled(actor_user_id, slug, enabled, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!("已{}商家 {slug}。", if enabled { "启用" } else { "停用" }),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "merchants" => {
            let Some(page) = parse_admin_page_argument(parts.next()) else {
                send_admin_usage(bot, chat_id, "merchants").await?;
                return Ok(());
            };
            match state.accounts.admin_list_merchants(actor_user_id).await {
                Ok(merchants) => {
                    send_plain(bot, chat_id, format_merchant_list(&merchants, page)).await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "sources" => {
            let Some(page) = parse_admin_page_argument(parts.next()) else {
                send_admin_usage(bot, chat_id, "sources").await?;
                return Ok(());
            };
            match state.accounts.admin_source_health(actor_user_id).await {
                Ok(sources) => {
                    send_plain(bot, chat_id, format_source_health(&sources, page)).await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "channels" => {
            let Some(page) = parse_admin_page_argument(parts.next()) else {
                send_admin_usage(bot, chat_id, "channels").await?;
                return Ok(());
            };
            match state.accounts.admin_list_channels(actor_user_id).await {
                Ok(bindings) => {
                    send_plain(bot, chat_id, format_channel_bindings(&bindings, page)).await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "bind_channel" => {
            let Some(channel_id) = parts.next().and_then(parse_channel_id) else {
                send_admin_usage(bot, chat_id, "bind_channel").await?;
                return Ok(());
            };
            let Some(target_kind) = parts.next() else {
                send_admin_usage(bot, chat_id, "bind_channel").await?;
                return Ok(());
            };
            let Some(target_id) = parts.next().and_then(parse_positive_id) else {
                send_admin_usage(bot, chat_id, "bind_channel").await?;
                return Ok(());
            };
            let Some(target) = target_from_kind(target_kind, target_id) else {
                send_admin_usage(bot, chat_id, "bind_channel").await?;
                return Ok(());
            };
            if parts.next().is_some() {
                send_admin_usage(bot, chat_id, "bind_channel").await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_bind_channel(actor_user_id, channel_id, target, Utc::now())
                .await
            {
                Ok(binding_id) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!(
                            "已绑定频道 {channel_id} → {}（绑定 #{binding_id}）。Bot 发帖权限已验证。",
                            target_label(target)
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "unbind" => {
            let Some(binding_id) = parts.next().and_then(parse_positive_id) else {
                send_admin_usage(bot, chat_id, "unbind").await?;
                return Ok(());
            };
            if parts.next().is_some() {
                send_admin_usage(bot, chat_id, "unbind").await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_unbind_channel(actor_user_id, binding_id, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(bot, chat_id, format!("已解除频道绑定 #{binding_id}。")).await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "enable_channel" => {
            let Some(channel_id) = parts.next().and_then(parse_channel_id) else {
                send_admin_usage(bot, chat_id, "enable_channel").await?;
                return Ok(());
            };
            if parts.next().is_some() {
                send_admin_usage(bot, chat_id, "enable_channel").await?;
                return Ok(());
            }
            match state
                .accounts
                .admin_enable_channel(actor_user_id, channel_id, Utc::now())
                .await
            {
                Ok(()) => {
                    send_plain(
                        bot,
                        chat_id,
                        format!("已重新启用频道 {channel_id}；Bot 发帖权限验证通过。"),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "status" => match format_admin_status(state, actor_user_id).await {
            Ok(text) => send_plain(bot, chat_id, text).await?,
            Err(error) => send_plain(bot, chat_id, service_error_text(error)).await?,
        },
        "test_source" => {
            let Some(raw_url) = parts.next() else {
                send_admin_usage(bot, chat_id, "test_source").await?;
                return Ok(());
            };
            if parts.next().is_some() {
                send_admin_usage(bot, chat_id, "test_source").await?;
                return Ok(());
            }
            let url = match Url::parse(raw_url) {
                Ok(url) => url,
                Err(error) => {
                    send_plain(bot, chat_id, format!("输入有误：invalid URL: {error}")).await?;
                    return Ok(());
                }
            };
            match WhmcsAdapter.load(&url, state.source_fetcher.as_ref()).await {
                Ok(output) => {
                    send_plain(bot, chat_id, format_test_source_result(&output)).await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, format!("试运行失败：{error}")).await?;
                }
            }
        }
        "web" => {
            if parts.next().is_some() {
                send_admin_usage(bot, chat_id, "web").await?;
                return Ok(());
            }
            let Some(base_url) = state.admin_web_url.as_deref() else {
                send_plain(
                    bot,
                    chat_id,
                    "Admin Web 未启用：请在 /etc/tgmo/tgmo.env 中设置 TGMO_ADMIN_WEB_URL，然后重启 tgmo-bot.service。",
                )
                .await?;
                return Ok(());
            };
            match state
                .accounts
                .admin_create_web_login(actor_user_id, state.admin_login_ttl_seconds, Utc::now())
                .await
            {
                Ok(token) => {
                    let url = crate::admin_web::login_url(base_url, &token);
                    send_plain(
                        bot,
                        chat_id,
                        format!(
                            "Admin Web 一次性登录链接（{} 秒内有效，只能使用一次）：\n{}\n\n如果链接过期，请重新发送 /admin web。",
                            state.admin_login_ttl_seconds, url
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        "queue" => match state.accounts.admin_queue_stats(actor_user_id).await {
            Ok(stats) => {
                let oldest = stats
                    .oldest_pending_at
                    .map(format_time)
                    .unwrap_or_else(|| "无".to_owned());
                send_plain(
                    bot,
                    chat_id,
                    format!(
                        "投递队列\n待发送：{}\n发送中：{}\n死信：{}\n已取消：{}\n管理员告警待发送：{}\n管理员告警发送中：{}\n管理员告警死信：{}\n最早待发送时间：{}",
                        stats.pending,
                        stats.sending,
                        stats.dead,
                        stats.canceled,
                        stats.admin_alerts_pending,
                        stats.admin_alerts_sending,
                        stats.admin_alerts_dead,
                        oldest
                    ),
                )
                .await?;
            }
            Err(error) => {
                send_plain(bot, chat_id, service_error_text(error)).await?;
            }
        },
        _ => {
            send_plain(bot, chat_id, format!("未知管理命令。\n\n{ADMIN_HELP}")).await?;
        }
    }
    Ok(())
}

async fn send_admin_usage(bot: &Bot, chat_id: ChatId, subcommand: &str) -> HandlerResult {
    let text = match subcommand {
        "add_whmcs" => "用法：/admin add_whmcs <slug> <url> <显示名称...>",
        "source_add" => "用法：/admin source_add <商家slug> <url> [标签...]",
        "source_enable" => "用法：/admin source_enable <数据源ID>",
        "source_disable" => "用法：/admin source_disable <数据源ID>",
        "source_interval" => "用法：/admin source_interval <数据源ID> <秒数>",
        "source_url" => "用法：/admin source_url <数据源ID> <URL>",
        "source_remove" => "用法：/admin source_remove <数据源ID> confirm",
        "merchant_remove" => "用法：/admin merchant_remove <商家slug> confirm",
        "test_source" => "用法：/admin test_source <url>",
        "web" => "用法：/admin web",
        "merchants" => "用法：/admin merchants [页码]",
        "sources" => "用法：/admin sources [页码]",
        "channels" => "用法：/admin channels [页码]",
        "enable" => "用法：/admin enable <slug>",
        "disable" => "用法：/admin disable <slug>",
        "bind_channel" => {
            "用法：/admin bind_channel <频道数字ID> <merchant|category|offer> <目标ID>"
        }
        "unbind" => "用法：/admin unbind <绑定ID>",
        "enable_channel" => "用法：/admin enable_channel <频道数字ID>",
        _ => "参数不完整。",
    };
    send_plain(bot, chat_id, text).await?;
    Ok(())
}

async fn handle_callback(bot: Bot, query: CallbackQuery, state: Arc<AppState>) -> HandlerResult {
    let Some(message) = query.regular_message() else {
        let _ = bot.answer_callback_query(query.id.clone()).await;
        return Ok(());
    };
    if !message.chat.is_private() {
        let _ = bot.answer_callback_query(query.id.clone()).await;
        return Ok(());
    }
    let chat_id = message.chat.id;
    let user_id = i64::try_from(query.from.id.0)?;
    if !state.callback_gate.allow(user_id) {
        let _ = bot.answer_callback_query(query.id.clone()).await;
        return Ok(());
    }
    let registered = state
        .accounts
        .store()
        .touch_user(
            user_id,
            chat_id.0,
            query.from.username.as_deref(),
            query.from.language_code.as_deref(),
            Utc::now(),
        )
        .await?;

    let _ = bot.answer_callback_query(query.id.clone()).await;
    if !registered {
        send_plain(
            &bot,
            chat_id,
            "请先发送 /start 注册（或恢复）后再使用此菜单。",
        )
        .await?;
        return Ok(());
    }
    let Some(data) = query.data.as_deref() else {
        return Ok(());
    };
    let Some(action) = parse_callback_action(data) else {
        send_plain(&bot, chat_id, "菜单已失效，请重新发送 /browse。").await?;
        return Ok(());
    };

    match action {
        CallbackAction::BrowseRoot { page } => {
            show_browse_root(&bot, chat_id, &state, page, Some(message.id)).await?;
        }
        CallbackAction::ViewSubscriptions { page } => {
            show_subscriptions(&bot, chat_id, user_id, &state, page, Some(message.id)).await?;
        }
        CallbackAction::BrowseMerchant { merchant_id, page } => {
            show_merchant(&bot, chat_id, merchant_id, &state, page, Some(message.id)).await?;
        }
        CallbackAction::BrowseSource { source_id, page } => {
            show_source(&bot, chat_id, source_id, &state, page, Some(message.id)).await?;
        }
        CallbackAction::Subscribe(target) => {
            match state.accounts.subscribe(user_id, target, Utc::now()).await {
                Ok(_) => {
                    send_plain(
                        &bot,
                        chat_id,
                        format!(
                            "已订阅{}。\n补货时会通过私信通知，可用 /subscriptions 管理。",
                            target_label(target)
                        ),
                    )
                    .await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        CallbackAction::SetEnabled {
            subscription_id,
            enabled,
            page,
        } => {
            match state
                .accounts
                .set_subscription_enabled(user_id, subscription_id, enabled, Utc::now())
                .await
            {
                Ok(()) => {
                    show_subscriptions(&bot, chat_id, user_id, &state, page, Some(message.id))
                        .await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        CallbackAction::Unsubscribe {
            subscription_id,
            page,
        } => {
            match state
                .accounts
                .delete_subscription(user_id, subscription_id, Utc::now())
                .await
            {
                Ok(()) => {
                    show_subscriptions(&bot, chat_id, user_id, &state, page, Some(message.id))
                        .await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
    }
    Ok(())
}

const BOT_MENU_PAGE_SIZE: usize = 20;

fn page_navigation_row(
    prefix: &str,
    page: usize,
    pages: usize,
) -> Option<Vec<InlineKeyboardButton>> {
    if pages <= 1 {
        return None;
    }
    let mut row = Vec::new();
    if page > 1 {
        row.push(InlineKeyboardButton::callback(
            "上一页",
            format!("{prefix}:{}", page - 1),
        ));
    }
    if page < pages {
        row.push(InlineKeyboardButton::callback(
            "下一页",
            format!("{prefix}:{}", page + 1),
        ));
    }
    (!row.is_empty()).then_some(row)
}

async fn show_browse_root(
    bot: &Bot,
    chat_id: ChatId,
    state: &AppState,
    requested_page: usize,
    message_id: Option<MessageId>,
) -> HandlerResult {
    let merchants = state.accounts.store().list_enabled_merchants().await?;
    if merchants.is_empty() {
        send_plain(bot, chat_id, "目前没有可用商家。").await?;
        return Ok(());
    }

    let pages = merchants.len().div_ceil(BOT_MENU_PAGE_SIZE);
    let (page, start, end) = page_bounds(merchants.len(), requested_page, BOT_MENU_PAGE_SIZE);
    let mut rows = Vec::new();
    for merchant in &merchants[start..end] {
        rows.push(vec![InlineKeyboardButton::callback(
            clip(&merchant.name, 48),
            format!("browse:m:{}", merchant.id),
        )]);
    }
    if let Some(row) = page_navigation_row("browse:root", page, pages) {
        rows.push(row);
    }
    rows.push(vec![InlineKeyboardButton::callback(
        "我的订阅",
        "browse:subs",
    )]);
    let mut text = format!("选择商家查看品类和商品（共 {} 个）：", merchants.len());
    if pages > 1 {
        text.push_str(&format!("\n第 {page}/{pages} 页"));
    }
    send_menu(bot, chat_id, text, rows, message_id).await?;
    Ok(())
}

async fn show_merchant(
    bot: &Bot,
    chat_id: ChatId,
    merchant_id: i64,
    state: &AppState,
    requested_page: usize,
    message_id: Option<MessageId>,
) -> HandlerResult {
    let merchants = state.accounts.store().list_enabled_merchants().await?;
    let Some(merchant_index) = merchants
        .iter()
        .position(|merchant| merchant.id == merchant_id)
    else {
        send_plain(bot, chat_id, "该商家已不可用，请重新 /browse。").await?;
        return Ok(());
    };
    let merchant = &merchants[merchant_index];
    let root_page = merchant_index / BOT_MENU_PAGE_SIZE + 1;
    let sources = state
        .accounts
        .store()
        .list_enabled_sources(merchant_id)
        .await?;

    let mut rows = vec![vec![InlineKeyboardButton::callback(
        "订阅整个商家",
        format!("sub:merchant:{merchant_id}"),
    )]];
    let pages = sources.len().div_ceil(BOT_MENU_PAGE_SIZE).max(1);
    let (page, start, end) = page_bounds(sources.len(), requested_page, BOT_MENU_PAGE_SIZE);
    for source in &sources[start..end] {
        rows.push(vec![InlineKeyboardButton::callback(
            format!("品类 · {}", clip(&source.label, 40)),
            format!("browse:s:{}", source.id),
        )]);
    }
    if let Some(row) = page_navigation_row(&format!("browse:m:{merchant_id}"), page, pages) {
        rows.push(row);
    }
    rows.push(vec![
        InlineKeyboardButton::callback("返回商家列表", format!("browse:root:{root_page}")),
        InlineKeyboardButton::callback("我的订阅", "browse:subs"),
    ]);

    let mut text = format!(
        "商家：{}\n点击品类查看商品和状态，也可以直接订阅整个商家。",
        merchant.name
    );
    if pages > 1 {
        text.push_str(&format!(
            "\n第 {page}/{pages} 页，共 {} 个品类。",
            sources.len()
        ));
    }
    send_menu(bot, chat_id, text, rows, message_id).await?;
    Ok(())
}

async fn show_source(
    bot: &Bot,
    chat_id: ChatId,
    source_id: i64,
    state: &AppState,
    requested_page: usize,
    message_id: Option<MessageId>,
) -> HandlerResult {
    let Some(detail) = state
        .accounts
        .store()
        .enabled_source_detail(source_id)
        .await?
    else {
        send_plain(bot, chat_id, "该品类已不可用，请重新 /browse。").await?;
        return Ok(());
    };
    let all_offers = state
        .accounts
        .store()
        .list_offers_for_source(source_id)
        .await?;
    let offers: Vec<OfferOption> = all_offers
        .into_iter()
        .filter(|offer| offer.active)
        .collect();
    let pages = offers.len().div_ceil(BOT_MENU_PAGE_SIZE).max(1);
    let (page, start, end) = page_bounds(offers.len(), requested_page, BOT_MENU_PAGE_SIZE);

    let mut text = format!(
        "{} / {}\n\n当前确认状态（数据源异常时可能已过期）：\n",
        detail.merchant_name, detail.label
    );
    if offers.is_empty() {
        text.push_str("暂无已识别的商品。\n");
    } else {
        for offer in &offers[start..end] {
            text.push_str(&format_offer_line(offer));
        }
        if pages > 1 {
            text.push_str(&format!(
                "第 {page}/{pages} 页，共 {} 个商品。\n",
                offers.len()
            ));
        }
    }

    let mut rows = vec![vec![InlineKeyboardButton::callback(
        "订阅该品类",
        format!("sub:source:{source_id}"),
    )]];
    for offer in &offers[start..end] {
        rows.push(vec![InlineKeyboardButton::callback(
            format!(
                "订阅 · {} [{}]",
                clip(&offer.name, 32),
                short_stock_label(&offer.stock_state)
            ),
            format!("sub:offer:{}", offer.id),
        )]);
    }
    if let Some(row) = page_navigation_row(&format!("browse:s:{source_id}"), page, pages) {
        rows.push(row);
    }
    rows.push(vec![
        InlineKeyboardButton::callback("返回商家", format!("browse:m:{}", detail.merchant_id)),
        InlineKeyboardButton::callback("我的订阅", "browse:subs"),
    ]);
    send_menu(bot, chat_id, text, rows, message_id).await?;
    Ok(())
}

async fn show_subscriptions(
    bot: &Bot,
    chat_id: ChatId,
    user_id: i64,
    state: &AppState,
    requested_page: usize,
    message_id: Option<MessageId>,
) -> HandlerResult {
    let subscriptions = state.accounts.list_subscriptions(user_id).await?;
    if subscriptions.is_empty() {
        send_menu(
            bot,
            chat_id,
            "你还没有订阅。",
            vec![vec![InlineKeyboardButton::callback(
                "浏览商家",
                "browse:root",
            )]],
            message_id,
        )
        .await?;
        return Ok(());
    }

    let pages = subscriptions.len().div_ceil(BOT_MENU_PAGE_SIZE).max(1);
    let (page, start, end) = page_bounds(subscriptions.len(), requested_page, BOT_MENU_PAGE_SIZE);
    let mut text = if pages > 1 {
        format!(
            "你的订阅（第 {page}/{pages} 页，共 {} 条）：\n",
            subscriptions.len()
        )
    } else {
        String::from("你的订阅：\n")
    };
    let mut rows = Vec::new();
    for subscription in &subscriptions[start..end] {
        text.push_str(&format_subscription_line(subscription));
        rows.push(vec![
            InlineKeyboardButton::callback(
                if subscription.enabled {
                    "暂停"
                } else {
                    "恢复"
                },
                format!(
                    "{}:{}:{}",
                    if subscription.enabled {
                        "pause"
                    } else {
                        "resume"
                    },
                    subscription.id,
                    page
                ),
            ),
            InlineKeyboardButton::callback("取消", format!("unsub:{}:{}", subscription.id, page)),
        ]);
    }
    if let Some(row) = page_navigation_row("browse:subs", page, pages) {
        rows.push(row);
    }
    rows.push(vec![InlineKeyboardButton::callback(
        "浏览商家",
        "browse:root",
    )]);
    send_menu(bot, chat_id, text, rows, message_id).await?;
    Ok(())
}

async fn send_menu(
    bot: &Bot,
    chat_id: ChatId,
    text: impl Into<String>,
    rows: Vec<Vec<InlineKeyboardButton>>,
    message_id: Option<MessageId>,
) -> Result<(), teloxide::RequestError> {
    let text = clip(&text.into(), 3_900);
    let markup = InlineKeyboardMarkup::new(rows);
    let _permit = match BOT_SEND_GATE.get() {
        Some(gate) => Some(gate.enter(chat_id.0).await),
        None => None,
    };
    let result = match message_id {
        Some(message_id) => match bot
            .edit_message_text(chat_id, message_id, text.clone())
            .reply_markup(markup.clone())
            .await
        {
            Ok(_) => Ok(()),
            Err(teloxide::RequestError::Api(teloxide::ApiError::MessageNotModified)) => Ok(()),
            Err(error @ teloxide::RequestError::RetryAfter(_)) => Err(error),
            Err(_) => bot
                .send_message(chat_id, text)
                .reply_markup(markup)
                .await
                .map(|_| ()),
        },
        None => bot
            .send_message(chat_id, text)
            .reply_markup(markup)
            .await
            .map(|_| ()),
    };
    match result {
        Ok(()) => Ok(()),
        Err(teloxide::RequestError::RetryAfter(seconds)) => {
            if let Some(gate) = BOT_SEND_GATE.get() {
                gate.penalize(chat_id.0, seconds.duration()).await;
            }
            Err(teloxide::RequestError::RetryAfter(seconds))
        }
        Err(error) => Err(error),
    }
}

async fn send_plain(
    bot: &Bot,
    chat_id: ChatId,
    text: impl Into<String>,
) -> Result<(), teloxide::RequestError> {
    let text = clip(&text.into(), 3_900);
    let _permit = match BOT_SEND_GATE.get() {
        Some(gate) => Some(gate.enter(chat_id.0).await),
        None => None,
    };
    match bot.send_message(chat_id, text).await {
        Ok(_message) => Ok(()),
        Err(teloxide::RequestError::RetryAfter(seconds)) => {
            if let Some(gate) = BOT_SEND_GATE.get() {
                gate.penalize(chat_id.0, seconds.duration()).await;
            }
            Err(teloxide::RequestError::RetryAfter(seconds))
        }
        Err(error) => Err(error),
    }
}

fn format_offer_line(offer: &OfferOption) -> String {
    let quantity = offer
        .stock_quantity
        .map(|quantity| format!("，数量 {quantity}"))
        .unwrap_or_default();
    let verified = offer
        .last_verified_at
        .map(format_time)
        .unwrap_or_else(|| "尚无明确确认".to_owned());
    format!(
        "#{} {} — {}（{}）{}\n",
        offer.id,
        clip(&offer.name, 80),
        stock_label(&offer.stock_state),
        verified,
        quantity
    )
}

fn format_subscription_line(subscription: &SubscriptionItem) -> String {
    let status = if !subscription.enabled {
        "已暂停"
    } else if subscription.available {
        "启用中"
    } else {
        "目标不可用"
    };
    format!(
        "#{} {} — {}\n",
        subscription.id,
        clip(&subscription.target_title, 80),
        status
    )
}

fn stock_label(state: &str) -> &'static str {
    match state {
        "in_stock" => "有货",
        "out_of_stock" => "缺货",
        _ => "未知",
    }
}

fn short_stock_label(state: &str) -> &'static str {
    match state {
        "in_stock" => "有货",
        "out_of_stock" => "缺货",
        _ => "未知",
    }
}

fn target_label(target: SubscriptionTarget) -> String {
    match target {
        SubscriptionTarget::Merchant(id) => format!("商家 #{id}"),
        SubscriptionTarget::Source(id) => format!("品类 #{id}"),
        SubscriptionTarget::Offer(id) => format!("商品 #{id}"),
    }
}

const ADMIN_MERCHANT_PAGE_SIZE: usize = 30;
const ADMIN_SOURCE_PAGE_SIZE: usize = 20;
const ADMIN_CHANNEL_PAGE_SIZE: usize = 20;

fn parse_admin_page_argument(argument: Option<&str>) -> Option<usize> {
    match argument {
        None => Some(1),
        Some(value) => value.parse::<usize>().ok().filter(|page| *page > 0),
    }
}

fn page_bounds(total: usize, requested_page: usize, page_size: usize) -> (usize, usize, usize) {
    let pages = total.div_ceil(page_size).max(1);
    let page = requested_page.clamp(1, pages);
    let start = (page - 1) * page_size;
    let end = (start + page_size).min(total);
    (page, start, end)
}

fn format_merchant_list(
    merchants: &[tgmo_core::store::MerchantSummary],
    requested_page: usize,
) -> String {
    if merchants.is_empty() {
        return "还没有商家。使用 /admin add_whmcs 添加。".to_owned();
    }
    let pages = merchants.len().div_ceil(ADMIN_MERCHANT_PAGE_SIZE);
    let (page, start, end) = page_bounds(merchants.len(), requested_page, ADMIN_MERCHANT_PAGE_SIZE);
    let mut text = format!(
        "商家（UTC）· 第 {page}/{pages} 页 · 共 {} 个：\n",
        merchants.len()
    );
    for merchant in &merchants[start..end] {
        text.push_str(&format!(
            "#{} {} | {} | {} | 数据源 {} | {}\n",
            merchant.id,
            merchant.slug,
            clip(&merchant.name, 60),
            merchant.adapter_key,
            merchant.source_count,
            if merchant.enabled { "启用" } else { "停用" }
        ));
    }
    if page > 1 {
        text.push_str(&format!("上一页：/admin merchants {}\n", page - 1));
    }
    if page < pages {
        text.push_str(&format!("下一页：/admin merchants {}\n", page + 1));
    }
    text
}

fn format_source_health(
    sources: &[tgmo_core::store::SourceSummary],
    requested_page: usize,
) -> String {
    if sources.is_empty() {
        return "还没有数据源。".to_owned();
    }
    let pages = sources.len().div_ceil(ADMIN_SOURCE_PAGE_SIZE);
    let (page, start, end) = page_bounds(sources.len(), requested_page, ADMIN_SOURCE_PAGE_SIZE);
    let mut text = format!(
        "数据源健康（UTC）· 第 {page}/{pages} 页 · 共 {} 个：\n",
        sources.len()
    );
    for source in &sources[start..end] {
        text.push_str(&format!(
            "#{} {}/{} | {} | {} | 间隔 {}s | failures {} | 最近成功 {} | 错误 {}\n",
            source.id,
            clip(&source.merchant_name, 40),
            clip(&source.label, 40),
            source.health,
            if source.enabled { "启用" } else { "停用" },
            source.interval_seconds,
            source.consecutive_failures,
            source
                .last_success_at
                .map(format_time)
                .unwrap_or_else(|| "从未".to_owned()),
            source.last_error_kind.as_deref().unwrap_or("无")
        ));
    }
    if page > 1 {
        text.push_str(&format!("上一页：/admin sources {}\n", page - 1));
    }
    if page < pages {
        text.push_str(&format!("下一页：/admin sources {}\n", page + 1));
    }
    text
}

async fn format_admin_status(state: &AppState, actor_user_id: i64) -> Result<String, ServiceError> {
    let merchants = state.accounts.admin_list_merchants(actor_user_id).await?;
    let sources = state.accounts.admin_source_health(actor_user_id).await?;
    let channels = state.accounts.admin_list_channels(actor_user_id).await?;
    let queue = state.accounts.admin_queue_stats(actor_user_id).await?;
    let merchants_enabled = merchants.iter().filter(|merchant| merchant.enabled).count();
    let sources_enabled = sources.iter().filter(|source| source.enabled).count();
    let mut healthy = 0;
    let mut degraded = 0;
    let mut blocked = 0;
    let mut unknown = 0;
    for source in &sources {
        match source.health.as_str() {
            "healthy" => healthy += 1,
            "degraded" => degraded += 1,
            "blocked" => blocked += 1,
            _ => unknown += 1,
        }
    }
    let oldest = queue
        .oldest_pending_at
        .map(format_time)
        .unwrap_or_else(|| "无".to_owned());
    Ok(format!(
        "TGMO 状态（版本 {}）\n商家：{}（启用 {}，停用 {}）\n数据源：{}（启用 {}）\n健康：healthy {} / degraded {} / blocked {} / unknown {}\n频道绑定：{}\n投递：待发送 {} / 发送中 {} / 死信 {} / 已取消 {}\n管理员告警：待发送 {} / 发送中 {} / 死信 {}\n最早待发送：{}",
        env!("CARGO_PKG_VERSION"),
        merchants.len(),
        merchants_enabled,
        merchants.len() - merchants_enabled,
        sources.len(),
        sources_enabled,
        healthy,
        degraded,
        blocked,
        unknown,
        channels.len(),
        queue.pending,
        queue.sending,
        queue.dead,
        queue.canceled,
        queue.admin_alerts_pending,
        queue.admin_alerts_sending,
        queue.admin_alerts_dead,
        oldest,
    ))
}

fn format_test_source_result(output: &AdapterOutput) -> String {
    let mut text = format!("数据源试运行结果\n识别商品：{} 个\n", output.offers.len());
    for offer in output.offers.iter().take(5) {
        let quantity = offer
            .stock_quantity
            .map(|quantity| format!("，数量 {quantity}"))
            .unwrap_or_default();
        let price = offer
            .attributes
            .get("price_text")
            .and_then(|value| value.as_str())
            .map(|price| format!("，价格 {}", clip(price, 40)))
            .unwrap_or_default();
        text.push_str(&format!(
            "#{} {} — {}{}{}\n",
            clip(&offer.external_id, 40),
            clip(&offer.name, 60),
            stock_label(offer.stock_state.as_str()),
            quantity,
            price,
        ));
    }
    if output.offers.len() > 5 {
        text.push_str("（仅显示前 5 个商品）\n");
    }
    if !output.warnings.is_empty() {
        text.push_str(&format!("警告：{} 条\n", output.warnings.len()));
        for warning in output.warnings.iter().take(3) {
            text.push_str(&format!("- {}\n", clip(warning, 200)));
        }
        if output.warnings.len() > 3 {
            text.push_str("（仅显示前 3 条警告）\n");
        }
    }
    text.push_str("未创建商家、数据源或投递。");
    text
}

fn format_channel_bindings(
    bindings: &[tgmo_core::store::ChannelBindingSummary],
    requested_page: usize,
) -> String {
    if bindings.is_empty() {
        return "还没有频道绑定。先手动创建频道、把 Bot 设为有发帖权限的管理员，再用 /admin bind_channel 绑定。".to_owned();
    }
    let pages = bindings.len().div_ceil(ADMIN_CHANNEL_PAGE_SIZE);
    let (page, start, end) = page_bounds(bindings.len(), requested_page, ADMIN_CHANNEL_PAGE_SIZE);
    let mut text = format!(
        "频道绑定 · 第 {page}/{pages} 页 · 共 {} 条：\n",
        bindings.len()
    );
    for binding in &bindings[start..end] {
        text.push_str(&format!(
            "#{} 频道 {}({}) | {} | {} → {}\n",
            binding.binding_id,
            binding.channel_chat_id,
            if binding.channel_enabled && binding.permission_ok {
                "可发帖"
            } else {
                "已暂停，需检查 Bot 权限后 /admin enable_channel"
            },
            clip(&binding.title, 40),
            binding.target_kind,
            clip(&binding.target_title, 60)
        ));
    }
    if page > 1 {
        text.push_str(&format!("上一页：/admin channels {}\n", page - 1));
    }
    if page < pages {
        text.push_str(&format!("下一页：/admin channels {}\n", page + 1));
    }
    text.push_str("使用 /admin unbind <绑定ID> 解除单个绑定。");
    text
}

fn format_time(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%d %H:%M UTC").to_string()
}

fn clip(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn service_error_text(error: ServiceError) -> String {
    match error {
        ServiceError::Unauthorized => "你没有权限执行管理员操作。".to_owned(),
        ServiceError::InvalidInput(message) => format!("输入有误：{message}"),
        ServiceError::AlreadyExists(message) => format!("已存在：{message}"),
        ServiceError::NotFound(message) => format!("未找到：{message}"),
        ServiceError::Internal(error) => {
            tracing::error!(error = %error, "internal service error");
            "服务暂时不可用，请稍后再试。".to_owned()
        }
    }
}

fn parse_command<'a>(text: &'a str, bot_username: Option<&str>) -> Option<(String, &'a str)> {
    let trimmed = text.trim();
    let (first, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((first, rest)) => (first, rest.trim()),
        None => (trimmed, ""),
    };
    let command = first.strip_prefix('/')?;
    let (command, addressed_to) = match command.split_once('@') {
        Some((command, addressed_to)) => (command, Some(addressed_to)),
        None => (command, None),
    };
    if let Some(addressed_to) = addressed_to {
        let expected = bot_username?;
        if addressed_to.is_empty() || !addressed_to.eq_ignore_ascii_case(expected) {
            return None;
        }
    }
    if command.is_empty() {
        None
    } else {
        Some((command.to_ascii_lowercase(), rest))
    }
}

fn parse_single_id(args: &str) -> Option<i64> {
    let mut parts = args.split_whitespace();
    let id = parse_positive_id(parts.next()?)?;
    if parts.next().is_some() {
        None
    } else {
        Some(id)
    }
}

fn parse_positive_id(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok().filter(|id| *id > 0)
}

fn parse_channel_id(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok().filter(|id| *id < 0)
}

fn parse_target_args(args: &str) -> Option<SubscriptionTarget> {
    let mut parts = args.split_whitespace();
    let kind = parts.next()?.to_ascii_lowercase();
    let id = parse_positive_id(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    target_from_kind(&kind, id)
}

fn target_from_kind(kind: &str, id: i64) -> Option<SubscriptionTarget> {
    match kind {
        "merchant" => Some(SubscriptionTarget::Merchant(id)),
        "source" | "category" => Some(SubscriptionTarget::Source(id)),
        "offer" => Some(SubscriptionTarget::Offer(id)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallbackAction {
    BrowseRoot {
        page: usize,
    },
    ViewSubscriptions {
        page: usize,
    },
    BrowseMerchant {
        merchant_id: i64,
        page: usize,
    },
    BrowseSource {
        source_id: i64,
        page: usize,
    },
    Subscribe(SubscriptionTarget),
    SetEnabled {
        subscription_id: i64,
        enabled: bool,
        page: usize,
    },
    Unsubscribe {
        subscription_id: i64,
        page: usize,
    },
}

fn parse_callback_action(data: &str) -> Option<CallbackAction> {
    let parts = data.split(':').collect::<Vec<_>>();
    match parts.as_slice() {
        ["browse", "root"] => Some(CallbackAction::BrowseRoot { page: 1 }),
        ["browse", "root", page] => Some(CallbackAction::BrowseRoot {
            page: parse_callback_page(page)?,
        }),
        ["browse", "subs"] => Some(CallbackAction::ViewSubscriptions { page: 1 }),
        ["browse", "subs", page] => Some(CallbackAction::ViewSubscriptions {
            page: parse_callback_page(page)?,
        }),
        ["browse", "m", id] => Some(CallbackAction::BrowseMerchant {
            merchant_id: parse_positive_id(id)?,
            page: 1,
        }),
        ["browse", "m", id, page] => Some(CallbackAction::BrowseMerchant {
            merchant_id: parse_positive_id(id)?,
            page: parse_callback_page(page)?,
        }),
        ["browse", "s", id] => Some(CallbackAction::BrowseSource {
            source_id: parse_positive_id(id)?,
            page: 1,
        }),
        ["browse", "s", id, page] => Some(CallbackAction::BrowseSource {
            source_id: parse_positive_id(id)?,
            page: parse_callback_page(page)?,
        }),
        ["sub", kind, id] => Some(CallbackAction::Subscribe(target_from_kind(
            kind,
            parse_positive_id(id)?,
        )?)),
        ["pause", id] => Some(CallbackAction::SetEnabled {
            subscription_id: parse_positive_id(id)?,
            enabled: false,
            page: 1,
        }),
        ["pause", id, page] => Some(CallbackAction::SetEnabled {
            subscription_id: parse_positive_id(id)?,
            enabled: false,
            page: parse_callback_page(page)?,
        }),
        ["resume", id] => Some(CallbackAction::SetEnabled {
            subscription_id: parse_positive_id(id)?,
            enabled: true,
            page: 1,
        }),
        ["resume", id, page] => Some(CallbackAction::SetEnabled {
            subscription_id: parse_positive_id(id)?,
            enabled: true,
            page: parse_callback_page(page)?,
        }),
        ["unsub", id] => Some(CallbackAction::Unsubscribe {
            subscription_id: parse_positive_id(id)?,
            page: 1,
        }),
        ["unsub", id, page] => Some(CallbackAction::Unsubscribe {
            subscription_id: parse_positive_id(id)?,
            page: parse_callback_page(page)?,
        }),
        _ => None,
    }
}

fn parse_callback_page(raw: &str) -> Option<usize> {
    raw.parse::<usize>()
        .ok()
        .filter(|page| (1..=100_000).contains(page))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tgmo_core::{adapters::ParsedOffer, domain::StockState};

    use super::*;

    #[test]
    fn parses_commands_and_strips_bot_username() {
        assert_eq!(
            parse_command("/start@ExampleBot", Some("examplebot")),
            Some(("start".to_owned(), ""))
        );
        assert_eq!(
            parse_command(
                "/ADMIN add_whmcs example https://example.test Example",
                Some("examplebot")
            ),
            Some((
                "admin".to_owned(),
                "add_whmcs example https://example.test Example"
            ))
        );
        assert_eq!(
            parse_command("/start@OtherBot", Some("examplebot")),
            None,
            "a command addressed to another bot must be ignored"
        );
        assert_eq!(
            parse_command("/start@", Some("examplebot")),
            None,
            "an empty username suffix must not fall back to a broadcast command"
        );
        assert_eq!(
            parse_command("/start@ExampleBot", None),
            None,
            "without a known username, addressed commands are not accepted"
        );
        assert_eq!(parse_command("not a command", Some("examplebot")), None);
    }

    #[test]
    fn parses_subscription_targets() {
        assert_eq!(
            parse_target_args("merchant 12"),
            Some(SubscriptionTarget::Merchant(12))
        );
        assert_eq!(
            parse_target_args("category 7"),
            Some(SubscriptionTarget::Source(7))
        );
        assert_eq!(
            parse_target_args("offer 9"),
            Some(SubscriptionTarget::Offer(9))
        );
        assert_eq!(parse_target_args("offer 0"), None);
        assert_eq!(parse_target_args("offer 9 extra"), None);
    }

    #[test]
    fn callback_data_is_strictly_parsed() {
        assert_eq!(
            parse_callback_action("browse:root"),
            Some(CallbackAction::BrowseRoot { page: 1 })
        );
        assert_eq!(
            parse_callback_action("browse:m:42"),
            Some(CallbackAction::BrowseMerchant {
                merchant_id: 42,
                page: 1
            })
        );
        assert_eq!(
            parse_callback_action("sub:offer:7"),
            Some(CallbackAction::Subscribe(SubscriptionTarget::Offer(7)))
        );
        assert_eq!(
            parse_callback_action("pause:3"),
            Some(CallbackAction::SetEnabled {
                subscription_id: 3,
                enabled: false,
                page: 1
            })
        );
        assert_eq!(
            parse_callback_action("resume:3"),
            Some(CallbackAction::SetEnabled {
                subscription_id: 3,
                enabled: true,
                page: 1
            })
        );
        assert_eq!(
            parse_callback_action("browse:root:3"),
            Some(CallbackAction::BrowseRoot { page: 3 })
        );
        assert_eq!(
            parse_callback_action("browse:subs:2"),
            Some(CallbackAction::ViewSubscriptions { page: 2 })
        );
        assert_eq!(
            parse_callback_action("browse:m:42:2"),
            Some(CallbackAction::BrowseMerchant {
                merchant_id: 42,
                page: 2
            })
        );
        assert_eq!(
            parse_callback_action("browse:s:9:2"),
            Some(CallbackAction::BrowseSource {
                source_id: 9,
                page: 2
            })
        );
        assert_eq!(
            parse_callback_action("pause:3:2"),
            Some(CallbackAction::SetEnabled {
                subscription_id: 3,
                enabled: false,
                page: 2
            })
        );
        assert_eq!(
            parse_callback_action("unsub:3:2"),
            Some(CallbackAction::Unsubscribe {
                subscription_id: 3,
                page: 2
            })
        );
        assert_eq!(parse_callback_action("sub:merchant:-1"), None);
        assert_eq!(parse_callback_action("admin:nuke"), None);
        assert_eq!(parse_callback_action("browse:root:0"), None);
        assert_eq!(parse_callback_action("browse:root:first"), None);
    }

    #[test]
    fn channel_ids_must_be_negative_numeric_ids() {
        assert_eq!(parse_channel_id("-1001234567890"), Some(-1_001_234_567_890));
        assert_eq!(parse_channel_id("1001234567890"), None);
        assert_eq!(parse_channel_id("@public_channel"), None);
    }

    #[test]
    fn update_rate_gate_limits_each_user_independently() {
        let gate = UpdateRateGate::new(Duration::from_secs(60));
        assert!(gate.allow(1001));
        assert!(!gate.allow(1001));
        assert!(gate.allow(1002));
    }

    #[tokio::test]
    async fn bot_send_gate_paces_replies_to_the_same_chat() {
        let mut notifier = tgmo_core::config::Config::for_tests("postgres://unused/test").notifier;
        notifier.min_interval_ms = 0;
        notifier.per_chat_interval_ms = 100;
        let gate = BotSendGate::new(&notifier);
        let started = Instant::now();
        let first = gate.enter(1001).await;
        drop(first);
        let second = gate.enter(1001).await;
        assert!(
            started.elapsed() >= Duration::from_millis(90),
            "second reply to the same chat was not paced"
        );
        drop(second);
    }

    #[test]
    fn test_source_result_formats_offers_and_warnings() {
        let output = AdapterOutput {
            offers: vec![ParsedOffer {
                external_id: "101".to_owned(),
                name: "Alpha VPS".to_owned(),
                url: Url::parse("https://merchant.example/store/alpha").unwrap(),
                stock_state: StockState::InStock,
                stock_quantity: Some(2),
                attributes: json!({"price_text": "$5.00 USD"}),
            }],
            warnings: vec!["one warning".to_owned()],
        };
        let text = format_test_source_result(&output);
        assert!(text.contains("识别商品：1 个"));
        assert!(text.contains("Alpha VPS — 有货，数量 2，价格 $5.00 USD"));
        assert!(text.contains("警告：1 条"));
        assert!(text.contains("未创建商家、数据源或投递"));
    }

    #[test]
    fn admin_list_page_arguments_are_positive_integers() {
        assert_eq!(parse_admin_page_argument(None), Some(1));
        assert_eq!(parse_admin_page_argument(Some("2")), Some(2));
        assert_eq!(parse_admin_page_argument(Some("0")), None);
        assert_eq!(parse_admin_page_argument(Some("-1")), None);
        assert_eq!(parse_admin_page_argument(Some("first")), None);
    }

    #[test]
    fn admin_lists_paginate_and_clamp_out_of_range_pages() {
        let merchants: Vec<_> = (1..=35)
            .map(|id| tgmo_core::store::MerchantSummary {
                id,
                slug: format!("slug-{id}"),
                name: format!("Merchant {id}"),
                adapter_key: "whmcs".to_owned(),
                enabled: true,
                source_count: 1,
            })
            .collect();
        let first = format_merchant_list(&merchants, 1);
        assert!(first.contains("第 1/2 页"));
        assert!(first.contains("#30 slug-30"));
        assert!(!first.contains("slug-31"));
        assert!(first.contains("下一页：/admin merchants 2"));
        assert!(!first.contains("上一页"));
        let second = format_merchant_list(&merchants, 2);
        assert!(second.contains("第 2/2 页"));
        assert!(second.contains("#31 slug-31"));
        assert!(second.contains("#35 slug-35"));
        assert!(!second.contains("slug-1 "));
        assert!(second.contains("上一页：/admin merchants 1"));
        assert!(!second.contains("下一页"));
        assert!(format_merchant_list(&merchants, 99).contains("第 2/2 页"));

        let sources: Vec<_> = (1..=25)
            .map(|id| tgmo_core::store::SourceSummary {
                id,
                merchant_id: id,
                merchant_name: format!("Merchant {id}"),
                url: format!("https://merchant.example/source-{id}"),
                label: format!("label-{id}"),
                interval_seconds: 300,
                jitter_seconds: 30,
                health: "healthy".to_owned(),
                enabled: true,
                last_attempt_at: None,
                last_success_at: None,
                consecutive_failures: 0,
                last_error_kind: None,
            })
            .collect();
        let source_page = format_source_health(&sources, 2);
        assert!(source_page.contains("第 2/2 页"));
        assert!(source_page.contains("#21 Merchant 21/label-21"));
        assert!(!source_page.contains("#20 Merchant"));
        assert!(source_page.contains("上一页：/admin sources 1"));
        assert!(!source_page.contains("下一页"));

        let bindings: Vec<_> = (1..=21)
            .map(|id| tgmo_core::store::ChannelBindingSummary {
                binding_id: id,
                channel_chat_id: -1_000_000_000_000 - id,
                title: format!("Channel {id}"),
                channel_enabled: true,
                permission_ok: true,
                target_kind: "merchant".to_owned(),
                target_title: format!("Merchant {id}"),
            })
            .collect();
        let channel_page = format_channel_bindings(&bindings, 2);
        assert!(channel_page.contains("第 2/2 页"));
        assert!(channel_page.contains("#21 频道"));
        assert!(!channel_page.contains("#20 频道"));
        assert!(channel_page.contains("上一页：/admin channels 1"));
        assert!(!channel_page.contains("下一页"));

        assert!(format_merchant_list(&[], 1).contains("还没有商家"));
        assert!(format_source_health(&[], 1).contains("还没有数据源"));
        assert!(format_channel_bindings(&[], 1).contains("还没有频道绑定"));
    }
}

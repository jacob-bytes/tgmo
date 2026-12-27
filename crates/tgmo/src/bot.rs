use std::{
    collections::HashMap,
    error::Error,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use teloxide::{
    dptree,
    payloads::SendMessageSetters,
    prelude::*,
    types::{CallbackQuery, InlineKeyboardButton, InlineKeyboardMarkup},
};
use tgmo_core::{
    accounts::{AccountsService, ServiceError},
    config::NotifierConfig,
    domain::SubscriptionTarget,
    notify::SendRateLimiter,
    store::{OfferOption, SubscriptionItem},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};

use crate::verifier::TeloxideChannelVerifier;

type HandlerResult = Result<(), Box<dyn Error + Send + Sync>>;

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
/admin enable <slug>
/admin disable <slug>
/admin merchants
/admin sources
/admin queue
/admin bind_channel <频道数字ID> <merchant|category|offer> <目标ID>
/admin unbind <绑定ID>
/admin channels
/admin enable_channel <频道数字ID>

示例：
/admin add_whmcs example https://cloud.example/store Example Cloud
/admin bind_channel -1001234567890 merchant 1
只允许添加已受支持的 whmcs 适配器；非公开目标会被拒绝。
绑定频道前，必须先把 Bot 设为该频道的管理员并授予发帖权限。";

struct AppState {
    accounts: AccountsService,
    bot_username: Option<String>,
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

pub async fn run(accounts: AccountsService, notifier: &NotifierConfig) -> anyhow::Result<()> {
    let token = std::env::var("TELEGRAM_BOT_TOKEN")
        .map_err(|_| anyhow::anyhow!("TELEGRAM_BOT_TOKEN is required for the bot process"))?;
    if token.trim().is_empty() {
        return Err(anyhow::anyhow!("TELEGRAM_BOT_TOKEN must not be empty"));
    }

    let bot = Bot::new(token);
    let me = bot.get_me().await?;
    tracing::info!(bot_username = ?me.username, "starting Telegram Bot");
    let _ = BOT_SEND_GATE.set(BotSendGate::new(notifier));
    let accounts =
        accounts.with_channel_verifier(Arc::new(TeloxideChannelVerifier::new(bot.clone(), me.id)));

    let state = Arc::new(AppState {
        accounts,
        bot_username: me.username.clone(),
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
            show_browse_root(&bot, chat_id, &state).await?;
        }
        "subscriptions" => {
            show_subscriptions(&bot, chat_id, user_id, &state).await?;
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
        "merchants" => match state.accounts.admin_list_merchants(actor_user_id).await {
            Ok(merchants) => {
                send_plain(bot, chat_id, format_merchant_list(&merchants)).await?;
            }
            Err(error) => {
                send_plain(bot, chat_id, service_error_text(error)).await?;
            }
        },
        "sources" => match state.accounts.admin_source_health(actor_user_id).await {
            Ok(sources) => {
                send_plain(bot, chat_id, format_source_health(&sources)).await?;
            }
            Err(error) => {
                send_plain(bot, chat_id, service_error_text(error)).await?;
            }
        },
        "channels" => match state.accounts.admin_list_channels(actor_user_id).await {
            Ok(bindings) => {
                send_plain(bot, chat_id, format_channel_bindings(&bindings)).await?;
            }
            Err(error) => {
                send_plain(bot, chat_id, service_error_text(error)).await?;
            }
        },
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
        CallbackAction::BrowseRoot => {
            show_browse_root(&bot, chat_id, &state).await?;
        }
        CallbackAction::ViewSubscriptions => {
            show_subscriptions(&bot, chat_id, user_id, &state).await?;
        }
        CallbackAction::BrowseMerchant(merchant_id) => {
            show_merchant(&bot, chat_id, merchant_id, &state).await?;
        }
        CallbackAction::BrowseSource(source_id) => {
            show_source(&bot, chat_id, source_id, &state).await?;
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
        } => {
            match state
                .accounts
                .set_subscription_enabled(user_id, subscription_id, enabled, Utc::now())
                .await
            {
                Ok(()) => {
                    show_subscriptions(&bot, chat_id, user_id, &state).await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
        CallbackAction::Unsubscribe(subscription_id) => {
            match state
                .accounts
                .delete_subscription(user_id, subscription_id, Utc::now())
                .await
            {
                Ok(()) => {
                    show_subscriptions(&bot, chat_id, user_id, &state).await?;
                }
                Err(error) => {
                    send_plain(&bot, chat_id, service_error_text(error)).await?;
                }
            }
        }
    }
    Ok(())
}

async fn show_browse_root(bot: &Bot, chat_id: ChatId, state: &AppState) -> HandlerResult {
    let merchants = state.accounts.store().list_enabled_merchants().await?;
    if merchants.is_empty() {
        send_plain(bot, chat_id, "目前没有可用商家。").await?;
        return Ok(());
    }

    let mut rows = Vec::new();
    for merchant in merchants.iter().take(20) {
        rows.push(vec![InlineKeyboardButton::callback(
            clip(&merchant.name, 48),
            format!("browse:m:{}", merchant.id),
        )]);
    }
    rows.push(vec![InlineKeyboardButton::callback(
        "我的订阅",
        "browse:subs",
    )]);
    let mut text = "选择商家查看品类和商品：".to_owned();
    if merchants.len() > 20 {
        text.push_str("\n（当前仅显示前 20 个商家）");
    }
    send_menu(bot, chat_id, text, rows).await?;
    Ok(())
}

async fn show_merchant(
    bot: &Bot,
    chat_id: ChatId,
    merchant_id: i64,
    state: &AppState,
) -> HandlerResult {
    let merchants = state.accounts.store().list_enabled_merchants().await?;
    let Some(merchant) = merchants
        .into_iter()
        .find(|merchant| merchant.id == merchant_id)
    else {
        send_plain(bot, chat_id, "该商家已不可用，请重新 /browse。").await?;
        return Ok(());
    };
    let sources = state
        .accounts
        .store()
        .list_enabled_sources(merchant_id)
        .await?;

    let mut rows = vec![vec![InlineKeyboardButton::callback(
        "订阅整个商家",
        format!("sub:merchant:{merchant_id}"),
    )]];
    for source in &sources {
        rows.push(vec![InlineKeyboardButton::callback(
            format!("品类 · {}", clip(&source.label, 40)),
            format!("browse:s:{}", source.id),
        )]);
    }
    rows.push(vec![
        InlineKeyboardButton::callback("返回商家列表", "browse:root"),
        InlineKeyboardButton::callback("我的订阅", "browse:subs"),
    ]);

    let text = format!(
        "商家：{}\n点击品类查看商品和状态，也可以直接订阅整个商家。",
        merchant.name
    );
    send_menu(bot, chat_id, text, rows).await?;
    Ok(())
}

async fn show_source(
    bot: &Bot,
    chat_id: ChatId,
    source_id: i64,
    state: &AppState,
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

    let mut text = format!(
        "{} / {}\n\n当前确认状态（数据源异常时可能已过期）：\n",
        detail.merchant_name, detail.label
    );
    if offers.is_empty() {
        text.push_str("暂无已识别的商品。\n");
    } else {
        for offer in offers.iter().take(20) {
            text.push_str(&format_offer_line(offer));
        }
        if offers.len() > 20 {
            text.push_str("（当前仅显示前 20 个商品）\n");
        }
    }

    let mut rows = vec![vec![InlineKeyboardButton::callback(
        "订阅该品类",
        format!("sub:source:{source_id}"),
    )]];
    for offer in offers.iter().take(20) {
        rows.push(vec![InlineKeyboardButton::callback(
            format!(
                "订阅 · {} [{}]",
                clip(&offer.name, 32),
                short_stock_label(&offer.stock_state)
            ),
            format!("sub:offer:{}", offer.id),
        )]);
    }
    rows.push(vec![
        InlineKeyboardButton::callback("返回商家", format!("browse:m:{}", detail.merchant_id)),
        InlineKeyboardButton::callback("我的订阅", "browse:subs"),
    ]);
    send_menu(bot, chat_id, text, rows).await?;
    Ok(())
}

async fn show_subscriptions(
    bot: &Bot,
    chat_id: ChatId,
    user_id: i64,
    state: &AppState,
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
        )
        .await?;
        return Ok(());
    }

    let mut text = String::from("你的订阅：\n");
    let mut rows = Vec::new();
    for subscription in subscriptions.iter().take(20) {
        text.push_str(&format_subscription_line(subscription));
        rows.push(vec![
            InlineKeyboardButton::callback(
                if subscription.enabled {
                    "暂停"
                } else {
                    "恢复"
                },
                format!(
                    "{}:{}",
                    if subscription.enabled {
                        "pause"
                    } else {
                        "resume"
                    },
                    subscription.id
                ),
            ),
            InlineKeyboardButton::callback("取消", format!("unsub:{}", subscription.id)),
        ]);
    }
    if subscriptions.len() > 20 {
        text.push_str("（当前仅显示前 20 条订阅）\n");
    }
    rows.push(vec![InlineKeyboardButton::callback(
        "浏览商家",
        "browse:root",
    )]);
    send_menu(bot, chat_id, text, rows).await?;
    Ok(())
}

async fn send_menu(
    bot: &Bot,
    chat_id: ChatId,
    text: impl Into<String>,
    rows: Vec<Vec<InlineKeyboardButton>>,
) -> Result<(), teloxide::RequestError> {
    let text = clip(&text.into(), 3_900);
    let _permit = match BOT_SEND_GATE.get() {
        Some(gate) => Some(gate.enter(chat_id.0).await),
        None => None,
    };
    match bot
        .send_message(chat_id, text)
        .reply_markup(InlineKeyboardMarkup::new(rows))
        .await
    {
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

fn format_merchant_list(merchants: &[tgmo_core::store::MerchantSummary]) -> String {
    if merchants.is_empty() {
        return "还没有商家。使用 /admin add_whmcs 添加。".to_owned();
    }
    let mut text = String::from("商家（UTC）：\n");
    for merchant in merchants.iter().take(30) {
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
    if merchants.len() > 30 {
        text.push_str("（仅显示前 30 个商家）\n");
    }
    text
}

fn format_source_health(sources: &[tgmo_core::store::SourceSummary]) -> String {
    if sources.is_empty() {
        return "还没有数据源。".to_owned();
    }
    let mut text = String::from("数据源健康（UTC）：\n");
    for source in sources.iter().take(20) {
        text.push_str(&format!(
            "#{} {}/{} | {} | {} | failures {} | 最近成功 {} | 错误 {}\n",
            source.id,
            clip(&source.merchant_name, 40),
            clip(&source.label, 40),
            source.health,
            if source.enabled { "启用" } else { "停用" },
            source.consecutive_failures,
            source
                .last_success_at
                .map(format_time)
                .unwrap_or_else(|| "从未".to_owned()),
            source.last_error_kind.as_deref().unwrap_or("无")
        ));
    }
    if sources.len() > 20 {
        text.push_str("（仅显示前 20 个数据源）\n");
    }
    text
}

fn format_channel_bindings(bindings: &[tgmo_core::store::ChannelBindingSummary]) -> String {
    if bindings.is_empty() {
        return "还没有频道绑定。先手动创建频道、把 Bot 设为有发帖权限的管理员，再用 /admin bind_channel 绑定。".to_owned();
    }
    let mut text = String::from("频道绑定：\n");
    for binding in bindings.iter().take(20) {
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
    if bindings.len() > 20 {
        text.push_str("（仅显示前 20 条频道绑定）\n");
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
    BrowseRoot,
    ViewSubscriptions,
    BrowseMerchant(i64),
    BrowseSource(i64),
    Subscribe(SubscriptionTarget),
    SetEnabled { subscription_id: i64, enabled: bool },
    Unsubscribe(i64),
}

fn parse_callback_action(data: &str) -> Option<CallbackAction> {
    let parts = data.split(':').collect::<Vec<_>>();
    match parts.as_slice() {
        ["browse", "root"] => Some(CallbackAction::BrowseRoot),
        ["browse", "subs"] => Some(CallbackAction::ViewSubscriptions),
        ["browse", "m", id] => Some(CallbackAction::BrowseMerchant(parse_positive_id(id)?)),
        ["browse", "s", id] => Some(CallbackAction::BrowseSource(parse_positive_id(id)?)),
        ["sub", kind, id] => Some(CallbackAction::Subscribe(target_from_kind(
            kind,
            parse_positive_id(id)?,
        )?)),
        ["pause", id] => Some(CallbackAction::SetEnabled {
            subscription_id: parse_positive_id(id)?,
            enabled: false,
        }),
        ["resume", id] => Some(CallbackAction::SetEnabled {
            subscription_id: parse_positive_id(id)?,
            enabled: true,
        }),
        ["unsub", id] => Some(CallbackAction::Unsubscribe(parse_positive_id(id)?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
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
            Some(CallbackAction::BrowseRoot)
        );
        assert_eq!(
            parse_callback_action("browse:m:42"),
            Some(CallbackAction::BrowseMerchant(42))
        );
        assert_eq!(
            parse_callback_action("sub:offer:7"),
            Some(CallbackAction::Subscribe(SubscriptionTarget::Offer(7)))
        );
        assert_eq!(
            parse_callback_action("pause:3"),
            Some(CallbackAction::SetEnabled {
                subscription_id: 3,
                enabled: false
            })
        );
        assert_eq!(
            parse_callback_action("resume:3"),
            Some(CallbackAction::SetEnabled {
                subscription_id: 3,
                enabled: true
            })
        );
        assert_eq!(parse_callback_action("sub:merchant:-1"), None);
        assert_eq!(parse_callback_action("admin:nuke"), None);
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
}

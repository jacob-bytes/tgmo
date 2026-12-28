//! Telegram DM rendering and durable delivery. Sending is rate-limited and
//! revalidates the destination's current subscription immediately before the
//! external call.

use std::{collections::HashMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rand::Rng;
use thiserror::Error;
use tokio::time::Instant;
use url::Url;

use crate::{
    config::NotifierConfig,
    store::{DeliveryJob, Store},
};

/// Upper bound for random additional delay on retries and rate-limit penalties.
const RETRY_JITTER_MAX_MS: u64 = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// The platform told us to wait for the given number of seconds.
    RetryAfter { seconds: u64 },
    /// Network or transient platform failure; retry with exponential backoff.
    Retryable(String),
    /// The destination cannot receive messages until the user interacts with
    /// the Bot again (blocked, deactivated, or chat not found).
    Blocked(String),
    /// A permanent error such as an invalid request.
    Permanent(String),
    /// Telegram rejected the Bot credentials. This is a configuration failure,
    /// not a reason to dead-letter queued work.
    Auth(String),
}

#[async_trait]
pub trait MessageSender: Send + Sync {
    async fn send_html(&self, chat_id: i64, html: &str) -> Result<i64, SendError>;

    /// Send a restock delivery with an optional URL button. Senders that do not
    /// support inline keyboards fall back to the plain HTML message.
    async fn send_delivery(
        &self,
        chat_id: i64,
        html: &str,
        button: Option<DeliveryButton>,
    ) -> Result<i64, SendError> {
        let _ = button;
        self.send_html(chat_id, html).await
    }
}

/// An optional URL-only button attached to a restock delivery. It never carries
/// a callback action or user identity, so it is safe for channel posts too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryButton {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Idle,
    Sent {
        delivery_id: i64,
        message_id: i64,
    },
    Canceled {
        delivery_id: i64,
        reason: &'static str,
    },
    RetryScheduled {
        delivery_id: i64,
        error_kind: &'static str,
        next_attempt_at: DateTime<Utc>,
    },
    Dead {
        delivery_id: i64,
        error_kind: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertOutcome {
    Idle,
    Canceled {
        alert_id: i64,
        reason: &'static str,
    },
    Sent {
        alert_id: i64,
        message_id: i64,
    },
    RetryScheduled {
        alert_id: i64,
        error_kind: &'static str,
        next_attempt_at: DateTime<Utc>,
    },
    Dead {
        alert_id: i64,
        error_kind: &'static str,
    },
}

#[derive(Debug, Error)]
pub enum DeliveryError {
    #[error("database operation failed: {0}")]
    Database(#[from] anyhow::Error),
    #[error("Telegram Bot authentication failed: {0}")]
    Authentication(String),
}

pub struct DeliveryWorker {
    store: Store,
    sender: Arc<dyn MessageSender>,
    config: NotifierConfig,
    admin_user_ids: Vec<i64>,
    limiter: SendRateLimiter,
}

impl DeliveryWorker {
    pub fn new(
        store: Store,
        sender: Arc<dyn MessageSender>,
        config: NotifierConfig,
        admin_user_ids: Vec<i64>,
    ) -> Self {
        let limiter = SendRateLimiter::new(
            Duration::from_millis(config.min_interval_ms),
            Duration::from_millis(config.per_chat_interval_ms),
        );
        Self {
            store,
            sender,
            config,
            admin_user_ids,
            limiter,
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Claim and attempt at most one due delivery. Callers must keep a single
    /// worker active for the default single-token deployment.
    pub async fn process_one(
        &mut self,
        now: DateTime<Utc>,
    ) -> Result<DeliveryOutcome, DeliveryError> {
        let started = Instant::now();
        let Some(job) = self
            .store
            .claim_due_delivery(now, self.config.lease_seconds)
            .await
            .map_err(DeliveryError::Database)?
        else {
            return Ok(DeliveryOutcome::Idle);
        };

        if let Some(reason) = self.unwanted_reason(&job, now).await? {
            self.store
                .mark_delivery_canceled(job.delivery_id, reason, now)
                .await
                .map_err(DeliveryError::Database)?;
            return Ok(DeliveryOutcome::Canceled {
                delivery_id: job.delivery_id,
                reason,
            });
        }

        self.limiter.wait(job.chat_id).await;
        // Recheck after waiting: a pause, deletion, unbind, or a newer restock
        // may have committed while this worker was waiting for its send slot.
        let checked_at = completion_time(now, started);
        if let Some(reason) = self.unwanted_reason(&job, checked_at).await? {
            self.store
                .mark_delivery_canceled(job.delivery_id, reason, checked_at)
                .await
                .map_err(DeliveryError::Database)?;
            return Ok(DeliveryOutcome::Canceled {
                delivery_id: job.delivery_id,
                reason,
            });
        }

        let message = render_restock_message(&job);
        let attempts_after = job.attempts.saturating_add(1);
        let max_attempts = self.config.max_attempts.max(1) as i32;

        let button = restock_url_button(&job);
        match self
            .sender
            .send_delivery(job.chat_id, &message, button)
            .await
        {
            Ok(message_id) => {
                let completed_at = completion_time(now, started);
                self.store
                    .mark_delivery_sent(job.delivery_id, message_id, completed_at)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(DeliveryOutcome::Sent {
                    delivery_id: job.delivery_id,
                    message_id,
                })
            }
            Err(SendError::Blocked(_reason)) => {
                let completed_at = completion_time(now, started);
                let error_kind = if job.destination_kind == "channel" {
                    self.store
                        .mark_channel_unavailable(
                            job.chat_id,
                            "channel_unavailable",
                            completed_at,
                            &self.admin_user_ids,
                        )
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.store
                        .mark_delivery_dead(job.delivery_id, "channel_unavailable", completed_at)
                        .await
                        .map_err(DeliveryError::Database)?;
                    "channel_unavailable"
                } else {
                    self.store
                        .mark_delivery_dead(job.delivery_id, "bot_blocked", completed_at)
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.store
                        .mark_user_unreachable(job.chat_id, completed_at)
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.notify_dead_delivery(&job, "bot_blocked", completed_at)
                        .await?;
                    "bot_blocked"
                };
                Ok(DeliveryOutcome::Dead {
                    delivery_id: job.delivery_id,
                    error_kind,
                })
            }
            Err(SendError::Permanent(_reason)) => {
                let error_kind = "permanent_send_error";
                let completed_at = completion_time(now, started);
                self.store
                    .mark_delivery_dead(job.delivery_id, error_kind, completed_at)
                    .await
                    .map_err(DeliveryError::Database)?;
                self.notify_dead_delivery(&job, error_kind, completed_at)
                    .await?;
                Ok(DeliveryOutcome::Dead {
                    delivery_id: job.delivery_id,
                    error_kind,
                })
            }
            Err(SendError::Auth(reason)) => Err(DeliveryError::Authentication(reason)),
            Err(SendError::RetryAfter { seconds }) => {
                let error_kind = "rate_limited";
                let completed_at = completion_time(now, started);
                let delay = retry_after_delay(seconds);
                self.limiter.penalize(
                    job.chat_id,
                    delay.to_std().unwrap_or(Duration::from_secs(1)),
                );
                if attempts_after >= max_attempts {
                    self.store
                        .mark_delivery_dead(job.delivery_id, error_kind, completed_at)
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.notify_dead_delivery(&job, error_kind, completed_at)
                        .await?;
                    return Ok(DeliveryOutcome::Dead {
                        delivery_id: job.delivery_id,
                        error_kind,
                    });
                }
                let next_attempt_at = completed_at + delay;
                self.store
                    .mark_delivery_retry(job.delivery_id, error_kind, next_attempt_at, completed_at)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(DeliveryOutcome::RetryScheduled {
                    delivery_id: job.delivery_id,
                    error_kind,
                    next_attempt_at,
                })
            }
            Err(SendError::Retryable(_reason)) => {
                let error_kind = "send_failed";
                let completed_at = completion_time(now, started);
                if attempts_after >= max_attempts {
                    self.store
                        .mark_delivery_dead(job.delivery_id, error_kind, completed_at)
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.notify_dead_delivery(&job, error_kind, completed_at)
                        .await?;
                    return Ok(DeliveryOutcome::Dead {
                        delivery_id: job.delivery_id,
                        error_kind,
                    });
                }
                let base = self.config.retry_base_seconds.max(1) as i64;
                let exponent = u32::try_from(job.attempts.clamp(0, 10)).unwrap_or(0);
                let delay = retry_backoff_delay(base.saturating_mul(1i64 << exponent).min(600));
                let next_attempt_at = completed_at + delay;
                self.store
                    .mark_delivery_retry(job.delivery_id, error_kind, next_attempt_at, completed_at)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(DeliveryOutcome::RetryScheduled {
                    delivery_id: job.delivery_id,
                    error_kind,
                    next_attempt_at,
                })
            }
        }
    }

    async fn unwanted_reason(
        &self,
        job: &DeliveryJob,
        at: DateTime<Utc>,
    ) -> Result<Option<&'static str>, DeliveryError> {
        if self.config.max_delivery_age_seconds > 0
            && at.signed_duration_since(job.occurred_at)
                > ChronoDuration::seconds(self.config.max_delivery_age_seconds as i64)
        {
            return Ok(Some("stale_event"));
        }
        if !self
            .store
            .delivery_still_wanted(job.delivery_id)
            .await
            .map_err(DeliveryError::Database)?
        {
            return Ok(Some("subscription_inactive"));
        }
        Ok(None)
    }

    async fn admin_recipient_unavailable_reason(
        &self,
        recipient_chat_id: i64,
    ) -> Result<Option<&'static str>, DeliveryError> {
        if self.admin_user_ids.is_empty() {
            return Ok(Some("recipient_not_admin"));
        }
        let allowed = self
            .store
            .admin_alert_recipient_allowed(recipient_chat_id, &self.admin_user_ids)
            .await
            .map_err(DeliveryError::Database)?;
        Ok((!allowed).then_some("recipient_not_admin"))
    }

    async fn notify_dead_delivery(
        &self,
        job: &DeliveryJob,
        error_kind: &str,
        now: DateTime<Utc>,
    ) -> Result<(), DeliveryError> {
        self.store
            .enqueue_dead_delivery_alert(job, error_kind, &self.admin_user_ids, now)
            .await
            .map_err(DeliveryError::Database)?;
        Ok(())
    }

    /// Claim and send at most one administrator alert through the same bounded
    /// rate limiter as subscriber notifications. Alerts never enqueue further
    /// alerts when delivery fails.
    pub async fn process_admin_alert(
        &mut self,
        now: DateTime<Utc>,
    ) -> Result<AlertOutcome, DeliveryError> {
        let started = Instant::now();
        let Some(alert) = self
            .store
            .claim_due_admin_alert(now, self.config.lease_seconds)
            .await
            .map_err(DeliveryError::Database)?
        else {
            return Ok(AlertOutcome::Idle);
        };

        if let Some(reason) = self
            .admin_recipient_unavailable_reason(alert.recipient_chat_id)
            .await?
        {
            self.store
                .cancel_admin_alert(alert.alert_id, reason, now)
                .await
                .map_err(DeliveryError::Database)?;
            return Ok(AlertOutcome::Canceled {
                alert_id: alert.alert_id,
                reason,
            });
        }

        self.limiter.wait(alert.recipient_chat_id).await;
        // The admin may have sent /delete_me or been removed from the
        // configured admin IDs between enqueueing and the actual send.
        let checked_at = completion_time(now, started);
        if let Some(reason) = self
            .admin_recipient_unavailable_reason(alert.recipient_chat_id)
            .await?
        {
            self.store
                .cancel_admin_alert(alert.alert_id, reason, checked_at)
                .await
                .map_err(DeliveryError::Database)?;
            return Ok(AlertOutcome::Canceled {
                alert_id: alert.alert_id,
                reason,
            });
        }

        let html = render_admin_alert(&alert.message);
        let attempts_after = alert.attempts.saturating_add(1);
        let max_attempts = self.config.max_attempts.max(1) as i32;

        match self.sender.send_html(alert.recipient_chat_id, &html).await {
            Ok(message_id) => {
                let completed_at = completion_time(now, started);
                self.store
                    .mark_admin_alert_sent(alert.alert_id, message_id, completed_at)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(AlertOutcome::Sent {
                    alert_id: alert.alert_id,
                    message_id,
                })
            }
            Err(SendError::Blocked(_)) => {
                let error_kind = "admin_unreachable";
                let completed_at = completion_time(now, started);
                self.store
                    .mark_user_unreachable(alert.recipient_chat_id, completed_at)
                    .await
                    .map_err(DeliveryError::Database)?;
                self.store
                    .mark_admin_alert_dead(alert.alert_id, error_kind, completed_at)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(AlertOutcome::Dead {
                    alert_id: alert.alert_id,
                    error_kind,
                })
            }
            Err(SendError::Permanent(_)) => {
                let error_kind = "permanent_send_error";
                let completed_at = completion_time(now, started);
                self.store
                    .mark_admin_alert_dead(alert.alert_id, error_kind, completed_at)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(AlertOutcome::Dead {
                    alert_id: alert.alert_id,
                    error_kind,
                })
            }
            Err(SendError::Auth(reason)) => Err(DeliveryError::Authentication(reason)),
            Err(SendError::RetryAfter { seconds }) => {
                let error_kind = "rate_limited";
                let completed_at = completion_time(now, started);
                let delay = retry_after_delay(seconds);
                self.limiter.penalize(
                    alert.recipient_chat_id,
                    delay.to_std().unwrap_or(Duration::from_secs(1)),
                );
                if attempts_after >= max_attempts {
                    self.store
                        .mark_admin_alert_dead(alert.alert_id, error_kind, completed_at)
                        .await
                        .map_err(DeliveryError::Database)?;
                    return Ok(AlertOutcome::Dead {
                        alert_id: alert.alert_id,
                        error_kind,
                    });
                }
                let next_attempt_at = completed_at + delay;
                self.store
                    .mark_admin_alert_retry(
                        alert.alert_id,
                        error_kind,
                        next_attempt_at,
                        completed_at,
                    )
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(AlertOutcome::RetryScheduled {
                    alert_id: alert.alert_id,
                    error_kind,
                    next_attempt_at,
                })
            }
            Err(SendError::Retryable(_)) => {
                let error_kind = "send_failed";
                let completed_at = completion_time(now, started);
                if attempts_after >= max_attempts {
                    self.store
                        .mark_admin_alert_dead(alert.alert_id, error_kind, completed_at)
                        .await
                        .map_err(DeliveryError::Database)?;
                    return Ok(AlertOutcome::Dead {
                        alert_id: alert.alert_id,
                        error_kind,
                    });
                }
                let base = self.config.retry_base_seconds.max(1) as i64;
                let exponent = u32::try_from(alert.attempts.clamp(0, 10)).unwrap_or(0);
                let delay = retry_backoff_delay(base.saturating_mul(1i64 << exponent).min(600));
                let next_attempt_at = completed_at + delay;
                self.store
                    .mark_admin_alert_retry(
                        alert.alert_id,
                        error_kind,
                        next_attempt_at,
                        completed_at,
                    )
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(AlertOutcome::RetryScheduled {
                    alert_id: alert.alert_id,
                    error_kind,
                    next_attempt_at,
                })
            }
        }
    }
}

/// Shared global and per-chat pacing gate for Telegram sends. It is used by
/// the persistent notifier and by the Bot's interactive replies.
pub struct SendRateLimiter {
    global_interval: Duration,
    per_chat_interval: Duration,
    next_global: Option<Instant>,
    next_chat: HashMap<i64, Instant>,
    blocked_global_until: Option<Instant>,
    blocked_chat_until: HashMap<i64, Instant>,
}

impl SendRateLimiter {
    pub fn new(global_interval: Duration, per_chat_interval: Duration) -> Self {
        Self {
            global_interval,
            per_chat_interval,
            next_global: None,
            next_chat: HashMap::new(),
            blocked_global_until: None,
            blocked_chat_until: HashMap::new(),
        }
    }

    pub async fn wait(&mut self, chat_id: i64) {
        loop {
            let now = Instant::now();
            let global_ready = self
                .next_global
                .unwrap_or(now)
                .max(self.blocked_global_until.unwrap_or(now));
            let chat_ready = self.next_chat.get(&chat_id).copied().unwrap_or(now).max(
                self.blocked_chat_until
                    .get(&chat_id)
                    .copied()
                    .unwrap_or(now),
            );
            let ready_at = global_ready.max(chat_ready);
            if ready_at <= now {
                break;
            }
            tokio::time::sleep_until(ready_at).await;
        }
        let now = Instant::now();
        self.next_global = Some(now + jittered_interval(self.global_interval));
        self.next_chat
            .insert(chat_id, now + jittered_interval(self.per_chat_interval));
    }

    /// A 429 applies to the destination; in a single-token deployment it is
    /// safest to also pause the global send loop until the advertised delay
    /// (plus jitter) has elapsed.
    pub fn penalize(&mut self, chat_id: i64, delay: Duration) {
        let until = Instant::now() + delay;
        self.blocked_global_until = Some(
            self.blocked_global_until
                .map(|current| current.max(until))
                .unwrap_or(until),
        );
        self.blocked_chat_until
            .entry(chat_id)
            .and_modify(|current| *current = (*current).max(until))
            .or_insert(until);
    }
}

fn completion_time(now: DateTime<Utc>, started: Instant) -> DateTime<Utc> {
    now + ChronoDuration::from_std(started.elapsed()).unwrap_or_default()
}

fn retry_jitter() -> ChronoDuration {
    ChronoDuration::milliseconds(
        rand::rng().random_range(0..=i64::try_from(RETRY_JITTER_MAX_MS).unwrap_or(0)),
    )
}

fn retry_after_delay(seconds: u64) -> ChronoDuration {
    ChronoDuration::seconds(seconds.clamp(1, 86_400) as i64) + retry_jitter()
}

fn retry_backoff_delay(seconds: i64) -> ChronoDuration {
    ChronoDuration::seconds(seconds.max(0)) + retry_jitter()
}

fn jittered_interval(interval: Duration) -> Duration {
    let millis = interval.as_millis();
    if millis < 10 {
        return interval;
    }
    let max = u64::try_from(millis / 10).unwrap_or(0);
    interval + Duration::from_millis(rand::rng().random_range(0..=max))
}

/// Render a restock notification as Telegram-safe HTML. Merchant content is
/// clipped and escaped; only HTTP(S) links become anchors.
pub fn render_restock_message(job: &DeliveryJob) -> String {
    let merchant = clip_for_html(&job.merchant_name, 200, 600);
    let offer = clip_for_html(&job.offer_name, 300, 1_200);
    let price = job
        .attributes
        .get("price_text")
        .and_then(|value| value.as_str())
        .map(|price| clip_for_html(price, 80, 240));
    let time = job.occurred_at.format("%Y-%m-%d %H:%M UTC");

    let mut message = format!("<b>补货通知</b>\n<b>{merchant}</b>\n{offer}\n");
    if let Some(price) = price {
        message.push_str(&format!("价格：{price}\n"));
    }
    message.push_str(&format!("确认时间：{time}\n"));

    if let Ok(url) = Url::parse(&job.offer_url) {
        if matches!(url.scheme(), "http" | "https") {
            // Do not emit a truncated or over-budget href: a broken link is
            // worse than an explicit omission.
            if let Some(href) = bounded_escape(url.as_str(), 1_200) {
                message.push_str(&format!("<a href=\"{href}\">查看商品</a>\n"));
            } else {
                message.push_str("商品链接过长，已省略；请在商家页面查看。\n");
            }
        }
    }
    message.push_str("监控只反映轮询时页面信息，不保证下单时仍有货。");
    debug_assert!(
        message.encode_utf16().count() <= 4_096,
        "rendered restock message exceeds Telegram's length limit"
    );
    message
}

/// Build the optional "open product" URL button for a restock message. Only a
/// short HTTP(S) URL is accepted; an invalid or oversized URL simply omits the
/// button without changing delivery behavior.
pub fn restock_url_button(job: &DeliveryJob) -> Option<DeliveryButton> {
    let url = Url::parse(&job.offer_url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let url = url.to_string();
    if url.len() > 256 {
        return None;
    }
    Some(DeliveryButton {
        label: "查看商品".to_owned(),
        url,
    })
}

pub fn render_admin_alert(plain_message: &str) -> String {
    format!(
        "<b>TGMO 管理员告警</b>\n{}",
        clip_for_html(plain_message, 3_500, 3_800)
    )
}

fn clip_for_html(value: &str, max_chars: usize, max_escaped_utf16: usize) -> String {
    let mut escaped = String::new();
    let mut used_utf16 = 0usize;
    for (plain_chars, character) in value.chars().enumerate() {
        if plain_chars >= max_chars {
            break;
        }
        let mut encoded = String::new();
        push_escaped(&mut encoded, character);
        let units = encoded.encode_utf16().count();
        if used_utf16.saturating_add(units) > max_escaped_utf16 {
            break;
        }
        escaped.push_str(&encoded);
        used_utf16 += units;
    }
    escaped
}

fn bounded_escape(value: &str, max_escaped_utf16: usize) -> Option<String> {
    if value.chars().count() > max_escaped_utf16 {
        return None;
    }
    let escaped = escape_html(value);
    (escaped.encode_utf16().count() <= max_escaped_utf16).then_some(escaped)
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        push_escaped(&mut escaped, character);
    }
    escaped
}

fn push_escaped(escaped: &mut String, character: char) {
    match character {
        '&' => escaped.push_str("&amp;"),
        '<' => escaped.push_str("&lt;"),
        '>' => escaped.push_str("&gt;"),
        '"' => escaped.push_str("&quot;"),
        '\'' => escaped.push_str("&#39;"),
        other => escaped.push(other),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn job() -> DeliveryJob {
        DeliveryJob {
            delivery_id: 1,
            event_id: 2,
            chat_id: 3,
            destination_kind: "user_dm".to_owned(),
            attempts: 0,
            offer_id: 4,
            offer_name: "VPS <script> & \"quoted\"".to_owned(),
            offer_url: "https://merchant.example/store/vps?a=1&b=2".to_owned(),
            attributes: json!({"price_text": "$5 < 6 USD"}),
            merchant_name: "Merchant <b>".to_owned(),
            occurred_at: DateTime::parse_from_rfc3339("2026-12-27T11:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        }
    }

    #[test]
    fn render_escapes_merchant_text_and_attributes() {
        let message = render_restock_message(&job());
        assert!(message.contains("Merchant &lt;b&gt;"));
        assert!(message.contains("VPS &lt;script&gt; &amp; &quot;quoted&quot;"));
        assert!(message.contains("$5 &lt; 6 USD"));
        assert!(message.contains("href=\"https://merchant.example/store/vps?a=1&amp;b=2\""));
        assert!(message.contains("2026-12-27 11:00 UTC"));
        assert!(!message.contains("<script>"));
    }

    #[test]
    fn render_drops_non_http_links() {
        let mut job = job();
        job.offer_url = "javascript:alert(1)".to_owned();
        let message = render_restock_message(&job);
        assert!(!message.contains("javascript:"));
        assert!(!message.contains("<a href="));
        assert!(restock_url_button(&job).is_none());
    }

    #[test]
    fn restock_button_uses_only_short_http_urls() {
        let button = restock_url_button(&job()).expect("a valid product URL must have a button");
        assert_eq!(button.label, "查看商品");
        assert_eq!(button.url, "https://merchant.example/store/vps?a=1&b=2");

        let mut job = job();
        job.offer_url = format!("https://merchant.example/{}", "a".repeat(300));
        assert!(restock_url_button(&job).is_none());
    }

    #[test]
    fn rendered_restock_message_is_bounded_and_keeps_html_well_formed() {
        let mut job = job();
        job.merchant_name = "&".repeat(5_000);
        job.offer_name = "\"".repeat(5_000);
        job.offer_url = format!("https://merchant.example/{}", "a".repeat(5_000));
        job.attributes = json!({"price_text": "'".repeat(5_000)});
        let message = render_restock_message(&job);
        assert!(message.encode_utf16().count() <= 4_096);
        assert!(message.contains("商品链接过长，已省略"));
        assert_eq!(
            message.matches("<b>").count(),
            message.matches("</b>").count()
        );
        assert!(!message.contains("<a href="));
        assert!(!message.contains("&am\n"));
        assert!(!message.contains("&quo "));
        // Escaped fragments end on a complete entity, never mid-entity.
        assert!(message.ends_with("不保证下单时仍有货。"));
    }

    #[test]
    fn rendered_admin_alert_is_bounded_after_escaping() {
        let message = render_admin_alert(&"<&\"'".repeat(5_000));
        assert!(message.encode_utf16().count() <= 4_096);
        assert!(message.starts_with("<b>TGMO 管理员告警</b>\n"));
        assert!(message.contains("&lt;&amp;&quot;&#39;"));
        assert!(!message.contains("<&"));
    }
}

//! Telegram DM rendering and durable delivery. Sending is rate-limited and
//! revalidates the destination's current subscription immediately before the
//! external call.

use std::{collections::HashMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use thiserror::Error;
use tokio::time::Instant;
use url::Url;

use crate::{
    config::NotifierConfig,
    store::{DeliveryJob, Store},
};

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
}

#[async_trait]
pub trait MessageSender: Send + Sync {
    async fn send_html(&self, chat_id: i64, html: &str) -> Result<i64, SendError>;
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
        let Some(job) = self
            .store
            .claim_due_delivery(now, self.config.lease_seconds)
            .await
            .map_err(DeliveryError::Database)?
        else {
            return Ok(DeliveryOutcome::Idle);
        };

        if self.config.max_delivery_age_seconds > 0
            && now.signed_duration_since(job.occurred_at)
                > ChronoDuration::seconds(self.config.max_delivery_age_seconds as i64)
        {
            let reason = "stale_event";
            self.store
                .mark_delivery_canceled(job.delivery_id, reason, now)
                .await
                .map_err(DeliveryError::Database)?;
            return Ok(DeliveryOutcome::Canceled {
                delivery_id: job.delivery_id,
                reason,
            });
        }

        if !self
            .store
            .delivery_still_wanted(job.delivery_id)
            .await
            .map_err(DeliveryError::Database)?
        {
            self.store
                .mark_delivery_canceled(job.delivery_id, "subscription_inactive", now)
                .await
                .map_err(DeliveryError::Database)?;
            return Ok(DeliveryOutcome::Canceled {
                delivery_id: job.delivery_id,
                reason: "subscription_inactive",
            });
        }

        self.limiter.wait(job.chat_id).await;
        let message = render_restock_message(&job);
        let attempts_after = job.attempts.saturating_add(1);
        let max_attempts = self.config.max_attempts.max(1) as i32;

        match self.sender.send_html(job.chat_id, &message).await {
            Ok(message_id) => {
                self.store
                    .mark_delivery_sent(job.delivery_id, message_id, now)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(DeliveryOutcome::Sent {
                    delivery_id: job.delivery_id,
                    message_id,
                })
            }
            Err(SendError::Blocked(_reason)) => {
                let error_kind = if job.destination_kind == "channel" {
                    self.store
                        .mark_channel_unavailable(
                            job.chat_id,
                            "channel_unavailable",
                            now,
                            &self.admin_user_ids,
                        )
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.store
                        .mark_delivery_dead(job.delivery_id, "channel_unavailable", now)
                        .await
                        .map_err(DeliveryError::Database)?;
                    "channel_unavailable"
                } else {
                    self.store
                        .mark_delivery_dead(job.delivery_id, "bot_blocked", now)
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.store
                        .mark_user_unreachable(job.chat_id, now)
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.notify_dead_delivery(&job, "bot_blocked", now).await?;
                    "bot_blocked"
                };
                Ok(DeliveryOutcome::Dead {
                    delivery_id: job.delivery_id,
                    error_kind,
                })
            }
            Err(SendError::Permanent(_reason)) => {
                let error_kind = "permanent_send_error";
                self.store
                    .mark_delivery_dead(job.delivery_id, error_kind, now)
                    .await
                    .map_err(DeliveryError::Database)?;
                self.notify_dead_delivery(&job, error_kind, now).await?;
                Ok(DeliveryOutcome::Dead {
                    delivery_id: job.delivery_id,
                    error_kind,
                })
            }
            Err(SendError::RetryAfter { seconds }) => {
                let error_kind = "rate_limited";
                if attempts_after >= max_attempts {
                    self.store
                        .mark_delivery_dead(job.delivery_id, error_kind, now)
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.notify_dead_delivery(&job, error_kind, now).await?;
                    return Ok(DeliveryOutcome::Dead {
                        delivery_id: job.delivery_id,
                        error_kind,
                    });
                }
                let delay = seconds.clamp(1, 86_400) as i64;
                let next_attempt_at = now + ChronoDuration::seconds(delay);
                self.store
                    .mark_delivery_retry(job.delivery_id, error_kind, next_attempt_at, now)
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
                if attempts_after >= max_attempts {
                    self.store
                        .mark_delivery_dead(job.delivery_id, error_kind, now)
                        .await
                        .map_err(DeliveryError::Database)?;
                    self.notify_dead_delivery(&job, error_kind, now).await?;
                    return Ok(DeliveryOutcome::Dead {
                        delivery_id: job.delivery_id,
                        error_kind,
                    });
                }
                let base = self.config.retry_base_seconds.max(1) as i64;
                let exponent = u32::try_from(job.attempts.clamp(0, 10)).unwrap_or(0);
                let delay = base.saturating_mul(1i64 << exponent).min(600);
                let next_attempt_at = now + ChronoDuration::seconds(delay);
                self.store
                    .mark_delivery_retry(job.delivery_id, error_kind, next_attempt_at, now)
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
        let Some(alert) = self
            .store
            .claim_due_admin_alert(now, self.config.lease_seconds)
            .await
            .map_err(DeliveryError::Database)?
        else {
            return Ok(AlertOutcome::Idle);
        };

        self.limiter.wait(alert.recipient_chat_id).await;
        let html = render_admin_alert(&alert.message);
        let attempts_after = alert.attempts.saturating_add(1);
        let max_attempts = self.config.max_attempts.max(1) as i32;

        match self.sender.send_html(alert.recipient_chat_id, &html).await {
            Ok(message_id) => {
                self.store
                    .mark_admin_alert_sent(alert.alert_id, message_id, now)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(AlertOutcome::Sent {
                    alert_id: alert.alert_id,
                    message_id,
                })
            }
            Err(SendError::Blocked(_)) => {
                let error_kind = "admin_unreachable";
                self.store
                    .mark_admin_alert_dead(alert.alert_id, error_kind, now)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(AlertOutcome::Dead {
                    alert_id: alert.alert_id,
                    error_kind,
                })
            }
            Err(SendError::Permanent(_)) => {
                let error_kind = "permanent_send_error";
                self.store
                    .mark_admin_alert_dead(alert.alert_id, error_kind, now)
                    .await
                    .map_err(DeliveryError::Database)?;
                Ok(AlertOutcome::Dead {
                    alert_id: alert.alert_id,
                    error_kind,
                })
            }
            Err(SendError::RetryAfter { seconds }) => {
                let error_kind = "rate_limited";
                if attempts_after >= max_attempts {
                    self.store
                        .mark_admin_alert_dead(alert.alert_id, error_kind, now)
                        .await
                        .map_err(DeliveryError::Database)?;
                    return Ok(AlertOutcome::Dead {
                        alert_id: alert.alert_id,
                        error_kind,
                    });
                }
                let next_attempt_at =
                    now + ChronoDuration::seconds(seconds.clamp(1, 86_400) as i64);
                self.store
                    .mark_admin_alert_retry(alert.alert_id, error_kind, next_attempt_at, now)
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
                if attempts_after >= max_attempts {
                    self.store
                        .mark_admin_alert_dead(alert.alert_id, error_kind, now)
                        .await
                        .map_err(DeliveryError::Database)?;
                    return Ok(AlertOutcome::Dead {
                        alert_id: alert.alert_id,
                        error_kind,
                    });
                }
                let base = self.config.retry_base_seconds.max(1) as i64;
                let exponent = u32::try_from(alert.attempts.clamp(0, 10)).unwrap_or(0);
                let delay = base.saturating_mul(1i64 << exponent).min(600);
                let next_attempt_at = now + ChronoDuration::seconds(delay);
                self.store
                    .mark_admin_alert_retry(alert.alert_id, error_kind, next_attempt_at, now)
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

struct SendRateLimiter {
    global_interval: Duration,
    per_chat_interval: Duration,
    last_global: Option<Instant>,
    per_chat: HashMap<i64, Instant>,
}

impl SendRateLimiter {
    fn new(global_interval: Duration, per_chat_interval: Duration) -> Self {
        Self {
            global_interval,
            per_chat_interval,
            last_global: None,
            per_chat: HashMap::new(),
        }
    }

    async fn wait(&mut self, chat_id: i64) {
        loop {
            let now = Instant::now();
            let global_ready = self
                .last_global
                .map(|last| last + self.global_interval)
                .unwrap_or(now);
            let chat_ready = self
                .per_chat
                .get(&chat_id)
                .map(|last| *last + self.per_chat_interval)
                .unwrap_or(now);
            let ready_at = global_ready.max(chat_ready);
            if ready_at <= now {
                break;
            }
            tokio::time::sleep_until(ready_at).await;
        }
        let now = Instant::now();
        self.last_global = Some(now);
        self.per_chat.insert(chat_id, now);
    }
}

/// Render a restock notification as Telegram-safe HTML. Merchant content is
/// clipped and escaped; only HTTP(S) links become anchors.
pub fn render_restock_message(job: &DeliveryJob) -> String {
    let merchant = escape_html(&clip(&job.merchant_name, 200));
    let offer = escape_html(&clip(&job.offer_name, 300));
    let price = job
        .attributes
        .get("price_text")
        .and_then(|value| value.as_str())
        .map(|price| escape_html(&clip(price, 80)));
    let time = job.occurred_at.format("%Y-%m-%d %H:%M UTC");

    let mut message = format!("<b>补货通知</b>\n<b>{merchant}</b>\n{offer}\n");
    if let Some(price) = price {
        message.push_str(&format!("价格：{price}\n"));
    }
    message.push_str(&format!("确认时间：{time}\n"));

    if let Ok(url) = Url::parse(&job.offer_url) {
        if matches!(url.scheme(), "http" | "https") {
            message.push_str(&format!(
                "<a href=\"{}\">查看商品</a>\n",
                escape_html(url.as_str())
            ));
        }
    }
    message.push_str("监控只反映轮询时页面信息，不保证下单时仍有货。");
    message
}

fn clip(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

pub fn render_admin_alert(plain_message: &str) -> String {
    format!(
        "<b>TGMO 管理员告警</b>\n{}",
        escape_html(&clip(plain_message, 3_500))
    )
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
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
    }
}

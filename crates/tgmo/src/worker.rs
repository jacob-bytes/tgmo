use std::{sync::Arc, time::Duration};

use chrono::Utc;
use teloxide::prelude::*;
use tgmo_core::{
    adapters::AdapterRegistry,
    config::Config,
    http::HttpFetcher,
    monitor::{Monitor, ProcessOutcome},
    notify::{DeliveryOutcome, DeliveryWorker},
    store::Store,
};
use tokio::time::sleep;
use tracing::{error, info};

use crate::sender::TeloxideSender;

/// Run the default single monitor loop and single notification sender inside
/// one `worker` process. The database provides the persistent queue and leases.
pub async fn run(store: Store, config: Config) -> anyhow::Result<()> {
    let token = std::env::var("TELEGRAM_BOT_TOKEN")
        .map_err(|_| anyhow::anyhow!("TELEGRAM_BOT_TOKEN is required for the worker process"))?;
    if token.trim().is_empty() {
        return Err(anyhow::anyhow!("TELEGRAM_BOT_TOKEN must not be empty"));
    }

    let fetcher = Arc::new(HttpFetcher::new(config.fetch.clone())?);
    let monitor = Monitor::new(
        store.clone(),
        fetcher,
        AdapterRegistry::builtin(),
        config.worker.clone(),
    );
    let sender = Arc::new(TeloxideSender::new(Bot::new(token)));
    let mut notifier = DeliveryWorker::new(store, sender, config.notifier.clone());

    let monitor_idle = Duration::from_millis(config.worker.idle_poll_ms.max(1));
    let notifier_idle = Duration::from_millis(config.notifier.idle_poll_ms.max(1));

    info!("worker started: single monitor loop and single delivery loop");
    tokio::select! {
        _ = async move {
            loop {
                match monitor.process_one(Utc::now()).await {
                    Ok(ProcessOutcome::Idle) => sleep(monitor_idle).await,
                    Ok(ProcessOutcome::Polled {
                        source_id,
                        offers_seen,
                        events_created,
                        degraded,
                    }) => {
                        info!(source_id, offers_seen, events_created, degraded, "source polled");
                    }
                    Ok(ProcessOutcome::Failed {
                        source_id,
                        error_kind,
                        health,
                    }) => {
                        error!(source_id, error_kind, health, "source poll failed");
                    }
                    Err(error) => {
                        error!(error = %error, "monitor iteration failed");
                        sleep(monitor_idle).await;
                    }
                }
            }
        } => {}
        _ = async move {
            loop {
                match notifier.process_one(Utc::now()).await {
                    Ok(DeliveryOutcome::Idle) => sleep(notifier_idle).await,
                    Ok(DeliveryOutcome::Sent { delivery_id, message_id }) => {
                        info!(delivery_id, message_id, "delivery sent");
                    }
                    Ok(DeliveryOutcome::Canceled { delivery_id, reason }) => {
                        info!(delivery_id, reason, "delivery canceled");
                    }
                    Ok(DeliveryOutcome::RetryScheduled {
                        delivery_id,
                        error_kind,
                        next_attempt_at,
                    }) => {
                        info!(delivery_id, error_kind, %next_attempt_at, "delivery retry scheduled");
                    }
                    Ok(DeliveryOutcome::Dead { delivery_id, error_kind }) => {
                        error!(delivery_id, error_kind, "delivery dead");
                    }
                    Err(error) => {
                        error!(error = %error, "delivery iteration failed");
                        sleep(notifier_idle).await;
                    }
                }
            }
        } => {}
        _ = tokio::signal::ctrl_c() => {
            info!("shutdown requested");
        }
    }
    Ok(())
}

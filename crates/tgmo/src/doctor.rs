//! Operator-facing diagnostics for an installed deployment.

use std::{collections::BTreeSet, env, fs, path::Path};

use anyhow::Result;
use teloxide::prelude::{Bot, Requester};
use tgmo_core::{
    channels::ChannelVerifier,
    config::Config,
    store::{ChannelBindingSummary, Store},
};

use crate::verifier::TeloxideChannelVerifier;

pub async fn run(store: &Store, config: &Config) -> Result<()> {
    println!("TGMO doctor (version {})", env!("CARGO_PKG_VERSION"));
    let mut failures = 0usize;
    let mut warnings = 0usize;

    let database_ready = match store.ping().await {
        Ok(()) => {
            println!("[OK] PostgreSQL connection");
            true
        }
        Err(error) => {
            println!("[FAIL] PostgreSQL connection: {error}");
            failures += 1;
            false
        }
    };

    let mut bindings: Vec<ChannelBindingSummary> = Vec::new();
    if database_ready {
        match store.migration_status().await {
            Ok(status) => {
                let pending: Vec<i64> = status
                    .available
                    .iter()
                    .copied()
                    .filter(|version| !status.applied.contains(version))
                    .collect();
                println!(
                    "[OK] migrations: applied={} available={}",
                    status.applied.len(),
                    status.available.len()
                );
                if !status.failed.is_empty() {
                    println!("[FAIL] failed migrations: {:?}", status.failed);
                    failures += 1;
                }
                if !pending.is_empty() {
                    println!(
                        "[FAIL] pending migrations: {:?}; run `tgmo migrate` (or the migrate service)",
                        pending
                    );
                    failures += 1;
                }
            }
            Err(error) => {
                println!("[FAIL] migration status: {error}");
                failures += 1;
            }
        }
        match store.queue_stats().await {
            Ok(queue) => {
                println!(
                    "[OK] queue: deliveries pending={} sending={} dead={} canceled={}; admin alerts pending={} sending={} dead={}",
                    queue.pending,
                    queue.sending,
                    queue.dead,
                    queue.canceled,
                    queue.admin_alerts_pending,
                    queue.admin_alerts_sending,
                    queue.admin_alerts_dead
                );
                if queue.dead > 0 || queue.admin_alerts_dead > 0 {
                    println!(
                        "[WARN] dead queue entries exist; inspect `tgmo`/admin queue diagnostics"
                    );
                    warnings += 1;
                }
            }
            Err(error) => {
                println!("[FAIL] queue status: {error}");
                failures += 1;
            }
        }
        match store.list_source_health().await {
            Ok(sources) => {
                let enabled = sources.iter().filter(|source| source.enabled).count();
                let blocked = sources
                    .iter()
                    .filter(|source| source.health == "blocked")
                    .count();
                let degraded = sources
                    .iter()
                    .filter(|source| source.health == "degraded")
                    .count();
                println!(
                    "[OK] sources: total={} enabled={} blocked={} degraded={}",
                    sources.len(),
                    enabled,
                    blocked,
                    degraded
                );
                if blocked > 0 || degraded > 0 {
                    println!("[WARN] source health needs attention; inspect those sources");
                    warnings += 1;
                }
            }
            Err(error) => {
                println!("[FAIL] source status: {error}");
                failures += 1;
            }
        }
        match store.list_channel_bindings().await {
            Ok(values) => {
                println!("[OK] channel bindings: {}", values.len());
                bindings = values;
            }
            Err(error) => {
                println!("[FAIL] channel bindings: {error}");
                failures += 1;
            }
        }
    }

    match env::var("TELEGRAM_BOT_TOKEN") {
        Ok(token) if !token.trim().is_empty() => {
            let bot = Bot::new(token);
            match bot.get_me().await {
                Ok(me) => {
                    println!("[OK] Telegram Bot token is valid (bot id {})", me.id);
                    if database_ready {
                        let mut channels = BTreeSet::new();
                        for binding in &bindings {
                            channels.insert(binding.channel_chat_id);
                        }
                        let verifier = TeloxideChannelVerifier::new(bot, me.id);
                        for channel_id in channels {
                            match verifier.verify(channel_id).await {
                                Ok(channel) => {
                                    println!(
                                        "[OK] channel {} ({}) can receive posts",
                                        channel.chat_id, channel.title
                                    );
                                }
                                Err(error) => {
                                    println!("[FAIL] channel {} verification: {error}", channel_id);
                                    failures += 1;
                                }
                            }
                        }
                    }
                }
                Err(error) => {
                    println!("[FAIL] Telegram Bot token validation: {error}");
                    failures += 1;
                }
            }
        }
        _ => {
            println!("[FAIL] TELEGRAM_BOT_TOKEN is missing or empty");
            failures += 1;
        }
    }

    let web_bind = env::var("TGMO_WEB_BIND").unwrap_or_else(|_| "127.0.0.1:8080".to_owned());
    match web_bind.rsplit_once(':') {
        Some((host, port))
            if !host.trim().is_empty() && port.parse::<u16>().is_ok_and(|port| port >= 1) =>
        {
            println!("[OK] TGMO_WEB_BIND={web_bind}");
        }
        _ => {
            println!("[FAIL] TGMO_WEB_BIND is not a host:port address: {web_bind:?}");
            failures += 1;
        }
    }

    match crate::admin_web::admin_web_public_url_from_env() {
        Ok(Some(url)) => {
            let admin_bind =
                env::var("TGMO_ADMIN_WEB_BIND").unwrap_or_else(|_| "127.0.0.1:8081".to_owned());
            let bind_valid = admin_bind.rsplit_once(':').is_some_and(|(host, port)| {
                !host.trim().is_empty() && port.parse::<u16>().is_ok_and(|port| port >= 1)
            });
            if !bind_valid {
                println!("[FAIL] TGMO_ADMIN_WEB_BIND is not a host:port address: {admin_bind:?}");
                failures += 1;
            } else if !admin_bind
                .parse::<std::net::SocketAddr>()
                .map(|address| address.ip().is_loopback())
                .unwrap_or_else(|_| admin_bind.starts_with("localhost:"))
                && !url.starts_with("https://")
            {
                println!(
                    "[FAIL] TGMO_ADMIN_WEB_URL must use https when TGMO_ADMIN_WEB_BIND is not loopback"
                );
                failures += 1;
            } else {
                println!("[OK] Admin Web: {admin_bind} -> {url}");
            }
        }
        Ok(None) => {
            println!(
                "[INFO] TGMO_ADMIN_WEB_URL is not set; Admin Web and /admin web are unavailable"
            );
        }
        Err(error) => {
            println!("[FAIL] TGMO_ADMIN_WEB_URL: {error}");
            failures += 1;
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let env_path = Path::new("/etc/tgmo/tgmo.env");
        match fs::metadata(env_path) {
            Ok(metadata) => {
                let mode = metadata.mode() & 0o777;
                if metadata.uid() == 0 && metadata.gid() == 0 && mode == 0o600 {
                    println!("[OK] /etc/tgmo/tgmo.env is root:root 0600");
                } else {
                    println!(
                        "[FAIL] /etc/tgmo/tgmo.env should be root:root 0600, got {}:{} {:o}",
                        metadata.uid(),
                        metadata.gid(),
                        mode
                    );
                    failures += 1;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                println!("[INFO] /etc/tgmo/tgmo.env not found (local development layout?)");
            }
            Err(error) => {
                println!("[WARN] cannot inspect /etc/tgmo/tgmo.env: {error}");
                warnings += 1;
            }
        }
    }

    if config.admin_user_ids.is_empty() {
        println!(
            "[WARN] TGMO_ADMIN_IDS is empty; /admin commands and admin alerts are unavailable"
        );
        warnings += 1;
    } else {
        println!(
            "[OK] configured administrators: {}",
            config.admin_user_ids.len()
        );
    }

    println!("doctor finished: failures={failures} warnings={warnings}");
    if failures > 0 {
        anyhow::bail!("doctor found {failures} failing check(s)");
    }
    Ok(())
}

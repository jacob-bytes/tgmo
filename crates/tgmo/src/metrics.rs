//! Prometheus text-format metrics for local scraping or a reverse proxy.

use std::fmt::Write as _;

use anyhow::Result;
use tgmo_core::store::Store;

pub async fn render(store: &Store) -> Result<String> {
    let queue = store.queue_stats().await?;
    let sources = store.list_source_health().await?;
    let bindings = store.list_channel_bindings().await?;
    let mut output = String::new();
    writeln!(
        output,
        "# HELP tgmo_up Whether the metrics query succeeded."
    )?;
    writeln!(output, "# TYPE tgmo_up gauge")?;
    writeln!(output, "tgmo_up 1")?;
    writeln!(
        output,
        "# HELP tgmo_version_info Build version information."
    )?;
    writeln!(output, "# TYPE tgmo_version_info gauge")?;
    writeln!(
        output,
        "tgmo_version_info{{version=\"{}\"}} 1",
        env!("CARGO_PKG_VERSION")
    )?;
    writeln!(
        output,
        "# HELP tgmo_deliveries Delivery queue size by status."
    )?;
    writeln!(output, "# TYPE tgmo_deliveries gauge")?;
    for (status, value) in [
        ("pending", queue.pending),
        ("sending", queue.sending),
        ("dead", queue.dead),
        ("canceled", queue.canceled),
    ] {
        writeln!(output, "tgmo_deliveries{{status=\"{status}\"}} {value}")?;
    }
    writeln!(
        output,
        "# HELP tgmo_admin_alerts Admin alert queue size by status."
    )?;
    writeln!(output, "# TYPE tgmo_admin_alerts gauge")?;
    for (status, value) in [
        ("pending", queue.admin_alerts_pending),
        ("sending", queue.admin_alerts_sending),
        ("dead", queue.admin_alerts_dead),
    ] {
        writeln!(output, "tgmo_admin_alerts{{status=\"{status}\"}} {value}")?;
    }
    writeln!(
        output,
        "# HELP tgmo_sources Data sources by health and enabled state."
    )?;
    writeln!(output, "# TYPE tgmo_sources gauge")?;
    for (health, enabled) in [
        ("healthy", true),
        ("healthy", false),
        ("degraded", true),
        ("degraded", false),
        ("blocked", true),
        ("blocked", false),
        ("unknown", true),
        ("unknown", false),
    ] {
        let count = sources
            .iter()
            .filter(|source| source.health == health && source.enabled == enabled)
            .count();
        writeln!(
            output,
            "tgmo_sources{{health=\"{health}\",enabled=\"{}\"}} {count}",
            if enabled { "true" } else { "false" }
        )?;
    }
    writeln!(
        output,
        "# HELP tgmo_channel_bindings Enabled channel bindings."
    )?;
    writeln!(output, "# TYPE tgmo_channel_bindings gauge")?;
    writeln!(output, "tgmo_channel_bindings {}", bindings.len())?;
    Ok(output)
}

pub async fn run(store: &Store) -> Result<()> {
    print!("{}", render(store).await?);
    Ok(())
}

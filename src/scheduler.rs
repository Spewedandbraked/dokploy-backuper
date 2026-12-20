use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use croner::Cron;

use crate::config::Config;
use crate::model::LogLevel;
use crate::sync::Engine;

/// Next time a source should run.
///
/// `None` means the schedule expression itself is invalid. A value `<= now`
/// means the source is due (never synced before, or an occurrence was missed).
pub fn next_due(
    schedule: &str,
    last_sync: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let expr = schedule.trim();
    if expr.is_empty() {
        return None;
    }
    let cron = Cron::from_str(expr).ok()?;
    match last_sync {
        None => Some(now),
        Some(last) => cron.find_next_occurrence(&last, false).ok(),
    }
}

/// Spawns the background scheduler: initial + periodic discovery, and
/// per-source scheduled syncs according to the effective config.
pub fn spawn(engine: Arc<Engine>) {
    tokio::spawn(async move {
        let mut last_discover: Option<tokio::time::Instant> = None;

        loop {
            let cfg = Config::load(&engine.config_path).unwrap_or_default();
            let tick = cfg.scheduler.tick_seconds.clamp(5, 3600);
            let rediscover = Duration::from_secs(cfg.scheduler.rediscover_minutes.max(1) * 60);

            if cfg.server.is_configured()
                && last_discover
                    .map(|t| t.elapsed() >= rediscover)
                    .unwrap_or(true)
            {
                last_discover = Some(tokio::time::Instant::now());
                let e = engine.clone();
                tokio::spawn(async move { e.discover().await });
            }

            let now = Utc::now();
            let due_keys: Vec<(String, String)> = {
                let shared = engine.shared.lock().unwrap();
                shared
                    .sources
                    .iter()
                    .filter(|s| s.enabled && !s.syncing)
                    .filter(|s| {
                        next_due(&s.schedule, s.last_sync, now)
                            .map(|due| due <= now)
                            .unwrap_or(false)
                    })
                    .map(|s| (s.def.key.clone(), s.def.label.clone()))
                    .collect()
            };

            for (key, label) in due_keys {
                if engine.is_busy(&key) {
                    continue;
                }
                let e = engine.clone();
                tokio::spawn(async move {
                    e.log(LogLevel::Info, format!("[{label}] scheduled sync due"));
                    e.sync_source(&key, "schedule").await;
                });
            }

            tokio::time::sleep(Duration::from_secs(tick)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn never_synced_is_due_now() {
        let now = Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap();
        assert_eq!(next_due("0 3 * * *", None, now), Some(now));
    }

    #[test]
    fn daily_schedule_next_occurrence() {
        let now = Utc.with_ymd_and_hms(2026, 1, 10, 12, 0, 0).unwrap();
        let last = Utc.with_ymd_and_hms(2026, 1, 10, 3, 0, 0).unwrap();
        let due = next_due("0 3 * * *", Some(last), now).unwrap();
        assert_eq!(due, Utc.with_ymd_and_hms(2026, 1, 11, 3, 0, 0).unwrap());
        assert!(due > now);
        // Missed occurrence is reported as due in the past.
        let last_old = Utc.with_ymd_and_hms(2026, 1, 8, 3, 0, 0).unwrap();
        let overdue = next_due("0 3 * * *", Some(last_old), now).unwrap();
        assert!(overdue <= now);
    }

    #[test]
    fn invalid_schedule_returns_none() {
        let now = Utc::now();
        assert!(next_due("not a cron", None, now).is_none());
        assert!(next_due("", None, now).is_none());
    }
}

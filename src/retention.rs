use std::collections::HashSet;

use chrono::{DateTime, Datelike, Utc};

use crate::model::RetentionPolicy;

/// A backup candidate for retention evaluation.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub name: String,
    pub ts: DateTime<Utc>,
    pub pinned: bool,
}

/// Decides which files to KEEP given a retention policy and `now`.
///
/// Rules:
/// - newest `keep_latest` files are always kept;
/// - the newest file in each of the last `keep_daily` days is kept;
/// - the newest file in each of the last `keep_weekly` ISO weeks is kept;
/// - the newest file in each of the last `keep_monthly` months is kept;
/// - pinned files are always kept;
/// - at least `max(1, min_keep)` newest files are always kept.
///
/// Returns the set of kept file names (subset of candidates).
pub fn compute_keep(candidates: &[Candidate], policy: &RetentionPolicy, now: DateTime<Utc>) -> HashSet<String> {
    let mut sorted: Vec<&Candidate> = candidates.iter().collect();
    // Newest first; tie-break by name for determinism.
    sorted.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| a.name.cmp(&b.name)));

    let mut keep: HashSet<String> = HashSet::new();

    for c in sorted.iter().take(policy.keep_latest as usize) {
        keep.insert(c.name.clone());
    }
    for c in &sorted {
        if c.pinned {
            keep.insert(c.name.clone());
        }
    }

    let today = now.date_naive();
    // Daily: last N calendar days (today included).
    if policy.keep_daily > 0 {
        let mut seen: HashSet<chrono::NaiveDate> = HashSet::new();
        for c in &sorted {
            let d = c.ts.date_naive();
            let age_days = (today - d).num_days();
            if age_days < 0 || age_days >= policy.keep_daily as i64 {
                continue;
            }
            if seen.insert(d) {
                keep.insert(c.name.clone());
            }
        }
    }

    // Weekly: newest file in each of the last N calendar weeks (Mon-based, current week included).
    if policy.keep_weekly > 0 {
        let week_start = |d: chrono::NaiveDate| {
            d - chrono::Duration::days(d.weekday().num_days_from_monday() as i64)
        };
        let today_week = week_start(today);
        let mut seen: HashSet<chrono::NaiveDate> = HashSet::new();
        for c in &sorted {
            let d = c.ts.date_naive();
            let w = week_start(d);
            let weeks_back = (today_week - w).num_days() / 7;
            if weeks_back < 0 || weeks_back >= policy.keep_weekly as i64 {
                continue;
            }
            if seen.insert(w) {
                keep.insert(c.name.clone());
            }
        }
    }

    // Monthly: last N calendar months (current month included).
    if policy.keep_monthly > 0 {
        let mut seen: HashSet<(i32, u32)> = HashSet::new();
        for c in &sorted {
            let d = c.ts.date_naive();
            let months_ago = (today.year() - d.year()) * 12 + (today.month() as i32 - d.month() as i32);
            if months_ago < 0 || months_ago >= policy.keep_monthly as i32 {
                continue;
            }
            let key = (d.year(), d.month());
            if seen.insert(key) {
                keep.insert(c.name.clone());
            }
        }
    }

    let floor = policy.min_keep.max(1) as usize;
    for c in sorted.iter().take(floor) {
        keep.insert(c.name.clone());
    }

    keep
}

/// Returns files that should be deleted (all candidates not in keep set).
pub fn compute_delete(candidates: &[Candidate], policy: &RetentionPolicy, now: DateTime<Utc>) -> Vec<String> {
    let keep = compute_keep(candidates, policy, now);
    candidates
        .iter()
        .filter(|c| !keep.contains(&c.name))
        .map(|c| c.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap()
    }

    fn cand(name: &str, ts: DateTime<Utc>) -> Candidate {
        Candidate {
            name: name.to_string(),
            ts,
            pinned: false,
        }
    }

    #[test]
    fn keeps_latest_and_safety_floor() {
        let now = at(2026, 11, 5, 12);
        let files = vec![
            cand("a-2026-11-05T10-00-00-000Z.sql.gz", at(2026, 11, 5, 10)),
            cand("a-2026-11-04T10-00-00-000Z.sql.gz", at(2026, 11, 4, 10)),
            cand("a-2026-11-03T10-00-00-000Z.sql.gz", at(2026, 11, 3, 10)),
        ];
        let policy = RetentionPolicy {
            keep_latest: 1,
            keep_daily: 0,
            keep_weekly: 0,
            keep_monthly: 0,
            min_keep: 1,
        };
        let keep = compute_keep(&files, &policy, now);
        assert_eq!(keep.len(), 1);
        assert!(keep.contains("a-2026-11-05T10-00-00-000Z.sql.gz"));
    }

    #[test]
    fn never_deletes_last_backup_even_if_old() {
        let now = at(2026, 11, 5, 12);
        let files = vec![cand("old-2020-01-01T10-00-00-000Z.sql.gz", at(2020, 1, 1, 10))];
        let policy = RetentionPolicy { keep_latest: 0, keep_daily: 0, keep_weekly: 0, keep_monthly: 0, min_keep: 1 };
        let keep = compute_keep(&files, &policy, now);
        assert!(keep.contains("old-2020-01-01T10-00-00-000Z.sql.gz"));
        assert!(compute_delete(&files, &policy, now).is_empty());
    }

    #[test]
    fn latest_plus_weekly() {
        // now is Thursday 2026-11-05
        let now = at(2026, 11, 5, 12);
        let files = vec![
            cand("b-2026-11-05T10-00-00-000Z.sql.gz", at(2026, 11, 5, 10)), // today/latest
            cand("b-2026-11-04T10-00-00-000Z.sql.gz", at(2026, 11, 4, 10)),
            cand("b-2026-11-02T10-00-00-000Z.sql.gz", at(2026, 11, 2, 10)), // prev week (Mon)
            cand("b-2026-10-30T10-00-00-000Z.sql.gz", at(2026, 10, 30, 10)), // prev week (Fri)
            cand("b-2026-10-20T10-00-00-000Z.sql.gz", at(2026, 10, 20, 10)), // older
        ];
        let policy = RetentionPolicy {
            keep_latest: 1,
            keep_daily: 0,
            keep_weekly: 2,
            keep_monthly: 0,
            min_keep: 1,
        };
        let keep = compute_keep(&files, &policy, now);
        assert!(keep.contains("b-2026-11-05T10-00-00-000Z.sql.gz"));
        // Current week's newest is 11-05 (11-02 is a Monday of the same week).
        // Previous week's newest is 10-30 (Fri).
        assert!(keep.contains("b-2026-10-30T10-00-00-000Z.sql.gz"));
        assert!(!keep.contains("b-2026-11-02T10-00-00-000Z.sql.gz"));
        assert!(!keep.contains("b-2026-10-20T10-00-00-000Z.sql.gz"));
    }

    #[test]
    fn daily_and_pinned() {
        let now = at(2026, 11, 5, 12);
        let mut pinned = cand("p-2026-01-01T00-00-00-000Z.sql.gz", at(2026, 1, 1, 0));
        pinned.pinned = true;
        let files = vec![
            cand("d-2026-11-05T10-00-00-000Z.sql.gz", at(2026, 11, 5, 10)),
            cand("d-2026-11-05T02-00-00-000Z.sql.gz", at(2026, 11, 5, 2)),
            cand("d-2026-11-04T10-00-00-000Z.sql.gz", at(2026, 11, 4, 10)),
            cand("d-2026-11-01T10-00-00-000Z.sql.gz", at(2026, 11, 1, 10)),
            pinned,
        ];
        let policy = RetentionPolicy { keep_latest: 1, keep_daily: 2, keep_weekly: 0, keep_monthly: 0, min_keep: 1 };
        let keep = compute_keep(&files, &policy, now);
        assert!(keep.contains("d-2026-11-05T10-00-00-000Z.sql.gz"));
        assert!(keep.contains("d-2026-11-04T10-00-00-000Z.sql.gz"));
        assert!(keep.contains("p-2026-01-01T00-00-00-000Z.sql.gz"));
        assert!(!keep.contains("d-2026-11-05T02-00-00-000Z.sql.gz"));
        assert!(!keep.contains("d-2026-11-01T10-00-00-000Z.sql.gz"));
    }
}

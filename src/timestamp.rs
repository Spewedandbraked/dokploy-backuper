use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};

/// Parse a Dokploy backup timestamp embedded in a file name, e.g.
/// `2026-11-05T12-34-56-789Z` (from `new Date().toISOString().replace(/[:.]/g, "-")`),
/// or the same without milliseconds. Leading `-` in fractional seconds is accepted.
pub fn parse_backup_timestamp(name: &str) -> Option<DateTime<Utc>> {
    let bytes = name.as_bytes();
    let mut found: Option<DateTime<Utc>> = None;
    let mut i = 0;
    while i + 19 <= bytes.len() {
        let slice = &name[i..];
        if let Some(ts) = try_parse_at(slice) {
            found = Some(ts);
            // Continue to find the last timestamp in the name (customName could contain digits).
            i += 19;
        } else {
            i += 1;
        }
    }
    found
}

fn try_parse_at(s: &str) -> Option<DateTime<Utc>> {
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    // YYYY-MM-DDTHH-MM-SS
    if !(b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|c| c.is_ascii_digit())
        && (b[10] == b'T' || b[10] == b't' || b[10] == b'_' || b[10] == b' ')
        && b[11..13].iter().all(|c| c.is_ascii_digit())
        && (b[13] == b'-' || b[13] == b':')
        && b[14..16].iter().all(|c| c.is_ascii_digit())
        && (b[16] == b'-' || b[16] == b':')
        && b[17..19].iter().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(
        s[0..4].parse().ok()?,
        s[5..7].parse().ok()?,
        s[8..10].parse().ok()?,
    )?;
    let time = chrono::NaiveTime::from_hms_opt(
        s[11..13].parse().ok()?,
        s[14..16].parse().ok()?,
        s[17..19].parse().ok()?,
    )?;
    let mut dt: NaiveDateTime = NaiveDateTime::new(date, time);

    // Optional fractional seconds: `.123Z` or `-123Z` (Dokploy) or `-123-456` etc.
    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        rest = frac;
    } else if let Some(frac) = rest.strip_prefix('-') {
        // Only treat as milliseconds if followed by 3+ digits then Z or end.
        let digits = frac.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits >= 3 {
            rest = frac;
        }
    }
    let digits = rest.bytes().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        let frac_digits = &rest[..digits.min(9)];
        let mut nanos: u32 = frac_digits.parse().ok()?;
        for _ in frac_digits.len()..9 {
            nanos *= 10;
        }
        dt = dt.with_nanosecond(nanos)?;
        rest = &rest[digits..];
    }
    // Expect UTC marker or end/separator.
    if rest.is_empty()
        || rest.starts_with('Z')
        || rest.starts_with('z')
        || rest.starts_with('.')
        || rest.starts_with('-')
        || rest.starts_with('_')
    {
        Some(Utc.from_utc_datetime(&dt))
    } else {
        None
    }
}

use chrono::Timelike;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dokploy_iso_with_millis() {
        let ts = parse_backup_timestamp("backup-2026-11-05T12-34-56-789Z.sql.gz").unwrap();
        assert_eq!(ts.format("%Y-%m-%d %H:%M:%S%.3f").to_string(), "2026-11-05 12:34:56.789");
    }

    #[test]
    fn parses_without_millis() {
        let ts = parse_backup_timestamp("mydb-2026-01-02T03-04-05Z.sql.gz").unwrap();
        assert_eq!(ts.format("%Y-%m-%d %H:%M:%S").to_string(), "2026-01-02 03:04:05");
    }

    #[test]
    fn parses_volume_tar_name() {
        let ts = parse_backup_timestamp("uploads-2026-11-05T12-34-56-789Z.tar").unwrap();
        assert_eq!(ts.format("%Y-%m-%d").to_string(), "2026-11-05");
    }

    #[test]
    fn returns_none_for_garbage() {
        assert!(parse_backup_timestamp("nonsense.sql.gz").is_none());
        assert!(parse_backup_timestamp("2026-13-40T99-99-99Z.sql.gz").is_none());
    }
}

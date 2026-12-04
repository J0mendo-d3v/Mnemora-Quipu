//! RFC3339 UTC timestamps without a time-crate dependency (task T11 prep
//! [S10]/D26). The parent task fixes the dependency set (ureq, serde,
//! serde_json; tiny_http dev-only), so `chrono`/`time` are out; `SystemTime`
//! + the well known civil-date conversion is the exact engine precedent
//!
//! (SQLite `strftime('%Y-%m-%dT%H:%M:%fZ','now')` — engine store.rs DSN doc).
//!
//! Civil conversion: `days_from_civil` inverse `civil_from_days` by Howard
//! Hinnant (public domain, cited in the chrono crate docs) — reversible
//! integer math valid across the whole RFC3339 range.
//!
//! Format: second-precision `YYYY-MM-DDTHH:MM:SSZ` (RFC3339 style, always
//! UTC); engine tables keep milliseconds via SQLite expensive clock — the
//! client stores the same shape minus the fraction for parity.

/// Days between 1970-01-01 and 0000-03-01 (Hinnant constant, shifts the civil
/// era start to a leap year for the integer math).
const UNIX_EPOCH_TO_DOE: i64 = 719_468;

/// Unix seconds → `YYYY-MM-DDTHH:MM:SSZ`.
pub fn rfc3339_from_unix(secs: u64) -> String {
    // Whole days + remainder seconds.
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Wall-clock now, RFC3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
///
/// Fall back to the epoch instant if the clock reports an error (honest,
/// deterministic degrade; D26 never invents plausible-looking values).
pub fn rfc3339_now() -> String {
    rfc3339_from_unix(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    )
}

/// Hinnant `civil_from_days`: days since 1970-01-01 → (year, month, day).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + UNIX_EPOCH_TO_DOE;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Known fixed vectors: epoch, leap day (2024-02-29, Hinnant math is the
    /// standard proof of leap handling), billionth second, pre-epoch edge.
    #[test]
    fn fixed_vectors() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        // 1704067200 = 2024-01-01T00:00:00Z; +59 days = leap day 2024-02-29.
        assert_eq!(rfc3339_from_unix(1_704_067_200), "2024-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1_704_067_200 + 59 * 86_400), "2024-02-29T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1_704_067_200 + 59 * 86_400 + 45_296), "2024-02-29T12:34:56Z");
        // 1_000_000_000 = 2001-09-09T01:46:40Z.
        assert_eq!(rfc3339_from_unix(1_000_000_000), "2001-09-09T01:46:40Z");
    }

    /// `rfc3339_now` answers a valid RFC3339 shape ≥ the epoch.
    #[test]
    fn now_is_valid_shape() {
        let now = rfc3339_now();
        let bytes = now.as_bytes();
        assert_eq!(now.len(), 20, "YYYY-MM-DDTHH:MM:SSZ literal shape");
        for i in [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18] {
            assert!(bytes[i].is_ascii_digit(), "digit at {i}: {now}");
        }
        assert_eq!(bytes[4], b'-');
        assert_eq!(bytes[7], b'-');
        assert_eq!(bytes[10], b'T');
        assert_eq!(bytes[13], b':');
        assert_eq!(bytes[16], b':');
        assert_eq!(bytes[19], b'Z');
        // Sanity ranges (RFC3339 legal).
        let month = &now[5..7];
        assert!((1..=12).contains(&month.parse::<u8>().unwrap_or(0)));
        assert!(now.as_str() >= "1970-01-01T00:00:00Z", "no pre-epoch clock values: {now}");
    }
}

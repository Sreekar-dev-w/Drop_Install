//! Time helpers built on libc's timezone-aware conversion (no extra deps).

/// Current Unix timestamp in seconds.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Format a Unix timestamp as local `YYYY-MM-DD HH:MM`.
///
/// # Safety
/// `localtime_r` writes a `libc::tm` struct; the buffer is zero-initialised
/// and `ts` is a plain integer, so no invalid memory can be produced.
pub fn format_local(timestamp: i64) -> String {
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let ts: libc::time_t = timestamp;
        if libc::localtime_r(&ts, &mut tm).is_null() {
            return format!("unknown date ({timestamp})");
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_is_after_2020() {
        assert!(now_unix() > 1_577_836_800);
    }

    #[test]
    fn formats_known_timestamp() {
        // 2021-01-01 00:00:00 UTC — local formatting depends on TZ, so only
        // check the shape.
        let s = format_local(1_609_459_200);
        assert_eq!(s.len(), 16);
        assert!(s.starts_with("2021-01-01 ") || s.starts_with("2020-12-31 "));
    }
}

//! Plain-text table printing and small formatting helpers.

/// Print a left-aligned table with a header row.
pub fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(c.chars().count());
            }
        }
    }
    let line = |cells: Vec<String>| {
        let parts: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{:<w$}", c, w = widths.get(i).copied().unwrap_or(0)))
            .collect();
        println!("{}", parts.join("  ").trim_end());
    };
    line(headers.iter().map(|s| s.to_string()).collect());
    line(widths.iter().map(|w| "-".repeat(*w)).collect());
    for r in rows {
        line(r.clone());
    }
}

/// Shorten a long id for display.
pub fn short_id(id: &str) -> String {
    id.chars().take(12).collect()
}

/// Availability label. When the local daemon is not running nothing about
/// remote devices is being verified, so "online" is shown as "stale".
pub fn availability(status: &str, is_local: bool, daemon_running: bool) -> String {
    if is_local {
        return if daemon_running { "online".into() } else { "daemon stopped".into() };
    }
    match status {
        "online" if !daemon_running => "online? (stale)".into(),
        "offline" => "OFFLINE".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn availability_labels() {
        assert_eq!(availability("online", false, true), "online");
        assert_eq!(availability("online", false, false), "online? (stale)");
        assert_eq!(availability("offline", false, true), "OFFLINE");
        assert_eq!(availability("online", true, false), "daemon stopped");
    }

    #[test]
    fn short_ids() {
        assert_eq!(short_id("0123456789abcdef"), "0123456789ab");
    }
}

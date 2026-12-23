//! Human-readable formatting helpers shared by the CLI and the dashboard.

/// `1536` -> `"1.5 KiB"`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

/// Relative time such as `"5s ago"`, `"3m ago"`, `"2h ago"`, `"4d ago"`.
pub fn ago(ts: i64, now: i64) -> String {
    if ts <= 0 {
        return "never".to_string();
    }
    let d = (now - ts).max(0);
    if d < 60 {
        format!("{d}s ago")
    } else if d < 3600 {
        format!("{}m ago", d / 60)
    } else if d < 86_400 {
        format!("{}h ago", d / 3600)
    } else {
        format!("{}d ago", d / 86_400)
    }
}

/// Text bar such as `"█████░░░░░"` for a percentage.
pub fn bar(percent: f32, width: usize) -> String {
    let p = percent.clamp(0.0, 100.0);
    let filled = ((p / 100.0) * width as f32).round() as usize;
    let filled = filled.min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }

    #[test]
    fn relative_time() {
        assert_eq!(ago(100, 130), "30s ago");
        assert_eq!(ago(0, 130), "never");
        assert_eq!(ago(0 + 1, 1 + 7300), "2h ago");
    }

    #[test]
    fn bars() {
        assert_eq!(bar(50.0, 10), "█████░░░░░");
        assert_eq!(bar(500.0, 4), "████");
    }
}

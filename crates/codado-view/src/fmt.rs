//! Compact human formatting for counts, durations and sizes.

/// `340`, `2.5k`, `12k`, `1.2M`.
pub(crate) fn tokens(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 10_000 {
        one_decimal(n as f64 / 1000.0, "k")
    } else if n < 1_000_000 {
        format!("{}k", (n as f64 / 1000.0).round() as u64)
    } else {
        one_decimal(n as f64 / 1_000_000.0, "M")
    }
}

fn one_decimal(v: f64, unit: &str) -> String {
    let s = format!("{v:.1}");
    let s = s.strip_suffix(".0").unwrap_or(&s);
    format!("{s}{unit}")
}

/// `420ms`, `8.2s`, `1m 05s`, `2h 03m`.
pub(crate) fn duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else if ms < 3_600_000 {
        let s = ms / 1000;
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        let m = ms / 60_000;
        format!("{}h {:02}m", m / 60, m % 60)
    }
}

/// `512 B`, `3.2 KB`, `14 MB`, `1.1 GB` (binary multiples).
pub(crate) fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit + 1 < UNITS.len() {
        v /= 1024.0;
        unit += 1;
    }
    if v < 10.0 { format!("{v:.1} {}", UNITS[unit]) } else { format!("{} {}", v.round() as u64, UNITS[unit]) }
}

/// "1 line" / "12 lines".
pub(crate) fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(tokens(340), "340");
        assert_eq!(tokens(2500), "2.5k");
        assert_eq!(tokens(2000), "2k");
        assert_eq!(tokens(12_400), "12k");
        assert_eq!(tokens(1_250_000), "1.2M");
        assert_eq!(duration_ms(420), "420ms");
        assert_eq!(duration_ms(8_200), "8.2s");
        assert_eq!(duration_ms(65_000), "1m 05s");
        assert_eq!(duration_ms(7_380_000), "2h 03m");
        assert_eq!(size(512), "512 B");
        assert_eq!(size(3_277), "3.2 KB");
        assert_eq!(size(14 * 1024 * 1024), "14 MB");
        assert_eq!(plural(1, "line", "lines"), "1 line");
        assert_eq!(plural(3, "line", "lines"), "3 lines");
    }
}

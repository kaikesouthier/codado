//! The build stamp from build.rs: which commit this binary was built from.

use codado_core::protocol::BuildInfo;

pub fn current() -> BuildInfo {
    BuildInfo {
        commit: env!("CODADO_BUILD_COMMIT").to_owned(),
        commit_time: env!("CODADO_BUILD_COMMIT_TIME").parse().unwrap_or(0),
        dirty: env!("CODADO_BUILD_DIRTY") == "1",
    }
}

/// `codado version`: one human line, or JSON for tools (the desktop app reads it from the CLI it
/// ships to decide whether a running daemon is older).
pub fn print(json: bool) {
    let b = current();
    if json {
        let v = serde_json::json!({ "version": codado_core::VERSION, "commit": b.commit, "commit_time": b.commit_time, "dirty": b.dirty });
        println!("{v}");
    } else {
        println!("{}", human(codado_core::VERSION, &b));
    }
}

/// "codado 0.2.0 (58c627ec2a79, 2026-11-06, modified)": the commit, its date, and whether the tree
/// had uncommitted changes.
fn human(version: &str, b: &BuildInfo) -> String {
    let mut parts = vec![b.commit.clone()];
    if b.commit_time > 0 {
        parts.push(utc_date(b.commit_time));
    }
    if b.dirty {
        parts.push("modified".to_owned());
    }
    format!("codado {version} ({})", parts.join(", "))
}

/// `YYYY-MM-DD` (UTC) of a Unix time, without a date library (Howard Hinnant's civil-from-days).
fn utc_date(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use codado_core::protocol::BuildInfo;

    #[test]
    fn the_human_line_names_the_commit_its_date_and_changes() {
        let b = BuildInfo { commit: "58c627ec2a79".into(), commit_time: 1_794_096_000, dirty: true };
        assert_eq!(super::human("0.2.0", &b), "codado 0.2.0 (58c627ec2a79, 2026-11-08, modified)");
        let clean = BuildInfo { commit: "unknown".into(), commit_time: 0, dirty: false };
        assert_eq!(super::human("0.2.0", &clean), "codado 0.2.0 (unknown)");
        assert_eq!(super::utc_date(0), "1970-01-01");
        assert_eq!(super::utc_date(951_782_400), "2000-02-29");
    }

    #[test]
    fn the_stamp_names_a_commit() {
        let b = super::current();
        assert!(!b.commit.is_empty());
        assert!(b.commit_time >= 0);
    }
}

//! `--since` / `--until` date filtering, shared by downloads and reports.

use chrono::{DateTime, Days, NaiveDate, Utc};

/// Inclusive date window (UTC). Either end may be open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DateRange {
    pub since: Option<NaiveDate>,
    pub until: Option<NaiveDate>,
}

/// Parse `YYYY-MM-DD` (clap value parser).
pub fn parse_date(s: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| format!("expected YYYY-MM-DD, got `{s}`"))
}

fn py_datetime(d: NaiveDate) -> String {
    format!(
        "datetime({}, {}, {})",
        d.format("%Y"),
        d.format("%-m"),
        d.format("%-d")
    )
}

impl DateRange {
    pub fn is_set(&self) -> bool {
        self.since.is_some() || self.until.is_some()
    }

    /// Whether a post time falls in the window. Undated posts only pass
    /// when no window is set.
    pub fn contains(&self, t: Option<DateTime<Utc>>) -> bool {
        let Some(t) = t else { return !self.is_set() };
        let d = t.date_naive();
        self.since.is_none_or(|s| d >= s) && self.until.is_none_or(|u| d <= u)
    }

    /// yt-dlp flags (both ends inclusive).
    pub fn ytdlp_args(&self) -> Vec<String> {
        let mut a = Vec::new();
        if let Some(s) = self.since {
            a.extend(["--dateafter".into(), s.format("%Y%m%d").to_string()]);
        }
        if let Some(u) = self.until {
            a.extend(["--datebefore".into(), u.format("%Y%m%d").to_string()]);
        }
        a
    }

    /// gallery-dl `--filter` expression. With `newest_first` (profile
    /// timelines), extraction stops at the first non-pinned post older
    /// than `since` instead of scanning the whole profile.
    pub fn gallerydl_filter(&self, newest_first: bool) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(s) = self.since {
            let cond = format!("date >= {}", py_datetime(s));
            parts.push(if newest_first {
                format!("({cond} or (False if locals().get('pinned') else abort()))")
            } else {
                cond
            });
        }
        if let Some(u) = self.until {
            let next = u.checked_add_days(Days::new(1)).unwrap_or(u);
            parts.push(format!("date < {}", py_datetime(next)));
        }
        (!parts.is_empty()).then(|| parts.join(" and "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(s: &str, u: &str) -> DateRange {
        DateRange {
            since: Some(parse_date(s).unwrap()),
            until: Some(parse_date(u).unwrap()),
        }
    }

    #[test]
    fn contains_is_inclusive() {
        let r = range("2025-01-01", "2025-01-31");
        let at = |s: &str| Some(format!("{s}T12:00:00Z").parse::<DateTime<Utc>>().unwrap());
        assert!(r.contains(at("2025-01-01")));
        assert!(r.contains(at("2025-01-31")));
        assert!(!r.contains(at("2025-02-01")));
        assert!(!r.contains(None));
        assert!(DateRange::default().contains(None));
    }

    #[test]
    fn builds_backend_args() {
        let r = range("2025-01-01", "2025-01-31");
        assert_eq!(
            r.ytdlp_args(),
            ["--dateafter", "20250101", "--datebefore", "20250131"]
        );
        assert_eq!(
            r.gallerydl_filter(false).unwrap(),
            "date >= datetime(2025, 1, 1) and date < datetime(2025, 2, 1)"
        );
        assert!(r.gallerydl_filter(true).unwrap().contains("abort()"));
        assert_eq!(DateRange::default().gallerydl_filter(true), None);
    }

    #[test]
    fn rejects_bad_dates() {
        assert!(parse_date("2025-13-01").is_err());
        assert!(parse_date("01/02/2025").is_err());
    }
}

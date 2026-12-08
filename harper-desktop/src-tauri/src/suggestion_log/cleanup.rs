//! Which log files are old enough to delete. The log has one file per local day, named
//! `YYYY-MM-DD.jsonl`.

use chrono::{Days, NaiveDate};

/// The number of days that a log file is kept, after the day of the file.
pub const KEEP_DAYS: u64 = 30;

/// The name of the log file of `date`.
pub fn file_name(date: NaiveDate) -> String {
    format!("{}.jsonl", date.format("%Y-%m-%d"))
}

/// The names in `names` of the log files that are older than [`KEEP_DAYS`] days on `today`.
/// Other names (other files) are never in the result.
pub fn expired_files<'a>(
    names: impl IntoIterator<Item = &'a str>,
    today: NaiveDate,
) -> Vec<&'a str> {
    let Some(oldest_kept) = today.checked_sub_days(Days::new(KEEP_DAYS)) else {
        return Vec::new();
    };

    names
        .into_iter()
        .filter(|name| {
            name.strip_suffix(".jsonl")
                .filter(|date| date.len() == 10)
                .and_then(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
                .is_some_and(|date| date < oldest_kept)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn files_of_the_last_30_days_are_kept() {
        let names = [
            "2026-12-08.jsonl",
            "2026-11-08.jsonl",
            "2026-11-07.jsonl",
            "2025-01-01.jsonl",
        ];

        assert_eq!(
            expired_files(names, date("2026-12-08")),
            ["2026-11-07.jsonl", "2025-01-01.jsonl"]
        );
    }

    #[test]
    fn other_names_are_kept() {
        let names = [
            "notes.txt",
            "2020-01-01.json",
            "2020-01-01.jsonl.tmp",
            "backup-2020-01-01.jsonl",
            "2020-1-1.jsonl",
            "2020-13-01.jsonl",
            ".jsonl",
        ];

        assert!(expired_files(names, date("2026-12-08")).is_empty());
    }

    #[test]
    fn file_name_has_the_date() {
        assert_eq!(file_name(date("2026-01-05")), "2026-01-05.jsonl");
    }
}

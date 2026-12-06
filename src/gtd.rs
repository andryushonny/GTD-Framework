//! The GTD model: lists (statuses), repeats, dates. Pure functions only.

use chrono::{Datelike, Duration, Months, NaiveDate};

/// Where an item lives. One item = one list at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Captured, not clarified yet.
    Inbox,
    /// Next action: do it as soon as you can.
    Next,
    /// Delegated / waiting for someone.
    Waiting,
    /// Bound to a date (the calendar / tickler). Shows up in Now on that day.
    Scheduled,
    /// Not now. Looked at during the weekly review.
    Someday,
    Done,
    /// Deleted. Purged after `trash_retention_days`.
    Trash,
}

impl Status {
    pub const fn as_str(self) -> &'static str {
        match self {
            Status::Inbox => "inbox",
            Status::Next => "next",
            Status::Waiting => "waiting",
            Status::Scheduled => "scheduled",
            Status::Someday => "someday",
            Status::Done => "done",
            Status::Trash => "trash",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "inbox" => Status::Inbox,
            "next" => Status::Next,
            "waiting" => Status::Waiting,
            "scheduled" => Status::Scheduled,
            "someday" => Status::Someday,
            "done" => Status::Done,
            "trash" => Status::Trash,
            _ => return None,
        })
    }

    pub const fn title(self) -> &'static str {
        match self {
            Status::Inbox => "📥 Inbox",
            Status::Next => "▶️ Next",
            Status::Waiting => "⏳ Waiting",
            Status::Scheduled => "📅 Upcoming",
            Status::Someday => "💭 Someday",
            Status::Done => "✅ Done",
            Status::Trash => "🗑 Trash",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recur {
    Daily,
    Weekly,
    Monthly,
}

impl Recur {
    pub const fn as_str(self) -> &'static str {
        match self {
            Recur::Daily => "daily",
            Recur::Weekly => "weekly",
            Recur::Monthly => "monthly",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "daily" | "d" => Recur::Daily,
            "weekly" | "w" => Recur::Weekly,
            "monthly" | "m" => Recur::Monthly,
            _ => return None,
        })
    }

    pub const fn code(self) -> &'static str {
        match self {
            Recur::Daily => "d",
            Recur::Weekly => "w",
            Recur::Monthly => "m",
        }
    }

    fn step(self, d: NaiveDate) -> NaiveDate {
        match self {
            Recur::Daily => d + Duration::days(1),
            Recur::Weekly => d + Duration::days(7),
            // chrono clamps to the last day of a shorter month (Jan 31 -> Feb 28).
            Recur::Monthly => d.checked_add_months(Months::new(1)).unwrap_or(d + Duration::days(30)),
        }
    }
}

/// Next date of a repeating item after it was done: strictly after both
/// the current due date and today (missed periods are skipped, not piled up).
pub fn next_due(due: NaiveDate, recur: Recur, today: NaiveDate) -> NaiveDate {
    let mut d = recur.step(due);
    while d <= today {
        d = recur.step(d);
    }
    d
}

pub fn fmt_date(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

pub fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

/// Compact date for callback data: YYYYMMDD.
pub fn date_code(d: NaiveDate) -> String {
    d.format("%Y%m%d").to_string()
}

pub fn parse_date_code(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y%m%d").ok()
}

/// Human label relative to today: "today", "tomorrow", "Mon 14 Dec", "2 days overdue".
pub fn rel_date(d: NaiveDate, today: NaiveDate) -> String {
    let diff = (d - today).num_days();
    match diff {
        0 => "today".into(),
        1 => "tomorrow".into(),
        -1 => "yesterday".into(),
        n if n < 0 => format!("{} days overdue", -n),
        n if n < 7 => d.format("%a").to_string(),
        _ if d.year() == today.year() => d.format("%a %-d %b").to_string(),
        _ => d.format("%-d %b %Y").to_string(),
    }
}

/// First day of the next month.
pub fn next_month(d: NaiveDate) -> NaiveDate {
    let first = d.with_day(1).unwrap_or(d);
    first.checked_add_months(Months::new(1)).unwrap_or(first)
}

pub fn prev_month(d: NaiveDate) -> NaiveDate {
    let first = d.with_day(1).unwrap_or(d);
    first.checked_sub_months(Months::new(1)).unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        parse_date(s).unwrap()
    }

    #[test]
    fn status_roundtrip() {
        for s in [
            Status::Inbox,
            Status::Next,
            Status::Waiting,
            Status::Scheduled,
            Status::Someday,
            Status::Done,
            Status::Trash,
        ] {
            assert_eq!(Status::parse(s.as_str()), Some(s));
        }
    }

    #[test]
    fn repeat_on_time() {
        assert_eq!(next_due(d("2026-12-06"), Recur::Daily, d("2026-12-06")), d("2026-12-07"));
        assert_eq!(next_due(d("2026-12-06"), Recur::Weekly, d("2026-12-06")), d("2026-12-13"));
        assert_eq!(next_due(d("2026-12-06"), Recur::Monthly, d("2026-12-06")), d("2027-01-06"));
    }

    #[test]
    fn repeat_done_early_keeps_rhythm() {
        // Weekly task due Sunday, done on Friday before: next is the following Sunday.
        assert_eq!(next_due(d("2026-12-13"), Recur::Weekly, d("2026-12-11")), d("2026-12-20"));
    }

    #[test]
    fn repeat_skips_missed_periods() {
        assert_eq!(next_due(d("2026-12-01"), Recur::Daily, d("2026-12-06")), d("2026-12-07"));
        assert_eq!(next_due(d("2026-11-01"), Recur::Weekly, d("2026-12-06")), d("2026-12-13"));
    }

    #[test]
    fn month_end_is_clamped() {
        assert_eq!(next_due(d("2027-01-31"), Recur::Monthly, d("2027-01-31")), d("2027-02-28"));
    }

    #[test]
    fn date_codes() {
        assert_eq!(parse_date_code(&date_code(d("2026-02-03"))), Some(d("2026-02-03")));
        assert_eq!(rel_date(d("2026-12-06"), d("2026-12-06")), "today");
        assert_eq!(rel_date(d("2026-12-04"), d("2026-12-06")), "2 days overdue");
        assert_eq!(next_month(d("2026-12-15")), d("2027-01-01"));
        assert_eq!(prev_month(d("2026-12-15")), d("2026-11-01"));
    }
}

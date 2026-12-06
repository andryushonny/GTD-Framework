//! Every screen the bot shows. Pure rendering: (database state) -> (text, buttons).
//!
//! Callback data format: `<ctx>|<item id>|<action>[|arg...]` (max 64 bytes).
//!   ctx: i = inbox, I = inbox during review, n = Now,
//!        N / W / S / U = review of Next / Waiting / Someday / Upcoming,
//!        R = review control, x = no-op.

use anyhow::Result;
use chrono::{Datelike, Duration, NaiveDate, Weekday};
use teloxide_core::types::{InlineKeyboardButton, InlineKeyboardMarkup, KeyboardButton, KeyboardMarkup};

use crate::db::{Counts, Db, Item};
use crate::gtd::{self, Recur, Status};

pub const BTN_INBOX: &str = "📥 Inbox";
pub const BTN_NOW: &str = "▶️ Now";
pub const BTN_REVIEW: &str = "🔄 Review";

pub type Screen = (String, InlineKeyboardMarkup);

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn short(s: &str, max: usize) -> String {
    let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let cut: String = one_line.chars().take(max - 1).collect();
        format!("{cut}…")
    }
}

fn btn(label: impl Into<String>, data: String) -> InlineKeyboardButton {
    InlineKeyboardButton::callback(label.into(), data)
}

fn cb(ctx: char, id: i64, act: &str) -> String {
    format!("{ctx}|{id}|{act}")
}

const NOOP: &str = "x|0|_";

fn markup(rows: Vec<Vec<InlineKeyboardButton>>) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(rows)
}

/// The always-visible bottom menu: 3 buttons, with live counters.
pub fn main_keyboard(c: &Counts) -> KeyboardMarkup {
    let inbox = if c.inbox > 0 { format!("{BTN_INBOX} ({})", c.inbox) } else { BTN_INBOX.to_string() };
    let now_n = c.due + c.next;
    let now = if now_n > 0 { format!("{BTN_NOW} ({now_n})") } else { BTN_NOW.to_string() };
    KeyboardMarkup::new(vec![vec![
        KeyboardButton::new(inbox),
        KeyboardButton::new(now),
        KeyboardButton::new(BTN_REVIEW),
    ]])
    .resize_keyboard()
    .persistent()
}

pub const WELCOME: &str = "<b>Your GTD inbox.</b>\n\n\
<b>1. Capture.</b> Type anything and send. It is saved to 📥 Inbox instantly.\n\
<b>2. Clarify.</b> Tap 📥 Inbox and decide each item with one tap.\n\
<b>3. Do.</b> Tap ▶️ Now: today's tasks and next actions.\n\
<b>4. Review.</b> Once a week, tap 🔄 Review to keep every list fresh.";

fn meta_line(item: &Item, today: NaiveDate, now: i64) -> String {
    let days = (now - item.status_at).max(0) / 86_400;
    match item.status {
        Status::Scheduled => {
            let mut s = format!("📅 {}", item.due.map(|d| gtd::rel_date(d, today)).unwrap_or_default());
            if let Some(r) = item.recur {
                s.push_str(&format!(" · 🔁 {}", r.as_str()));
            }
            s
        }
        Status::Waiting => format!("⏳ waiting {days} d"),
        Status::Someday | Status::Next if days > 0 => format!("on the list {days} d"),
        _ => String::new(),
    }
}

fn item_block(item: &Item, today: NaiveDate, now: i64) -> String {
    let meta = meta_line(item, today, now);
    if meta.is_empty() {
        format!("<b>{}</b>", esc(&item.text))
    } else {
        format!("<b>{}</b>\n<i>{}</i>", esc(&item.text), esc(&meta))
    }
}

// ---------- Clarify (Inbox) ----------

pub fn inbox(db: &Db, user: i64, review: bool, today: NaiveDate, now: i64) -> Result<Screen> {
    let ctx = if review { 'I' } else { 'i' };
    let Some(item) = db.next_in(user, Status::Inbox, 0)? else {
        return Ok(if review {
            step_done('I')
        } else {
            ("📥 <b>Inbox is empty.</b> 🎉\nType anything to capture it.".into(), markup(vec![]))
        });
    };
    let left = db.count_from(user, Status::Inbox, 0)?;
    let head = if review { "🔄 Review 1/5 · 📥 Inbox" } else { "📥 Inbox" };
    let text = format!("{head} · {left} left\n\n{}", item_block(&item, today, now));
    let id = item.id;
    let mut rows = vec![
        vec![
            btn("✅ Done", cb(ctx, id, "d")),
            btn("▶️ Next", cb(ctx, id, "n")),
            btn("📅 Date", cb(ctx, id, "t")),
        ],
        vec![
            btn("⏳ Waiting", cb(ctx, id, "w")),
            btn("💭 Someday", cb(ctx, id, "s")),
            btn("🗑", cb(ctx, id, "x")),
        ],
    ];
    if review {
        rows.push(vec![btn("⏭ Skip step", cb(ctx, id, "X"))]);
    }
    Ok((text, markup(rows)))
}

// ---------- Now ----------

pub fn now_list(db: &Db, user: i64, limit: usize, today: NaiveDate, header: &str) -> Result<Screen> {
    let items = db.now_items(user, today, limit)?;
    let c = db.counts(Some(user), today)?;
    let mut text = String::from(header);
    if items.is_empty() {
        text.push_str("▶️ <b>Now</b>\nNothing to do right now.");
        if c.inbox > 0 {
            text.push_str(&format!("\n📥 {} in Inbox to sort.", c.inbox));
        }
        return Ok((text, markup(vec![])));
    }
    text.push_str(&format!("▶️ <b>Now</b> · {} due · {} next", c.due, c.next));
    let shown = items.len() as i64;
    if c.due + c.next > shown {
        text.push_str(&format!("\n<i>showing first {shown}</i>"));
    }
    text.push_str("\nTap a task.");
    let rows = items
        .iter()
        .map(|it| {
            let label = match (it.status, it.due) {
                (Status::Scheduled, Some(d)) if d < today => format!("❗ {}", short(&it.text, 40)),
                (Status::Scheduled, _) => format!("📅 {}", short(&it.text, 40)),
                _ => short(&it.text, 42),
            };
            vec![btn(label, cb('n', it.id, "O"))]
        })
        .collect();
    Ok((text, markup(rows)))
}

pub fn now_item(item: &Item, today: NaiveDate, now: i64) -> Screen {
    let id = item.id;
    (
        format!("▶️ Now\n\n{}", item_block(item, today, now)),
        markup(vec![
            vec![
                btn("✅ Done", cb('n', id, "d")),
                btn("📅 Date", cb('n', id, "t")),
                btn("🗑", cb('n', id, "x")),
            ],
            vec![btn("⬅ Back", cb('n', 0, "L"))],
        ]),
    )
}

// ---------- Weekly review ----------

pub const REVIEW_STEPS: [char; 5] = ['I', 'N', 'W', 'S', 'U'];

pub fn review_list(ctx: char) -> Option<Status> {
    Some(match ctx {
        'I' => Status::Inbox,
        'N' => Status::Next,
        'W' => Status::Waiting,
        'S' => Status::Someday,
        'U' => Status::Scheduled,
        _ => return None,
    })
}

fn step_no(ctx: char) -> usize {
    REVIEW_STEPS.iter().position(|c| *c == ctx).map_or(0, |p| p + 1)
}

pub fn next_step(ctx: char) -> Option<char> {
    REVIEW_STEPS.get(step_no(ctx)).copied()
}

pub fn review_intro() -> Screen {
    (
        "🔄 <b>Weekly review</b>\n\n\
         1. 📥 Inbox to zero\n2. ▶️ Next: still relevant?\n3. ⏳ Waiting: follow up?\n\
         4. 💭 Someday: time to start?\n5. 📅 Upcoming: anything to prepare?\n\n\
         <i>One tap per item. ⏭ skips a step.</i>"
            .into(),
        markup(vec![vec![btn("▶ Start", cb('R', 0, "G"))]]),
    )
}

fn step_done(ctx: char) -> Screen {
    let title = review_list(ctx).map_or("", Status::title);
    match next_step(ctx) {
        Some(n) => {
            let next_title = review_list(n).map_or("", Status::title);
            (
                format!("🔄 Review {}/5\n\n✅ <b>{title}</b> done.", step_no(ctx)),
                markup(vec![vec![btn(format!("▶ Continue: {next_title}"), cb(n, 0, "K"))]]),
            )
        }
        None => ("🎉 <b>Weekly review done.</b>\nEverything is where it belongs.".into(), markup(vec![])),
    }
}

/// One review card: the first item of the step's list with id > `after`.
pub fn review(db: &Db, user: i64, ctx: char, after: i64, today: NaiveDate, now: i64) -> Result<Screen> {
    if ctx == 'I' {
        return inbox(db, user, true, today, now);
    }
    let Some(list) = review_list(ctx) else { return Ok(review_intro()) };
    let Some(item) = db.next_in(user, list, after)? else { return Ok(step_done(ctx)) };
    let left = db.count_from(user, list, item.id)?;
    let text = format!(
        "🔄 Review {}/5 · {} · {left} left\n\n{}",
        step_no(ctx),
        list.title(),
        item_block(&item, today, now)
    );
    let id = item.id;
    let keep = btn("👍 Keep", cb(ctx, id, "k"));
    let done = btn("✅ Done", cb(ctx, id, "d"));
    let del = btn("🗑", cb(ctx, id, "x"));
    let date = btn("📅 Date", cb(ctx, id, "t"));
    let next = btn("▶️ Next", cb(ctx, id, "n"));
    let skip = btn("⏭ Skip", cb(ctx, id, "X"));
    let rows = match ctx {
        'N' => vec![vec![keep, done, del], vec![date, btn("💭 Someday", cb(ctx, id, "s")), skip]],
        'W' => vec![vec![keep, done, del], vec![next, skip]],
        'S' => vec![vec![keep, next, del], vec![date, skip]],
        _ => vec![vec![keep, done, del], vec![date, skip]],
    };
    Ok((text, markup(rows)))
}

// ---------- Dates ----------

pub fn date_picker(ctx: char, item: &Item, today: NaiveDate) -> Screen {
    let id = item.id;
    let d = |label: &str, day: NaiveDate| btn(label, format!("{ctx}|{id}|D|{}", gtd::date_code(day)));
    let next_monday = today + Duration::days(7 - today.weekday().num_days_from_monday() as i64);
    (
        format!("📅 <b>When?</b>\n\n{}", esc(&item.text)),
        markup(vec![
            vec![d("Today", today), d("Tomorrow", today + Duration::days(1))],
            vec![d("Monday", next_monday), d("+1 week", today + Duration::days(7))],
            vec![btn("📆 Pick a date", format!("{ctx}|{id}|C|{}", today.format("%Y%m")))],
            vec![btn("⬅ Back", cb(ctx, id, "B"))],
        ]),
    )
}

pub fn repeat_picker(ctx: char, item: &Item, day: NaiveDate, today: NaiveDate) -> Screen {
    let id = item.id;
    let code = gtd::date_code(day);
    let r = |label: &str, rule: &str| btn(label, format!("{ctx}|{id}|R|{code}|{rule}"));
    (
        format!("🔁 <b>Repeat?</b>\n\n{}\n📅 {}", esc(&item.text), gtd::rel_date(day, today)),
        markup(vec![
            vec![r("Once", "o"), r("Daily", Recur::Daily.code())],
            vec![r("Weekly", Recur::Weekly.code()), r("Monthly", Recur::Monthly.code())],
            vec![btn("⬅ Back", cb(ctx, id, "t"))],
        ]),
    )
}

/// Month grid. Past days are not selectable.
pub fn calendar(ctx: char, item: &Item, month: NaiveDate, today: NaiveDate) -> Screen {
    let id = item.id;
    let first = month.with_day(1).unwrap_or(month);
    let this_month = today.with_day(1).unwrap_or(today);
    let prev = gtd::prev_month(first);
    let next = gtd::next_month(first);
    let nav = |label: &str, m: NaiveDate| btn(label, format!("{ctx}|{id}|C|{}", m.format("%Y%m")));
    let mut rows = vec![vec![
        if prev >= this_month { nav("‹", prev) } else { btn(" ", NOOP.into()) },
        btn(first.format("%B %Y").to_string(), NOOP.into()),
        nav("›", next),
    ]];
    rows.push(
        [Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri, Weekday::Sat, Weekday::Sun]
            .iter()
            .map(|w| btn(&w.to_string()[..2], NOOP.into()))
            .collect(),
    );
    let mut week: Vec<InlineKeyboardButton> =
        (0..first.weekday().num_days_from_monday()).map(|_| btn(" ", NOOP.into())).collect();
    let mut day = first;
    while day < next {
        let b = if day < today {
            btn("·", NOOP.into())
        } else if day == today {
            btn(format!("[{}]", day.day()), format!("{ctx}|{id}|D|{}", gtd::date_code(day)))
        } else {
            btn(day.day().to_string(), format!("{ctx}|{id}|D|{}", gtd::date_code(day)))
        };
        week.push(b);
        if week.len() == 7 {
            rows.push(std::mem::take(&mut week));
        }
        day += Duration::days(1);
    }
    if !week.is_empty() {
        while week.len() < 7 {
            week.push(btn(" ", NOOP.into()));
        }
        rows.push(week);
    }
    rows.push(vec![btn("⬅ Back", cb(ctx, id, "t"))]);
    (format!("📆 <b>Pick a date</b>\n\n{}", esc(&item.text)), markup(rows))
}

/// Parsed callback data.
#[derive(Debug, PartialEq, Eq)]
pub struct Cb<'a> {
    pub ctx: char,
    pub id: i64,
    pub act: &'a str,
    pub args: Vec<&'a str>,
}

pub fn parse_cb(data: &str) -> Option<Cb<'_>> {
    let mut parts = data.split('|');
    let mut ctx_s = parts.next()?.chars();
    let ctx = ctx_s.next()?;
    if ctx_s.next().is_some() {
        return None;
    }
    let id = parts.next()?.parse().ok()?;
    let act = parts.next()?;
    Some(Cb { ctx, id, act, args: parts.collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_data(m: &InlineKeyboardMarkup) -> Vec<String> {
        use teloxide_core::types::InlineKeyboardButtonKind;
        m.inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| match &b.kind {
                InlineKeyboardButtonKind::CallbackData(d) => Some(d.clone()),
                _ => None,
            })
            .collect()
    }

    fn item() -> Item {
        Item {
            id: 2_000_000_000,
            text: "a <b> & c".into(),
            status: Status::Inbox,
            due: None,
            recur: None,
            status_at: 0,
        }
    }

    #[test]
    fn callback_data_fits_telegram_limit_and_parses() {
        let today = gtd::parse_date("2026-12-06").unwrap();
        let it = item();
        for ctx in ['i', 'I', 'n', 'N', 'W', 'S', 'U'] {
            for (_, m) in [
                date_picker(ctx, &it, today),
                repeat_picker(ctx, &it, today, today),
                calendar(ctx, &it, today, today),
            ] {
                for d in all_data(&m) {
                    assert!(d.len() <= 64, "{d}");
                    assert!(parse_cb(&d).is_some(), "{d}");
                }
            }
        }
        assert_eq!(
            parse_cb("n|42|R|20261207|w"),
            Some(Cb { ctx: 'n', id: 42, act: "R", args: vec!["20261207", "w"] })
        );
        assert_eq!(parse_cb("nn|1|x"), None);
    }

    #[test]
    fn calendar_has_whole_weeks() {
        let today = gtd::parse_date("2026-12-06").unwrap();
        let (_, m) = calendar('i', &item(), today, today);
        for row in &m.inline_keyboard[1..m.inline_keyboard.len() - 1] {
            assert_eq!(row.len(), 7);
        }
    }

    #[test]
    fn escapes_html() {
        assert_eq!(esc("a <b> & c"), "a &lt;b&gt; &amp; c");
        assert_eq!(short("one\ntwo   three", 7), "one tw…");
    }

    #[test]
    fn review_order() {
        assert_eq!(next_step('I'), Some('N'));
        assert_eq!(next_step('U'), None);
    }
}

//! Claude usage limits: when the 5-hour and weekly windows reset.
//!
//! Claude Code only reports them to its status line (`rate_limits.five_hour` and
//! `.seven_day`, each with `used_percentage` and `resets_at`), so deck sessions run
//! with `claude-deck statusline` as their status line. It forwards the numbers to the
//! daemon, which remembers the newest window of each kind and, when its `resets_at`
//! passes, tells you the limit is back, whether or not any session is still open. From then
//! on Claude reports nothing for that kind until you use it again, so the daemon keeps the
//! window, as one that ended: nothing of the next one is used yet.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::proto::{self, Request};

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    FiveHour,
    SevenDay,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::FiveHour, Kind::SevenDay];

    fn key(self) -> &'static str {
        match self {
            Kind::FiveHour => "five_hour",
            Kind::SevenDay => "seven_day",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Kind::FiveHour => "5h",
            Kind::SevenDay => "7d",
        }
    }

    pub fn long(self) -> &'static str {
        match self {
            Kind::FiveHour => "5-hour",
            Kind::SevenDay => "weekly",
        }
    }
}

/// One rate-limit window as Claude last reported it.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// 0–100.
    pub used: f64,
    /// Unix seconds.
    pub resets_at: u64,
    /// `resets_at` has passed, and no newer window has been reported since: all of the
    /// limit is there again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
}

impl Window {
    /// The same window as `other`: reports of one may differ by a rounded second.
    fn same(&self, other: &Window) -> bool {
        self.resets_at.abs_diff(other.resets_at) <= 60
    }
}

/// A window that has reset.
#[derive(Debug, Clone, PartialEq)]
pub struct Reset {
    pub kind: Kind,
    /// How full it was when it reset.
    pub used: f64,
}

/// The newest known window of each kind.
#[derive(Serialize, Deserialize, Default, Debug, Clone, PartialEq)]
pub struct Tracker {
    windows: HashMap<Kind, Window>,
    /// What each session said last, to tell news from a repeat.
    #[serde(skip)]
    reports: HashMap<(String, Kind), Window>,
}

/// Read the windows out of a status-line payload (or just its `rate_limits`).
pub fn parse(payload: &Value) -> Vec<(Kind, Window)> {
    let limits = payload.get("rate_limits").unwrap_or(payload);
    Kind::ALL
        .iter()
        .filter_map(|k| {
            let w = limits.get(k.key())?;
            let used = w.get("used_percentage")?.as_f64()?;
            // Seconds since the epoch; a float or a string is not what Claude sends.
            let resets_at = w.get("resets_at")?.as_u64()?;
            Some((*k, Window { used: used.clamp(0.0, 100.0), resets_at, ended: false }))
        })
        .collect()
}

impl Tracker {
    /// Take one report. The newest window wins, so a session that has not noticed a
    /// reset yet cannot bring back the window that just ended. Within a window the
    /// fullest reading wins: usage grows, and an idle session repeats an old number. Only a
    /// session (`sid`) whose number just went down has news: Claude answered it, and the
    /// limit has been raised, or given back. True if what is remembered changed.
    pub fn observe(&mut self, kind: Kind, w: Window, sid: Option<&str>, now_ms: u64) -> bool {
        if w.resets_at.saturating_mul(1000) <= now_ms {
            return false;
        }
        let before = sid.and_then(|s| self.reports.insert((s.to_string(), kind), w));
        let dropped = before.is_some_and(|b| b.same(&w) && w.used < b.used);
        match self.windows.get(&kind) {
            Some(old) if old.same(&w) && !old.ended => {
                if old.used >= w.used && !(dropped && old.used > w.used) {
                    return false;
                }
                self.windows.insert(kind, w);
                true
            }
            Some(old) if old.resets_at > w.resets_at => false,
            _ => {
                self.windows.insert(kind, w);
                true
            }
        }
    }

    /// The window of `kind` that is running, if one is.
    pub fn get(&self, kind: Kind) -> Option<Window> {
        self.windows.get(&kind).copied().filter(|w| !w.ended)
    }

    /// A session is gone: what it said last is of no use.
    pub fn forget_session(&mut self, sid: &str) {
        self.reports.retain(|(s, _), _| s != sid);
    }

    /// Mark every window whose reset time has come as ended, and return the ones worth
    /// announcing (each once, ever): at least `min_used` percent full, and not more than `max_late_ms`
    /// ago (the computer was asleep: it is no longer news).
    pub fn due(&mut self, now_ms: u64, min_used: f64, max_late_ms: u64) -> Vec<Reset> {
        let mut out = vec![];
        for kind in Kind::ALL {
            let Some(w) = self.get(kind) else { continue };
            let at = w.resets_at.saturating_mul(1000);
            if at > now_ms {
                continue;
            }
            self.windows.insert(kind, Window { ended: true, ..w });
            if w.used >= min_used && now_ms - at <= max_late_ms {
                out.push(Reset { kind, used: w.used });
            }
        }
        out
    }

    /// For the state JSON: what the panel may show. A window that ended has nothing used and
    /// no `resets_at`: the next one starts with your next message, whenever that is.
    pub fn json(&self) -> Value {
        let mut m = serde_json::Map::new();
        for kind in Kind::ALL {
            if let Some(w) = self.windows.get(&kind) {
                let v = if w.ended {
                    json!({ "used": 0, "ended": true, "reset_at": w.resets_at })
                } else {
                    json!({ "used": w.used, "resets_at": w.resets_at })
                };
                m.insert(kind.key().into(), v);
            }
        }
        Value::Object(m)
    }

    pub fn load() -> Tracker {
        std::fs::read_to_string(crate::paths::usage_file())
            // Where it was kept before; gone at every reboot.
            .or_else(|_| std::fs::read_to_string(crate::paths::runtime_dir().join("usage.json")))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Ok(body) = serde_json::to_string(self) {
            let _ = crate::daemon::write_atomic(&crate::paths::usage_file(), body.as_bytes());
        }
    }
}

/// A limit reset Claude gave you to use when you like, before a date: it fills both windows
/// up again. You use it on claude.ai (Settings > Usage), and nothing reports whether you
/// have. Claude Code keeps the line it says about it in its `.claude.json`, with the date;
/// that is where this comes from. If that line changes or goes, there is just no reminder.
#[derive(Debug, Default)]
pub struct FreeReset {
    /// When the one on offer runs out (Unix ms).
    until: Option<u64>,
    /// The one that ran out then is used, or was hidden: no more of it.
    done: u64,
    /// What was last said about it: when that one runs out, and how close it was (`STEPS`).
    told: (u64, u64),
    /// When `.claude.json` was last written, the last time it was read.
    read: Option<std::time::SystemTime>,
}

/// Say so when there is one, then when this much time (ms) is left.
const STEPS: [u64; 6] = [u64::MAX, 12 * 3_600_000, 3 * 3_600_000, 3_600_000, 15 * 60_000, 5 * 60_000];

/// Open the page where you use it: there it asks you once more, and it can't be undone.
pub fn open_free_reset_page() {
    let mut c = Command::new("xdg-open");
    c.arg("https://claude.ai/settings/usage");
    crate::notify::spawn_reaped(c);
}

/// What the notification about a free reset says, with this much time (ms) left.
pub fn free_reset_reminder(left_ms: u64, windows: &[(Kind, Window)]) -> (String, String) {
    let summary = format!("Your free limit reset runs out in {}", span(left_ms / 1000));
    let used: Vec<String> = windows.iter().map(|(k, w)| format!("{:.0}% of the {} limit", w.used, k.long())).collect();
    let used = if used.is_empty() { String::new() } else { format!(" You have used {}.", used.join(" and ")) };
    (summary, format!("It fills your limits up again.{used} Use it on claude.ai, in Settings > Usage, or it is gone."))
}

impl FreeReset {
    pub fn load() -> FreeReset {
        let saved = std::fs::read_to_string(crate::paths::free_reset_file()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_default();
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        FreeReset { done: n(&saved["done"]), told: (n(&saved["told"][0]), n(&saved["told"][1])), ..Default::default() }
    }

    fn save(&self) {
        let body = json!({ "done": self.done, "told": [self.told.0, self.told.1] }).to_string();
        let _ = crate::daemon::write_atomic(&crate::paths::free_reset_file(), body.as_bytes());
    }

    /// The time (ms) left of the one on offer, when it is time to say so: each step once, and
    /// of several that passed meanwhile (the computer was asleep) only the last.
    pub fn remind(&mut self, now_ms: u64) -> Option<u64> {
        let until = self.on_offer(now_ms)?;
        let left = until - now_ms;
        let step = STEPS.into_iter().rfind(|s| left <= *s)?;
        if self.told.0 == until && self.told.1 <= step {
            return None;
        }
        self.told = (until, step);
        self.save();
        Some(left)
    }

    /// Look at Claude Code's file, if it was written since.
    pub fn look(&mut self, now_ms: u64) {
        let file = crate::paths::claude_files().1;
        let written = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        if written != self.read {
            self.read = written;
            let json = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
            // Half written: the next look has it.
            if let Some(v) = json {
                self.until = offered_until(&v, now_ms);
            }
        }
    }

    /// When the one you still have runs out.
    pub fn on_offer(&self, now_ms: u64) -> Option<u64> {
        self.until.filter(|u| *u > now_ms && *u != self.done)
    }

    /// It is used, or you don't want to hear of it. True if there was one.
    pub fn finish(&mut self, now_ms: u64) -> bool {
        let Some(until) = self.on_offer(now_ms) else { return false };
        self.done = until;
        self.save();
        true
    }
}

/// The weekly window filled up again before its time, which is what using a reset does.
pub fn refilled(was: Option<Window>, now: Option<Window>) -> bool {
    matches!((was, now), (Some(a), Some(b)) if a.same(&b) && a.used >= 3.0 && b.used <= a.used / 4.0)
}

/// When the reset Claude Code tells of in its `.claude.json` runs out: "You have a limit reset
/// to use by Dec 24: …", kept with its other server-sent settings. By what it says, not by
/// its setting's code name, which means nothing and changes.
fn offered_until(claude_json: &Value, now_ms: u64) -> Option<u64> {
    let settings = ["cachedGrowthBookFeatures", "cachedFeatureFlags"].into_iter().filter_map(|k| claude_json.get(k)?.as_object());
    let notes = settings.flat_map(|s| s.values()).filter(|v| v["only_if_unused_reset"] == true);
    let texts = notes.filter_map(Value::as_object).flat_map(|n| n.values()).filter_map(Value::as_str);
    texts.filter_map(|t| t.split_once("limit reset to use by ")).find_map(|(_, day)| end_of_pacific_day(day, now_ms / 1000)).map(|s| s * 1000)
}

/// 11:59 pm in California, when Claude's offers end, on the day `text` starts with ("Dec
/// 24"): the next one, no more than two months off. Unix seconds.
fn end_of_pacific_day(text: &str, now: u64) -> Option<u64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut words = text.split_whitespace();
    let name = words.next()?;
    let month = MONTHS.iter().position(|m| name.starts_with(m))? as i64 + 1;
    let digits: String = words.next()?.chars().take_while(char::is_ascii_digit).collect();
    let day: i64 = digits.parse().ok().filter(|d| (1..=31).contains(d))?;
    let year = 1970 + now as i64 / 31_556_952;
    (year - 1..=year + 1).find_map(|y| {
        let date = days_to(y, month, day);
        // The first Sunday from a date on (1970-01-01 was a Thursday). Summer time there: from
        // March's second Sunday to November's first.
        let sunday = |d: i64| d + (3 - d).rem_euclid(7);
        let summer = (sunday(days_to(y, 3, 8))..sunday(days_to(y, 11, 1))).contains(&date);
        let end = date * 86_400 + 86_340 + if summer { 7 } else { 8 } * 3600;
        u64::try_from(end).ok().filter(|e| *e > now && *e - now < 60 * 86_400)
    })
}

/// Days from 1970-01-01 to a date.
fn days_to(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let of_era = y.rem_euclid(400);
    let of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    y.div_euclid(400) * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// "2d 3h", "2h 10m", "35m", "<1m".
pub fn span(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (d, h, m) {
        (0, 0, 0) => "<1m".into(),
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

/// The text of the notification for a reset, mentioning the other window if it matters.
pub fn announcement(reset: &Reset, other: Option<(Kind, Window)>, now_ms: u64) -> (String, String) {
    let summary = if still_out(reset, other) {
        "Claude's 5-hour limit reset, but the weekly one is used up".to_string()
    } else {
        format!("Claude's {} limit is back", reset.kind.long())
    };
    let mut body = if reset.used >= 99.5 {
        "You had hit it. A fresh window starts with your next message.".to_string()
    } else {
        format!("You had used {:.0}% of it. A fresh window starts with your next message.", reset.used)
    };
    if let Some((kind, w)) = other {
        let left = (w.resets_at.saturating_mul(1000).saturating_sub(now_ms)) / 1000;
        body.push_str(&format!("\nThe {} limit: {:.0}% used, resets in {}.", kind.long(), w.used, span(left)));
    }
    (summary, body)
}

/// The 5-hour limit reset while the weekly one is used up: you still can't work, so it is
/// said, but not chimed about.
pub fn still_out(reset: &Reset, other: Option<(Kind, Window)>) -> bool {
    reset.kind == Kind::FiveHour && other.is_some_and(|(k, w)| k == Kind::SevenDay && w.used >= 99.5)
}

/// The short line shown in Claude's status line, from the daemon's usage (`Tracker::json`):
/// "5h 77% left (2h 10m) · 7d 59% left (1d 4h)". What is left, as everywhere in the deck; in
/// parentheses, when it resets.
pub fn status_line(usage: &Value, now_secs: u64) -> String {
    let parts = Kind::ALL.iter().filter_map(|k| {
        let w = usage.get(k.key())?;
        let left = (100.0 - w.get("used")?.as_f64()?).clamp(0.0, 100.0);
        let resets = w.get("resets_at").and_then(Value::as_u64).map(|at| format!(" ({})", span(at.saturating_sub(now_secs))));
        Some(format!("{} {left:.0}% left{}", k.short(), resets.unwrap_or_default()))
    });
    parts.collect::<Vec<_>>().join(" · ")
}

/// `claude-deck statusline [--chain CMD]`: run by Claude Code as the status line of a
/// deck session. It passes the usage to the daemon, then prints the status line: the
/// user's own, if they have one (`chain`), else a short usage summary.
pub fn run_statusline(chain: Option<String>) {
    let mut buf = Vec::new();
    let _ = std::io::stdin().take(8 << 20).read_to_end(&mut buf);
    if let Ok(payload) = serde_json::from_slice::<Value>(&buf) {
        let mut usage = Value::Null;
        if let Some(limits) = payload.get("rate_limits").filter(|l| l.is_object()) {
            // What the daemon knows, from every session: Claude leaves out a window that reset.
            // Without the daemon, what Claude said.
            let mut own = Tracker::default();
            for (k, w) in parse(limits) {
                own.observe(k, w, None, crate::now_ms());
            }
            let sid = std::env::var("CLAUDE_DECK_SID").ok();
            let reply = proto::call(&Request::Usage { limits: limits.clone(), sid }, Duration::from_millis(300));
            usage = reply.ok().and_then(|r| r.get("usage").cloned()).unwrap_or_else(|| own.json());
        }
        if chain.is_none() {
            let line = status_line(&usage, crate::now_ms() / 1000);
            if !line.is_empty() {
                println!("{line}");
            }
            return;
        }
    }
    if let Some(cmd) = chain {
        // The user's own status line gets exactly what Claude sent.
        let Ok(mut child) = Command::new("sh").arg("-c").arg(&cmd).stdin(Stdio::piped()).stdout(Stdio::inherit()).spawn() else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&buf);
        }
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000_000_000; // ms

    fn w(used: f64, resets_in_s: u64) -> Window {
        Window { used, resets_at: NOW / 1000 + resets_in_s, ended: false }
    }

    /// 2026-12-24 17:24 UTC.
    const EVE: u64 = 1_798_133_040;

    #[test]
    fn a_free_reset_ends_with_the_day_in_california() {
        // Dec 25, 07:59 UTC: winter time.
        assert_eq!(end_of_pacific_day("Dec 24: `clau.de/reset`", EVE), Some(1_798_185_540));
        assert_eq!(end_of_pacific_day("Dec 24", 1_798_185_541), None, "over, and next year's is no offer");
        assert_eq!(end_of_pacific_day("January 3, 4pm PT", EVE), Some(1_798_185_540 + 10 * 86_400), "over new year");
        // 2026-07-04 12:00 UTC; Jul 10 ends 06:59 UTC on the 11th: summer time.
        assert_eq!(end_of_pacific_day("Jul 10.", 1_783_166_400), Some(1_783_753_140));
        for odd in ["", "soon", "Dec", "Dec soon", "Dec 99", "24 Dec"] {
            assert_eq!(end_of_pacific_day(odd, EVE), None, "{odd}");
        }
    }

    #[test]
    fn a_free_reset_is_read_from_what_claude_code_says_of_it() {
        let note = |only: bool| json!({ "cachedGrowthBookFeatures": { "x": true, "some_name": {
            "note_session": "Use your limit reset to reset it now", "note_weekly": "You have a limit reset to use by Dec 24: `clau.de/reset`", "only_if_unused_reset": only } } });
        let until = 1_798_185_540_000;
        assert_eq!(offered_until(&note(true), EVE * 1000), Some(until));
        assert_eq!(offered_until(&note(false), EVE * 1000), None);
        assert_eq!(offered_until(&json!({ "cachedGrowthBookFeatures": [1] }), EVE * 1000), None);
        assert_eq!(offered_until(&Value::Null, EVE * 1000), None);
        let mut r = FreeReset { until: Some(until), ..Default::default() };
        assert_eq!((r.on_offer(EVE * 1000), r.on_offer(until)), (Some(until), None));
        r.done = until;
        assert_eq!(r.on_offer(EVE * 1000), None);
    }

    #[test]
    fn a_free_reset_is_told_of_closer_and_closer() {
        // Which steps are due; saving is `remind`'s business.
        let min = 60_000;
        let until = 1_000_000 * min;
        let step = |left: u64| STEPS.into_iter().rfind(|s| left <= *s).unwrap();
        assert_eq!([step(600 * min), step(180 * min), step(59 * min), step(min)], [STEPS[1], STEPS[2], STEPS[3], STEPS[5]]);
        assert_eq!(step(1000 * min), u64::MAX, "found: said once");
        // Said already, for this one: not again (and nothing is written).
        let mut r = FreeReset { until: Some(until), told: (until, STEPS[2]), ..Default::default() };
        assert_eq!(r.remind(until - 100 * min), None);
        assert_eq!(r.remind(until - 170 * min), None);
        r.done = until;
        assert_eq!(r.remind(until - min), None, "used, or hidden");
        let w = Window { used: 22.4, resets_at: 1, ended: false };
        let (summary, body) = free_reset_reminder(5 * min, &[(Kind::FiveHour, w), (Kind::SevenDay, w)]);
        assert_eq!(summary, "Your free limit reset runs out in 5m");
        assert!(body.contains("You have used 22% of the 5-hour limit and 22% of the weekly limit."), "{body}");
        assert!(!free_reset_reminder(min, &[]).1.contains("You have used"));
    }

    #[test]
    fn using_a_reset_shows_in_the_weekly_window() {
        let w = |used, resets_at| Some(Window { used, resets_at, ended: false });
        assert!(refilled(w(31.0, 9000), w(0.0, 9000)));
        assert!(!refilled(w(31.0, 9000), w(16.0, 9000)), "limits doubled");
        assert!(!refilled(w(31.0, 9000), w(0.0, 900_000)), "a new week");
        assert!(!refilled(w(31.0, 9000), None) && !refilled(None, w(0.0, 9000)));
        assert!(!refilled(w(1.0, 9000), w(0.0, 9000)), "too little to tell");
    }

    #[test]
    fn reads_what_claude_sends() {
        let p = json!({
            "model": {"display_name": "Opus"},
            "rate_limits": {
                "five_hour": {"used_percentage": 23.5, "resets_at": 1738425600u64},
                "seven_day": {"used_percentage": 41.2, "resets_at": 1738857600u64},
                "spend_limit": {"used_percentage": 62.8, "resets_at": 1740787200u64}
            }
        });
        let got = parse(&p);
        assert_eq!(got.len(), 2, "spend limits (behind a gateway) are not tracked");
        assert_eq!(got[0], (Kind::FiveHour, Window { used: 23.5, resets_at: 1738425600, ended: false }));
        assert_eq!(got[1].0, Kind::SevenDay);
        // Absent for non-subscribers, and before the first reply; windows come and go alone.
        assert!(parse(&json!({"model": {}})).is_empty());
        assert_eq!(parse(&json!({"rate_limits": {"seven_day": {"used_percentage": 1, "resets_at": 5}}})).len(), 1);
        assert!(parse(&json!({"rate_limits": {"five_hour": {"used_percentage": "x", "resets_at": 5}}})).is_empty());
        // The daemon is sent only the limits object; it parses the same.
        assert_eq!(parse(&p["rate_limits"]), got);
    }

    #[test]
    fn newest_window_wins_and_stale_reports_are_ignored() {
        let mut t = Tracker::default();
        assert!(t.observe(Kind::FiveHour, w(40.0, 3600), None, NOW));
        assert!(!t.observe(Kind::FiveHour, w(30.0, 3600), None, NOW), "same window, lower reading");
        assert!(t.observe(Kind::FiveHour, w(55.0, 3600), None, NOW), "same window, fuller reading");
        assert!(!t.observe(Kind::FiveHour, w(99.0, 1800), None, NOW), "an older window never replaces a newer one");
        assert!(t.observe(Kind::FiveHour, w(2.0, 5 * 3600), None, NOW), "a newer window replaces it, even if emptier");
        assert_eq!(t.get(Kind::FiveHour).unwrap().used, 2.0);
        assert!(!t.observe(Kind::SevenDay, w(90.0, 0), None, NOW), "already over");
        assert!(t.get(Kind::SevenDay).is_none());
    }

    #[test]
    fn announces_a_reset_once_only_when_it_was_worth_it() {
        let mut t = Tracker::default();
        t.observe(Kind::FiveHour, w(100.0, 60), None, NOW);
        t.observe(Kind::SevenDay, w(30.0, 3 * 86_400), None, NOW);
        let min = 80.0;
        let late = 3_600_000;
        assert!(t.due(NOW, min, late).is_empty(), "not yet");
        let after = NOW + 61_000;
        assert_eq!(t.due(after, min, late), vec![Reset { kind: Kind::FiveHour, used: 100.0 }]);
        assert!(t.due(after + 1000, min, late).is_empty(), "said once");
        assert!(t.get(Kind::FiveHour).is_none() && t.get(Kind::SevenDay).is_some());
        // Nothing used since, and no telling when the next window ends.
        assert_eq!(t.json()["five_hour"], json!({ "used": 0, "ended": true, "reset_at": NOW / 1000 + 60 }));
        // A daemon started later says it no second time either.
        let mut back: Tracker = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert!(back.due(after + 2000, min, late).is_empty());
        assert_eq!(back.json(), t.json());
        // A session that still reports the old window changes nothing; a new window does.
        assert!(!t.observe(Kind::FiveHour, w(100.0, 60), None, after));

        // A window that was barely used resets quietly...
        t.observe(Kind::FiveHour, w(10.0, 60), None, after);
        assert!(t.due(after + 61_000, min, late).is_empty());
        assert_eq!(t.json()["five_hour"]["ended"], true, "...and is over all the same");

        // ...and one that reset while the computer slept is not news.
        t.observe(Kind::FiveHour, w(100.0, 60), None, after);
        assert!(t.due(after + 61_000 + 2 * 3_600_000, min, late).is_empty());
    }

    #[test]
    fn survives_a_restart() {
        let mut t = Tracker::default();
        t.observe(Kind::FiveHour, w(88.0, 600), None, NOW);
        let back: Tracker = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(back, t);
        assert_eq!(t.json()["five_hour"]["used"], 88.0);
        assert!(t.json().get("seven_day").is_none());
    }

    #[test]
    fn reads_naturally() {
        assert_eq!(span(0), "<1m");
        assert_eq!(span(35 * 60), "35m");
        assert_eq!(span(2 * 3600 + 10 * 60), "2h 10m");
        assert_eq!(span(2 * 86_400 + 3 * 3600 + 59), "2d 3h");

        let reset = Reset { kind: Kind::FiveHour, used: 100.0 };
        let (s, b) = announcement(&reset, Some((Kind::SevenDay, w(41.2, 2 * 86_400 + 3 * 3600))), NOW);
        assert_eq!(s, "Claude's 5-hour limit is back");
        assert!(b.contains("hit it") && b.contains("weekly limit: 41% used, resets in 2d 3h"), "{b}");
        let (s, b) = announcement(&Reset { kind: Kind::SevenDay, used: 87.0 }, None, NOW);
        assert_eq!(s, "Claude's weekly limit is back");
        assert!(b.contains("87%") && !b.contains('\n'), "{b}");

        let p = json!({"rate_limits": {
            "five_hour": {"used_percentage": 23.5, "resets_at": NOW / 1000 + 2 * 3600 + 600},
            "seven_day": {"used_percentage": 41.2, "resets_at": NOW / 1000 + 86_400}}});
        let mut t = Tracker::default();
        for (k, win) in parse(&p) {
            t.observe(k, win, None, NOW);
        }
        assert_eq!(status_line(&t.json(), NOW / 1000), "5h 76% left (2h 10m) · 7d 59% left (1d 0h)");
        t.due(NOW + 3 * 3_600_000, 0.0, 0);
        assert_eq!(status_line(&t.json(), NOW / 1000 + 3 * 3600), "5h 100% left · 7d 59% left (21h 0m)");
        assert_eq!(status_line(&json!({}), NOW / 1000), "");

        let (s, _) = announcement(&reset, Some((Kind::SevenDay, w(100.0, 86_400))), NOW);
        assert!(s.contains("weekly one is used up"), "{s}");
    }

    #[test]
    fn a_limit_given_back_shows_and_an_old_number_does_not() {
        let mut t = Tracker::default();
        assert!(t.observe(Kind::SevenDay, w(100.0, 86_400), Some("a"), NOW));
        assert!(!t.observe(Kind::SevenDay, w(60.0, 86_400), Some("idle"), NOW), "a session that has not replied for a while");
        assert!(!t.observe(Kind::SevenDay, w(60.0, 86_400), Some("idle"), NOW), "saying it again");
        assert!(t.observe(Kind::SevenDay, w(10.0, 86_401), Some("a"), NOW), "it went down for a session: you upgraded");
        assert_eq!(t.get(Kind::SevenDay).unwrap().used, 10.0);
        // A second's difference is no newer window.
        assert!(!t.observe(Kind::SevenDay, w(5.0, 86_430), Some("b"), NOW));
        t.forget_session("a");
        assert!(!t.observe(Kind::SevenDay, w(3.0, 86_400), Some("a"), NOW));
    }
}

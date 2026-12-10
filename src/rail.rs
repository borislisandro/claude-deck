//! The session rail: the list of every workspace and session down the left edge of each
//! deck tab. kitty's watcher (watcher.py) opens one per tab and holds it in place; this
//! draws it, from the daemon's long-poll, and turns clicks and keys into deck actions.
//! It is never a session: it registers nothing, and the deck looks past it.

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;
use std::sync::mpsc;
use std::time::Duration;

use crate::critter;
use crate::picker::{ACCENT, GREEN, MUTED, RED, SELECTED_BG, YELLOW, elapsed, status_color};
use crate::proto::{self, Placement, Request, Side};

/// One line of the rail's list.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// A workspace (kitty tab), the top of its box: its 1-based place, its name, its most
    /// urgent session's state, and whether this rail is in it. Its name is its sessions'
    /// project when they share one, else "Session group N".
    /// `zoomed`: one pane shown full size (F8), the others and its rail hidden.
    Workspace { tab: u64, number: usize, name: String, status: String, seen: bool, since: u64, here: bool, count: usize, zoomed: bool },
    /// A session: its line (`label`: its project, or what it is about where the
    /// workspace already names the project), then a muted line of detail.
    Session { sid: String, index: u64, window: u64, label: String, status: String, seen: bool, since: u64, focused: bool },
    Detail { sid: String, text: String },
    /// A pane that isn't a session yet (the project picker) or a plain shell.
    Other { window: u64 },
    /// The bottom of a workspace's box.
    End { here: bool },
    /// Between two workspaces' boxes.
    Gap,
    /// While a session is dragged: drop it here for a workspace of its own.
    Drop,
}

/// What a row stands for, to click, hover or drop on: a session's card (both its
/// lines), a workspace's header, or the new-workspace zone.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Session(String),
    Workspace(u64),
    NewWorkspace,
}

fn target(row: &Row) -> Option<Target> {
    match row {
        Row::Session { sid, .. } | Row::Detail { sid, .. } => Some(Target::Session(sid.clone())),
        Row::Workspace { tab, .. } => Some(Target::Workspace(*tab)),
        Row::Drop => Some(Target::NewWorkspace),
        _ => None,
    }
}

/// Where a dragged session would go if dropped on row `i`: the workspace that row is
/// in (its header, a card, the gap under it), or a new one. On another session's card:
/// beside that session's pane, on the side the pointer picks (`beside`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum DropTo {
    Workspace { tab: u64, number: usize },
    Beside { tab: u64, number: usize, window: u64, side: Side },
    New,
}

/// On another session's card while dragging `dragged`: beside that session's pane. The
/// card's first line is its left and right, its second line above and below; the half of
/// the line under the pointer picks. `mid`: the column halfway across the card.
fn beside(rows: &[Row], i: usize, column: u16, mid: u16, dragged: &str) -> Option<DropTo> {
    let (window, first) = card_window(rows, i)?;
    let sid = rows[i].sid()?;
    if sid == dragged {
        return None;
    }
    let Some(DropTo::Workspace { tab, number }) = drop_at(rows, i) else { return None };
    let side = match (first, column < mid) {
        (true, true) => Side::Left,
        (true, false) => Side::Right,
        (false, true) => Side::Top,
        (false, false) => Side::Bottom,
    };
    Some(DropTo::Beside { tab, number, window, side })
}

/// The pane of the session whose card row `i` is part of, and whether it's the card's
/// first line.
fn card_window(rows: &[Row], i: usize) -> Option<(u64, bool)> {
    match rows.get(i)? {
        Row::Session { window, .. } => Some((*window, true)),
        Row::Detail { sid, .. } => rows[..i].iter().rev().find_map(|r| match r {
            Row::Session { sid: s, window, .. } if s == sid => Some((*window, false)),
            _ => None,
        }),
        _ => None,
    }
}

fn drop_at(rows: &[Row], i: usize) -> Option<DropTo> {
    if matches!(rows.get(i)?, Row::Drop) {
        return Some(DropTo::New);
    }
    rows[..=i].iter().rev().find_map(|r| match r {
        Row::Workspace { tab, number, .. } => Some(DropTo::Workspace { tab: *tab, number: *number }),
        _ => None,
    })
}

/// A session being dragged: which, from which workspace, and where it would land.
#[derive(Clone, Debug, PartialEq)]
struct Drag {
    sid: String,
    from: u64,
    over: Option<DropTo>,
}

impl Row {
    fn sid(&self) -> Option<&str> {
        match self {
            Row::Session { sid, .. } | Row::Detail { sid, .. } => Some(sid),
            _ => None,
        }
    }
}

/// Lower is more urgent; a workspace shows its most urgent session (as tab_bar.py does).
fn rank(status: &str, seen: bool) -> u8 {
    match (status, seen) {
        ("needs_you", _) => 0,
        ("your_turn", false) => 1,
        ("working", _) => 2,
        ("background", _) => 3,
        ("your_turn", true) => 4,
        _ => 5,
    }
}

pub fn glyph(status: &str, seen: bool) -> &'static str {
    match (status, seen) {
        ("working", _) => "●",
        ("needs_you", _) => "◆",
        ("your_turn", false) => "●",
        ("your_turn", true) => "○",
        ("background", _) => "◐",
        _ => "◌",
    }
}

/// The rail's rows from the daemon's state, for the rail in kitty window `me`.
/// Workspaces come in the deck's tab order (the watcher's `tabs`); a daemon or watcher
/// too old to report tabs gets the sessions grouped by their `tab` field instead.
pub fn rows(state: &Value, me: Option<u64>) -> Vec<Row> {
    let sessions: Vec<&Value> = state["sessions"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let by_window = |w: u64| sessions.iter().copied().find(|s| s["kitty_window"].as_u64() == Some(w));
    let focused = state["focused_window"].as_u64();
    // (tab id, its panes, whether this rail is in it, its number). The number is its place
    // among all of kitty's tabs, as Alt+N and "move to workspace N" count them, even
    // where a tab with no panes (a dialog) isn't listed.
    let mut tabs: Vec<(u64, Vec<u64>, bool, usize, bool)> = state["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, t)| {
            let id = t["id"].as_u64()?;
            let wins: Vec<u64> = t["windows"].as_array()?.iter().filter_map(Value::as_u64).collect();
            let here = me.is_some_and(|m| t["rails"].as_array().is_some_and(|r| r.iter().any(|x| x.as_u64() == Some(m))));
            Some((id, wins, here, i + 1, t["zoomed"].as_bool().unwrap_or(false)))
        })
        .filter(|(_, wins, _, _, _)| !wins.is_empty())
        .collect();
    if tabs.is_empty() {
        for s in &sessions {
            let (Some(tab), Some(w)) = (s["tab"].as_u64().or(s["kitty_window"].as_u64()), s["kitty_window"].as_u64()) else { continue };
            match tabs.iter_mut().find(|t| t.0 == tab) {
                Some(t) => t.1.push(w),
                None => {
                    let n = tabs.len() + 1;
                    tabs.push((tab, vec![w], false, n, false));
                }
            }
        }
    }
    let mut out = vec![];
    for (tab, wins, here, number, zoomed) in &tabs {
        let members: Vec<&Value> = wins.iter().filter_map(|w| by_window(*w)).collect();
        let top = members
            .iter()
            .min_by_key(|s| rank(s["status"].as_str().unwrap_or(""), s["seen"].as_bool().unwrap_or(true)))
            .copied();
        let project = |s: &Value| s["project"].as_str().unwrap_or("").to_string();
        // One project for the whole workspace: it is the workspace's name, and its cards
        // say what each session is about instead of repeating it.
        let shared = members.first().map(|f| project(f)).filter(|p| members.iter().all(|s| project(s) == *p));
        let name = match (&shared, members.len()) {
            (_, 0) => "new session".to_string(),
            (Some(p), _) => p.clone(),
            (None, _) => format!("Session group {number}"),
        };
        if !out.is_empty() {
            out.push(Row::Gap);
        }
        out.push(Row::Workspace {
            tab: *tab,
            number: *number,
            name,
            status: top.and_then(|s| s["status"].as_str()).unwrap_or("").to_string(),
            seen: top.and_then(|s| s["seen"].as_bool()).unwrap_or(true),
            since: top.and_then(|s| s["since"].as_u64()).unwrap_or(0),
            here: *here,
            count: members.len(),
            zoomed: *zoomed,
        });
        for w in wins {
            let Some(s) = by_window(*w) else {
                out.push(Row::Other { window: *w });
                continue;
            };
            let sid = s["sid"].as_str().unwrap_or("").to_string();
            let label = if shared.is_some() { about(s) } else { project(s) };
            out.push(Row::Session {
                sid: sid.clone(),
                index: s["index"].as_u64().unwrap_or(0),
                window: *w,
                label,
                status: s["status"].as_str().unwrap_or("").to_string(),
                seen: s["seen"].as_bool().unwrap_or(true),
                since: s["since"].as_u64().unwrap_or(0),
                focused: focused == Some(*w),
            });
            // A card is always two lines, both of them the session's: a click lands on
            // the session it looks like it's on. Where the label is the topic, the detail
            // line doesn't say it again.
            out.push(Row::Detail { sid, text: detail(s, shared.is_none()) });
        }
        out.push(Row::End { here: *here });
    }
    out
}

/// What a session is about, for its card where the workspace names its project: the
/// conversation's title, else its last prompt, else that it's new.
fn about(s: &Value) -> String {
    if let Some(t) = s["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
        return t.to_string();
    }
    if let Some(p) = s["last_prompt"].as_str().and_then(|p| p.lines().map(str::trim).find(|l| !l.is_empty())) {
        return p.to_string();
    }
    "new conversation".to_string()
}

/// What a session's second line says: its error, else what it's doing or waiting on,
/// else (with `topic`) what the conversation is about, else its branch and model.
fn detail(s: &Value, topic: bool) -> String {
    if let Some(e) = s["error"].as_str() {
        return format!("! {e}");
    }
    let status = s["status"].as_str().unwrap_or("");
    if matches!(status, "working" | "needs_you") {
        if let Some(a) = s["last_action"].as_str() {
            return a.to_string();
        }
    }
    if topic && let Some(t) = s["title"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
        return t.to_string();
    }
    let mut parts = vec![];
    if let Some(b) = s["branch"].as_str() {
        parts.push(format!("⎇ {b}"));
    }
    if let Some(m) = s["model"].as_str() {
        parts.push(m.to_string());
    }
    parts.join(" · ")
}

/// How long a session has waited on you, as the tab bar says it: nothing under a
/// minute, then "4m", "1h05".
pub fn waited(now: u64, since: u64, status: &str, seen: bool) -> String {
    let waiting = status == "needs_you" || (status == "your_turn" && !seen);
    if !waiting || now == 0 || now.saturating_sub(since) < 60_000 {
        return String::new();
    }
    elapsed(now, since)
}

/// "▰▰▰▱▱" for the share of a limit that is left, `n` cells wide.
/// The header's height: the title, a bar per usage limit, a rule.
const HEAD: u16 = 4;

/// One usage limit, as the panel's popup has it: its name, the percent LEFT (whole; all of
/// it once its reset time has passed), and how long until it resets.
#[derive(Debug, PartialEq)]
pub struct Limit {
    pub label: &'static str,
    pub left: u32,
    pub resets_in: Option<u64>,
}

/// The 5-hour and weekly limits from the daemon's `usage` ({ five_hour: { used, resets_at
/// (s) }, seven_day: … }), at `now_ms`. logic.js's usageMeters, for the rail.
pub fn limits(usage: &Value, now_ms: u64) -> Vec<Limit> {
    [("five_hour", "5-hour"), ("seven_day", "Weekly")]
        .into_iter()
        .filter_map(|(key, label)| {
            let w = &usage[key];
            let used = w["used"].as_f64()?;
            let resets_in = w["resets_at"].as_u64().map(|s| (s * 1000).saturating_sub(now_ms)).filter(|ms| *ms > 0);
            let left = if resets_in.is_some() || w["resets_at"].is_null() { (100.0 - used).round().clamp(0.0, 100.0) as u32 } else { 100 };
            Some(Limit { label, left, resets_in })
        })
        .collect()
}

/// A duration as the popup says it: "3d 4h", "2h 10m", "5m", "<1m".
pub fn span_of(ms: u64) -> String {
    let s = ms / 1000;
    let (d, h, m) = (s / 86400, (s % 86400) / 3600, (s % 3600) / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        "<1m".to_string()
    }
}

/// Green from half left up, yellow under half, red under a fifth: the popup's levels.
fn left_color(left: u32) -> Color {
    match left {
        50.. => GREEN,
        20.. => YELLOW,
        _ => RED,
    }
}


/// Cut `s` to `w` characters, with an ellipsis if it was longer.
fn fit(s: &str, w: usize) -> String {
    if s.chars().count() <= w {
        return s.to_string();
    }
    let mut out: String = s.chars().take(w.saturating_sub(1)).collect();
    out.push('…');
    out
}

struct Ui {
    state: Option<Value>,
    error: Option<String>,
    /// The selected row (keyboard), an index into `rows`.
    selected: Option<usize>,
    scroll: usize,
    me: Option<u64>,
    /// Where the list was drawn last, to map clicks to rows.
    list_area: Rect,
    /// Narrow (ctrl+shift+b): a glyph and a number per session, nothing else.
    compact: bool,
    /// `m` was pressed on this session: the next digit moves it to that workspace.
    moving: Option<String>,
    /// Pixel critters, when kitty can show them.
    critters: Option<Critters>,
    /// What the pointer is over (highlighted), and when it last moved.
    hover: Option<Target>,
    last_motion: Option<std::time::Instant>,
    /// The left button went down here (a row and what it stands for): a click on release,
    /// or the start of a drag.
    press: Option<(usize, Target)>,
    drag: Option<Drag>,
    /// Where the pointer was last seen (column, row).
    pointer: Option<(u16, u16)>,
    /// `press` is a click kitty kept for itself (see `on_focus`), and when it came.
    kept: Option<std::time::Instant>,
    /// The session just asked for, and when: shown as the one you're in at once, before
    /// the daemon says so.
    going: Option<(String, std::time::Instant)>,
    /// Whether the rail is the focused pane (kitty's focus reports).
    has_focus: bool,
    /// The pointer last moved over the rail while another pane had the focus: where a
    /// click that focuses the rail comes from (`on_focus`).
    moved_unfocused: bool,
    /// The deck said the focus coming next is from the keyboard (`KEYBOARD_FOCUS`), and when.
    keyboard_focus: Option<std::time::Instant>,
}

/// The critter animations this rail has sent kitty, by what they show, and what is yet
/// to be sent (written out after each draw).
#[derive(Default)]
struct Critters {
    ids: std::collections::HashMap<(critter::Mood, critter::Rgba, u16, u16), u32>,
    pending: String,
}

/// Under the pointer, and where a drop would land.
const HOVER_BG: Color = Color::Rgb(0x34, 0x27, 0x2a);
const DROP_BG: Color = Color::Rgb(0x4a, 0x2c, 0x22);
/// The edges of the boxes of workspaces the rail isn't in.
const EDGE: Color = Color::Rgb(0x5a, 0x4c, 0x4e);
/// Session names and other workspaces' names: quieter than the one you're in.
const LABEL: Color = Color::Rgb(0xc8, 0xb8, 0xba);

/// The rail's image ids start here (any id would do: each pane has its own images).
const CRITTER_IDS: u32 = 0xC0DE00;

impl Critters {
    /// The placeholder for a critter, `cols` × `rows` cells, sending its animation
    /// first if this rail hasn't yet.
    fn cells(&mut self, mood: critter::Mood, accent: critter::Rgba, cols: u16, rows: u16) -> (u32, Color) {
        let next = CRITTER_IDS + self.ids.len() as u32;
        let id = *self.ids.entry((mood, accent, cols, rows)).or_insert_with(|| {
            self.pending.push_str(&critter::upload(next, &critter::animation(mood, accent), cols, rows));
            next
        });
        let (r, g, b) = critter::id_color(id);
        (id, Color::Rgb(r, g, b))
    }

    fn span(&mut self, mood: critter::Mood, accent: critter::Rgba, cols: u16, rows: u16, row: usize) -> Span<'static> {
        let (_, color) = self.cells(mood, accent, cols, rows);
        Span::styled(critter::placeholder(row, cols as usize), Style::default().fg(color))
    }

    /// Send everything again (kitty may drop a pane's images when it clears it).
    fn resend(&mut self) {
        self.ids.clear();
    }
}

/// How wide a session's critter is: four cells by two lines, down its card.
const CARD_CRITTER: u16 = 4;

/// A session's name, in its state's color: green working, yellow when it needs you, red
/// when it's done and you haven't looked, purple with work in the background. Once you've
/// seen it, or it has exited, plain grey: nothing going on.
fn label_color(status: &str, seen: bool) -> Color {
    match (status, seen) {
        ("your_turn", true) | ("exited", _) | ("", _) => LABEL,
        _ => status_color(status, seen),
    }
}

/// A status's color, for a critter's antenna light.
fn accent(status: &str, seen: bool) -> critter::Rgba {
    match status_color(status, seen) {
        Color::Rgb(r, g, b) => critter::Rgba(r, g, b, 255),
        _ => critter::DECK_ACCENT,
    }
}

/// Critters only where kitty draws them, and when the config wants them.
fn critters_wanted() -> bool {
    std::env::var("KITTY_WINDOW_ID").is_ok_and(|v| !v.is_empty())
        && std::env::var("TERM").is_ok_and(|t| t.contains("kitty"))
        && crate::config::Config::load().rail.critters
}

/// Below this many columns the rail draws itself compact.
const COMPACT_BELOW: u16 = 14;

impl Ui {
    fn new(state: Option<Value>, me: Option<u64>, critters: Option<Critters>) -> Ui {
        Ui {
            state,
            error: None,
            selected: None,
            scroll: 0,
            me,
            list_area: Rect::default(),
            compact: false,
            moving: None,
            critters,
            hover: None,
            last_motion: None,
            pointer: None,
            kept: None,
            going: None,
            has_focus: false,
            moved_unfocused: false,
            keyboard_focus: None,
            press: None,
            drag: None,
        }
    }

    fn rows(&self) -> Vec<Row> {
        let mut all = self.state.as_ref().map(|s| rows(s, self.me)).unwrap_or_default();
        if let Some((sid, at)) = &self.going
            && at.elapsed() < GOING_FOR
        {
            for r in &mut all {
                if let Row::Session { sid: s, focused, .. } = r {
                    *focused = s == sid;
                }
            }
        }
        if self.drag.is_some() {
            all.push(Row::Drop);
        }
        if self.compact { compact(all) } else { all }
    }

    /// The row under a point of the screen, if it is in the list.
    fn row_at(&self, column: u16, row: u16) -> Option<usize> {
        let a = self.list_area;
        let inside = column >= a.x && column < a.x + a.width && row >= a.y && row < a.y + a.height;
        inside.then(|| self.scroll + (row - a.y) as usize)
    }
}

/// The rows a narrow rail keeps: workspaces and sessions.
pub fn compact(rows: Vec<Row>) -> Vec<Row> {
    rows.into_iter().filter(|r| matches!(r, Row::Workspace { .. } | Row::Session { .. })).collect()
}

fn draw(f: &mut Frame, ui: &mut Ui) {
    let area = f.area();
    ui.compact = area.width < COMPACT_BELOW;
    if ui.compact {
        return draw_compact(f, ui);
    }
    let [head, list, foot] = Layout::vertical([Constraint::Length(HEAD), Constraint::Min(1), Constraint::Length(2)]).areas(area);
    let w = area.width as usize;

    // The deck's mark (its critter, doing what the whole deck does) and the usage meters.
    let deck_mood = ui.state.as_ref().map(|st| {
        let sessions = st["sessions"].as_array().map(Vec::as_slice).unwrap_or_default();
        critter::deck_mood(sessions.iter().filter_map(|s| s["status"].as_str()))
    });
    let mut mark = |row: usize| -> Span<'static> {
        match (&mut ui.critters, deck_mood) {
            (Some(c), Some(mood)) => c.span(mood, critter::DECK_ACCENT, 4, 2, row),
            _ if row == 0 => Span::styled(" ✻", Style::default().fg(ACCENT)),
            _ => Span::raw("  "),
        }
    };
    let mut head_lines = vec![Line::from(vec![
        mark(0),
        Span::raw(" "),
        Span::styled("CLAUDE DECK", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
    ])];
    // Your usage limits, as the panel's popup says them: what is LEFT of each, and when it
    // resets. Beside the deck's critter.
    let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let limits: Vec<Limit> = ui.state.as_ref().map(|st| limits(&st["usage"], now_ms)).unwrap_or_default();
    let lower = mark(1);
    let indent = " ".repeat(lower.width());
    let mut lower = Some(lower);
    for i in 0..2 {
        // The critter's lower half beside the first; the second lines up under it.
        let lead = lower.take().unwrap_or_else(|| Span::raw(indent.clone()));
        let mut spans = vec![lead, Span::raw(" ")];
        if let Some(l) = limits.get(i) {
            let color = left_color(l.left);
            let what = if l.left == 0 { "used up".to_string() } else { format!("{}% left", l.left) };
            spans.push(Span::styled(format!("{:<6} ", l.label), Style::default().fg(MUTED)));
            spans.push(Span::styled(what, Style::default().fg(color).add_modifier(Modifier::BOLD)));
            if let Some(r) = l.resets_in.map(span_of) {
                let used: usize = spans.iter().map(Span::width).sum();
                let resets = format!("↻ {r}");
                let room = w.saturating_sub(used + 1);
                if room > resets.chars().count() {
                    spans.push(Span::raw(" ".repeat(room - resets.chars().count())));
                    spans.push(Span::styled(resets, Style::default().fg(MUTED)));
                }
            }
        }
        head_lines.push(Line::from(spans));
    }
    head_lines.push(Line::from(Span::styled(format!(" {}", "─".repeat(w.saturating_sub(2))), Style::default().fg(MUTED))));
    f.render_widget(Paragraph::new(head_lines), head);

    // The list.
    ui.list_area = list;
    let rows = ui.rows();
    let now = ui.state.as_ref().and_then(|s| s["now"].as_u64()).unwrap_or(0);
    let height = list.height as usize;
    if let Some(sel) = ui.selected {
        if sel < ui.scroll {
            ui.scroll = sel;
        } else if sel >= ui.scroll + height {
            ui.scroll = sel + 1 - height;
        }
    }
    ui.scroll = ui.scroll.min(rows.len().saturating_sub(height));
    let mut lines: Vec<Line> = vec![];
    if let Some(e) = &ui.error {
        // Nothing to click while the daemon is away: the list would be stale.
        lines.push(Line::from(Span::styled(" waiting for claude-deck…", Style::default().fg(MUTED))));
        lines.push(Line::from(Span::styled(format!(" {}", fit(e, w.saturating_sub(2))), Style::default().fg(MUTED))));
        ui.list_area = Rect::default();
        f.render_widget(Paragraph::new(lines), list);
        return draw_footer(f, ui, foot);
    }
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(" no sessions yet", Style::default().fg(MUTED))));
    }
    let dragged = ui.drag.as_ref().map(|d| d.sid.clone());
    let drop_over = ui.drag.as_ref().and_then(|d| d.over.map(|o| (o, d.from)));
    // Each workspace is a box: its name in the top edge, its sessions' cards inside. The
    // box of the workspace this rail is in is drawn in the accent color.
    let iw = w.saturating_sub(3);
    let mut in_here = false;
    for (i, row) in rows.iter().enumerate() {
        if let Row::Workspace { here, .. } = row {
            in_here = *here;
        }
        if i < ui.scroll || i >= ui.scroll + height {
            continue;
        }
        let selected = ui.selected == Some(i);
        let edge = Style::default().fg(if in_here { ACCENT } else { EDGE });
        let card_focused = match row {
            Row::Session { focused, .. } => *focused,
            Row::Detail { sid, .. } => rows[..i].iter().rev().find_map(|r| match r {
                Row::Session { sid: s, focused, .. } if s == sid => Some(*focused),
                _ => None,
            }) == Some(true),
            _ => false,
        };
        // A card's lines: the left edge (a heavy accent bar on the session you're in),
        // the inside, the right edge.
        let card = |inner: Vec<Span<'static>>| -> Line<'static> {
            let used: usize = inner.iter().map(Span::width).sum();
            let mut spans = vec![
                Span::raw(" "),
                if card_focused || selected { Span::styled("┃", Style::default().fg(ACCENT)) } else { Span::styled("│", edge) },
            ];
            spans.extend(inner);
            spans.push(Span::raw(" ".repeat(iw.saturating_sub(used))));
            spans.push(Span::styled("│", edge));
            Line::from(spans)
        };
        let mut line = match row {
            Row::Workspace { number, name, here, zoomed, .. } => {
                // "╭ 1 Mt2-Fishbot ─────╮"; "Session group 3" already says its number. A
                // zoomed one says so, and how to undo it: "─ ⤢ F8 ╮".
                let num = if name.ends_with(&format!(" {number}")) { String::new() } else { format!("{number} ") };
                let zoom = if *zoomed { " ⤢ F8" } else { "" };
                let zoom_w = zoom.chars().count();
                // " ╭ " + number and name + " " + the edge + mark + "╮": as wide as the box.
                let room = iw.saturating_sub(2 + num.chars().count() + 1 + zoom_w);
                let name = fit(name, room);
                let fill = iw.saturating_sub(2 + num.chars().count() + name.chars().count() + zoom_w);
                let name_style = if *here { Style::default().fg(Color::White).add_modifier(Modifier::BOLD) } else { Style::default().fg(LABEL).add_modifier(Modifier::BOLD) };
                Line::from(vec![
                    Span::styled(" ╭ ", edge),
                    Span::styled(num, edge.add_modifier(Modifier::BOLD)),
                    Span::styled(name, name_style),
                    Span::styled(format!(" {}", "─".repeat(fill)), edge),
                    Span::styled(zoom, Style::default().fg(YELLOW).add_modifier(Modifier::BOLD)),
                    Span::styled("╮", edge),
                ])
            }
            Row::Session { label, status, seen, since, focused, .. } => {
                let color = status_color(status, *seen);
                let timer = waited(now, *since, status, *seen);
                // Its critter, two lines tall down the card, then its state's light; the
                // name in the state's color too.
                let mut spans = vec![Span::raw(" ")];
                if let Some(c) = &mut ui.critters {
                    spans.push(c.span(critter::session_mood(status), accent(status, *seen), CARD_CRITTER, 2, 0));
                    spans.push(Span::raw(" "));
                }
                spans.push(Span::styled(glyph(status, *seen), Style::default().fg(color)));
                spans.push(Span::raw(" "));
                let used: usize = spans.iter().map(Span::width).sum();
                let name_w = iw.saturating_sub(used + timer.chars().count() + 2);
                let mut name_style = Style::default().fg(label_color(status, *seen));
                if *focused {
                    name_style = name_style.add_modifier(Modifier::BOLD);
                }
                spans.push(Span::styled(format!("{:<name_w$}", fit(label, name_w)), name_style));
                spans.push(Span::styled(format!(" {timer} "), Style::default().fg(color)));
                card(spans)
            }
            Row::Detail { sid, text } => {
                // Under the name: the critter's lower half, then the text.
                let mut spans = vec![Span::raw(" ")];
                let owner = rows[..i].iter().rev().find_map(|r| match r {
                    Row::Session { sid: s, status, seen, .. } if s == sid => Some((status.clone(), *seen)),
                    _ => None,
                });
                if let (Some(c), Some((status, seen))) = (&mut ui.critters, &owner) {
                    spans.push(c.span(critter::session_mood(status), accent(status, *seen), CARD_CRITTER, 2, 1));
                    spans.push(Span::raw(" "));
                }
                spans.push(Span::raw("  "));
                let used: usize = spans.iter().map(Span::width).sum();
                spans.push(Span::styled(fit(text, iw.saturating_sub(used + 1)), Style::default().fg(MUTED)));
                card(spans)
            }
            Row::Other { .. } => card(vec![Span::styled(" ◌  picking a project…", Style::default().fg(MUTED))]),
            Row::End { .. } => Line::from(Span::styled(format!(" ╰{}╯", "─".repeat(iw)), edge)),
            Row::Gap => Line::from(""),
            Row::Drop => {
                let label = " new workspace ";
                let side = w.saturating_sub(label.chars().count() + 2) / 2;
                Line::from(Span::styled(
                    format!(" {}{label}{}", "┄".repeat(side), "┄".repeat(side)),
                    Style::default().fg(if drop_over.map(|(o, _)| o) == Some(DropTo::New) { ACCENT } else { MUTED }),
                ))
            }
        };
        // The card a drag is over: its four sides to drop on, the one under the pointer lit.
        if let Some((DropTo::Beside { window, side, .. }, _)) = drop_over
            && let Some((w_here, first)) = card_window(&rows, i)
            && w_here == window
        {
            let (a, b) = if first { (Side::Left, Side::Right) } else { (Side::Top, Side::Bottom) };
            let (la, lb) = if first { ("◀ left", "right ▶") } else { ("▲ above", "below ▼") };
            let half = iw / 2;
            let zone = |label: &str, s: Side, width: usize| {
                let pad = width.saturating_sub(label.chars().count());
                let text = format!("{}{label}{}", " ".repeat(pad / 2), " ".repeat(pad - pad / 2));
                if s == side {
                    Span::styled(text, Style::default().fg(Color::White).bg(DROP_BG).add_modifier(Modifier::BOLD))
                } else {
                    Span::styled(text, Style::default().fg(MUTED))
                }
            };
            line = Line::from(vec![
                Span::raw(" "),
                Span::styled("┃", Style::default().fg(ACCENT)),
                zone(la, a, half),
                zone(lb, b, iw - half),
                Span::styled("│", edge),
            ]);
            lines.push(line);
            continue;
        }
        // What a drop would do, what the pointer is on, the keyboard's choice: the inside of
        // the box lights up (a header, all of it). The session being dragged is greyed out.
        let tgt = target(row);
        let over_ws = drop_over.is_some_and(|(o, from)| match (o, drop_at(&rows, i)) {
            (DropTo::Workspace { tab, .. }, Some(DropTo::Workspace { tab: t, .. })) => tab == t && tab != from && !matches!(row, Row::Gap),
            (DropTo::New, Some(DropTo::New)) => true,
            _ => false,
        });
        let bg = if over_ws {
            Some(DROP_BG)
        } else if selected {
            Some(SELECTED_BG)
        } else if ui.drag.is_none() && tgt.is_some() && ui.hover == tgt {
            Some(HOVER_BG)
        } else {
            None
        };
        let inside = |line: &mut Line, f: &dyn Fn(Style) -> Style| {
            let n = line.spans.len();
            let span_range = if matches!(row, Row::Session { .. } | Row::Detail { .. } | Row::Other { .. }) { 2..n - 1 } else { 0..n };
            for sp in &mut line.spans[span_range] {
                sp.style = f(sp.style);
            }
        };
        if let Some(bg) = bg {
            inside(&mut line, &|st| st.bg(bg));
        }
        if dragged.is_some() && dragged.as_deref() == row.sid() {
            inside(&mut line, &|st| st.fg(MUTED).add_modifier(Modifier::DIM));
        }
        lines.push(line);
    }
    f.render_widget(Paragraph::new(lines), list);

    draw_footer(f, ui, foot);
}

/// Key hints, what `m` waits for, or what a drag will do.
fn draw_footer(f: &mut Frame, ui: &Ui, foot: Rect) {
    if let Some(d) = &ui.drag {
        let what = match d.over {
            Some(DropTo::Beside { number, side, .. }) => format!("{} it, in {number}", match side {
                Side::Left => "left of",
                Side::Right => "right of",
                Side::Top => "above",
                Side::Bottom => "below",
            }),
            Some(DropTo::Workspace { tab, number }) if tab != d.from => format!("to workspace {number}"),
            Some(DropTo::New) => "to a new workspace".to_string(),
            _ => "onto a workspace".to_string(),
        };
        let l1 = Line::from(vec![Span::styled(" drop ", Style::default().fg(MUTED)), Span::styled(what, Style::default().fg(ACCENT))]);
        let l2 = Line::from(Span::styled(" Esc cancels", Style::default().fg(MUTED)));
        f.render_widget(Paragraph::new(vec![l1, l2]), foot);
        return;
    }
    if ui.moving.is_some() {
        let l = Line::from(vec![Span::styled(" move to workspace ", Style::default().fg(MUTED)), Span::styled("1-9 · 0 new", Style::default().fg(ACCENT))]);
        f.render_widget(Paragraph::new(vec![l]), foot);
        return;
    }
    let hint = |k: &str, what: &str| {
        vec![Span::styled(k.to_string(), Style::default().fg(ACCENT)), Span::styled(format!(" {what}  "), Style::default().fg(MUTED))]
    };
    let mut l1 = vec![Span::raw(" ")];
    l1.extend(hint("F4", "new"));
    l1.extend(hint("F5", "split"));
    let mut l2 = vec![Span::raw(" ")];
    l2.extend(hint("drag", "move"));
    l2.extend(hint("F1", "find"));
    f.render_widget(Paragraph::new(vec![Line::from(l1), Line::from(l2)]), foot);
}

/// The narrow rail: the deck's mark, then per workspace its number and per session its
/// state glyph and number.
fn draw_compact(f: &mut Frame, ui: &mut Ui) {
    let area = f.area();
    let [head, list] = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(area);
    f.render_widget(Paragraph::new(vec![Line::from(Span::styled(" ✻", Style::default().fg(ACCENT))), Line::from("")]), head);
    ui.list_area = list;
    let rows = ui.rows();
    let height = list.height as usize;
    ui.scroll = ui.scroll.min(rows.len().saturating_sub(height));
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .skip(ui.scroll)
        .take(height)
        .map(|(i, row)| {
            let mut line = match row {
                Row::Workspace { number, here, .. } => Line::from(Span::styled(
                    format!(" {}{number}", if *here { "▾" } else { "▸" }),
                    Style::default().fg(if *here { ACCENT } else { MUTED }).add_modifier(Modifier::BOLD),
                )),
                Row::Session { index, status, seen, focused, .. } => Line::from(vec![
                    Span::styled(if *focused { "▌" } else { " " }, Style::default().fg(ACCENT)),
                    Span::styled(glyph(status, *seen), Style::default().fg(status_color(status, *seen))),
                    Span::styled(format!("{index}"), Style::default().fg(MUTED)),
                ]),
                _ => Line::from(""),
            };
            if ui.selected == Some(i) {
                line = line.style(Style::default().bg(SELECTED_BG));
            }
            line
        })
        .collect();
    f.render_widget(Paragraph::new(lines), list);
}

/// How long a highlight stays after the pointer last moved.
const HOVER_FOR: Duration = Duration::from_secs(4);

/// A mouse event: hover, click (on release, where it was pressed), drag a session onto a
/// workspace (or the new-workspace zone), scroll. What it asks the deck to do, if anything.
fn on_mouse(ui: &mut Ui, rows: &[Row], m: MouseEvent) -> Option<Act> {
    let at = ui.row_at(m.column, m.row);
    let target_at = |i: Option<usize>| i.and_then(|i| rows.get(i)).and_then(target);
    ui.pointer = Some((m.column, m.row));
    match m.kind {
        // The pointer moving with no button down after a click kitty kept: that click's
        // release, which kitty keeps too.
        MouseEventKind::Moved if ui.kept.take().is_some() => on_mouse(ui, rows, MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), ..m }),
        MouseEventKind::Moved => {
            ui.hover = target_at(at);
            ui.last_motion = Some(std::time::Instant::now());
            ui.moved_unfocused = !ui.has_focus;
            None
        }
        MouseEventKind::Down(MouseButton::Left) => {
            ui.kept = None;
            ui.press = at.and_then(|i| target_at(Some(i)).map(|t| (i, t)));
            ui.hover = ui.press.as_ref().map(|p| p.1.clone());
            ui.last_motion = Some(std::time::Instant::now());
            None
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            ui.last_motion = Some(std::time::Instant::now());
            // A session pulled off its card starts a drag.
            if ui.drag.is_none()
                && let Some((i, Target::Session(sid))) = &ui.press
                && target_at(at).as_ref() != Some(&Target::Session(sid.clone()))
                && let Some(DropTo::Workspace { tab, .. }) = drop_at(rows, *i)
            {
                ui.drag = Some(Drag { sid: sid.clone(), from: tab, over: None });
            }
            if let Some(dragged) = ui.drag.as_ref().map(|d| d.sid.clone()) {
                // With the drop zone now in the list.
                let rows = ui.rows();
                // Halfway across the inside of the cards, as the side targets are drawn.
                let mid = ui.list_area.x + 2 + ui.list_area.width.saturating_sub(3) / 2;
                let over = match at {
                    Some(i) if i >= rows.len() => Some(DropTo::New),
                    Some(i) => beside(&rows, i, m.column, mid, &dragged).or_else(|| drop_at(&rows, i)),
                    None => None,
                };
                if let Some(d) = &mut ui.drag {
                    d.over = over;
                }
            }
            None
        }
        MouseEventKind::Up(MouseButton::Left) => {
            ui.kept = None;
            let press = ui.press.take();
            if let Some(d) = ui.drag.take() {
                return match d.over {
                    Some(DropTo::Beside { window, side, .. }) => Some(Act::Place(d.sid, window, side)),
                    Some(DropTo::Workspace { tab, number }) if tab != d.from => Some(Act::MoveTo(d.sid, number as u32)),
                    Some(DropTo::New) => Some(Act::MoveTo(d.sid, 0)),
                    _ => None,
                };
            }
            // A click: released on what it was pressed on (either line of a card). Where
            // it was released: the rows may have moved since the press.
            let (_, t) = press?;
            if target_at(at).as_ref() != Some(&t) {
                return None;
            }
            ui.selected = None;
            at.and_then(|i| rows.get(i)).and_then(act_on)
        }
        MouseEventKind::ScrollDown => {
            ui.scroll = (ui.scroll + 2).min(rows.len().saturating_sub(ui.list_area.height as usize));
            None
        }
        MouseEventKind::ScrollUp => {
            ui.scroll = ui.scroll.saturating_sub(2);
            None
        }
        _ => None,
    }
}

/// How long a session just asked for shows as the one you're in without the daemon
/// saying so (if it never does, the switch failed).
const GOING_FOR: Duration = Duration::from_millis(1500);

/// Ask the deck for `act`, and show what it will do at once.
fn act(ui: &mut Ui, act: Act) {
    foresee(ui, &act);
    send(act);
}

fn foresee(ui: &mut Ui, act: &Act) {
    if let Act::Activate(sid) = act {
        ui.going = Some((sid.clone(), std::time::Instant::now()));
    }
}

/// How soon after the pointer moved over the rail a focus change counts as a click.
const FOCUS_CLICK: Duration = Duration::from_millis(1500);
/// A kept click on a session that no drag followed is a click after this long: about
/// how long a click holds the button.
const KEPT_CLICK: Duration = Duration::from_millis(120);

/// The rail was focused. A click in a pane that isn't focused only focuses it: kitty
/// sends the program neither the press nor the release. If the pointer was just over a
/// row, that click was meant for it: take it as pressed there (a drag may follow).
/// Not when the focus came from the keyboard (ctrl+shift+e, which the deck announces),
/// nor when the pointer last moved while the rail already had the focus: then the
/// deck's window is getting the focus back (Alt+Tab), with the rail still its pane.
fn on_focus(ui: &mut Ui, rows: &[Row]) -> Option<Act> {
    let keyboard = ui.keyboard_focus.take().is_some_and(|t| t.elapsed() < FOCUS_CLICK);
    let recent = ui.last_motion.is_some_and(|t| t.elapsed() < FOCUS_CLICK);
    let (col, row) = ui.pointer.filter(|_| recent && ui.moved_unfocused && !keyboard && ui.press.is_none())?;
    let i = ui.row_at(col, row)?;
    match rows.get(i).and_then(target)? {
        // Nothing to drag there: go at once.
        Target::Workspace(_) | Target::NewWorkspace => act_on(&rows[i]),
        t => {
            ui.press = Some((i, t));
            ui.kept = Some(std::time::Instant::now());
            None
        }
    }
}

/// A kept click with no drag after it: go where it was.
fn kept_click_due(ui: &mut Ui, rows: &[Row]) -> Option<Act> {
    if ui.drag.is_some() || !ui.kept.is_some_and(|t| t.elapsed() >= KEPT_CLICK) {
        return None;
    }
    ui.kept = None;
    let (i, _) = ui.press.take()?;
    ui.selected = None;
    rows.get(i).and_then(act_on)
}

/// A new state from the daemon. The keyboard's selection stays on what it was on (a
/// session, a workspace) wherever its row is now, and goes if it is gone: `x` and `m`
/// act on the session you see selected, never on whatever moved into its place.
fn take_state(ui: &mut Ui, v: Value) {
    let was = ui.selected.and_then(|i| ui.rows().get(i).and_then(target));
    ui.state = Some(v);
    ui.error = None;
    ui.selected = was.and_then(|t| ui.rows().iter().position(|r| selectable(r) && target(r).as_ref() == Some(&t)));
}

/// F17, which the deck sends the rail just before it focuses it from the keyboard
/// (deck.py, RAIL_KEYBOARD_FOCUS): the focus that follows is no click.
const KEYBOARD_FOCUS: KeyCode = KeyCode::F(17);

/// What a key or a click asks for.
#[derive(Debug, PartialEq)]
enum Act {
    Activate(String),
    Workspace(usize),
    MoveTo(String, u32),
    /// Beside a pane: the session, the pane, the side.
    Place(String, u64, Side),
    Back,
    New,
    Close(String),
    Goto(u32),
    /// Rails this many columns wider (narrower if less than 0).
    Width(i16),
}

/// How much `<` and `>` in the rail narrow or widen it.
const RAIL_STEP: i16 = 4;

fn send(act: Act) {
    let req = match act {
        Act::Activate(sid) => Request::Activate { sid, raise: false },
        // A workspace's header: the session there you were last in, else its first.
        Act::Workspace(n) => Request::GotoWorkspace { n: n as u32 },
        Act::MoveTo(sid, workspace) => Request::MoveTo { sid: Some(sid), window: None, workspace },
        Act::Place(sid, window, side) => Request::Place { sid, next_to: Some(window), side: Some(side) },
        Act::Back => Request::RailFocus,
        Act::New => Request::New { cwd: None, placement: Placement::Tab, pick: true, near_last: true },
        Act::Close(sid) => Request::Close { sid, force: false },
        Act::Goto(index) => Request::Goto { index },
        Act::Width(delta) => Request::RailWidth { width: None, delta: Some(delta), reset: false },
    };
    // A click must never hang the rail: actions are fire and forget.
    std::thread::spawn(move || {
        let _ = proto::call(&req, Duration::from_secs(5));
    });
}

/// The rows a click or the keys can land on.
fn selectable(r: &Row) -> bool {
    matches!(r, Row::Workspace { .. } | Row::Session { .. })
}

fn step(rows: &[Row], from: Option<usize>, down: bool) -> Option<usize> {
    let n = rows.len();
    if n == 0 {
        return None;
    }
    let start = from.unwrap_or(if down { n - 1 } else { 0 });
    let mut i = start;
    for _ in 0..n {
        i = if down { (i + 1) % n } else { (i + n - 1) % n };
        if selectable(&rows[i]) {
            return Some(i);
        }
    }
    from
}

fn act_on(row: &Row) -> Option<Act> {
    match row {
        Row::Workspace { number, .. } => Some(Act::Workspace(*number)),
        Row::Session { sid, .. } | Row::Detail { sid, .. } => Some(Act::Activate(sid.clone())),
        _ => None,
    }
}

/// What wakes the rail: a new state from the daemon, or a key or the mouse.
enum Msg {
    State(Result<Value, String>),
    Input(std::io::Result<Event>),
}

/// How long the rail may sleep: until its next redraw (every second, for the wait
/// timers), a hover highlight going stale, or a held click turning into a click.
fn next_wake(ui: &Ui, drawn: std::time::Instant) -> Duration {
    let mut wait = Duration::from_secs(1).saturating_sub(drawn.elapsed());
    if ui.drag.is_none() {
        if let (Some(_), Some(t)) = (&ui.hover, ui.last_motion) {
            wait = wait.min(HOVER_FOR.saturating_sub(t.elapsed()));
        }
        if let Some(t) = ui.kept {
            wait = wait.min(KEPT_CLICK.saturating_sub(t.elapsed()));
        }
    }
    // Never a busy loop, whatever is due.
    wait.max(Duration::from_millis(10))
}

pub fn run() -> Result<()> {
    use ratatui::crossterm::event::{DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture};
    use ratatui::crossterm::execute;

    let me = std::env::var("KITTY_WINDOW_ID").ok().and_then(|v| v.parse().ok());
    // The daemon's state, as it changes: a long-poll on its own thread.
    let (tx, rx) = mpsc::channel::<Msg>();
    let tx_state = tx.clone();
    std::thread::spawn(move || {
        let tx = tx_state;
        let mut since = 0;
        loop {
            match proto::call(&Request::Watch { since }, Duration::from_secs(40)) {
                Ok(v) => {
                    since = v["rev"].as_u64().unwrap_or(0);
                    if tx.send(Msg::State(Ok(v))).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    if tx.send(Msg::State(Err(format!("{e:#}")))).is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        }
    });

    let mut terminal = ratatui::init();
    // Focus reports too: how a click that focuses the rail reaches it (`on_focus`).
    let _ = execute!(std::io::stdout(), EnableMouseCapture, EnableFocusChange);
    // The keys and the mouse, on a thread of their own too: the loop sleeps until
    // something comes in or a timer is due, instead of looking every few milliseconds.
    std::thread::spawn(move || {
        loop {
            let e = event::read();
            let failed = e.is_err();
            if tx.send(Msg::Input(e)).is_err() || failed {
                return;
            }
        }
    });
    let critters = critters_wanted().then(Critters::default);
    let mut ui = Ui::new(None, me, critters);
    let result = (|| -> Result<()> {
        let mut dirty = true;
        let mut drawn = std::time::Instant::now();
        loop {
            // kitty doesn't say when the pointer leaves the pane: a highlight left behind
            // goes once the pointer has been still for a while.
            if ui.drag.is_none() && ui.hover.is_some() && ui.last_motion.is_some_and(|t| t.elapsed() > HOVER_FOR) {
                ui.hover = None;
                dirty = true;
            }
            // Redraw on any change, and every second for the wait timers.
            if dirty || drawn.elapsed() >= Duration::from_secs(1) {
                terminal.draw(|f| draw(f, &mut ui))?;
                // Critters drawn for the first time: their animations, after the cells
                // that show them (kitty puts the picture in as it arrives).
                if let Some(c) = &mut ui.critters
                    && !c.pending.is_empty()
                {
                    use std::io::Write;
                    let mut out = std::io::stdout();
                    let _ = out.write_all(std::mem::take(&mut c.pending).as_bytes());
                    let _ = out.flush();
                }
                dirty = false;
                drawn = std::time::Instant::now();
            }
            let rows = if ui.kept.is_some() { ui.rows() } else { vec![] };
            if let Some(a) = kept_click_due(&mut ui, &rows) {
                act(&mut ui, a);
                dirty = true;
            }
            let ev = match rx.recv_timeout(next_wake(&ui, drawn)) {
                Ok(Msg::State(Ok(v))) => {
                    take_state(&mut ui, v);
                    dirty = true;
                    continue;
                }
                Ok(Msg::State(Err(e))) => {
                    ui.error = Some(e);
                    dirty = true;
                    continue;
                }
                Ok(Msg::Input(e)) => e?,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            };
            dirty = true;
            let rows = ui.rows();
            match ev {
                Event::Key(k) if k.kind == KeyEventKind::Press && k.code == KeyCode::Esc && ui.drag.is_some() => {
                    ui.drag = None;
                    ui.press = None;
                }
                Event::Key(k) if k.code == KEYBOARD_FOCUS => {
                    ui.keyboard_focus = Some(std::time::Instant::now());
                }
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                    if let Some(sid) = ui.moving.take() {
                        // m, then the workspace: 1-9, or 0 for one of its own.
                        if let KeyCode::Char(c @ '0'..='9') = k.code {
                            send(Act::MoveTo(sid, c as u32 - '0' as u32));
                        }
                        continue;
                    }
                    match k.code {
                        KeyCode::Char('m') => ui.moving = ui.selected.and_then(|i| rows.get(i)).and_then(|r| r.sid()).map(String::from),
                        KeyCode::Down | KeyCode::Char('j') => ui.selected = step(&rows, ui.selected, true),
                        KeyCode::Up | KeyCode::Char('k') => ui.selected = step(&rows, ui.selected, false),
                        KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                            if let Some(a) = ui.selected.and_then(|i| rows.get(i)).and_then(act_on) {
                                act(&mut ui, a);
                            }
                        }
                        KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left => send(Act::Back),
                        KeyCode::Char('n') => send(Act::New),
                        KeyCode::Char('<' | '-') => send(Act::Width(-RAIL_STEP)),
                        KeyCode::Char('>' | '+' | '=') => send(Act::Width(RAIL_STEP)),
                        KeyCode::Char('x') => {
                            if let Some(sid) = ui.selected.and_then(|i| rows.get(i)).and_then(|r| r.sid()) {
                                send(Act::Close(sid.to_string()));
                            }
                        }
                        KeyCode::Char(c @ '1'..='9') if !ctrl => send(Act::Goto(c as u32 - '0' as u32)),
                        _ => {}
                    }
                }
                Event::Resize(..) => {
                    if let Some(c) = &mut ui.critters {
                        c.resend();
                    }
                }
                Event::Mouse(m) => {
                    if let Some(a) = on_mouse(&mut ui, &rows, m) {
                        act(&mut ui, a);
                    }
                }
                Event::FocusGained => {
                    if let Some(a) = on_focus(&mut ui, &rows) {
                        act(&mut ui, a);
                    }
                    ui.has_focus = true;
                }
                Event::FocusLost => ui.has_focus = false,
                _ => {}
            }
        }
    })();
    let _ = execute!(std::io::stdout(), DisableMouseCapture, DisableFocusChange);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    #[test]
    fn sleeps_until_something_is_due() {
        let now = std::time::Instant::now();
        let mut ui = Ui::new(None, None, None);
        assert!(next_wake(&ui, now) > Duration::from_millis(900), "only the once-a-second redraw");
        ui.kept = Some(now);
        assert!(next_wake(&ui, now) <= KEPT_CLICK, "a held click is due sooner");
        ui.kept = None;
        let long_ago = now - Duration::from_secs(10);
        assert_eq!(next_wake(&ui, long_ago), Duration::from_millis(10), "overdue: soon, but never a busy loop");
    }

    fn state() -> Value {
        json!({
            "now": 1_000_000,
            "focused_window": 3,
            "usage": { "five_hour": { "used": 23.0 }, "seven_day": { "used": 85.0 } },
            "tabs": [
                { "id": 1, "windows": [3, 4], "rails": [9] },
                { "id": 2, "windows": [5], "rails": [10] },
                { "id": 3, "windows": [], "rails": [11] },
            ],
            "sessions": [
                { "sid": "a", "index": 1, "kitty_window": 3, "project": "api", "status": "working", "seen": true, "since": 0, "branch": "feat/x", "model": "Opus 5.5", "last_action": "Running tests" },
                { "sid": "b", "index": 2, "kitty_window": 4, "project": "docs", "status": "needs_you", "seen": false, "since": 880_000 },
                { "sid": "c", "index": 3, "kitty_window": 6, "project": "lost", "status": "working", "seen": true, "since": 0 },
            ],
        })
    }

    #[test]
    fn workspaces_follow_the_tabs_and_lead_with_their_most_urgent_session() {
        let r = rows(&state(), Some(9));
        let Row::Workspace { tab, number, name, status, here, count, .. } = &r[0] else { panic!("{:?}", r[0]) };
        // Two projects: a session group, named by its number.
        assert_eq!((*tab, *number, name.as_str(), status.as_str(), *here, *count), (1, 1, "Session group 1", "needs_you", true, 2));
        assert!(matches!(&r[1], Row::Session { sid, focused: true, .. } if sid == "a"));
        assert_eq!(r[2], Row::Detail { sid: "a".into(), text: "Running tests".into() });
        assert!(matches!(&r[3], Row::Session { sid, focused: false, .. } if sid == "b"));
        assert_eq!(r[4], Row::Detail { sid: "b".into(), text: String::new() }, "a card is two lines even with nothing to say");
        assert_eq!((&r[5], &r[6]), (&Row::End { here: true }, &Row::Gap), "the box closes; a gap before the next");
        // The second tab holds a pane that isn't a session (the picker).
        let ws2 = r.iter().position(|x| matches!(x, Row::Workspace { tab: 2, .. })).unwrap();
        assert!(matches!(&r[ws2], Row::Workspace { here: false, name, .. } if name == "new session"));
        assert_eq!(r[ws2 + 1], Row::Other { window: 5 });
        // An empty tab (a rail alone, about to close) isn't listed.
        assert!(!r.iter().any(|x| matches!(x, Row::Workspace { tab: 3, .. })));
    }

    #[test]
    fn one_project_names_the_workspace_and_its_cards_say_what_they_are_about() {
        let s = json!({
            "focused_window": 4,
            "tabs": [{ "id": 1, "windows": [3, 4], "rails": [9] }, { "id": 2, "windows": [5], "rails": [10] }],
            "sessions": [
                { "sid": "a", "index": 1, "kitty_window": 3, "project": "fishbot", "status": "your_turn", "seen": true, "since": 0, "title": "Jigsaw guards", "branch": "main", "model": "Opus 5.5" },
                { "sid": "b", "index": 2, "kitty_window": 4, "project": "fishbot", "status": "your_turn", "seen": true, "since": 0, "last_prompt": "\nadd a test\nplease" },
                { "sid": "c", "index": 3, "kitty_window": 5, "project": "deck", "status": "working", "seen": true, "since": 0, "title": "Rail groups", "last_action": "Editing rail.rs" },
            ],
        });
        let r = rows(&s, Some(9));
        assert!(matches!(&r[0], Row::Workspace { name, count: 2, here: true, .. } if name == "fishbot"));
        assert!(matches!(&r[1], Row::Session { label, .. } if label == "Jigsaw guards"), "the project isn't said again");
        assert_eq!(r[2], Row::Detail { sid: "a".into(), text: "⎇ main · Opus 5.5".into() });
        assert!(matches!(&r[3], Row::Session { label, focused: true, .. } if label == "add a test"), "no title yet: the prompt");
        // The box closes, and the next workspace's opens after a gap.
        assert_eq!(r[5], Row::End { here: true });
        assert_eq!(r[6], Row::Gap);
        assert!(matches!(&r[7], Row::Workspace { name, number: 2, here: false, .. } if name == "deck"));
        assert!(matches!(&r[8], Row::Session { sid, label, .. } if sid == "c" && label == "Rail groups"));
        assert_eq!(r[9], Row::Detail { sid: "c".into(), text: "Editing rail.rs".into() });
        // Its box's edges are its own to drop on, the gap between boxes nobody's to click.
        assert_eq!(drop_at(&r, 10), Some(DropTo::Workspace { tab: 2, number: 2 }));
        assert_eq!((target(&r[6]), target(&r[10])), (None, None));
        let mut term = Terminal::new(TestBackend::new(28, 20)).unwrap();
        let mut ui = Ui::new(Some(s), Some(9), None);
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let lines: Vec<String> = (0..20)
            .map(|y| (0..28).map(|x| term.backend().buffer()[(x, y)].symbol().to_string()).collect::<String>())
            .collect();
        let text = lines.join("\n");
        assert_eq!(text.matches("fishbot").count(), 1, "said once: {text}");
        let top = lines.iter().position(|l| l.contains("╭ 1 fishbot")).expect(&text);
        assert!(lines[top].trim_end().ends_with('╮'), "{text}");
        let edge = |l: &str| l.trim_end().chars().count();
        assert_eq!(edge(&lines[top]), edge(&lines[top + 5]), "top and bottom edges line up: {text}");
        assert_eq!(edge(&lines[top]), edge(&lines[top + 2]), "and the sides: {text}");
        assert!(lines[top + 1].starts_with(" │") && lines[top + 1].trim_end().ends_with('│'), "cards sit inside: {text}");
        assert!(lines[top + 3].starts_with(" ┃"), "the session you're in: {text}");
        assert!(lines[top + 5].starts_with(" ╰"), "{text}");
        assert!(lines[top + 7].contains("╭ 2 deck"), "{text}");
        assert!(!text.contains(" 3 "), "no session numbers beside the workspace numbers: {text}");
    }

    #[test]
    fn a_zoomed_workspace_says_so_and_how_to_undo_it() {
        let mut s = state();
        s["tabs"][1]["zoomed"] = json!(true);
        let r = rows(&s, Some(9));
        assert!(r.iter().any(|x| matches!(x, Row::Workspace { tab: 2, zoomed: true, .. })));
        assert!(r.iter().any(|x| matches!(x, Row::Workspace { tab: 1, zoomed: false, .. })));
        let mut term = Terminal::new(TestBackend::new(28, 20)).unwrap();
        let mut ui = Ui::new(Some(s), Some(9), None);
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let lines: Vec<String> = (0..20)
            .map(|y| (0..28).map(|x| term.backend().buffer()[(x, y)].symbol().to_string()).collect::<String>())
            .collect();
        let line = lines.iter().find(|l| l.contains("new session")).unwrap();
        let bottom = lines.iter().find(|l| l.contains('╰')).unwrap();
        assert!(line.trim_end().ends_with("⤢ F8╮"), "{line}");
        assert_eq!(line.trim_end().chars().count(), bottom.trim_end().chars().count(), "still as wide as the box: {line}");
    }

    #[test]
    fn workspaces_are_numbered_as_kitty_counts_tabs() {
        // A dialog tab first: kitty's Alt+2 and "move to workspace 2" mean the api tab.
        let mut s = state();
        s["tabs"] = json!([{ "id": 50, "windows": [], "rails": [] }, { "id": 1, "windows": [3, 4], "rails": [9] }, { "id": 2, "windows": [5], "rails": [10] }]);
        let numbers: Vec<(u64, usize)> =
            rows(&s, Some(9)).iter().filter_map(|x| if let Row::Workspace { tab, number, .. } = x { Some((*tab, *number)) } else { None }).collect();
        assert_eq!(numbers, vec![(1, 2), (2, 3)]);
    }

    /// The rail as drawn, 28 × 30, with `on_mouse` driven by (column, row) points.
    fn drawn() -> (Ui, Vec<Row>) {
        let mut term = Terminal::new(TestBackend::new(28, 30)).unwrap();
        let mut ui = Ui::new(Some(state()), Some(9), None);
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let rows = ui.rows();
        (ui, rows)
    }

    fn at(ui: &mut Ui, rows: &[Row], kind: MouseEventKind, row: u16) -> Option<Act> {
        on_mouse(ui, rows, MouseEvent { kind, column: 5, row, modifiers: KeyModifiers::NONE })
    }

    /// The screen row of list row `i`.
    fn y(ui: &Ui, i: usize) -> u16 {
        ui.list_area.y + i as u16
    }

    #[test]
    fn a_click_goes_to_the_card_it_lands_on() {
        let (mut ui, rows) = drawn();
        let down = MouseEventKind::Down(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);
        // docs' name line, and docs' detail line: docs either way.
        for i in [3, 4] {
            let row = y(&ui, i);
            assert_eq!(at(&mut ui, &rows, down, row), None, "nothing happens on press");
            assert_eq!(at(&mut ui, &rows, up, row), Some(Act::Activate("b".into())));
        }
        // The box's bottom edge, and the gap after it: nothing.
        for i in [5, 6] {
            let row = y(&ui, i);
            at(&mut ui, &rows, down, row);
            assert_eq!(at(&mut ui, &rows, up, row), None);
        }
        // Pressed on one card, released on another: no click.
        let (a, b) = (y(&ui, 1), y(&ui, 3));
        at(&mut ui, &rows, down, a);
        assert_eq!(at(&mut ui, &rows, up, b), None);
        // A workspace header goes to the workspace.
        let row = y(&ui, 0);
        at(&mut ui, &rows, down, row);
        assert_eq!(at(&mut ui, &rows, up, row), Some(Act::Workspace(1)));
    }

    #[test]
    fn a_click_that_focuses_the_rail_still_counts() {
        // kitty keeps the press and the release of a click that focuses a pane; the rail
        // sees the pointer arrive, then gains focus.
        let (mut ui, rows) = drawn();
        let docs = y(&ui, 3);
        let top = y(&ui, 0);
        at(&mut ui, &rows, MouseEventKind::Moved, docs);
        assert_eq!(on_focus(&mut ui, &rows), None);
        assert_eq!(kept_click_due(&mut ui, &rows), None, "not yet: a drag may follow");
        ui.kept = Some(std::time::Instant::now() - KEPT_CLICK);
        assert_eq!(kept_click_due(&mut ui, &rows), Some(Act::Activate("b".into())));
        assert_eq!((ui.press.clone(), ui.kept), (None, None));
        // The pointer moving on is the release: a click at once.
        at(&mut ui, &rows, MouseEventKind::Moved, docs);
        on_focus(&mut ui, &rows);
        assert_eq!(at(&mut ui, &rows, MouseEventKind::Moved, docs), Some(Act::Activate("b".into())));
        // A workspace header can't be dragged: it goes at once.
        at(&mut ui, &rows, MouseEventKind::Moved, top);
        assert_eq!(on_focus(&mut ui, &rows), Some(Act::Workspace(1)));
        assert_eq!(ui.kept, None);
        // Or a drag: docs carried onto workspace 2, dropped when the button comes up.
        at(&mut ui, &rows, MouseEventKind::Moved, docs);
        on_focus(&mut ui, &rows);
        let ws2 = y(&ui, rows.iter().position(|x| matches!(x, Row::Workspace { tab: 2, .. })).unwrap());
        at(&mut ui, &rows, MouseEventKind::Drag(MouseButton::Left), ws2);
        assert!(ui.drag.is_some());
        assert_eq!(kept_click_due(&mut ui, &rows), None, "a drag isn't a click");
        assert_eq!(at(&mut ui, &rows, MouseEventKind::Moved, ws2), Some(Act::MoveTo("b".into(), 2)));
        // Focus from the keyboard, the pointer long still: no click.
        ui.last_motion = Some(std::time::Instant::now() - FOCUS_CLICK);
        on_focus(&mut ui, &rows);
        assert_eq!((ui.press.clone(), ui.kept), (None, None));
    }

    #[test]
    fn focus_that_no_click_brought_is_not_a_click() {
        // The deck getting its window's focus back (Alt+Tab) with the rail still its
        // pane: the pointer last moved while the rail had the focus.
        let (mut ui, rows) = drawn();
        let (docs, top) = (y(&ui, 3), y(&ui, 0));
        ui.has_focus = true;
        at(&mut ui, &rows, MouseEventKind::Moved, top);
        ui.has_focus = false;
        assert_eq!(on_focus(&mut ui, &rows), None, "not a click on the workspace under the pointer");
        at(&mut ui, &rows, MouseEventKind::Moved, docs);
        // ctrl+shift+e: the deck says the focus comes from the keyboard, just before it.
        ui.keyboard_focus = Some(std::time::Instant::now());
        assert_eq!(on_focus(&mut ui, &rows), None);
        assert_eq!((ui.press.clone(), ui.kept), (None, None), "nothing pressed, nothing to release");
        // The sign is used up: a real click after it counts again.
        at(&mut ui, &rows, MouseEventKind::Moved, top);
        assert_eq!(on_focus(&mut ui, &rows), Some(Act::Workspace(1)));
    }

    #[test]
    fn the_selection_stays_on_its_session_when_rows_move() {
        let (mut ui, rows) = drawn();
        let docs = rows.iter().position(|r| matches!(r, Row::Session { sid, .. } if sid == "b")).unwrap();
        ui.selected = Some(docs);
        // A workspace opens before it (a voice prompt's tab, say): its rows move down.
        let mut s = state();
        s["tabs"].as_array_mut().unwrap().insert(0, json!({ "id": 7, "windows": [8], "rails": [12] }));
        s["sessions"].as_array_mut().unwrap().push(json!({ "sid": "v", "index": 4, "kitty_window": 8, "project": "voice", "status": "working", "seen": true, "since": 0 }));
        take_state(&mut ui, s.clone());
        let sel = ui.selected.and_then(|i| ui.rows().get(i).cloned());
        assert!(matches!(&sel, Some(Row::Session { sid, .. }) if sid == "b"), "still docs: {sel:?}");
        // A workspace's header stays selected too.
        let ws = ui.rows().iter().position(|r| matches!(r, Row::Workspace { tab: 2, .. })).unwrap();
        ui.selected = Some(ws);
        s["tabs"].as_array_mut().unwrap().remove(0);
        take_state(&mut ui, s.clone());
        assert!(matches!(ui.selected.and_then(|i| ui.rows().get(i).cloned()), Some(Row::Workspace { tab: 2, .. })));
        // Gone: nothing selected, so `x` closes nothing.
        ui.selected = Some(docs);
        s["tabs"][0]["windows"] = json!([3]);
        take_state(&mut ui, s);
        assert_eq!(ui.selected, None);
    }

    #[test]
    fn the_pointer_lights_up_the_whole_card() {
        let (mut ui, rows) = drawn();
        let row = y(&ui, 2);
        at(&mut ui, &rows, MouseEventKind::Moved, row);
        assert_eq!(ui.hover, Some(Target::Session("a".into())), "api's detail line is api's card");
        let mut term = Terminal::new(TestBackend::new(28, 30)).unwrap();
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let buf = term.backend().buffer();
        let bg = |i: usize| buf[(10, y(&ui, i))].bg;
        assert_eq!((bg(1), bg(2)), (HOVER_BG, HOVER_BG));
        assert_ne!(bg(3), HOVER_BG, "not the gap");
        assert_ne!(bg(4), HOVER_BG, "not the next card");
    }

    #[test]
    fn dragging_a_card_onto_a_workspace_moves_it_there() {
        let (mut ui, rows) = drawn();
        let drag = MouseEventKind::Drag(MouseButton::Left);
        let ws2 = rows.iter().position(|x| matches!(x, Row::Workspace { tab: 2, .. })).unwrap();
        // Press on api, move within its own card: still a click in the making.
        let (a, a2) = (y(&ui, 1), y(&ui, 2));
        at(&mut ui, &rows, MouseEventKind::Down(MouseButton::Left), a);
        at(&mut ui, &rows, drag, a2);
        assert!(ui.drag.is_none());
        // Off the card: a drag. Over its own workspace's edge, nothing to do.
        let edge = y(&ui, 5);
        at(&mut ui, &rows, drag, edge);
        assert_eq!(ui.drag.as_ref().map(|d| (d.sid.as_str(), d.from, d.over)), Some(("a", 1, Some(DropTo::Workspace { tab: 1, number: 1 }))));
        // The drop zone shows up at the end of the list.
        assert_eq!(ui.rows().last(), Some(&Row::Drop));
        // Over workspace 2 (its header, or anything of it) and let go: moved there.
        let w = y(&ui, ws2 + 1);
        at(&mut ui, &rows, drag, w);
        assert_eq!(ui.drag.as_ref().and_then(|d| d.over), Some(DropTo::Workspace { tab: 2, number: 2 }));
        assert_eq!(at(&mut ui, &rows, MouseEventKind::Up(MouseButton::Left), w), Some(Act::MoveTo("a".into(), 2)));
        assert!(ui.drag.is_none() && ui.press.is_none());
    }

    #[test]
    fn a_session_asked_for_shows_as_yours_at_once() {
        let (mut ui, _) = drawn();
        foresee(&mut ui, &Act::Activate("b".into()));
        let focused: Vec<String> = ui.rows().into_iter().filter_map(|r| if let Row::Session { sid, focused: true, .. } = r { Some(sid) } else { None }).collect();
        assert_eq!(focused, vec!["b".to_string()], "before the daemon says so");
        // The daemon never agreeing: back to what it says.
        ui.going = Some(("b".into(), std::time::Instant::now() - GOING_FOR));
        assert!(ui.rows().iter().any(|r| matches!(r, Row::Session { sid, focused: true, .. } if sid == "a")));
    }

    #[test]
    fn dropping_on_a_card_picks_its_side() {
        // Two sessions in workspace 1 (api, docs) and one in workspace 2 (web).
        let mut st = state();
        st["tabs"][1]["windows"] = json!([5]);
        st["sessions"][2]["kitty_window"] = json!(5);
        st["sessions"][2]["project"] = json!("web");
        let mut term = Terminal::new(TestBackend::new(28, 30)).unwrap();
        let mut ui = Ui::new(Some(st), Some(9), None);
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let rows = ui.rows();
        let top = ui.list_area.y;
        let y = |i: usize| top + i as u16;
        let drag = MouseEventKind::Drag(MouseButton::Left);
        let web = rows.iter().position(|r| matches!(r, Row::Session { sid, .. } if sid == "c")).unwrap();
        let (left, right) = (4, 24);
        for (row, col, side) in [(web, left, Side::Left), (web, right, Side::Right), (web + 1, left, Side::Top), (web + 1, right, Side::Bottom)] {
            on_mouse(&mut ui, &rows, MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: 5, row: y(1), modifiers: KeyModifiers::NONE });
            on_mouse(&mut ui, &rows, MouseEvent { kind: drag, column: col, row: y(row), modifiers: KeyModifiers::NONE });
            assert_eq!(ui.drag.as_ref().and_then(|d| d.over), Some(DropTo::Beside { tab: 2, number: 2, window: 5, side }));
            // The card shows its sides, the one picked lit.
            term.draw(|f| draw(f, &mut ui)).unwrap();
            let line: String = (0..28).map(|x| term.backend().buffer()[(x, y(row))].symbol().to_string()).collect();
            let want = match side { Side::Left | Side::Right => ("◀ left", "right ▶"), _ => ("▲ above", "below ▼") };
            assert!(line.contains(want.0) && line.contains(want.1), "{line}");
            let up = on_mouse(&mut ui, &rows, MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), column: col, row: y(row), modifiers: KeyModifiers::NONE });
            assert_eq!(up, Some(Act::Place("a".into(), 5, side)));
        }
        // Its own card: no side to pick; the same workspace's other card: yes (re-tiling).
        let docs = rows.iter().position(|r| matches!(r, Row::Session { sid, .. } if sid == "b")).unwrap();
        on_mouse(&mut ui, &rows, MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: 5, row: y(1), modifiers: KeyModifiers::NONE });
        on_mouse(&mut ui, &rows, MouseEvent { kind: drag, column: left, row: y(docs), modifiers: KeyModifiers::NONE });
        assert_eq!(ui.drag.as_ref().and_then(|d| d.over), Some(DropTo::Beside { tab: 1, number: 1, window: 4, side: Side::Left }));
        on_mouse(&mut ui, &rows, MouseEvent { kind: drag, column: left, row: y(1), modifiers: KeyModifiers::NONE });
        assert_eq!(ui.drag.as_ref().and_then(|d| d.over), Some(DropTo::Workspace { tab: 1, number: 1 }), "its own card");
    }

    #[test]
    fn dropping_on_the_new_workspace_zone_or_its_own_workspace() {
        let (mut ui, rows) = drawn();
        let drag = MouseEventKind::Drag(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);
        let (b, gap) = (y(&ui, 3), y(&ui, 5));
        at(&mut ui, &rows, MouseEventKind::Down(MouseButton::Left), b);
        at(&mut ui, &rows, drag, gap);
        // The zone: a workspace of its own.
        let zone = y(&ui, ui.rows().len() - 1);
        at(&mut ui, &rows, drag, zone);
        assert_eq!(ui.drag.as_ref().and_then(|d| d.over), Some(DropTo::New));
        assert_eq!(at(&mut ui, &rows, up, zone), Some(Act::MoveTo("b".into(), 0)));
        // Let go over its own workspace: nothing.
        at(&mut ui, &rows, MouseEventKind::Down(MouseButton::Left), b);
        at(&mut ui, &rows, drag, gap);
        assert_eq!(at(&mut ui, &rows, up, gap), None);
    }

    #[test]
    fn without_tabs_sessions_are_grouped_by_their_tab() {
        let mut s = state();
        s["tabs"] = json!([]);
        s["sessions"][0]["tab"] = json!(7);
        s["sessions"][1]["tab"] = json!(7);
        s["sessions"][2]["tab"] = json!(8);
        let r = rows(&s, None);
        let tabs: Vec<u64> = r.iter().filter_map(|x| if let Row::Workspace { tab, .. } = x { Some(*tab) } else { None }).collect();
        assert_eq!(tabs, vec![7, 8]);
    }

    #[test]
    fn details_say_what_matters() {
        assert_eq!(detail(&json!({ "status": "working", "last_action": "Editing a.rs", "branch": "m" }), false), "Editing a.rs");
        assert_eq!(detail(&json!({ "status": "your_turn", "last_action": "x", "branch": "main", "model": "Sonnet 5.5" }), false), "⎇ main · Sonnet 5.5");
        assert_eq!(detail(&json!({ "status": "your_turn", "error": "rate limited" }), false), "! rate limited");
        assert_eq!(detail(&json!({ "status": "exited" }), false), "");
        let titled = json!({ "status": "your_turn", "title": "Fix the login", "branch": "main" });
        assert_eq!(detail(&titled, true), "Fix the login", "where the card names the project, the topic comes next");
        assert_eq!(detail(&titled, false), "⎇ main", "where the card already says the topic");
    }

    #[test]
    fn only_a_real_wait_gets_a_timer() {
        assert_eq!(waited(200_000, 0, "needs_you", false), "3m");
        assert_eq!(waited(200_000, 0, "your_turn", false), "3m");
        assert_eq!(waited(200_000, 0, "your_turn", true), "", "seen: not waiting on you any more");
        assert_eq!(waited(200_000, 0, "working", false), "");
        assert_eq!(waited(30_000, 0, "needs_you", false), "", "under a minute");
        assert_eq!(waited(0, 0, "needs_you", false), "", "no clock yet");
    }

    #[test]
    fn a_narrow_rail_draws_glyphs_and_numbers() {
        let mut term = Terminal::new(TestBackend::new(6, 10)).unwrap();
        let mut ui = Ui::new(Some(state()), Some(9), None);
        term.draw(|f| draw(f, &mut ui)).unwrap();
        assert!(ui.compact);
        let lines: Vec<String> = (0..10)
            .map(|y| (0..6).map(|x| term.backend().buffer()[(x, y)].symbol().to_string()).collect::<String>().trim_end().to_string())
            .collect();
        assert_eq!(&lines[2..6], &[" ▾1", "▌●1", " ◆2", " ▸2"]);
        // Clicks map onto the same rows that are drawn.
        assert_eq!(ui.rows().len(), 4, "the picker in workspace 2 is not drawn narrow");
        assert!(matches!(ui.rows()[3], Row::Workspace { number: 2, .. }));
    }

    #[test]
    fn limits_say_what_is_left_as_the_popup_does() {
        let now = 1_000_000_000;
        let usage = json!({
            "five_hour": { "used": 81.4, "resets_at": 1_000_000 + 2 * 3600 + 600 },
            "seven_day": { "used": 120.0, "resets_at": 999_000 },
        });
        let l = limits(&usage, now);
        assert_eq!(l[0], Limit { label: "5-hour", left: 19, resets_in: Some((2 * 3600 + 600) * 1000) });
        assert_eq!(l[1], Limit { label: "Weekly", left: 100, resets_in: None }, "its reset time has passed: full again");
        assert!(limits(&json!({}), now).is_empty());
        assert_eq!((span_of(130 * 60_000), span_of(3 * 86_400_000 + 4 * 3_600_000), span_of(30_000)), ("2h 10m".into(), "3d 4h".into(), "<1m".into()));
        assert_eq!((left_color(60), left_color(49), left_color(19)), (GREEN, YELLOW, RED));
    }

    #[test]
    fn keys_step_over_details_and_gaps() {
        let r = rows(&state(), Some(9));
        let first = step(&r, None, true).unwrap();
        assert!(matches!(r[first], Row::Workspace { tab: 1, .. }));
        let next = step(&r, Some(first), true).unwrap();
        assert!(matches!(&r[next], Row::Session { sid, .. } if sid == "a"));
        let after = step(&r, Some(next), true).unwrap();
        assert!(matches!(&r[after], Row::Session { sid, .. } if sid == "b"), "the detail line is skipped");
        assert_eq!(step(&[], None, true), None);
    }

    #[test]
    fn draws_the_rail() {
        let mut term = Terminal::new(TestBackend::new(28, 16)).unwrap();
        let mut ui = Ui::new(Some(state()), Some(9), None);
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let text: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("CLAUDE DECK"));
        assert!(text.contains("╭ Session group 1 ─"), "the workspace, atop its box");
        assert!(text.contains("docs"));
        assert!(text.contains("api"));
        assert!(text.contains("2m"), "docs has waited two minutes");
        // The limits: what is left of each, in words, as the popup says it.
        let row = |y: u16| (0..28).map(|x| term.backend().buffer()[(x, y)].symbol().to_string()).collect::<String>();
        assert!(row(1).contains("5-hour 77% left"), "{:?}", row(1));
        assert!(row(2).contains("Weekly 15% left"), "{:?}", row(2));
        assert_eq!(row(1).find("5-hour"), row(2).find("Weekly"), "they line up");
        let x = row(2).chars().position(|c| c == '1').unwrap() as u16;
        assert_eq!(term.backend().buffer()[(x, 2)].fg, RED, "15% left: little");
        assert_eq!(ui.list_area, Rect { x: 0, y: 4, width: 28, height: 10 });
        // `m` asks where to.
        ui.moving = Some("b".into());
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let text: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("move to workspace"));
        ui.moving = None;
        // A daemon that isn't there is said, not hidden.
        ui.error = Some("claude-deck is not running".into());
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let text: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("waiting for claude-deck"));
    }

    #[test]
    fn names_take_their_state_color() {
        assert_eq!(label_color("working", true), GREEN);
        assert_eq!(label_color("needs_you", true), YELLOW, "asking you something");
        assert_eq!(label_color("your_turn", false), RED, "done, not looked at yet");
        assert_eq!(label_color("your_turn", true), LABEL, "seen: nothing going on");
        assert_eq!(label_color("exited", true), LABEL);
        assert_ne!(label_color("background", true), LABEL, "work running in the background");
        // Drawn: docs (needs you) has a yellow light and a yellow name.
        let mut term = Terminal::new(TestBackend::new(28, 16)).unwrap();
        let mut ui = Ui::new(Some(state()), Some(9), None);
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let buf = term.backend().buffer().clone();
        let row = |y: u16| -> String { (0..28).map(|x| buf[(x, y)].symbol().to_string()).collect() };
        let docs = (3..16).find(|y| row(*y).contains("docs")).unwrap();
        let light = (0..28).find(|x| buf[(*x, docs)].symbol() == "◆").unwrap();
        assert_eq!((buf[(light, docs)].fg, buf[(light + 2, docs)].fg), (YELLOW, YELLOW));
    }

    #[test]
    fn critters_sit_beside_the_lights() {
        let mut term = Terminal::new(TestBackend::new(28, 16)).unwrap();
        let mut ui = Ui::new(Some(state()), Some(9), Some(Critters::default()));
        term.draw(|f| draw(f, &mut ui)).unwrap();
        let buf = term.backend().buffer().clone();
        let row = |y: u16| -> String { (0..28).map(|x| buf[(x, y)].symbol().to_string()).collect() };
        // The header: the deck's critter, 4 × 2 cells, beside the name and the meters.
        assert!(row(0).starts_with(&critter::placeholder(0, 4)), "{:?}", row(0));
        assert!(row(0).contains("CLAUDE DECK"));
        assert!(row(1).starts_with(&critter::placeholder(1, 4)));
        // Each session's card: its critter, 4 cells by its two lines, colored as its image,
        // then its state's light and its name.
        let api = (3..16).find(|y| row(*y).contains("api") && !row(*y).contains('╭')).expect("api's row");
        assert_eq!(buf[(3, api)].symbol(), "\u{10EEEE}\u{0305}\u{0305}");
        assert_eq!(buf[(6, api)].symbol(), "\u{10EEEE}\u{0305}\u{0310}");
        assert_eq!(buf[(3, api + 1)].symbol(), "\u{10EEEE}\u{030D}\u{0305}", "its lower half, on the detail line");
        assert_eq!(buf[(8, api)].symbol(), "●");
        assert_eq!(buf[(8, api)].fg, GREEN, "api is working");
        assert_eq!(buf[(10, api)].fg, GREEN, "and so is its name");
        assert_eq!((buf[(27, api)].symbol(), buf[(27, api + 1)].symbol()), ("│", "│"), "the box's edge stays put");
        let Color::Rgb(r, g, b) = buf[(3, api)].fg else { panic!("{:?}", buf[(3, api)].fg) };
        let id = u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b);
        assert!(id >= CRITTER_IDS);
        assert_eq!(buf[(3, api + 1)].fg, buf[(3, api)].fg, "one picture");
        // What was drawn is sent once, and only once.
        let c = ui.critters.as_mut().unwrap();
        let sent = std::mem::take(&mut c.pending);
        assert!(sent.contains(&format!("a=p,U=1,i={id},c=4,r=2")));
        assert!(sent.contains(",c=4,r=2,"), "the header's critter");
        term.draw(|f| draw(f, &mut ui)).unwrap();
        assert!(ui.critters.as_ref().unwrap().pending.is_empty());
        // After a resize, again.
        ui.critters.as_mut().unwrap().resend();
        term.draw(|f| draw(f, &mut ui)).unwrap();
        assert!(!ui.critters.as_ref().unwrap().pending.is_empty());
    }
}

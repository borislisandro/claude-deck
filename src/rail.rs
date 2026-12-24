//! The session rail: the list of every workspace and session down the left edge of each
//! deck tab. kitty's watcher (watcher.py) opens one per tab and holds it in place; this
//! draws it, from the daemon's long-poll, and turns clicks and keys into deck actions.
//! It is never a session: it registers nothing, and the deck looks past it.

use anyhow::{Context, Result};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::critter;
use crate::dropmap::{self, Map, Node};
use crate::motion::{self, Motion};
use crate::pixels::Pixels;
use crate::picker::{ACCENT, GREEN, MUTED, RED, SELECTED_BG, YELLOW, elapsed, status_color};
use crate::proto::{self, Placement, Request, Side};

/// One line of the rail's list.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// A workspace (kitty tab), the top of its box: its 1-based place, its name, its most
    /// urgent session's state, and whether this rail is in it. Its name is the one you gave
    /// it, else its sessions' project when they share one, else "Session group N".
    /// `zoomed`: one pane shown full size (F8), the others and its rail hidden.
    Workspace { tab: u64, number: usize, name: String, status: String, seen: bool, since: u64, here: bool, count: usize, zoomed: bool },
    /// A session: its line (`label`: its project, or what it is about where the
    /// workspace already names the project), then a muted line of detail.
    Session { sid: String, index: u64, window: u64, label: String, status: String, seen: bool, since: u64, focused: bool },
    Detail { sid: String, text: String },
    /// A pane that isn't a session yet (the project picker) or a plain shell.
    Other { window: u64, picking: bool },
    /// The bottom of a workspace's box.
    End { here: bool },
    /// Between two workspaces' boxes.
    Gap,
    /// A line of the map a workspace's box holds while a session is dragged over it, in
    /// place of its cards.
    Map,
}

/// What a row stands for, to click or hover: a session's card (both its lines) or a
/// workspace's header.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Session(String),
    Workspace(u64),
    /// The line about a free limit reset: where to use it, and its ✕.
    Reset,
    HideReset,
}

fn target(row: &Row) -> Option<Target> {
    match row {
        Row::Session { sid, .. } | Row::Detail { sid, .. } => Some(Target::Session(sid.clone())),
        Row::Workspace { tab, .. } => Some(Target::Workspace(*tab)),
        _ => None,
    }
}

/// Where a dragged session would go if it were dropped now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DropTo {
    /// Beside a pane, on the side the pointer picks on the workspace's map.
    Beside { window: u64, side: Side },
    /// Into a workspace, wherever there is room: on a narrow rail, too narrow for a map.
    Workspace { tab: u64, number: usize },
    /// A workspace of its own.
    New,
}

/// The workspace a drop would make, while a drag previews it: no tab yet (kitty counts from 1).
const NEW_TAB: u64 = 0;

/// The workspace row `i` is in (its header, a card, the gap under it), and its number.
fn workspace_at(rows: &[Row], i: usize) -> Option<(u64, usize)> {
    rows.get(..=i)?.iter().rev().find_map(|r| match r {
        Row::Workspace { tab, number, .. } => Some((*tab, *number)),
        _ => None,
    })
}

/// The panes of workspace `tab`, in the rail's order.
fn windows_of(rows: &[Row], tab: u64) -> Vec<u64> {
    let from = rows.iter().position(|r| matches!(r, Row::Workspace { tab: t, .. } if *t == tab)).map_or(rows.len(), |i| i + 1);
    rows[from..]
        .iter()
        .take_while(|r| !matches!(r, Row::Workspace { .. }))
        .filter_map(|r| match r {
            Row::Session { window, .. } | Row::Other { window, .. } => Some(*window),
            _ => None,
        })
        .collect()
}

/// A session being dragged: which, its pane, from which workspace, the workspace whose box
/// is open as a map of its panes, and where it would land.
#[derive(Clone, Debug, PartialEq)]
struct Drag {
    sid: String,
    window: u64,
    from: u64,
    open: Option<(u64, Map)>,
    over: Option<DropTo>,
}

/// A workspace's name being typed, in its header. `at`: the cursor, in characters.
/// `fresh`: nothing typed yet, so the first character replaces the whole name.
#[derive(Clone, Debug, PartialEq)]
struct Rename {
    tab: u64,
    text: String,
    at: usize,
    fresh: bool,
}

/// The longest name a workspace takes (the daemon cuts it there too).
const NAME_MAX: usize = proto::WORKSPACE_NAME_MAX;

impl Rename {
    fn new(tab: u64, name: &str) -> Rename {
        Rename { tab, text: name.to_string(), at: name.chars().count(), fresh: true }
    }

    fn key(&mut self, code: KeyCode, ctrl: bool) {
        let mut text: Vec<char> = self.text.chars().collect();
        let fresh = std::mem::take(&mut self.fresh);
        match code {
            KeyCode::Char('u') if ctrl => (text, self.at) = (vec![], 0),
            KeyCode::Char('a') if ctrl => self.at = 0,
            KeyCode::Char('e') if ctrl => self.at = text.len(),
            KeyCode::Char(_) if ctrl => self.fresh = fresh,
            KeyCode::Char(c) => {
                if fresh {
                    (text, self.at) = (vec![], 0);
                }
                if text.len() < NAME_MAX {
                    text.insert(self.at, c);
                    self.at += 1;
                }
            }
            KeyCode::Backspace | KeyCode::Delete if fresh => (text, self.at) = (vec![], 0),
            KeyCode::Backspace if self.at > 0 => {
                self.at -= 1;
                text.remove(self.at);
            }
            KeyCode::Delete if self.at < text.len() => {
                text.remove(self.at);
            }
            KeyCode::Left => self.at = self.at.saturating_sub(1),
            KeyCode::Right => self.at = (self.at + 1).min(text.len()),
            KeyCode::Home => self.at = 0,
            KeyCode::End => self.at = text.len(),
            _ => {}
        }
        self.text = text.into_iter().collect();
    }

    /// The name as typed so far in exactly `w` columns, the cursor in sight.
    fn spans(&self, w: usize) -> Vec<Span<'static>> {
        let field = Style::default().fg(Color::White).bg(SELECTED_BG);
        let cursor = Style::default().fg(Color::Black).bg(ACCENT);
        let text: Vec<char> = self.text.chars().collect();
        let mut from = 0;
        let upto = |from: usize, to: usize| width(&text[from..to].iter().collect::<String>());
        while from < self.at && upto(from, self.at) + 2 > w {
            from += 1;
        }
        let mut spans = vec![];
        let mut used = 0;
        for i in from..=text.len() {
            let c = text.get(i).copied().unwrap_or(' ');
            let cw = width(&c.to_string());
            if used + cw > w {
                break;
            }
            used += cw;
            let style = if i == self.at || (self.fresh && i < text.len()) { cursor } else { field };
            spans.push(Span::styled(c.to_string(), style));
        }
        spans.push(Span::styled(" ".repeat(w - used), field));
        spans
    }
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
    // (tab id, its panes, whether this rail is in it, its number, zoomed, the name you gave
    // it). The number is its place
    // among all of kitty's tabs, as Alt+N and "move to workspace N" count them, even
    // where a tab with no panes (a dialog) isn't listed.
    let mut tabs: Vec<(u64, Vec<u64>, bool, usize, bool, String)> = state["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, t)| {
            let id = t["id"].as_u64()?;
            let wins: Vec<u64> = t["windows"].as_array()?.iter().filter_map(Value::as_u64).collect();
            let here = me.is_some_and(|m| t["rails"].as_array().is_some_and(|r| r.iter().any(|x| x.as_u64() == Some(m))));
            Some((id, wins, here, i + 1, t["zoomed"].as_bool().unwrap_or(false), t["name"].as_str().unwrap_or("").to_string()))
        })
        .filter(|(_, wins, ..)| !wins.is_empty())
        .collect();
    if tabs.is_empty() {
        for s in &sessions {
            let (Some(tab), Some(w)) = (s["tab"].as_u64().or(s["kitty_window"].as_u64()), s["kitty_window"].as_u64()) else { continue };
            match tabs.iter_mut().find(|t| t.0 == tab) {
                Some(t) => t.1.push(w),
                None => {
                    let n = tabs.len() + 1;
                    tabs.push((tab, vec![w], false, n, false, String::new()));
                }
            }
        }
    }
    let pickers: Vec<u64> = state["tabs"].as_array().into_iter().flatten().filter_map(|t| t["pickers"].as_array()).flatten().filter_map(Value::as_u64).collect();
    let mut out = vec![];
    for (tab, wins, here, number, zoomed, given) in &tabs {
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
            _ if !given.is_empty() => given.clone(),
            (_, 0) if wins.iter().any(|w| pickers.contains(w)) => "new session".to_string(),
            (_, 0) => "shell".to_string(),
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
                out.push(Row::Other { window: *w, picking: pickers.contains(w) });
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


/// How many columns `s` takes: a Japanese character or an emoji takes two.
pub fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Cut `s` to `w` columns, with an ellipsis if it was longer.
pub fn fit(s: &str, w: usize) -> String {
    if width(s) <= w {
        return s.to_string();
    }
    let mut out = String::new();
    for c in s.chars() {
        out.push(c);
        if width(&out) > w.saturating_sub(1) {
            out.pop();
            break;
        }
    }
    // Half an emoji sequence would join itself to what follows.
    let mut out = out.trim_end_matches('\u{200d}').to_string();
    out.push('…');
    out
}

/// `s` over at most `lines` lines of `w` columns, broken between words (within one that is
/// longer than a line); what doesn't fit is cut from the last.
pub fn wrap(s: &str, w: usize, lines: usize) -> Vec<String> {
    let mut left = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = vec![];
    while !left.is_empty() && out.len() < lines {
        if out.len() + 1 == lines || width(&left) <= w {
            out.push(fit(&left, w));
            break;
        }
        // As much as fits, back to the last space in it (or the one right after it).
        let fits = left.char_indices().map(|(i, c)| i + c.len_utf8()).take_while(|i| width(&left[..*i]) <= w).last().unwrap_or(0);
        if fits == 0 {
            break;
        }
        let at = if left[fits..].starts_with(' ') { fits } else { left[..fits].rfind(' ').unwrap_or(fits) };
        out.push(left[..at].to_string());
        left = left[at..].trim_start().to_string();
    }
    out
}

/// `s`, cut or filled with spaces to exactly `w` columns.
pub fn pad(s: &str, w: usize) -> String {
    let s = fit(s, w);
    let room = w.saturating_sub(width(&s));
    s + &" ".repeat(room)
}

struct Ui {
    state: Option<Value>,
    error: Option<String>,
    /// The selected row (keyboard), an index into `rows`.
    selected: Option<usize>,
    scroll: usize,
    /// A key moved the selection: scroll to it, once. (The wheel may then go elsewhere.)
    reveal: bool,
    /// The session (or, in a workspace without one, the workspace) last scrolled to
    /// because you went there.
    shown: Option<Target>,
    me: Option<u64>,
    /// Where the list was drawn last, to map clicks to rows.
    list_area: Rect,
    /// While dragging: the line under the list that is the "new workspace" drop zone.
    drop_line: Option<u16>,
    /// The size changed: when, until the critters are sent again.
    resized: Option<std::time::Instant>,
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
    /// How each workspace is split, and its height over its width, as kitty last said (asked
    /// when a drag starts), for the map.
    splits: HashMap<u64, (Node, f64)>,
    /// A cell's height over its width, so the map has the workspace's proportions.
    cell: f64,
    /// A click on a workspace's header, and when: a second one soon after renames it;
    /// otherwise it goes there (`header_click_due`).
    header: Option<(u64, std::time::Instant)>,
    renaming: Option<Rename>,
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
    motion: Motion,
    /// Where kitty can move pictures by the pixel, and does.
    pixels: Option<Pixels>,
    /// Where the pointer is, in pixels.
    pointer_px: Option<(f64, f64)>,
    /// While the list is moving, outside a drag: the first line on screen, and which row each
    /// line is, so a click lands on what you see.
    moving_rows: Option<(usize, Vec<Option<usize>>)>,
    /// The header of the new workspace's preview: once the drag is elsewhere, its box rolls up.
    preview: Option<Row>,
    /// The line about a free limit reset, to click.
    reset_line: Option<Rect>,
}

/// The critter animations this rail has sent kitty, by what they show, and what is yet
/// to be sent (written out after each draw).
#[derive(Default)]
struct Critters {
    ids: HashMap<(critter::Mood, critter::Rgba, u16, u16), u32>,
    pending: String,
}

/// Under the pointer, and where a drop would land.
const HOVER_BG: Color = Color::Rgb(0x34, 0x27, 0x2a);
const DROP_BG: Color = Color::Rgb(0x4a, 0x2c, 0x22);
/// The half of a pane a drop would take, on the map.
const LIT: Color = Color::Rgb(0x8a, 0x4a, 0x36);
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
            reveal: false,
            shown: None,
            me,
            list_area: Rect::default(),
            drop_line: None,
            resized: None,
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
            splits: HashMap::new(),
            cell: 2.0,
            header: None,
            renaming: None,
            // Still, until it is on a screen (`run`).
            motion: Motion::new(Duration::ZERO),
            pixels: None,
            pointer_px: None,
            moving_rows: None,
            preview: None,
            reset_line: None,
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
        // The workspace a drop would make: the last one, as kitty will have it.
        if let Some(d) = &self.drag
            && let Some((NEW_TAB, map)) = &d.open
        {
            let session = self.session(&d.sid);
            let text = |k: &str| session.and_then(|s| s[k].as_str()).unwrap_or("").to_string();
            let header = Row::Workspace {
                tab: NEW_TAB,
                number: self.state.as_ref().and_then(|s| s["tabs"].as_array()).map_or(0, Vec::len) + 1,
                name: text("project"),
                status: text("status"),
                seen: true,
                since: 0,
                here: false,
                count: 1,
                zoomed: false,
            };
            all.extend([Row::Gap, header]);
            all.extend((0..map.height).map(|_| Row::Map));
            all.push(Row::End { here: false });
            return all;
        }
        // The workspace a drag is over holds a map of its panes instead of its cards.
        if let Some((tab, map)) = self.drag.as_ref().and_then(|d| d.open.as_ref())
            && let Some(top) = all.iter().position(|r| matches!(r, Row::Workspace { tab: t, .. } if t == tab))
            && let Some(end) = all[top..].iter().position(|r| matches!(r, Row::End { .. }))
        {
            all.splice(top + 1..top + end, (0..map.height).map(|_| Row::Map));
        }
        if self.compact { compact(all) } else { all }
    }

    /// The dragged session has its workspace to itself: a new one would be the same again.
    fn drag_is_alone(&self) -> bool {
        // By the state, not by what the open map leaves of the cards.
        let all = self.state.as_ref().map(|s| rows(s, self.me)).unwrap_or_default();
        self.drag.as_ref().is_some_and(|d| windows_of(&all, d.from).len() < 2)
    }

    fn session(&self, sid: &str) -> Option<&Value> {
        self.state.as_ref()?["sessions"].as_array()?.iter().find(|s| s["sid"] == sid)
    }

    /// How workspace `tab` will be split once pane `gone` has left it. None: nothing left.
    fn split_without(&self, rows: &[Row], tab: u64, gone: u64) -> Option<Node> {
        let windows = windows_of(rows, tab);
        let known = self.splits.get(&tab).map(|(node, _)| node).filter(|node| {
            let (mut a, mut b) = (node.windows(), windows.clone());
            a.sort_unstable();
            b.sort_unstable();
            a == b
        });
        // Not known, or no longer so: side by side until kitty says.
        known.cloned().or_else(|| Node::columns(&windows))?.without(gone)
    }

    /// The lines a map takes, the same for every workspace: moving down the list, the box
    /// that closes above never pulls the one under the pointer out from under it.
    fn map_height(&self, rows: &[Row], gone: u64) -> u16 {
        let w = f64::from(self.list_area.width.saturating_sub(3));
        let tallest = rows
            .iter()
            .filter_map(|r| if let Row::Workspace { tab, .. } = r { Some(*tab) } else { None })
            .filter_map(|tab| {
                let node = self.split_without(rows, tab, gone)?;
                let aspect = self.splits.get(&tab).map_or(0.6, |(_, a)| *a);
                Some(((w * aspect / self.cell).round() as u16).clamp(7, 14).max(node.least_height()))
            })
            .max();
        tallest.unwrap_or(7)
    }

    /// The row under a point of the screen, if it is in the list.
    fn row_at(&self, column: u16, row: u16) -> Option<usize> {
        let a = self.list_area;
        let inside = column >= a.x && column < a.x + a.width && row >= a.y && row < a.y + a.height;
        // A drag aims at where things will be; a click, at what is there now.
        if let Some((top, rows)) = self.moving_rows.as_ref().filter(|_| inside && self.drag.is_none()) {
            return rows.get(top + (row - a.y) as usize).copied().flatten();
        }
        inside.then(|| self.scroll + (row - a.y) as usize)
    }

    /// What of the line about a free limit reset is under a point of the screen.
    fn reset_at(&self, column: u16, row: u16) -> Option<Target> {
        let line = self.reset_line.filter(|r| r.contains((column, row).into()))?;
        Some(if column + 3 >= line.right() { Target::HideReset } else { Target::Reset })
    }
}

/// Keep the last line under the list for the "new workspace" zone while dragging: in sight
/// however long the list is.
fn pin_drop_zone(ui: &mut Ui) {
    ui.drop_line = None;
    if ui.drag.is_some() && ui.list_area.height > 2 {
        ui.list_area.height -= 1;
        ui.drop_line = Some(ui.list_area.y + ui.list_area.height);
    }
}

/// Work out what the drag is over from where the pointer is: open that workspace's box into
/// a map of its panes, and pick the side of the pane the pointer is nearest.
fn aim(ui: &mut Ui) {
    let Some(mut drag) = ui.drag.clone() else { return };
    let all = ui.state.as_ref().map(|s| rows(s, ui.me)).unwrap_or_default();
    if !all.iter().any(|r| r.sid() == Some(&drag.sid)) {
        // It closed meanwhile.
        ui.drag = None;
        ui.press = None;
        return;
    }
    let shown = ui.rows();
    let Some((col, row)) = ui.pointer else { return };
    let at = ui.row_at(col, row);
    let below = ui.drop_line == Some(row) || at.is_some_and(|i| i >= shown.len());
    let ws = at.and_then(|i| workspace_at(&shown, i)).filter(|_| !below);
    // On the new one's preview: still a new one.
    let below = below || ws.is_some_and(|(tab, _)| tab == NEW_TAB);
    let ws = ws.filter(|_| !below);
    let was = drag.open.take().map(|(tab, _)| tab);
    drag.over = below.then_some(DropTo::New);
    if ui.compact {
        drag.over = drag.over.or(ws.filter(|(tab, _)| *tab != drag.from).map(|(tab, number)| DropTo::Workspace { tab, number }));
        ui.drag = Some(drag);
        return;
    }
    if let Some((tab, _)) = ws
        && let Some(node) = ui.split_without(&all, tab, drag.window)
    {
        // At least as tall as the cards it stands in for, so it opens under the pointer.
        let cards = all
            .iter()
            .skip_while(|r| !matches!(r, Row::Workspace { tab: t, .. } if *t == tab))
            .skip(1)
            .take_while(|r| !matches!(r, Row::End { .. }))
            .count() as u16;
        let height = ui.map_height(&all, drag.window).max(cards).min(ui.list_area.height.saturating_sub(2)).max(1);
        drag.open = Some((tab, Map::new(&node, ui.list_area.width.saturating_sub(3), height)));
    }
    if below && !ui.drag_is_alone() {
        let height = ui.map_height(&all, drag.window).min(ui.list_area.height.saturating_sub(2)).max(1);
        drag.open = Some((NEW_TAB, Map::new(&Node::Pane(drag.window), ui.list_area.width.saturating_sub(3), height)));
    }
    let opened = drag.open.as_ref().map(|(tab, _)| *tab);
    ui.drag = Some(drag);
    if let Some(tab) = opened {
        if opened != was {
            // All of the box in sight.
            let (top, end) = map_rows(&ui.rows(), tab);
            ui.scroll = ui.scroll.max((end + 1).saturating_sub(ui.list_area.height as usize)).min(top);
        }
        let origin = map_origin(ui, tab);
        if tab != NEW_TAB
            && let Some(d) = &mut ui.drag
            && let Some((_, map)) = &d.open
        {
            d.over = map.hit(i32::from(col) - origin.0, i32::from(row) - origin.1).map(|(window, side)| DropTo::Beside { window, side });
        }
    }
}

/// The rows of workspace `tab`'s header and of its box's bottom edge.
fn map_rows(rows: &[Row], tab: u64) -> (usize, usize) {
    let top = rows.iter().position(|r| matches!(r, Row::Workspace { tab: t, .. } if *t == tab)).unwrap_or(0);
    let end = rows[top..].iter().position(|r| matches!(r, Row::End { .. })).unwrap_or(0);
    (top, top + end)
}

/// Where on screen the first cell of `tab`'s map is; above the list when scrolled past.
fn map_origin(ui: &Ui, tab: u64) -> (i32, i32) {
    let (top, _) = map_rows(&ui.rows(), tab);
    (i32::from(ui.list_area.x) + 2, i32::from(ui.list_area.y) + top as i32 + 1 - ui.scroll as i32)
}

/// The rows a narrow rail keeps: workspaces and sessions.
pub fn compact(rows: Vec<Row>) -> Vec<Row> {
    rows.into_iter().filter(|r| matches!(r, Row::Workspace { .. } | Row::Session { .. })).collect()
}

/// Scroll the list, `height` lines of it on screen, to what a key just selected or to where
/// you just went. Otherwise it stays where the wheel left it.
fn scroll_to(ui: &mut Ui, rows: &[Row], height: usize) {
    let here = rows
        .iter()
        .position(|r| matches!(r, Row::Session { focused: true, .. }))
        .or_else(|| rows.iter().position(|r| matches!(r, Row::Workspace { here: true, .. })));
    let went = here.and_then(|i| target(&rows[i]));
    let mut to = None;
    if ui.drag.is_none() && went.is_some() && went != ui.shown {
        ui.shown = went;
        to = here;
    }
    if std::mem::take(&mut ui.reveal) {
        to = ui.selected.or(to);
    }
    if let Some(first) = to.filter(|_| height > 0) {
        // All of a card, and the edge its box ends with.
        let mut last = first;
        while rows.get(last + 1).is_some_and(|r| matches!(r, Row::Detail { .. } | Row::End { .. })) {
            last += 1;
        }
        if last >= ui.scroll + height {
            ui.scroll = last + 1 - height;
        }
        if first < ui.scroll {
            ui.scroll = first;
        }
    }
    ui.scroll = ui.scroll.min(rows.len().saturating_sub(height));
}

/// One frame, with everything that is moving where it is by now.
fn draw(f: &mut Frame, ui: &mut Ui) {
    ui.motion.begin(Instant::now());
    ui.moving_rows = None;
    draw_rail(f, ui);
    let open = ui.drag.as_ref().and_then(|d| d.open.as_ref()).map(|(tab, _)| *tab);
    if !matches!(ui.drag.as_ref().and_then(|d| d.over), Some(DropTo::Beside { .. } | DropTo::New)) || open.is_none() || ui.error.is_some() {
        ui.motion.lit = None;
        if let Some(p) = &mut ui.pixels {
            p.unlit();
        }
    }
    draw_ghost(ui);
    // The map fades by itself. A name being typed shows at once.
    let skip = open.map(|tab| map_area(ui, tab)).or(ui.renaming.is_some().then_some(ui.list_area));
    ui.motion.fade(f.buffer_mut(), skip);
}

/// The dragged session's critter, under the pointer.
fn draw_ghost(ui: &mut Ui) {
    let held = ui.drag.as_ref().and_then(|d| {
        let s = ui.session(&d.sid)?;
        let (status, seen) = (s["status"].as_str()?, s["seen"].as_bool().unwrap_or(false));
        Some((critter::session_mood(status), accent(status, seen)))
    });
    let Some(p) = &mut ui.pixels else { return };
    match (held, ui.pointer_px) {
        (Some((mood, accent)), Some((x, y))) => p.ghost((x, y + p.cell.1 * 0.5), mood, accent),
        _ => p.unghost(),
    }
}

/// The rows as they are on screen now, each with its place in `rows`: boxes on their way to
/// what they will hold show the first of it, or have lines to spare.
fn unrolled(ui: &mut Ui, rows: &[Row]) -> Vec<(Option<usize>, Row)> {
    let boxes_in = |rows: &[Row]| {
        let end = |i: usize| rows[i + 1..].iter().position(|r| matches!(r, Row::End { .. })).unwrap_or(0);
        rows.iter().enumerate().filter_map(|(i, r)| if let Row::Workspace { tab, .. } = r { Some((*tab, end(i))) } else { None }).collect::<Vec<_>>()
    };
    let real = rows.len();
    let mut rows = rows.to_vec();
    let mut boxes = boxes_in(&rows);
    match rows.iter().find(|r| matches!(r, Row::Workspace { tab: NEW_TAB, .. })) {
        Some(header) => ui.preview = Some(header.clone()),
        // The new workspace is there: its box goes on from the preview's.
        None if ui.motion.any_new(&boxes) => ui.preview = None,
        None => {}
    }
    if boxes.last().is_none_or(|(tab, _)| *tab != NEW_TAB)
        && let Some(header) = ui.preview.clone()
    {
        rows.extend([Row::Gap, header, Row::End { here: false }]);
        boxes.push((NEW_TAB, 0));
    }
    let mut heights = ui.motion.heights(&boxes, NEW_TAB);
    if rows.len() > real && heights.last() == Some(&0) {
        // Rolled up.
        rows.truncate(real);
        boxes.pop();
        heights.pop();
        ui.preview = None;
    }
    let mut heights = boxes.iter().map(|(_, n)| *n).zip(heights);
    let place = |i: usize| (i < real).then_some(i);
    let mut out = Vec::with_capacity(rows.len());
    let mut i = 0;
    while i < rows.len() {
        out.push((place(i), rows[i].clone()));
        i += 1;
        if matches!(rows[i - 1], Row::Workspace { .. })
            && let Some((holds, shows)) = heights.next()
        {
            out.extend((i..i + holds.min(shows)).map(|j| (place(j), rows[j].clone())));
            out.extend((holds..shows).map(|_| (None, Row::Map)));
            i += holds;
        }
    }
    out
}

fn draw_rail(f: &mut Frame, ui: &mut Ui) {
    let area = f.area();
    ui.compact = area.width < COMPACT_BELOW;
    if ui.compact {
        return draw_compact(f, ui);
    }
    let now_ms = crate::now_ms();
    let notice = ui.state.as_ref().and_then(|s| Notice::of(s, now_ms));
    let [head, list, foot, last] =
        Layout::vertical([Constraint::Length(HEAD), Constraint::Min(1), Constraint::Length(2), Constraint::Length(notice.is_some().into())]).areas(area);
    draw_notice(f, ui, notice, last);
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
                if room > width(&resets) {
                    spans.push(Span::raw(" ".repeat(room - width(&resets))));
                    spans.push(Span::styled(resets, Style::default().fg(MUTED)));
                }
            }
        }
        head_lines.push(Line::from(spans));
    }
    head_lines.push(Line::from(Span::styled(format!(" {}", "─".repeat(w.saturating_sub(2))), Style::default().fg(MUTED))));
    f.render_widget(Paragraph::new(head_lines), head);

    // The list; while dragging, the "new workspace" zone under it.
    ui.list_area = list;
    pin_drop_zone(ui);
    let list = ui.list_area;
    if ui.drag.is_some() {
        aim(ui);
    } else {
        let rows = ui.rows();
        scroll_to(ui, &rows, list.height as usize);
    }
    if let Some(y) = ui.drop_line {
        let alone = ui.drag_is_alone();
        let line = drop_zone(w, alone, ui.drag.as_ref().and_then(|d| d.over) == Some(DropTo::New));
        f.render_widget(Paragraph::new(line), Rect { y, height: 1, ..list });
    }
    let rows = ui.rows();
    let now = ui.state.as_ref().and_then(|s| s["now"].as_u64()).unwrap_or(0);
    let height = list.height as usize;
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
    let rows = unrolled(ui, &rows);
    let top = ui.motion.scrolled(ui.scroll).min(rows.len().saturating_sub(height));
    if ui.motion.slides {
        ui.moving_rows = Some((top, rows.iter().map(|(i, _)| *i).collect()));
    }
    let dragged = ui.drag.as_ref().map(|d| d.sid.clone());
    let opened = ui.drag.as_ref().and_then(|d| d.open.as_ref()).map(|(tab, _)| *tab);
    // Each workspace is a box: its name in the top edge, its sessions' cards inside. The
    // box of the workspace this rail is in is drawn in the accent color.
    let iw = w.saturating_sub(3);
    let mut in_here = false;
    for (i, (place, row)) in rows.iter().enumerate() {
        if let Row::Workspace { here, tab, .. } = row {
            // The one a drag is over too.
            in_here = *here || opened == Some(*tab);
        }
        if i < top || i >= top + height {
            continue;
        }
        let selected = place.is_some() && ui.selected == *place;
        let edge = Style::default().fg(if in_here { ACCENT } else { EDGE });
        let card_focused = match row {
            Row::Session { focused, .. } => *focused,
            Row::Detail { sid, .. } => rows[..i].iter().rev().find_map(|(_, r)| match r {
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
            Row::Workspace { tab, .. } if ui.renaming.as_ref().is_some_and(|r| r.tab == *tab) => {
                let field = ui.renaming.as_ref().map(|r| r.spans(iw.saturating_sub(2))).unwrap_or_default();
                let mut spans = vec![Span::styled(" ╭ ", edge)];
                spans.extend(field);
                spans.push(Span::styled(" ╮", edge));
                Line::from(spans)
            }
            Row::Workspace { number, name, here, zoomed, .. } => {
                // "╭ 1 Mt2-Fishbot ─────╮"; "Session group 3" already says its number. A
                // zoomed one says so, and how to undo it: "─ ⤢ F8 ╮".
                let num = if *name == format!("Session group {number}") { String::new() } else { format!("{number} ") };
                let zoom = if *zoomed { " ⤢ F8" } else { "" };
                let zoom_w = width(zoom);
                // " ╭ " + number and name + " " + the edge + mark + "╮": as wide as the box.
                let room = iw.saturating_sub(2 + num.chars().count() + 1 + zoom_w);
                let name = fit(name, room);
                let fill = iw.saturating_sub(2 + num.chars().count() + width(&name) + zoom_w);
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
                spans.push(Span::styled(pad(label, name_w), name_style));
                spans.push(Span::styled(format!(" {timer} "), Style::default().fg(color)));
                card(spans)
            }
            Row::Detail { sid, text } => {
                // Under the name: the critter's lower half, then the text.
                let mut spans = vec![Span::raw(" ")];
                let owner = rows[..i].iter().rev().find_map(|(_, r)| match r {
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
            Row::Other { picking, .. } => card(vec![Span::styled(if *picking { " ◌  picking a project…" } else { " ◌  shell" }, Style::default().fg(MUTED))]),
            Row::End { .. } => Line::from(Span::styled(format!(" ╰{}╯", "─".repeat(iw)), edge)),
            Row::Gap => Line::from(""),
            Row::Map => card(vec![]),
        };
        // What the pointer is on, the keyboard's choice: the inside of the box lights up (a
        // header, all of it). The session being dragged is greyed out.
        let tgt = target(row);
        let naming = matches!(row, Row::Workspace { tab, .. } if ui.renaming.as_ref().is_some_and(|r| r.tab == *tab));
        let bg = if naming {
            None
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
    let ink = ui.motion.map_in(opened);
    if let Some(tab) = opened {
        // Where its box is now: the first line in it, and how many it shows.
        let first = rows.iter().position(|(_, r)| matches!(r, Row::Workspace { tab: t, .. } if *t == tab)).unwrap_or(0) + 1;
        let shows = rows[first..].iter().position(|(_, r)| matches!(r, Row::End { .. })).unwrap_or(0);
        let origin = (i32::from(list.x) + 2, i32::from(list.y) + first as i32 - top as i32);
        draw_map(f, ui, tab, origin, shows, ink);
    }
    draw_footer(f, ui, foot);
}

/// What the map says of a pane: its state's light and its color, what the session is about
/// (as its card says it), and what it is doing.
struct Label {
    light: &'static str,
    color: Color,
    text: String,
    detail: String,
}

fn label_of(rows: &[Row], window: u64) -> Label {
    let muted = |text: &str| Label { light: "◌", color: MUTED, text: text.to_string(), detail: String::new() };
    let i = rows.iter().position(|r| matches!(r, Row::Session { window: w, .. } | Row::Other { window: w, .. } if *w == window));
    match i.map(|i| (&rows[i], rows.get(i + 1))) {
        Some((Row::Session { label, status, seen, .. }, next)) => Label {
            light: glyph(status, *seen),
            color: label_color(status, *seen),
            text: label.clone(),
            detail: if let Some(Row::Detail { text, .. }) = next { text.clone() } else { String::new() },
        },
        Some((Row::Other { picking: true, .. }, _)) => muted("new session"),
        _ => muted("shell"),
    }
}

/// The open box's inside: its panes where they sit in the workspace, a line between them,
/// and the half of a pane the dragged session would take, lit, with its name in it.
/// `origin`: where its first cell is on screen now; `shows`: how many of its lines the box
/// has room for so far; `ink`: how far its text has faded in.
fn draw_map(f: &mut Frame, ui: &mut Ui, tab: u64, origin: (i32, i32), shows: usize, ink: f64) {
    let Some(drag) = &ui.drag else { return };
    let Some((_, map)) = &drag.open else { return };
    let all = ui.state.as_ref().map(|s| rows(s, ui.me)).unwrap_or_default();
    let (ox, oy) = origin;
    let list = ui.list_area;
    let paper = ui.motion.paper;
    let lit = rgba(LIT);
    let on_lit = motion::Paper { back: (lit.0, lit.1, lit.2), ..paper };
    let buf = f.buffer_mut();
    // A map cell's place on screen, if it is in sight.
    let on_screen = |x: i32, y: i32| {
        let shown = y <= shows as i32;
        let (x, y) = (u16::try_from(ox + x).ok()?, u16::try_from(oy + y).ok()?);
        (shown && list.contains((x, y).into())).then_some((x, y))
    };
    for (x, y, line) in dropmap::lines(map) {
        let frame = x < 0 || y < 0 || x == i32::from(map.width) || y == i32::from(map.height);
        // The bottom edge is where the box ends so far.
        let y = if y == i32::from(map.height) { shows as i32 } else if y < shows as i32 { y } else { continue };
        let Some(at) = on_screen(x, y) else { continue };
        // The box's top edge has its name in it: joined only where it is a plain line.
        if !frame {
            buf[at].set_symbol(line).set_fg(paper.faded(EDGE, ink));
        } else if matches!(buf[at].symbol(), "─" | "│") {
            buf[at].set_symbol(line);
        }
    }
    // Inside the box: not on its bottom edge.
    let on_screen = |x: i32, y: i32| on_screen(x, y).filter(|_| y < shows as i32);
    // What the session would take of a pane, and what it leaves: a side of one, or all of a
    // workspace of its own.
    let over = drag.over;
    let split = |window: u64, area: Rect| match over {
        Some(DropTo::Beside { window: w, side }) if w == window => Some(dropmap::halves(area, side)),
        Some(DropTo::New) if tab == NEW_TAB => Some((area, Rect::default())),
        _ => None,
    };
    // The lit part, on its way from the last one.
    let mut written = 1.0;
    if let Some((takes, _)) = map.panes.iter().find_map(|(w, area)| split(*w, *area)) {
        let (at, t) = ui.motion.light(tab, [takes.x, takes.y, takes.width, takes.height].map(f64::from));
        written = t;
        if let Some(p) = &mut ui.pixels {
            let (cw, ch) = p.cell;
            let px = |x: f64, y: f64, w: f64, h: f64| [x * cw, y * ch, w * cw, h * ch];
            let (x, y) = (f64::from(ox), f64::from(oy));
            let inside = px(x, y, map.width.into(), shows as f64);
            let seen = px(list.x.into(), list.y.into(), list.width.into(), list.height.into());
            let (top, bottom) = (inside[1].max(seen[1]), (inside[1] + inside[3]).min(seen[1] + seen[3]));
            let clip = [inside[0], top, inside[2], (bottom - top).max(0.0)];
            // A hair of room around it, as on the popup's map.
            let [lx, ly, lw, lh] = px(x + at[0], y + at[1], at[2], at[3]);
            p.lit([lx + 1.0, ly + 1.0, (lw - 2.0).max(1.0), (lh - 2.0).max(1.0)], clip, (inside[2], f64::from(map.height) * ch), lit, rgba(ACCENT));
        } else {
            let edge = |v: f64| v.round() as i32;
            for y in edge(at[1])..edge(at[1] + at[3]) {
                for x in edge(at[0])..edge(at[0] + at[2]) {
                    if let Some(at) = on_screen(x, y) {
                        buf[at].set_bg(LIT);
                    }
                }
            }
        }
    }
    for (window, area) in &map.panes {
        let mut keeps = *area;
        if let Some((takes, rest)) = split(*window, *area) {
            keeps = rest;
            // Its name, in the middle. In a workspace named after its project: its topic.
            let topic = ui.session(&drag.sid).filter(|_| tab == NEW_TAB).map(about);
            let name = wrap(&topic.unwrap_or_else(|| label_of(&all, drag.window).text), takes.width as usize, (takes.height as usize).min(3));
            let top = takes.y + (takes.height - name.len() as u16) / 2;
            for (y, text) in (top..).zip(&name) {
                let x = takes.x + (takes.width - width(text) as u16) / 2;
                if let Some((x, y)) = on_screen(i32::from(x), i32::from(y)) {
                    buf.set_string(x, y, text, Style::default().fg(on_lit.faded(Color::White, written)).add_modifier(Modifier::BOLD));
                }
            }
        }
        // Who is in it, in what it keeps: the light and what it's about, then, with room, what
        // it's doing.
        let label = label_of(&all, *window);
        let left = keeps.x + u16::from(keeps.width >= 8);
        let room = keeps.right().saturating_sub(left) as usize;
        // Its light only where it leaves room for a name.
        let indent = if room >= 8 { 2 } else { 0 };
        let text_w = room - indent;
        let mut said: Vec<(String, Color)> = wrap(&label.text, text_w, (keeps.height as usize).min(3)).into_iter().map(|t| (t, label.color)).collect();
        if said.len() < keeps.height as usize && !label.detail.is_empty() && text_w >= 8 {
            said.push((fit(&label.detail, text_w), MUTED));
        }
        if text_w < 2 {
            said.clear();
        }
        if indent > 0
            && keeps.height > 0
            && let Some((x, y)) = on_screen(i32::from(left), i32::from(keeps.y))
        {
            buf.set_string(x, y, label.light, Style::default().fg(paper.faded(label.color, ink)));
        }
        for (y, (text, color)) in (keeps.y..).zip(&said) {
            if let Some((x, y)) = on_screen(i32::from(left) + indent as i32, i32::from(y)) {
                buf.set_string(x, y, text, Style::default().fg(paper.faded(*color, ink)));
            }
        }
    }
}

/// The map's part of the screen, as far as the list is in sight.
fn map_area(ui: &Ui, tab: u64) -> Rect {
    let (x, y) = map_origin(ui, tab);
    let (top, end) = map_rows(&ui.rows(), tab);
    let list = ui.list_area;
    let first = y.clamp(list.y.into(), list.bottom().into());
    let last = (y + (end - top) as i32 - 1).clamp(first, list.bottom().into());
    Rect { x: x as u16, y: first as u16, width: list.width.saturating_sub(3), height: (last - first) as u16 }
}

fn rgba(c: Color) -> critter::Rgba {
    match c {
        Color::Rgb(r, g, b) => critter::Rgba(r, g, b, 255),
        _ => critter::DECK_ACCENT,
    }
}

/// What the rail's last line reminds you of: a limit reset you have to use before it runs
/// out, else the weekly limit resetting within a day. (The 5-hour one is always about to;
/// the top of the rail says when.) With the seconds left.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Notice {
    Free(u64),
    Week(u64),
}

impl Notice {
    fn of(state: &Value, now_ms: u64) -> Option<Notice> {
        let left = |ms: u64| ms.checked_sub(now_ms).filter(|l| *l > 0).map(|l| l / 1000);
        let week = || state["usage"]["seven_day"]["resets_at"].as_u64().and_then(|s| left(s.saturating_mul(1000)));
        let free = state["free_reset"].as_u64().and_then(left).map(Notice::Free);
        free.or_else(|| week().filter(|s| *s < 86_400).map(Notice::Week))
    }

    /// What it says, in at most `w` columns.
    fn text(self, w: usize) -> String {
        let says = match self {
            Notice::Free(s) => {
                let s = span_of(s * 1000);
                [format!("↻ free limit reset to use · {s} left"), format!("↻ free limit reset · {s} left"), format!("↻ free reset · {s}"), format!("↻ {s}")]
            }
            Notice::Week(s) => {
                let s = span_of(s * 1000);
                [format!("↻ weekly limit resets in {s}"), format!("↻ weekly resets in {s}"), format!("↻ weekly {s}"), format!("↻ {s}")]
            }
        };
        let [.., short] = &says;
        fit(says.iter().find(|t| width(t) <= w).unwrap_or(short), w)
    }
}

fn draw_notice(f: &mut Frame, ui: &mut Ui, notice: Option<Notice>, area: Rect) {
    ui.reset_line = None;
    let Some(n) = notice else { return };
    let w = area.width as usize;
    let line = match n {
        Notice::Free(_) => {
            ui.reset_line = Some(area);
            let lit = |t: Target, st: Style| if ui.hover == Some(t) { st.bg(HOVER_BG) } else { st };
            // " ↻ free limit reset · 14h 20m left       ✕ ": a click on it goes to where you
            // use it, one on the ✕ hides it.
            let text = pad(&n.text(w.saturating_sub(5)), w.saturating_sub(4));
            Line::from(vec![
                Span::styled(format!(" {text}"), lit(Target::Reset, Style::default().fg(YELLOW).add_modifier(Modifier::BOLD))),
                Span::styled(" ✕ ", lit(Target::HideReset, Style::default().fg(MUTED))),
            ])
        }
        Notice::Week(_) => Line::from(Span::styled(format!(" {}", n.text(w.saturating_sub(2))), Style::default().fg(GREEN))),
    };
    f.render_widget(Paragraph::new(line), area);
}

/// Where a dragged session gets a workspace of its own, unless it has one.
fn drop_zone(w: usize, alone: bool, over: bool) -> Line<'static> {
    let label = if alone { " on its own already " } else { " new workspace " };
    let over = over && !alone;
    let side = w.saturating_sub(label.chars().count() + 2) / 2;
    let style = Style::default().fg(if over { ACCENT } else { MUTED });
    Line::from(Span::styled(format!(" {}{label}{}", "┄".repeat(side), "┄".repeat(side)), style))
}

/// Key hints, what `m` waits for, or what a drag will do.
fn draw_footer(f: &mut Frame, ui: &Ui, foot: Rect) {
    if let Some(d) = &ui.drag {
        let what = match d.over {
            Some(DropTo::Beside { window, side }) => {
                let all = ui.state.as_ref().map(|s| rows(s, ui.me)).unwrap_or_default();
                let side = match side {
                    Side::Left => "left of",
                    Side::Right => "right of",
                    Side::Top => "above",
                    Side::Bottom => "below",
                };
                format!("{side} {}", label_of(&all, window).text)
            }
            Some(DropTo::Workspace { number, .. }) => format!("to workspace {number}"),
            Some(DropTo::New) if ui.drag_is_alone() => "here changes nothing".to_string(),
            Some(DropTo::New) => "to a new workspace".to_string(),
            None => "onto a workspace".to_string(),
        };
        let what = fit(&what, (foot.width as usize).saturating_sub(7));
        let l1 = Line::from(vec![Span::styled(" drop ", Style::default().fg(MUTED)), Span::styled(what, Style::default().fg(ACCENT))]);
        let l2 = Line::from(Span::styled(" Esc cancels", Style::default().fg(MUTED)));
        f.render_widget(Paragraph::new(vec![l1, l2]), foot);
        return;
    }
    if ui.renaming.is_some() {
        let l1 = Line::from(vec![Span::styled(" Enter", Style::default().fg(ACCENT)), Span::styled(" names it", Style::default().fg(MUTED)), Span::styled("  Esc", Style::default().fg(ACCENT)), Span::styled(" cancels", Style::default().fg(MUTED))]);
        let l2 = Line::from(Span::styled(" empty: its project's name", Style::default().fg(MUTED)));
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
    // A free limit reset to use: only its mark (widen the rail to read it).
    let free = matches!(ui.state.as_ref().and_then(|s| Notice::of(s, crate::now_ms())), Some(Notice::Free(_)));
    ui.reset_line = None;
    let [head, list, last] = Layout::vertical([Constraint::Length(2), Constraint::Min(1), Constraint::Length(free.into())]).areas(area);
    if free {
        f.render_widget(Paragraph::new(Line::from(Span::styled(" ↻", Style::default().fg(YELLOW).add_modifier(Modifier::BOLD)))), last);
    }
    f.render_widget(Paragraph::new(vec![Line::from(Span::styled(" ✻", Style::default().fg(ACCENT))), Line::from("")]), head);
    ui.list_area = list;
    ui.drop_line = None;
    aim(ui);
    let rows = ui.rows();
    let height = list.height as usize;
    scroll_to(ui, &rows, height);
    let over = ui.drag.as_ref().and_then(|d| d.over);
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
            // Where a drop would put it.
            if matches!(over, Some(DropTo::Workspace { tab, .. }) if workspace_at(&rows, i).is_some_and(|(t, _)| t == tab)) {
                line = line.style(Style::default().bg(DROP_BG));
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
    let reset = ui.reset_at(m.column, m.row);
    ui.pointer = Some((m.column, m.row));
    match m.kind {
        // The pointer moving with no button down after a click kitty kept: that click's
        // release, which kitty keeps too.
        MouseEventKind::Moved if ui.kept.take().is_some() => on_mouse(ui, rows, MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), ..m }),
        MouseEventKind::Moved => {
            ui.hover = target_at(at).or(reset);
            ui.last_motion = Some(std::time::Instant::now());
            ui.moved_unfocused = !ui.has_focus;
            None
        }
        MouseEventKind::Down(MouseButton::Left) => {
            ui.kept = None;
            let pressed = target_at(at);
            // The second click on a workspace's header: rename it, there.
            if let Some((tab, t)) = ui.header.take()
                && t.elapsed() < DOUBLE_CLICK
                && pressed == Some(Target::Workspace(tab))
            {
                start_rename(ui, rows, tab);
                return None;
            }
            if let Some(r) = &ui.renaming {
                // On the name being typed: still typing. Elsewhere: done with it.
                if pressed == Some(Target::Workspace(r.tab)) {
                    return None;
                }
                let done = finish_rename(ui);
                ui.press = None;
                return done;
            }
            ui.press = at.and_then(|i| target_at(Some(i)).map(|t| (i, t))).or(reset.map(|t| (usize::MAX, t)));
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
                && let Some((from, _)) = workspace_at(rows, *i)
                && let Some(window) = rows.iter().find_map(|r| match r {
                    Row::Session { sid: s, window, .. } if s == sid => Some(*window),
                    _ => None,
                })
            {
                ui.drag = Some(Drag { sid: sid.clone(), window, from, open: None, over: None });
                ui.selected = None;
                ui.hover = None;
                if !ui.compact {
                    pin_drop_zone(ui);
                }
            }
            aim(ui);
            None
        }
        MouseEventKind::Up(MouseButton::Left) => {
            ui.kept = None;
            let press = ui.press.take();
            aim(ui);
            if let Some(d) = ui.drag.take() {
                return match d.over? {
                    DropTo::Beside { window, side } => Some(Act::Place(d.sid, window, side)),
                    DropTo::Workspace { number, .. } => Some(Act::MoveTo(d.sid, number as u32)),
                    DropTo::New => Some(Act::MoveTo(d.sid, 0)),
                };
            }
            // A click: released on what it was pressed on (either line of a card). Where
            // it was released: the rows may have moved since the press.
            let (_, t) = press?;
            if reset.as_ref() == Some(&t) {
                return act_on_reset(&t);
            }
            if target_at(at).as_ref() != Some(&t) {
                return None;
            }
            ui.selected = None;
            click(ui, at.and_then(|i| rows.get(i))?)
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
    if *act == Act::HideReset
        && let Some(s) = ui.state.as_mut().and_then(Value::as_object_mut)
    {
        s.remove("free_reset");
        ui.hover = None;
    }
    if let Act::Rename(tab, name) = act
        && let Some(tabs) = ui.state.as_mut().and_then(|s| s["tabs"].as_array_mut())
        && let Some(t) = tabs.iter_mut().find(|t| t["id"].as_u64() == Some(*tab))
    {
        t["name"] = Value::from(name.as_str());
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
    if let Some(t) = ui.reset_at(col, row) {
        return act_on_reset(&t);
    }
    let i = ui.row_at(col, row)?;
    match rows.get(i).and_then(target)? {
        // Nothing to drag there: a click at once.
        Target::Workspace(_) => click(ui, &rows[i]),
        t => {
            ui.press = Some((i, t));
            ui.kept = Some(std::time::Instant::now());
            None
        }
    }
}

/// How long after a click on a workspace's header a second one renames it.
const DOUBLE_CLICK: Duration = Duration::from_millis(300);

/// A click on a row: go there. A workspace's header waits a moment first, in case it is the
/// first of a double click: going there at once would leave this rail behind (the other
/// workspace shows its own), and the second click with it.
fn click(ui: &mut Ui, row: &Row) -> Option<Act> {
    if let Row::Workspace { tab, .. } = row
        && !ui.compact
    {
        ui.header = Some((*tab, std::time::Instant::now()));
        return None;
    }
    act_on(row)
}

/// A header clicked once: go to its workspace.
fn header_click_due(ui: &mut Ui, rows: &[Row]) -> Option<Act> {
    let (tab, _) = ui.header.filter(|(_, t)| t.elapsed() >= DOUBLE_CLICK)?;
    ui.header = None;
    rows.iter().find(|r| matches!(r, Row::Workspace { tab: t, .. } if *t == tab)).and_then(act_on)
}

fn start_rename(ui: &mut Ui, rows: &[Row], tab: u64) {
    // A narrow rail has no room for names.
    if ui.compact {
        return;
    }
    let Some(i) = rows.iter().position(|r| matches!(r, Row::Workspace { tab: t, .. } if *t == tab)) else { return };
    let Row::Workspace { name, .. } = &rows[i] else { return };
    ui.renaming = Some(Rename::new(tab, name));
    ui.press = None;
    ui.header = None;
    ui.selected = Some(i);
    ui.reveal = true;
}

/// The name typed, for the deck. None when it wasn't changed.
fn finish_rename(ui: &mut Ui) -> Option<Act> {
    let r = ui.renaming.take()?;
    ui.selected = None;
    let name = r.text.trim().to_string();
    let was = ui.rows().into_iter().find_map(|row| match row {
        Row::Workspace { tab, name, .. } if tab == r.tab => Some(name),
        _ => None,
    })?;
    (name != was).then_some(Act::Rename(r.tab, name))
}

/// A key while a name is typed.
fn rename_key(ui: &mut Ui, code: KeyCode, ctrl: bool) -> Option<Act> {
    match code {
        KeyCode::Enter => return finish_rename(ui),
        KeyCode::Esc => {
            ui.renaming = None;
            ui.selected = None;
        }
        _ => {
            if let Some(r) = &mut ui.renaming {
                r.key(code, ctrl);
            }
        }
    }
    None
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
    let rows = ui.rows();
    ui.selected = was.and_then(|t| rows.iter().position(|r| selectable(r) && target(r).as_ref() == Some(&t)));
    // The workspace being named closed.
    if ui.renaming.as_ref().is_some_and(|r| !rows.iter().any(|x| matches!(x, Row::Workspace { tab, .. } if *tab == r.tab))) {
        ui.renaming = None;
    }
}

/// F17, which the deck sends the rail just before it focuses it from the keyboard
/// (deck.py, RAIL_KEYBOARD_FOCUS): the focus that follows is no click.
const KEYBOARD_FOCUS: KeyCode = KeyCode::F(17);

/// F16, which the watcher sends the rail after kitty changed the size of its screen (watcher.py,
/// RAIL_REDRAW): what is on it may be cut, even if its size is what it was.
const REDRAW: KeyCode = KeyCode::F(16);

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
    /// A workspace's name; empty: back to the one it gets by itself.
    Rename(u64, String),
    /// Rails this many columns wider (narrower if less than 0).
    Width(i16),
    /// To the page where a free limit reset is used. You use it there: it can't be undone.
    UseReset,
    /// No more about this one.
    HideReset,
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
        Act::New => Request::New { cwd: None, placement: Placement::Tab, pick: true, near_last: true, cloud: false },
        Act::Close(sid) => Request::Close { sid, force: false },
        Act::Goto(index) => Request::Goto { index },
        Act::Rename(tab, name) => Request::RenameWorkspace { tab, name },
        Act::Width(delta) => Request::RailWidth { width: None, delta: Some(delta), reset: false },
        Act::HideReset => Request::HideFreeReset,
        Act::UseReset => return crate::usage::open_free_reset_page(),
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

fn act_on_reset(t: &Target) -> Option<Act> {
    match t {
        Target::Reset => Some(Act::UseReset),
        Target::HideReset => Some(Act::HideReset),
        _ => None,
    }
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
    /// How each workspace is split, asked when a drag starts.
    Splits(Value),
    /// The terminal's colors, asked once.
    Paper(motion::Paper),
    Input(std::io::Result<Event>),
}

/// How long the size must have stayed the same before the critters (hundreds of kilobytes)
/// are sent again: a window being resized changes many times a second.
const RESIZED_FOR: Duration = Duration::from_millis(200);

/// How long the rail may sleep: until its next redraw (every second, for the wait
/// timers), a hover highlight going stale, or a held click turning into a click.
fn next_wake(ui: &Ui, drawn: std::time::Instant) -> Duration {
    if ui.motion.busy {
        return motion::FRAME.saturating_sub(drawn.elapsed()).max(Duration::from_millis(1));
    }
    let mut wait = Duration::from_secs(1).saturating_sub(drawn.elapsed());
    if ui.drag.is_none() {
        if let (Some(_), Some(t)) = (&ui.hover, ui.last_motion) {
            wait = wait.min(HOVER_FOR.saturating_sub(t.elapsed()));
        }
        if let Some(t) = ui.kept {
            wait = wait.min(KEPT_CLICK.saturating_sub(t.elapsed()));
        }
    }
    if let Some((_, t)) = ui.header {
        wait = wait.min(DOUBLE_CLICK.saturating_sub(t.elapsed()));
    }
    if let Some(t) = ui.resized {
        wait = wait.min(RESIZED_FOR.saturating_sub(t.elapsed()));
    }
    // Never a busy loop, whatever is due.
    wait.max(Duration::from_millis(10))
}

/// The daemon's answer about every workspace's panes: how each is split, and its shape.
fn take_splits(ui: &mut Ui, v: &Value) {
    ui.splits = v["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            // No splits (a zoomed workspace): in columns, as kitty lists its panes.
            let panes: Vec<u64> = t["panes"].as_array().into_iter().flatten().filter_map(|p| p["window"].as_u64()).collect();
            let node = Node::from_kitty(&t["tree"]).or_else(|| Node::columns(&panes))?;
            Some((t["tab"].as_u64()?, (node, t["aspect"].as_f64().filter(|a| *a > 0.0).unwrap_or(0.6))))
        })
        .collect();
}

/// A cell's height over its width, from the size kitty reports in pixels.
fn cell_shape() -> f64 {
    cell_size().map_or(2.0, |(w, h)| h / w)
}

/// A cell's width and height in pixels, where the terminal says.
fn cell_size() -> Option<(f64, f64)> {
    let s = ratatui::crossterm::terminal::window_size().ok()?;
    let known = s.width > 0 && s.height > 0 && s.columns > 0 && s.rows > 0;
    known.then(|| (f64::from(s.width) / f64::from(s.columns), f64::from(s.height) / f64::from(s.rows)))
}

/// The mouse in pixels (kitty's mode 1016), so what is dragged follows the pointer smoothly.
const PIXEL_MOUSE: &str = "\x1b[?1016h";
const CELL_MOUSE: &str = "\x1b[?1016l";

/// A mouse event in pixels, as one in cells; where it was is kept.
fn in_cells(ui: &mut Ui, mut m: MouseEvent) -> MouseEvent {
    let Some(p) = &ui.pixels else { return m };
    // The very first pixel comes as -1: crossterm counts from 1.
    let px = |v: u16| if v > u16::MAX - 8 { 0.0 } else { f64::from(v) };
    let (x, y) = (px(m.column), px(m.row));
    (m.column, m.row) = ((x / p.cell.0) as u16, (y / p.cell.1) as u16);
    ui.pointer_px = Some((x, y));
    m
}

fn write_out(s: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

/// The colors fades start from and end at.
fn ask_paper() -> Option<motion::Paper> {
    let to = std::env::var("KITTY_LISTEN_ON").ok()?;
    let out = std::process::Command::new("kitty").args(["@", "--to", &to, "get-colors"]).stdin(std::process::Stdio::null()).output().ok()?;
    motion::Paper::parse(&String::from_utf8_lossy(&out.stdout))
}

pub fn run() -> Result<()> {
    use ratatui::crossterm::event::{DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture};
    use ratatui::crossterm::execute;
    use ratatui::crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};

    let me = std::env::var("KITTY_WINDOW_ID").ok().and_then(|v| v.parse().ok());
    // The daemon's state, as it changes: a long-poll on its own thread.
    let (tx, rx) = mpsc::channel::<Msg>();
    let tx_state = tx.clone();
    let tx_splits = tx.clone();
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

    let mut terminal = ratatui::try_init().context("the rail needs a terminal")?;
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
    ui.cell = cell_shape();
    ui.motion = Motion::new(motion::long_duration());
    if ui.critters.is_some() {
        ui.pixels = cell_size().map(Pixels::new);
    }
    if ui.pixels.is_some() {
        write_out(PIXEL_MOUSE);
    }
    if ui.motion.on() {
        let tx = tx_splits.clone();
        std::thread::spawn(move || ask_paper().map(|p| tx.send(Msg::Paper(p))));
    }
    let result = (|| -> Result<()> {
        let mut dirty = true;
        // The size changed since the last frame, even if it is the same again by now: what
        // didn't fit meanwhile is gone from the screen, so all of it is drawn again.
        let mut wiped = false;
        let mut drawn = std::time::Instant::now() - Duration::from_secs(1);
        loop {
            // kitty doesn't say when the pointer leaves the pane: a highlight left behind
            // goes once the pointer has been still for a while.
            if ui.drag.is_none() && ui.hover.is_some() && ui.last_motion.is_some_and(|t| t.elapsed() > HOVER_FOR) {
                ui.hover = None;
                dirty = true;
            }
            if ui.resized.is_some_and(|t| t.elapsed() >= RESIZED_FOR) {
                ui.resized = None;
                if let Some(c) = &mut ui.critters {
                    c.resend();
                }
                dirty = true;
            }
            // Redraw on any change, and every second for the wait timers.
            // What moves goes on moving; a burst of input is drawn once a frame.
            let due = drawn.elapsed() >= motion::FRAME && (dirty || ui.motion.busy);
            if due || drawn.elapsed() >= Duration::from_secs(1) {
                drawn = std::time::Instant::now();
                // The text and the pictures of a frame show together.
                let _ = execute!(std::io::stdout(), BeginSynchronizedUpdate);
                if std::mem::take(&mut wiped) {
                    let size = terminal.size()?;
                    terminal.resize(Rect::new(0, 0, size.width, size.height))?;
                }
                let done = terminal.draw(|f| draw(f, &mut ui)).map(|_| ());
                // Critters drawn for the first time: their animations, after the cells
                // that show them (kitty puts the picture in as it arrives).
                let mut pictures = ui.critters.as_mut().map(|c| std::mem::take(&mut c.pending)).unwrap_or_default();
                if let Some(p) = &mut ui.pixels {
                    pictures += &p.take();
                }
                if !pictures.is_empty() {
                    write_out(&pictures);
                }
                let _ = execute!(std::io::stdout(), EndSynchronizedUpdate);
                done?;
                dirty = false;
            }
            let rows = if ui.kept.is_some() || ui.header.is_some() { ui.rows() } else { vec![] };
            if let Some(a) = kept_click_due(&mut ui, &rows).or_else(|| header_click_due(&mut ui, &rows)) {
                act(&mut ui, a);
                dirty = true;
            }
            let wait = next_wake(&ui, drawn);
            let wait = if dirty { wait.min(motion::FRAME.saturating_sub(drawn.elapsed())) } else { wait };
            let ev = match rx.recv_timeout(wait) {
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
                Ok(Msg::Splits(v)) => {
                    take_splits(&mut ui, &v);
                    dirty = true;
                    continue;
                }
                Ok(Msg::Paper(p)) => {
                    ui.motion.paper = p;
                    continue;
                }
                Ok(Msg::Input(e)) => e?,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            };
            // The pointer moving over the same thing changes nothing.
            let was = (dirty, ui.hover.clone());
            dirty = true;
            let rows = ui.rows();
            match ev {
                Event::Key(k) if k.code == REDRAW => wiped = true,
                Event::Key(k) if k.kind == KeyEventKind::Press && k.code == KeyCode::Esc && ui.drag.is_some() => {
                    ui.drag = None;
                    ui.press = None;
                }
                Event::Key(k) if k.code == KEYBOARD_FOCUS => {
                    ui.keyboard_focus = Some(std::time::Instant::now());
                }
                Event::Key(k) if k.kind != KeyEventKind::Release && ui.renaming.is_some() => {
                    if let Some(a) = rename_key(&mut ui, k.code, k.modifiers.contains(KeyModifiers::CONTROL)) {
                        act(&mut ui, a);
                    }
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
                        KeyCode::Down | KeyCode::Char('j') => {
                            ui.selected = step(&rows, ui.selected, true);
                            ui.reveal = true;
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            ui.selected = step(&rows, ui.selected, false);
                            ui.reveal = true;
                        }
                        KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => {
                            if let Some(a) = ui.selected.and_then(|i| rows.get(i)).and_then(act_on) {
                                act(&mut ui, a);
                            }
                        }
                        KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left => send(Act::Back),
                        KeyCode::Char('n') => send(Act::New),
                        // The workspace selected (or the selected session's), else this one.
                        KeyCode::Char('r') | KeyCode::F(2) => {
                            let here = || rows.iter().position(|r| matches!(r, Row::Workspace { here: true, .. }));
                            if let Some((tab, _)) = ui.selected.or_else(here).and_then(|i| workspace_at(&rows, i)) {
                                start_rename(&mut ui, &rows, tab);
                            }
                        }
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
                    wiped = true;
                    ui.resized = Some(std::time::Instant::now());
                    ui.cell = cell_shape();
                    // A new size may be a new font size: its pictures are made anew.
                    if let (Some(p), Some(cell)) = (&mut ui.pixels, cell_size()) {
                        p.unlit();
                        p.unghost();
                        p.cell = cell;
                    }
                }
                Event::Mouse(m) => {
                    let dragging = ui.drag.is_some();
                    let m = in_cells(&mut ui, m);
                    if let Some(a) = on_mouse(&mut ui, &rows, m) {
                        act(&mut ui, a);
                    } else if m.kind == MouseEventKind::Moved && was.1 == ui.hover {
                        dirty = was.0;
                    }
                    if ui.drag.is_some() && !dragging {
                        let tx = tx_splits.clone();
                        std::thread::spawn(move || {
                            if let Ok(v) = proto::call(&Request::Panes, Duration::from_secs(5)) {
                                let _ = tx.send(Msg::Splits(v));
                            }
                        });
                    }
                }
                Event::FocusGained => {
                    if let Some(a) = on_focus(&mut ui, &rows) {
                        act(&mut ui, a);
                    }
                    ui.has_focus = true;
                }
                Event::FocusLost => {
                    ui.has_focus = false;
                    // Off to another pane with a name half typed: keep what was typed.
                    if let Some(a) = finish_rename(&mut ui) {
                        act(&mut ui, a);
                    }
                    // The keyboard is elsewhere: a selection left behind would look like the
                    // session you're in.
                    ui.selected = None;
                    ui.moving = None;
                }
                _ => {}
            }
        }
    })();
    if ui.pixels.is_some() {
        write_out(CELL_MOUSE);
    }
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
    fn wide_characters_count_as_two() {
        assert_eq!((width("日本語"), width("a🚀")), (6, 3));
        assert_eq!(fit("日本語の題", 6), "日本…");
        assert_eq!(fit("日本語", 6), "日本語");
        assert_eq!(pad("日本語", 8), "日本語  ");
        assert_eq!(width(&pad("日本語の長い題名", 8)), 8);
        for w in 0..12 {
            assert!(width(&fit("🚀👩‍💻🚀 launch", w)) <= w.max(1), "{w}");
        }
    }

    /// `n` workspaces of one session each; you are in session `at`.
    fn many(n: u64, at: u64) -> Value {
        json!({
            "now": 0, "focused_window": at,
            "tabs": (1..=n).map(|i| json!({ "id": i, "windows": [i], "rails": [100 + i] })).collect::<Vec<_>>(),
            "sessions": (1..=n).map(|i| json!({
                "sid": format!("s{i}"), "index": i, "kitty_window": i, "tab": i, "tab_index": i, "project": format!("プロジェクト{i}"),
                "title": "ログインを直す 🚀🚀🚀 とても長い", "status": "needs_you", "seen": false, "since": 0,
            })).collect::<Vec<_>>(),
        })
    }

    fn screen(ui: &mut Ui, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, ui)).unwrap();
        let b = t.backend().buffer().clone();
        // A wide character's second cell is an empty one of its own: skip it.
        (0..h)
            .map(|y| {
                let mut line = String::new();
                let mut x = 0;
                while x < w {
                    let s = b[(x, y)].symbol();
                    line.push_str(s);
                    x += width(s).max(1) as u16;
                }
                line
            })
            .collect()
    }

    #[test]
    fn words_wrap_and_the_rest_is_cut() {
        assert_eq!(wrap("Fix the login redirect", 9, 2), vec!["Fix the", "login re…"]);
        assert_eq!(wrap("Fix the login", 20, 2), vec!["Fix the login"]);
        assert_eq!(wrap("claude-deck", 6, 3), vec!["claude", "-deck"], "a word longer than a line");
        assert_eq!(wrap("a claude-deck", 6, 2), vec!["a", "claud…"]);
        assert_eq!(wrap("日本語の題", 5, 3), vec!["日本", "語の", "題"]);
        assert!(wrap("日本", 1, 3).is_empty(), "no room for one character");
        assert!(wrap("", 6, 2).is_empty() && wrap("a", 6, 0).is_empty());
    }

    #[test]
    fn wide_titles_leave_the_boxes_whole() {
        let mut ui = Ui::new(Some(many(2, 1)), Some(101), None);
        for line in screen(&mut ui, 28, 20).iter().filter(|l| l.starts_with(" ╭") || l.starts_with(" ┃") || l.starts_with(" │")) {
            assert_eq!(width(line), 28, "{line}");
            assert!(line.ends_with('╮') || line.ends_with('│'), "{line}");
        }
    }

    #[test]
    fn the_list_goes_where_you_go_and_the_wheel_stays() {
        let mut ui = Ui::new(Some(many(12, 1)), Some(112), None);
        screen(&mut ui, 28, 24);
        assert_eq!(ui.scroll, 0);
        // You go to the last workspace: its card comes on screen.
        take_state(&mut ui, many(12, 12));
        assert!(screen(&mut ui, 28, 24).iter().any(|l| l.contains(" 12 ")));
        let there = ui.scroll;
        assert!(there > 0);
        // The wheel looks elsewhere, and the next redraw leaves it.
        ui.scroll = 3;
        screen(&mut ui, 28, 24);
        assert_eq!(ui.scroll, 3);
        // So does a selection that is not being moved; a key brings the list to it.
        ui.selected = ui.rows().iter().rposition(selectable);
        screen(&mut ui, 28, 24);
        assert_eq!(ui.scroll, 3);
        ui.reveal = true;
        screen(&mut ui, 28, 24);
        assert_eq!(ui.scroll, there);
    }

    #[test]
    fn the_drop_zone_is_in_sight_in_a_long_list() {
        let mut st = many(12, 1);
        st["tabs"][0]["windows"] = json!([1, 50]);
        let mut ui = Ui::new(Some(st), Some(101), None);
        screen(&mut ui, 30, 24);
        let from = ui.list_area.y + 1;
        drag_to(&mut ui, 5, from, 5, from + 6);
        let lines = screen(&mut ui, 30, 24);
        let y = lines.iter().position(|l| l.contains("new workspace")).expect("in sight, however long the list");
        assert_eq!(y as u16, ui.list_area.y + ui.list_area.height);
        assert_eq!(drag_on(&mut ui, 5, y as u16), Some(DropTo::New));
        assert!(screen(&mut ui, 30, 24).iter().any(|l| l.contains("╭ 13")), "and so is the workspace it would make");
    }

    /// A drawn frame's cells, for their colors.
    fn cells(ui: &mut Ui, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, ui)).unwrap();
        t.backend().buffer().clone()
    }

    #[test]
    fn moving_ends_exactly_where_a_still_rail_is() {
        let size = (40, 22);
        let mut still = Ui::new(Some(many(5, 1)), Some(101), None);
        let mut moving = Ui::new(Some(many(5, 1)), Some(101), None);
        moving.motion = Motion::new(Duration::from_millis(20));
        let mut same = |what: &str, change: &dyn Fn(&mut Ui)| {
            for ui in [&mut still, &mut moving] {
                change(ui);
                screen(ui, size.0, size.1);
            }
            let mut frames = 0;
            while moving.motion.busy {
                std::thread::sleep(Duration::from_millis(2));
                screen(&mut moving, size.0, size.1);
                frames += 1;
            }
            assert_eq!(cells(&mut still, size.0, size.1), cells(&mut moving, size.0, size.1), "{what}");
            assert!(moving.moving_rows.is_none(), "{what}");
            frames
        };
        assert_eq!(same("at first", &|_| ()), 0, "the first frame is just there");
        assert!(same("hover", &|ui| ui.hover = Some(Target::Session("s2".into()))) > 0);
        assert!(same("scroll", &|ui| ui.scroll = 4) > 0);
        assert!(same("a new workspace", &|ui| take_state(ui, many(6, 1))) > 0);
        assert!(
            same("a drag", &|ui| {
                ui.scroll = 0;
                let y = ui.list_area.y;
                drag_to(ui, 5, y + 1, 5, y + 7);
            }) > 0
        );
        assert!(same("elsewhere", &|ui| assert!(drag_on(ui, 36, ui.list_area.y + 9).is_some())) > 0);
        assert!(
            same("let go", &|ui| {
                ui.drag = None;
                ui.press = None;
            }) > 0
        );
    }

    #[test]
    fn a_click_lands_on_what_is_there_while_the_list_moves() {
        let mut ui = Ui::new(Some(many(12, 1)), Some(101), None);
        ui.motion = Motion::new(Duration::from_secs(1000));
        screen(&mut ui, 30, 24);
        ui.scroll = 6;
        let lines = screen(&mut ui, 30, 24);
        // Hardly moved yet: the first workspace is still on top, whatever it scrolls to.
        let y = ui.list_area.y;
        assert!(lines[y as usize].contains(" 1 "), "{}", lines[y as usize]);
        assert_eq!(ui.row_at(5, y), Some(0));
        ui.motion.long_for_tests(Duration::ZERO);
        screen(&mut ui, 30, 24);
        assert_eq!(ui.row_at(5, y), Some(6));
    }

    #[test]
    fn a_free_reset_is_the_last_line_until_you_hide_it() {
        let now = crate::now_ms();
        let mut st = many(2, 1);
        st["free_reset"] = json!(now + 52_260_000);
        let mut ui = Ui::new(Some(st.clone()), Some(101), None);
        let at = |ui: &mut Ui, w: u16| screen(ui, w, 24).pop().unwrap();
        assert!(at(&mut ui, 50).starts_with(" ↻ free limit reset to use · 14h 3"), "{}", at(&mut ui, 50));
        assert!(at(&mut ui, 50).ends_with(" ✕ "));
        assert!(at(&mut ui, 30).starts_with(" ↻ free reset · 14h 3"), "{}", at(&mut ui, 30));
        assert_eq!(width(&at(&mut ui, 20)), 20);
        assert!(at(&mut ui, 8).starts_with(" ↻"), "a narrow rail has its mark");
        // The hints stay above it, and it stays while dragging.
        let lines = screen(&mut ui, 50, 24);
        assert!(lines[22].contains("find"), "{lines:?}");
        let click = |ui: &mut Ui, x: u16| {
            let rows = ui.rows();
            let m = |kind| MouseEvent { kind, column: x, row: 23, modifiers: KeyModifiers::NONE };
            on_mouse(ui, &rows, m(MouseEventKind::Down(MouseButton::Left)));
            on_mouse(ui, &rows, m(MouseEventKind::Up(MouseButton::Left)))
        };
        assert_eq!(click(&mut ui, 5), Some(Act::UseReset));
        assert_eq!(click(&mut ui, 48), Some(Act::HideReset));
        foresee(&mut ui, &Act::HideReset);
        assert!(at(&mut ui, 50).contains("find"), "gone at once");
        assert_eq!(click(&mut ui, 5), None);
    }

    #[test]
    fn the_weekly_reset_is_told_on_its_last_day() {
        let now = 1_000_000_000;
        let week = |s: u64| json!({ "usage": { "seven_day": { "used": 80, "resets_at": now / 1000 + s } } });
        assert_eq!(Notice::of(&week(5 * 3600), now), Some(Notice::Week(5 * 3600)));
        assert_eq!(Notice::of(&week(2 * 86_400), now), None);
        assert_eq!(Notice::of(&json!({ "usage": { "seven_day": { "used": 0, "ended": true } } }), now), None);
        let mut both = week(3600);
        both["free_reset"] = json!(now + 60_000);
        assert_eq!(Notice::of(&both, now), Some(Notice::Free(60)), "the one you'd lose first");
        both["free_reset"] = json!(now);
        assert_eq!(Notice::of(&both, now), Some(Notice::Week(3600)));
        assert_eq!(Notice::Week(3600).text(40), "↻ weekly limit resets in 1h 0m");
    }

    #[test]
    fn the_mouse_in_pixels() {
        let mut ui = Ui::new(None, None, None);
        let m = |column, row| MouseEvent { kind: MouseEventKind::Moved, column, row, modifiers: KeyModifiers::NONE };
        assert_eq!(in_cells(&mut ui, m(7, 9)), m(7, 9), "in cells already");
        ui.pixels = Some(Pixels::new((10.0, 21.5)));
        assert_eq!(in_cells(&mut ui, m(39, 43)), m(3, 2));
        assert_eq!(ui.pointer_px, Some((39.0, 43.0)));
        assert_eq!(in_cells(&mut ui, m(u16::MAX, 0)), m(0, 0));
    }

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
                { "id": 2, "windows": [5], "rails": [10], "pickers": [5] },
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
        assert_eq!(r[ws2 + 1], Row::Other { window: 5, picking: true });
        // The same tab with a plain shell in it.
        let mut shell = state();
        shell["tabs"][1]["pickers"] = json!([]);
        let r2 = rows(&shell, Some(9));
        assert!(matches!(&r2[ws2], Row::Workspace { name, .. } if name == "shell"));
        assert_eq!(r2[ws2 + 1], Row::Other { window: 5, picking: false });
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
        assert_eq!(workspace_at(&r, 10), Some((2, 2)));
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
        assert_eq!(at(&mut ui, &rows, up, row), None, "not yet: it may be a double click");
        assert_eq!(header_due(&mut ui, &rows), Some(Act::Workspace(1)));
    }

    /// The time a double click may take has passed.
    fn header_due(ui: &mut Ui, rows: &[Row]) -> Option<Act> {
        assert_eq!(header_click_due(ui, rows), None);
        if let Some((_, t)) = &mut ui.header {
            *t -= DOUBLE_CLICK;
        }
        header_click_due(ui, rows)
    }

    #[test]
    fn a_double_click_on_a_workspace_renames_it() {
        let (mut ui, rows) = drawn();
        let (down, up) = (MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left));
        let top = y(&ui, 0);
        let double = |ui: &mut Ui| {
            let rows = ui.rows();
            for kind in [down, up, down, up] {
                assert_eq!(at(ui, &rows, kind, top), None);
            }
            assert_eq!(header_click_due(ui, &rows), None);
        };
        double(&mut ui);
        assert_eq!(ui.renaming.as_ref().map(|r| (r.tab, r.text.as_str())), Some((1, "Session group 1")));
        let lines = screen(&mut ui, 28, 30);
        assert!(lines[top as usize].starts_with(" ╭ Session group 1 ") && lines[top as usize].ends_with('╮'), "{:?}", lines[top as usize]);
        assert!(lines[28].contains("Enter names it") && lines[28].contains("Esc cancels"), "{:?}", lines[28]);
        // All of the name marked, as the next letter replaces it; then only the cursor.
        let marked = |ui: &mut Ui| {
            let mut term = Terminal::new(TestBackend::new(28, 30)).unwrap();
            term.draw(|f| draw(f, ui)).unwrap();
            (0..28).filter(|x| term.backend().buffer()[(*x, top)].bg == ACCENT).count()
        };
        assert_eq!(marked(&mut ui), "Session group 1 ".len());
        rename_key(&mut ui, KeyCode::End, false);
        assert_eq!(marked(&mut ui), 1);
        ui.renaming.as_mut().unwrap().fresh = true;
        // Typing replaces the name; the rail's own keys (x closes, n opens) are letters here.
        for c in "next x".chars() {
            assert_eq!(rename_key(&mut ui, KeyCode::Char(c), false), None);
        }
        let done = rename_key(&mut ui, KeyCode::Enter, false).unwrap();
        assert_eq!(done, Act::Rename(1, "next x".into()));
        assert_eq!(ui.renaming, None);
        // Shown at once, before the daemon says so, with its number.
        foresee(&mut ui, &done);
        assert!(screen(&mut ui, 28, 30)[top as usize].starts_with(" ╭ 1 next x ─"));
        // Esc keeps the name; so does Enter on an unchanged one.
        double(&mut ui);
        rename_key(&mut ui, KeyCode::Char('z'), false);
        assert_eq!(rename_key(&mut ui, KeyCode::Esc, false), None);
        assert_eq!(ui.renaming, None);
        double(&mut ui);
        assert_eq!(rename_key(&mut ui, KeyCode::Enter, false), None);
        // Emptied: back to the name it gets by itself.
        double(&mut ui);
        rename_key(&mut ui, KeyCode::Backspace, false);
        let done = rename_key(&mut ui, KeyCode::Enter, false).unwrap();
        assert_eq!(done, Act::Rename(1, String::new()));
        foresee(&mut ui, &done);
        assert!(screen(&mut ui, 28, 30)[top as usize].contains("Session group 1"));
        // A click elsewhere keeps what was typed, and does nothing else.
        double(&mut ui);
        rename_key(&mut ui, KeyCode::Char('q'), false);
        let docs = y(&ui, 3);
        assert_eq!(at(&mut ui, &rows, down, docs), Some(Act::Rename(1, "q".into())));
        assert_eq!(at(&mut ui, &rows, up, docs), None);
        // Its workspace closed meanwhile: nothing left to name.
        double(&mut ui);
        take_state(&mut ui, json!({ "tabs": [], "sessions": [] }));
        assert_eq!(ui.renaming, None);
    }

    #[test]
    fn a_second_click_counts_only_soon_and_on_the_same_header() {
        let (mut ui, rows) = drawn();
        let (down, up) = (MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left));
        let ws2 = y(&ui, rows.iter().position(|x| matches!(x, Row::Workspace { tab: 2, .. })).unwrap());
        let top = y(&ui, 0);
        for row in [top, ws2] {
            at(&mut ui, &rows, down, row);
            at(&mut ui, &rows, up, row);
        }
        assert_eq!(ui.renaming, None);
        assert_eq!(header_due(&mut ui, &rows), Some(Act::Workspace(2)), "the last one clicked");
        // The first click of a double click may be one kitty kept, focusing the rail.
        at(&mut ui, &rows, MouseEventKind::Moved, ws2);
        assert_eq!(on_focus(&mut ui, &rows), None);
        at(&mut ui, &rows, down, ws2);
        assert_eq!(ui.renaming.as_ref().map(|r| r.tab), Some(2));
    }

    #[test]
    fn a_name_is_edited_in_place() {
        let mut r = Rename::new(1, "Games");
        r.key(KeyCode::End, false);
        r.key(KeyCode::Char('!'), false);
        assert_eq!(r.text, "Games!", "moving first keeps the name");
        r.key(KeyCode::Home, false);
        r.key(KeyCode::Delete, false);
        r.key(KeyCode::Char('g'), false);
        r.key(KeyCode::Right, false);
        r.key(KeyCode::Backspace, false);
        assert_eq!((r.text.as_str(), r.at), ("gmes!", 1));
        r.key(KeyCode::Char('u'), true);
        assert_eq!(r.text, "");
        for _ in 0..200 {
            r.key(KeyCode::Char('題'), false);
        }
        assert_eq!(r.text.chars().count(), NAME_MAX);
        // Always exactly as wide as its room, the cursor in it.
        for w in 3..30 {
            for at in [0, 7, NAME_MAX] {
                r.at = at;
                let spans = r.spans(w);
                assert_eq!(spans.iter().map(Span::width).sum::<usize>(), w);
                assert!(spans.iter().any(|s| s.style.bg == Some(ACCENT)), "{w} {at}");
            }
        }
    }

    #[test]
    fn a_name_you_gave_wins() {
        let mut s = state();
        s["tabs"][0]["name"] = json!("Phase 1");
        let r = rows(&s, Some(9));
        assert!(matches!(&r[0], Row::Workspace { name, .. } if name == "Phase 1"));
        let mut ui = Ui::new(Some(s), Some(9), None);
        assert!(screen(&mut ui, 28, 30)[4].starts_with(" ╭ 1 Phase 1 ─"), "its number too, though the name ends in one");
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
        // A workspace header can't be dragged: a click at once.
        at(&mut ui, &rows, MouseEventKind::Moved, top);
        assert_eq!(on_focus(&mut ui, &rows), None);
        assert_eq!(ui.kept, None);
        assert_eq!(header_due(&mut ui, &rows), Some(Act::Workspace(1)));
        // Or a drag: docs carried onto workspace 2, dropped when the button comes up.
        at(&mut ui, &rows, MouseEventKind::Moved, docs);
        on_focus(&mut ui, &rows);
        let ws2 = y(&ui, rows.iter().position(|x| matches!(x, Row::Workspace { tab: 2, .. })).unwrap());
        at(&mut ui, &rows, MouseEventKind::Drag(MouseButton::Left), ws2);
        assert!(ui.drag.is_some());
        assert_eq!(kept_click_due(&mut ui, &rows), None, "a drag isn't a click");
        assert!(matches!(at(&mut ui, &rows, MouseEventKind::Moved, ws2), Some(Act::Place(sid, 5, _)) if sid == "b"));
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
        on_focus(&mut ui, &rows);
        assert_eq!(header_due(&mut ui, &rows), Some(Act::Workspace(1)));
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

    /// Press at one point of the rail and drag to another; what it is over then.
    fn drag_to(ui: &mut Ui, x: u16, y: u16, to_x: u16, to_y: u16) -> Option<DropTo> {
        let rows = ui.rows();
        on_mouse(ui, &rows, MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x, row: y, modifiers: KeyModifiers::NONE });
        drag_on(ui, to_x, to_y)
    }

    fn drag_on(ui: &mut Ui, x: u16, y: u16) -> Option<DropTo> {
        let rows = ui.rows();
        assert_eq!(on_mouse(ui, &rows, MouseEvent { kind: MouseEventKind::Drag(MouseButton::Left), column: x, row: y, modifiers: KeyModifiers::NONE }), None);
        ui.drag.as_ref().and_then(|d| d.over)
    }

    fn let_go(ui: &mut Ui) -> Option<Act> {
        let (column, row) = ui.pointer.unwrap();
        let rows = ui.rows();
        on_mouse(ui, &rows, MouseEvent { kind: MouseEventKind::Up(MouseButton::Left), column, row, modifiers: KeyModifiers::NONE })
    }

    /// api and docs in workspace 1; web beside logs over tests in workspace 2, as kitty
    /// says it is split; solo alone in workspace 3.
    fn split() -> Ui {
        let s = |sid: &str, i: u64, w: u64| json!({ "sid": sid, "index": i, "kitty_window": w, "project": sid, "title": sid, "status": "working", "seen": true, "since": 0, "last_action": "busy" });
        let state = json!({
            "now": 0, "focused_window": 3,
            "tabs": [{ "id": 1, "windows": [3, 4], "rails": [9] }, { "id": 2, "windows": [5, 6, 7], "rails": [10] }, { "id": 3, "windows": [8], "rails": [11] }],
            "sessions": [s("api", 1, 3), s("docs", 2, 4), s("web", 3, 5), s("logs", 4, 6), s("tests", 5, 7), s("solo", 6, 8)],
        });
        let mut ui = Ui::new(Some(state), Some(9), None);
        take_splits(&mut ui, &json!({ "tabs": [
            { "tab": 1, "aspect": 0.6, "tree": { "h": true, "bias": 0.5, "one": 3, "two": 4 }, "panes": [] },
            { "tab": 2, "aspect": 0.6, "tree": { "h": true, "bias": 0.5, "one": 5, "two": { "h": false, "bias": 0.5, "one": 6, "two": 7 } }, "panes": [] },
        ] }));
        screen(&mut ui, 32, 40);
        ui
    }

    /// The screen row of the first line with `text` in it.
    fn find(ui: &mut Ui, text: &str) -> u16 {
        let lines = screen(ui, 32, 40);
        lines.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text}: {lines:#?}")) as u16
    }

    #[test]
    fn dragging_over_a_workspace_opens_its_map() {
        let mut ui = split();
        let (api, web) = (find(&mut ui, "● api"), find(&mut ui, "● web"));
        // Within its own card: still a click in the making.
        drag_to(&mut ui, 5, api, 5, api + 1);
        assert_eq!(ui.drag, None);
        drag_on(&mut ui, 4, web);
        let top = find(&mut ui, "╭ Session group 2");
        let lines = screen(&mut ui, 32, 40);
        let map = &ui.drag.as_ref().unwrap().open.as_ref().unwrap().1;
        let box_ = &lines[top as usize..=(top + map.height + 1) as usize];
        // Its panes where they sit: web down the left, logs over tests on the right, lines
        // between them that join the box.
        assert!(box_.last().unwrap().contains('┴'), "{box_:#?}");
        assert!(box_.iter().any(|l| l.contains('├') && l.ends_with('┤')), "{box_:#?}");
        let line_of = |t: &str| box_.iter().position(|l| l.contains(t)).unwrap_or_else(|| panic!("{t}: {box_:#?}"));
        assert!(line_of("● logs") < line_of("● tests"));
        assert!(box_.iter().all(|l| width(l) == 32 && !l.contains("◀") && !l.contains("▲")), "{box_:#?}");
        // The other boxes still show their cards.
        assert!(lines.iter().any(|l| l.contains("● docs")) && lines.iter().any(|l| l.contains("● solo")));
        // Let go: the boxes are as they were.
        let_go(&mut ui);
        assert!(!screen(&mut ui, 32, 40).iter().any(|l| l.contains('├')));
    }

    #[test]
    fn the_map_lights_the_half_a_drop_takes() {
        let mut ui = split();
        let (api, web) = (find(&mut ui, "● api"), find(&mut ui, "● web"));
        drag_to(&mut ui, 5, api, 4, web);
        let top = find(&mut ui, "╭ Session group 2");
        let map = ui.drag.as_ref().unwrap().open.as_ref().unwrap().1.clone();
        let panes = map.panes.clone();
        for (window, r) in panes {
            let (l, t) = (2 + r.x, top + 1 + r.y);
            let (mx, my) = (l + r.width / 2, t + r.height / 2);
            for (side, x, y) in [(Side::Left, l, my), (Side::Right, l + r.width - 1, my), (Side::Top, mx, t), (Side::Bottom, mx, t + r.height - 1)] {
                assert_eq!(drag_on(&mut ui, x, y), Some(DropTo::Beside { window, side }), "{window} {side:?}");
                let mut term = Terminal::new(TestBackend::new(32, 40)).unwrap();
                term.draw(|f| draw(f, &mut ui)).unwrap();
                let buf = term.backend().buffer();
                let lit: Vec<(u16, u16)> = (0..40).flat_map(|y| (0..32).map(move |x| (x, y))).filter(|at| buf[*at].bg == LIT).collect();
                let (takes, _) = dropmap::halves(r, side);
                assert_eq!(lit.len() as u32, takes.area(), "that half, and nothing else");
                assert!(lit.contains(&(x, y)), "under the pointer");
                let named: String = lit.iter().map(|at| buf[*at].symbol()).collect();
                assert!(named.contains("api"), "{named:?}");
            }
        }
        let foot = screen(&mut ui, 32, 40)[38].clone();
        assert!(foot.contains("drop below tests"), "{foot:?}");
        assert_eq!(let_go(&mut ui), Some(Act::Place("api".into(), 7, Side::Bottom)));
        assert!(ui.drag.is_none() && ui.press.is_none());
    }

    #[test]
    fn its_own_workspace_shows_it_gone() {
        let mut ui = split();
        let (logs, web) = (find(&mut ui, "● logs"), find(&mut ui, "● web"));
        drag_to(&mut ui, 5, logs, 4, web);
        let map = &ui.drag.as_ref().unwrap().open.as_ref().unwrap().1;
        // tests has taken the room logs leaves, as in kitty.
        assert_eq!(map.panes.iter().map(|(w, r)| (*w, r.height)).collect::<Vec<_>>(), vec![(5, map.height), (7, map.height)]);
        // Alone in its workspace: nothing there to aim at, and letting go does nothing.
        let mut ui = split();
        let solo = find(&mut ui, "● solo");
        assert_eq!(drag_to(&mut ui, 5, solo, 5, solo - 1), None);
        assert_eq!(ui.drag.as_ref().unwrap().open, None);
        assert_eq!(let_go(&mut ui), None);
    }

    #[test]
    fn the_box_under_the_pointer_stays_under_it() {
        // Down and back up a long list, a line at a time: every workspace is reached in
        // turn, and the one that opens is the one drawn under the pointer.
        for (w, h) in [(30, 60), (30, 24), (28, 14)] {
            let mut ui = Ui::new(Some(many(6, 1)), Some(101), None);
            screen(&mut ui, w, h);
            let from = ui.list_area.y + 1;
            let mut seen = vec![];
            drag_to(&mut ui, 5, from, 5, from + 2);
            let last = ui.list_area.bottom();
            for y in (from..last).chain((from..last).rev()) {
                drag_on(&mut ui, 5, y);
                screen(&mut ui, w, h);
                let i = ui.row_at(5, y).unwrap();
                let under = workspace_at(&ui.rows(), i).map(|(tab, _)| tab);
                if let Some((tab, _)) = &ui.drag.as_ref().unwrap().open {
                    assert_eq!(under, Some(*tab), "{w}×{h}, line {y}");
                    if seen.last() != Some(tab) {
                        seen.push(*tab);
                    }
                }
            }
            if h == 60 {
                assert_eq!(seen, vec![2, 3, 4, 5, 6, 5, 4, 3, 2]);
            } else {
                assert!(seen.windows(2).all(|p| p[0].abs_diff(p[1]) == 1), "none skipped: {seen:?}");
            }
        }
    }

    #[test]
    fn a_map_without_kittys_word_is_columns_and_follows_the_state() {
        let mut ui = split();
        // Stale: a pane kitty's answer doesn't know.
        let mut s = ui.state.clone().unwrap();
        s["tabs"][1]["windows"] = json!([5, 6]);
        take_state(&mut ui, s.clone());
        let (api, web) = (find(&mut ui, "● api"), find(&mut ui, "● web"));
        drag_to(&mut ui, 5, api, 4, web);
        let panes = ui.drag.as_ref().unwrap().open.as_ref().unwrap().1.panes.clone();
        assert!(panes.len() == 2 && panes[0].1.height == panes[1].1.height, "{panes:?}");
        // The dragged session closes meanwhile: no drag, nothing to drop.
        s["tabs"][0]["windows"] = json!([4]);
        take_state(&mut ui, s);
        screen(&mut ui, 32, 40);
        assert_eq!(ui.drag, None);
    }

    #[test]
    fn a_narrow_rail_drops_into_the_workspace() {
        let mut ui = split();
        screen(&mut ui, 6, 40);
        let top = ui.list_area.y;
        // 1, api, docs, 2, web, ...
        assert_eq!(drag_to(&mut ui, 1, top + 1, 1, top + 4), Some(DropTo::Workspace { tab: 2, number: 2 }));
        screen(&mut ui, 6, 40);
        assert_eq!(let_go(&mut ui), Some(Act::MoveTo("api".into(), 2)));
        assert_eq!(drag_to(&mut ui, 1, top + 1, 1, top + 2), None, "its own");
        assert_eq!(let_go(&mut ui), None);
        assert_eq!(drag_to(&mut ui, 1, top + 1, 1, top + 30), Some(DropTo::New));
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
    fn dropping_on_the_new_workspace_zone() {
        let mut ui = split();
        let docs = find(&mut ui, "● docs");
        drag_to(&mut ui, 5, docs, 5, docs + 4);
        let zone = find(&mut ui, "new workspace");
        assert_eq!(drag_on(&mut ui, 5, zone), Some(DropTo::New));
        assert_eq!(let_go(&mut ui), Some(Act::MoveTo("docs".into(), 0)));
        // Off the list (the footer): nowhere.
        drag_to(&mut ui, 5, docs, 5, docs + 4);
        assert_eq!(drag_on(&mut ui, 5, 39), None);
        assert_eq!(let_go(&mut ui), None);
    }

    #[test]
    fn a_new_workspace_is_shown_before_it_is_made() {
        let mut ui = split();
        let docs = find(&mut ui, "● docs");
        let solo = find(&mut ui, "● solo");
        // Below the last box.
        assert_eq!(drag_to(&mut ui, 5, docs, 5, solo + 5), Some(DropTo::New));
        let top = find(&mut ui, "╭ 4 docs");
        let lines = screen(&mut ui, 32, 40);
        assert!(top > solo && lines.iter().all(|l| width(l) == 32), "{lines:#?}");
        // All of it lit, with the session's name in it.
        let height = ui.drag.as_ref().unwrap().open.as_ref().unwrap().1.height;
        let buf = cells(&mut ui, 32, 40);
        let lit: Vec<(u16, u16)> = (0..40).flat_map(|y| (0..32).map(move |x| (x, y))).filter(|at| buf[*at].bg == LIT).collect();
        assert_eq!((lit.first(), lit.len()), (Some(&(2, top + 1)), usize::from(height) * 29));
        assert!(lines[usize::from(top + 1)..=usize::from(top + height)].iter().any(|l| l.contains("docs")), "{lines:#?}");
        assert!(lines[usize::from(top + height + 1)].contains('╰'), "{lines:#?}");
        assert!(lines[38].contains("to a new workspace"));
        // Over its own workspace, whose cards are a map meanwhile: a new one is still on offer.
        drag_on(&mut ui, 5, docs);
        assert!(ui.drag.as_ref().unwrap().open.is_some() && screen(&mut ui, 32, 40).iter().any(|l| l.contains(" new workspace ")));
        drag_on(&mut ui, 5, 37);
        screen(&mut ui, 32, 40);
        // On the preview: still new. Back on another workspace: gone.
        assert_eq!(drag_on(&mut ui, 5, top + 2), Some(DropTo::New));
        assert!(matches!(drag_on(&mut ui, 5, solo), Some(DropTo::Beside { window: 8, .. })));
        assert!(!screen(&mut ui, 32, 40).iter().any(|l| l.contains("╭ 4")));
        drag_on(&mut ui, 5, 37);
        assert_eq!(let_go(&mut ui), Some(Act::MoveTo("docs".into(), 0)));
        assert!(!screen(&mut ui, 32, 40).iter().any(|l| l.contains("╭ 4")));
        // Alone in its workspace already: nothing to show, and it says so.
        assert_eq!(drag_to(&mut ui, 5, solo, 5, solo + 5), Some(DropTo::New));
        let lines = screen(&mut ui, 32, 40);
        assert!(!lines.iter().any(|l| l.contains("╭ 4")) && lines.iter().any(|l| l.contains("on its own already")), "{lines:#?}");
    }

    #[test]
    fn the_new_workspaces_preview_rolls_up_or_becomes_it() {
        let mut ui = split();
        ui.motion = Motion::new(Duration::from_millis(40));
        screen(&mut ui, 32, 40);
        let (docs, solo) = (find(&mut ui, "● docs"), find(&mut ui, "● solo"));
        let settle = |ui: &mut Ui| {
            screen(ui, 32, 40);
            while ui.motion.busy {
                std::thread::sleep(Duration::from_millis(3));
                screen(ui, 32, 40);
            }
            screen(ui, 32, 40)
        };
        let shown = |lines: &[String]| lines.iter().filter(|l| l.contains("╭ 4")).count();
        drag_to(&mut ui, 5, docs, 5, solo + 5);
        assert_eq!(shown(&settle(&mut ui)), 1);
        // Elsewhere: still there, on its way out, and no row of it is one to click.
        drag_on(&mut ui, 5, solo);
        assert_eq!(shown(&screen(&mut ui, 32, 40)), 1);
        assert_eq!(shown(&settle(&mut ui)), 0);
        // Dropped, and the workspace comes: one box, not two.
        drag_on(&mut ui, 5, 37);
        settle(&mut ui);
        let_go(&mut ui);
        let mut s = ui.state.clone().unwrap();
        s["tabs"][0]["windows"] = json!([3]);
        s["tabs"].as_array_mut().unwrap().push(json!({ "id": 9, "windows": [4], "rails": [12] }));
        take_state(&mut ui, s);
        let lines = screen(&mut ui, 32, 40);
        assert_eq!(shown(&lines), 1, "{lines:#?}");
        let top = lines.iter().position(|l| l.contains("╭ 4")).unwrap();
        assert!(lines[top..].iter().position(|l| l.contains('╰')).unwrap() > 5, "it shrinks from the preview's size: {lines:#?}");
        let lines = settle(&mut ui);
        assert!(shown(&lines) == 1 && lines[lines.iter().position(|l| l.contains("╭ 4")).unwrap() + 3].contains('╰'), "{lines:#?}");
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
        let l = limits(&json!({"five_hour": {"used": 0, "ended": true, "reset_at": 999_000}}), now);
        assert_eq!((l[0].left, l[0].resets_in), (100, None), "reset, and nothing used since");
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

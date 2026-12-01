//! The small TUIs that run inside deck panes: the project picker (new session /
//! restore), the session overview (ctrl+shift+o) and the "close the deck?" dialog.

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, ListState, Paragraph};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::{Config, expand_tilde};
use crate::proto::{self, Request};
use crate::{daemon, paths};

const ACCENT: Color = Color::Rgb(0xe3, 0x25, 0x3d);
const MUTED: Color = Color::Rgb(0x9a, 0x8a, 0x8c);
/// The selected row: a red-tinted band plus an accent bar at its left edge, so it
/// stands out on any terminal background rather than blending into it.
const SELECTED_BG: Color = Color::Rgb(0x55, 0x24, 0x2d);
const SELECTED_BAR: &str = "▌";
const GREEN: Color = Color::Rgb(0x5f, 0xbf, 0x7a);
const YELLOW: Color = Color::Rgb(0xf5, 0xa5, 0x24);
const RED: Color = Color::Rgb(0xff, 0x5a, 0x6a);
const PURPLE: Color = Color::Rgb(0xb0, 0x4c, 0xff);
const GREY: Color = Color::Rgb(0x7a, 0x6a, 0x6c);

#[derive(Clone, Debug)]
enum Entry {
    Here(String),
    /// A closed workspace: its place in the history, when it closed, its projects.
    Restore { index: usize, closed_at: u64, names: Vec<String> },
    /// Opens the list of every closed workspace kept (`n` of them).
    History(usize),
    Project { path: String, name: String, recent: bool },
    Typed(String),
}

impl Entry {
    fn key(&self) -> String {
        match self {
            Entry::Here(p) => p.clone(),
            Entry::Restore { names, .. } => format!("restore {}", names.join(", ")),
            Entry::History(_) => "recent workspaces history".into(),
            Entry::Project { path, .. } => path.clone(),
            Entry::Typed(p) => p.clone(),
        }
    }
}

/// Subsequence fuzzy match; higher is better, None if not all chars appear in order.
pub fn fuzzy(query: &str, text: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let text_l: Vec<char> = text.to_lowercase().chars().collect();
    let mut score = 0i64;
    let mut ti = 0usize;
    let mut prev: Option<usize> = None;
    for qc in query.to_lowercase().chars() {
        let found = (ti..text_l.len()).find(|&i| text_l[i] == qc)?;
        score += 10;
        if prev.is_some_and(|p| p + 1 == found) {
            score += 15; // consecutive
        }
        if found == 0 || matches!(text_l[found - 1], '/' | '-' | '_' | ' ' | '.') {
            score += 20; // word start
        }
        prev = Some(found);
        ti = found + 1;
    }
    // A plain substring beats a scattered match, most of all in the folder name.
    let q = query.to_lowercase();
    let text_lower = text.to_lowercase();
    let last = text_lower.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if last.contains(&q) {
        score += if last.starts_with(&q) { 300 } else { 200 };
    } else if text_lower.contains(&q) {
        score += 100;
    }
    Some(score)
}

/// Claude's own project-folder naming: every non-alphanumeric char becomes '-'.
fn claude_project_dir(home: &Path, path: &str) -> PathBuf {
    let enc: String = path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    home.join(".claude/projects").join(enc)
}

fn mtime(p: &Path) -> SystemTime {
    p.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Projects Claude has been used in (most recent first), then the folders under
/// the configured project roots.
pub fn projects(cfg: &Config) -> Vec<(String, bool)> {
    projects_in(&paths::home(), cfg)
}

/// `projects` for a given home folder. Each entry: (path, used with Claude recently).
pub fn projects_in(home_dir: &Path, cfg: &Config) -> Vec<(String, bool)> {
    let home = home_dir.display().to_string();
    let mut recent: Vec<(String, SystemTime)> = vec![];
    if let Ok(text) = std::fs::read_to_string(home_dir.join(".claude.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(map) = v.get("projects").and_then(Value::as_object) {
                for path in map.keys() {
                    let p = Path::new(path);
                    if path == "/" || !p.is_dir() || path.contains("/.claude/") {
                        continue;
                    }
                    let dir = claude_project_dir(home_dir, path);
                    let t = if dir.exists() { mtime(&dir) } else { SystemTime::UNIX_EPOCH };
                    recent.push((path.clone(), t));
                }
            }
        }
    }
    recent.sort_by(|a, b| b.1.cmp(&a.1));
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<(String, bool)> = vec![];
    for (p, t) in recent {
        if seen.insert(p.clone()) {
            out.push((p, t != SystemTime::UNIX_EPOCH));
        }
    }
    for root in &cfg.project_roots {
        let root = crate::config::expand_tilde_in(home_dir, root);
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        let mut dirs: Vec<(String, SystemTime)> = rd
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| (e.path().display().to_string(), mtime(&e.path())))
            .collect();
        dirs.sort_by(|a, b| b.1.cmp(&a.1));
        for (p, _) in dirs {
            if seen.insert(p.clone()) {
                out.push((p, false));
            }
        }
    }
    if seen.insert(home.clone()) {
        out.push((home, false));
    }
    out
}

fn short(path: &str) -> String {
    let home = paths::home().display().to_string();
    match path.strip_prefix(&home) {
        Some(rest) => format!("~{rest}"),
        None => path.to_string(),
    }
}

/// How long ago a unix time was, roughly ("just now", "5 min ago", "3 h ago", "2 days ago").
pub fn ago(t: u64) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    ago_at(now, t)
}

fn ago_at(now: u64, t: u64) -> String {
    let s = now.saturating_sub(t);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// What the user picked.
pub enum Picked {
    Project(String),
    /// A closed workspace, by its place in the history.
    Restore(usize),
    Cancel,
}

pub fn pick() -> Result<Picked> {
    let cfg = Config::load();
    let history = daemon::load_history();
    // Every closed workspace kept, for the history list.
    let closed: Vec<Entry> = history
        .iter()
        .enumerate()
        .map(|(index, w)| Entry::Restore { index, closed_at: w.closed_at, names: w.sessions.iter().map(|s| s.project.clone()).collect() })
        .collect();
    let mut main: Vec<Entry> = vec![];
    // On top, even in a deck that already has sessions (a project picked by mistake
    // must not cost the last layout): the last workspace, then all the recent ones.
    // Restoring skips what is already open.
    if let Some(last) = closed.first() {
        main.push(last.clone());
        main.push(Entry::History(closed.len()));
    }
    // Then the folder this picker was opened from (F4/Shift+F5 keep the pane's folder).
    let here = std::env::current_dir().ok().map(|d| d.display().to_string()).filter(|d| Path::new(d) != paths::home());
    if let Some(h) = &here {
        main.push(Entry::Here(h.clone()));
    }
    for (p, recent) in projects(&cfg) {
        if here.as_deref() == Some(p.as_str()) {
            continue;
        }
        let name = crate::state::project_name(&p);
        main.push(Entry::Project { path: p, name, recent });
    }
    // Showing the history list instead of the main one.
    let mut in_history = false;

    let mut query = String::new();
    let mut state = ListState::default().with_selected(Some(0));
    let mut terminal = ratatui::init();
    let result = loop {
        let all = if in_history { &closed } else { &main };
        let mut shown: Vec<(i64, usize, Entry)> = all
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let hay = match e {
                    Entry::Project { path, .. } | Entry::Here(path) => short(path),
                    other => other.key(),
                };
                fuzzy(&query, &hay).map(|s| (s, i, e.clone()))
            })
            .collect();
        if !query.is_empty() {
            shown.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        let mut entries: Vec<Entry> = shown.into_iter().map(|(_, _, e)| e).collect();
        let typed = expand_tilde(query.trim());
        if !in_history && (query.starts_with('/') || query.starts_with('~')) && Path::new(&typed).is_dir() {
            entries.insert(0, Entry::Typed(typed));
        }
        let sel = state.selected().unwrap_or(0).min(entries.len().saturating_sub(1));
        state.select(if entries.is_empty() { None } else { Some(sel) });

        terminal.draw(|f| {
            let area = centered(f.area(), 90, 30);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(ACCENT))
                .title(Line::from(vec![Span::styled(" ✻ claude-deck ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)), Span::styled(if in_history { "· recent workspaces " } else { "· new session " }, Style::default().fg(MUTED))]));
            let inner = block.inner(area);
            f.render_widget(block, area);
            let [search, list, help] = Layout::vertical([Constraint::Length(2), Constraint::Min(1), Constraint::Length(1)]).areas(inner);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" ❯ ", Style::default().fg(ACCENT)),
                    Span::raw(query.clone()),
                    Span::styled("▏", Style::default().fg(ACCENT)),
                    if query.is_empty() { Span::styled("type to filter, or a path like ~/code/thing", Style::default().fg(MUTED)) } else { Span::raw("") },
                ])),
                search,
            );
            let items: Vec<ListItem> = entries
                .iter()
                .map(|e| match e {
                    Entry::Here(p) => ListItem::new(Line::from(vec![
                        Span::styled(" ↳ ", Style::default().fg(GREEN)),
                        Span::styled(format!("{:<28}", crate::state::project_name(p)), Style::default().add_modifier(Modifier::BOLD)),
                        Span::styled(format!("{}  ", short(p)), Style::default().fg(MUTED)),
                        Span::styled("same folder", Style::default().fg(GREEN)),
                    ])),
                    Entry::Restore { index: 0, closed_at, names } if !in_history => ListItem::new(Line::from(vec![
                        Span::styled(" ↻ ", Style::default().fg(YELLOW)),
                        Span::styled(format!("Restore last workspace ({})", names.len()), Style::default().add_modifier(Modifier::BOLD)),
                        Span::styled(format!("  {} · {}", ago(*closed_at), names.join(", ")), Style::default().fg(MUTED)),
                    ])),
                    Entry::History(n) => ListItem::new(Line::from(vec![
                        Span::styled(" ☰ ", Style::default().fg(YELLOW)),
                        Span::styled("Recent workspaces", Style::default().add_modifier(Modifier::BOLD)),
                        Span::styled(format!("  the last {n} closed, to restore any of them  →"), Style::default().fg(MUTED)),
                    ])),
                    Entry::Restore { closed_at, names, .. } => ListItem::new(Line::from(vec![
                        Span::styled(" ↻ ", Style::default().fg(YELLOW)),
                        Span::styled(format!("{:<14}", ago(*closed_at)), Style::default().fg(YELLOW)),
                        Span::styled(format!("({}) {}", names.len(), names.join(", ")), Style::default().fg(MUTED)),
                    ])),
                    Entry::Project { path, name, recent } => ListItem::new(Line::from(vec![
                        Span::styled(if *recent { " ● " } else { "   " }, Style::default().fg(ACCENT)),
                        Span::styled(format!("{name:<28}"), Style::default().add_modifier(Modifier::BOLD)),
                        Span::styled(short(path), Style::default().fg(MUTED)),
                    ])),
                    Entry::Typed(p) => ListItem::new(Line::from(vec![
                        Span::styled(" ＋ ", Style::default().fg(GREEN)),
                        Span::raw(format!("Open {}", short(p))),
                    ])),
                })
                .collect();
            f.render_stateful_widget(
                List::new(items)
                    .highlight_style(
                        Style::default()
                            .bg(SELECTED_BG)
                            .add_modifier(Modifier::BOLD),
                    )
                    .highlight_symbol(Span::styled(SELECTED_BAR, Style::default().fg(ACCENT))),
                list,
                &mut state,
            );
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" enter", Style::default().fg(ACCENT)),
                    Span::styled(if in_history { " restore  " } else { " start  " }, Style::default().fg(MUTED)),
                    Span::styled("↑↓", Style::default().fg(ACCENT)),
                    Span::styled(" move  ", Style::default().fg(MUTED)),
                    Span::styled("esc", Style::default().fg(ACCENT)),
                    Span::styled(if in_history { " back" } else { " cancel" }, Style::default().fg(MUTED)),
                ])),
                help,
            );
        })?;

        let Event::Key(k) = event::read()? else { continue };
        if k.kind != KeyEventKind::Press {
            continue;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            // Out of the history list, back to the main one.
            KeyCode::Esc | KeyCode::Left if in_history => {
                in_history = false;
                query.clear();
                state.select(Some(1));
            }
            KeyCode::Esc => break Picked::Cancel,
            KeyCode::Right if matches!(state.selected().and_then(|i| entries.get(i)), Some(Entry::History(_))) => {
                in_history = true;
                query.clear();
                state.select(Some(0));
            }
            KeyCode::Char('c') if ctrl => break Picked::Cancel,
            KeyCode::Enter => match state.selected().and_then(|i| entries.get(i)) {
                Some(Entry::Restore { index, .. }) => break Picked::Restore(*index),
                Some(Entry::History(_)) => {
                    in_history = true;
                    query.clear();
                    state.select(Some(0));
                }
                Some(Entry::Project { path, .. }) => break Picked::Project(path.clone()),
                Some(Entry::Typed(p)) | Some(Entry::Here(p)) => break Picked::Project(p.clone()),
                None => {}
            },
            KeyCode::Up => state.select_previous(),
            KeyCode::Char('p') if ctrl => state.select_previous(),
            KeyCode::Down => state.select_next(),
            KeyCode::Char('n') if ctrl => state.select_next(),
            KeyCode::Tab => state.select_next(),
            KeyCode::BackTab => state.select_previous(),
            KeyCode::Backspace => {
                query.pop();
                state.select(Some(0));
            }
            KeyCode::Char('u') if ctrl => {
                query.clear();
                state.select(Some(0));
            }
            KeyCode::Char(c) if !ctrl => {
                query.push(c);
                state.select(Some(0));
            }
            _ => {}
        }
    };
    ratatui::restore();
    Ok(result)
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

pub fn status_color(status: &str, seen: bool) -> Color {
    match (status, seen) {
        ("working", _) => GREEN,
        ("needs_you", _) => YELLOW,
        ("your_turn", false) => RED,
        ("your_turn", true) => Color::Rgb(0xa8, 0x50, 0x5a),
        ("background", _) => PURPLE,
        _ => GREY,
    }
}

pub fn elapsed(now: u64, since: u64) -> String {
    let s = now.saturating_sub(since) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ => format!("{}h{:02}", s / 3600, (s % 3600) / 60),
    }
}

/// ctrl+shift+o: every session with its state; enter jumps to it.
pub fn overview() -> Result<()> {
    let mut terminal = ratatui::init();
    let mut state = ListState::default().with_selected(Some(0));
    let result = (|| -> Result<Option<String>> {
        loop {
            let v = proto::call(&Request::State, Duration::from_secs(1))?;
            let now = v["now"].as_u64().unwrap_or(0);
            let sessions: Vec<Value> = v["sessions"].as_array().cloned().unwrap_or_default();
            terminal.draw(|f| {
                let area = centered(f.area(), 100, (sessions.len() as u16 * 2 + 4).max(8));
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(ACCENT))
                    .title(Line::from(vec![
                        Span::styled(" ✻ sessions ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
                        Span::styled(format!("· {} ", v["summary"].as_str().unwrap_or("")), Style::default().fg(MUTED)),
                    ]));
                let inner = block.inner(area);
                f.render_widget(block, area);
                let items: Vec<ListItem> = sessions
                    .iter()
                    .map(|s| {
                        let st = s["status"].as_str().unwrap_or("");
                        let seen = s["seen"].as_bool().unwrap_or(true);
                        let color = status_color(st, seen);
                        let label = st.replace('_', " ");
                        let branch = s["branch"].as_str().map(|b| format!(" ⎇ {b}")).unwrap_or_default();
                        ListItem::new(vec![
                            Line::from(vec![
                                Span::styled(if !seen { " ◉ " } else { " ● " }, Style::default().fg(color)),
                                Span::styled(format!("{} ", s["index"]), Style::default().fg(MUTED)),
                                Span::styled(format!("{:<22}", s["project"].as_str().unwrap_or("")), Style::default().add_modifier(Modifier::BOLD)),
                                Span::styled(format!("{label:<10}"), Style::default().fg(color)),
                                Span::styled(format!("{:>6}", elapsed(now, s["since"].as_u64().unwrap_or(now))), Style::default().fg(MUTED)),
                                Span::styled(branch, Style::default().fg(MUTED)),
                            ]),
                            Line::from(Span::styled(
                                format!("       {}", s["error"].as_str().or(s["last_action"].as_str()).unwrap_or("")),
                                Style::default().fg(MUTED),
                            )),
                        ])
                    })
                    .collect();
                f.render_stateful_widget(
                    List::new(items)
                        .highlight_style(Style::default().bg(SELECTED_BG))
                        .highlight_symbol(Span::styled(SELECTED_BAR, Style::default().fg(ACCENT))),
                    inner,
                    &mut state,
                );
            })?;
            if !event::poll(Duration::from_millis(1000))? {
                continue;
            }
            let Event::Key(k) = event::read()? else { continue };
            if k.kind != KeyEventKind::Press {
                continue;
            }
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(None),
                KeyCode::Up | KeyCode::Char('k') => state.select_previous(),
                KeyCode::Down | KeyCode::Char('j') => state.select_next(),
                KeyCode::Char(c @ '1'..='9') => {
                    let i = c as usize - '1' as usize;
                    if let Some(s) = sessions.get(i) {
                        return Ok(s["sid"].as_str().map(String::from));
                    }
                }
                KeyCode::Enter => {
                    let i = state.selected().unwrap_or(0);
                    return Ok(sessions.get(i).and_then(|s| s["sid"].as_str().map(String::from)));
                }
                _ => {}
            }
        }
    })();
    ratatui::restore();
    if let Some(sid) = result? {
        // The overlay closes when we exit; then focus the chosen pane.
        let _ = std::process::Command::new(paths::self_exe()).args(["activate", &sid]).spawn();
    }
    Ok(())
}

/// What the "close the deck?" dialog answers with: a user var on its kitty window,
/// which watcher.py reads (`close` or `keep`).
const CLOSE_ANSWER_VAR: &str = "deck_close";
/// The most sessions the dialog lists by name.
const CLOSE_LIST_MAX: usize = 8;

/// The deck's own "close the deck?" dialog. kitty (watcher.py) opens it in a tab of
/// its own, filling the window, when the deck window is closed (titlebar X, Alt+F4)
/// or kitty quits; it lists the sessions that would end. Enter or a click on
/// "Close deck" closes, Esc keeps. The answer goes back to kitty as a user var.
pub fn confirm_close(quit: bool) -> Result<()> {
    use ratatui::crossterm::event::{
        DisableMouseCapture, EnableMouseCapture, MouseButton, MouseEventKind,
    };
    use ratatui::crossterm::execute;
    use ratatui::layout::Position;

    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    let result = (|| -> Result<bool> {
        // Which button is selected: true for "Close deck".
        let mut close = true;
        let mut buttons = (Rect::default(), Rect::default());
        let mut state = Value::Null;
        let mut fetched: Option<std::time::Instant> = None;
        loop {
            if fetched.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                state =
                    proto::call(&Request::State, Duration::from_millis(500)).unwrap_or(Value::Null);
                fetched = Some(std::time::Instant::now());
            }
            terminal.draw(|f| buttons = draw_close(f, &state, quit, close))?;
            if !event::poll(Duration::from_millis(250))? {
                continue;
            }
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                    match k.code {
                        KeyCode::Char('c') if ctrl => return Ok(false),
                        KeyCode::Enter | KeyCode::Char(' ') => return Ok(close),
                        KeyCode::Esc | KeyCode::Char('n' | 'k' | 'q') => return Ok(false),
                        KeyCode::Char('y' | 'c') => return Ok(true),
                        KeyCode::Left
                        | KeyCode::Right
                        | KeyCode::Tab
                        | KeyCode::BackTab
                        | KeyCode::Char('h' | 'l') => close = !close,
                        _ => {}
                    }
                }
                Event::Mouse(m) => {
                    let at = Position::new(m.column, m.row);
                    let hit = if buttons.0.contains(at) {
                        Some(true)
                    } else if buttons.1.contains(at) {
                        Some(false)
                    } else {
                        None
                    };
                    match (m.kind, hit) {
                        (MouseEventKind::Down(MouseButton::Left), Some(h)) => return Ok(h),
                        (MouseEventKind::Moved, Some(h)) => close = h,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    })();
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    // Whatever went wrong, the answer is "keep": the deck stays open.
    let answer = if matches!(result, Ok(true)) {
        "close"
    } else {
        "keep"
    };
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = write!(out, "{}", set_user_var(CLOSE_ANSWER_VAR, answer));
    let _ = out.flush();
    // kitty closes this tab (or the whole deck) as soon as it reads the answer; until
    // then, stay, so the answer isn't lost with the window.
    std::thread::sleep(Duration::from_secs(3));
    result.map(|_| ())
}

/// The escape sequence that sets a user var on the kitty window it is written to.
fn set_user_var(key: &str, value: &str) -> String {
    format!(
        "\x1b]1337;SetUserVar={key}={}\x07",
        base64(value.as_bytes())
    )
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ABC[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// The dialog's text above its buttons: what closes, and what that ends.
fn close_body(state: &Value, quit: bool) -> Vec<Line<'static>> {
    let bright = Style::default()
        .fg(Color::Rgb(0xf4, 0xee, 0xef))
        .add_modifier(Modifier::BOLD);
    let muted = Style::default().fg(MUTED);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                "✻  ",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if quit {
                    "Quit Claude Deck?"
                } else {
                    "Close Claude Deck?"
                },
                bright,
            ),
        ]),
        Line::default(),
    ];
    let Some(sessions) = state["sessions"].as_array() else {
        lines.push(Line::styled(
            "Every pane in the deck closes with it.",
            muted,
        ));
        return lines;
    };
    if sessions.is_empty() {
        lines.push(Line::styled("No sessions are open.", muted));
        return lines;
    }
    let n = sessions.len();
    let busy = sessions
        .iter()
        .filter(|s| matches!(s["status"].as_str(), Some("working" | "background")))
        .count();
    let mut head = vec![Span::styled(
        format!(
            "{n} {} will end.",
            if n == 1 { "session" } else { "sessions" }
        ),
        bright,
    )];
    if busy > 0 {
        let verb = if busy == 1 { "is" } else { "are" };
        head.push(Span::styled(
            format!("  {busy} {verb} still working."),
            Style::default().fg(YELLOW),
        ));
    }
    lines.push(Line::from(head));
    lines.push(Line::default());
    let now = state["now"].as_u64().unwrap_or(0);
    for s in sessions.iter().take(CLOSE_LIST_MAX) {
        let st = s["status"].as_str().unwrap_or("");
        let seen = s["seen"].as_bool().unwrap_or(true);
        let color = status_color(st, seen);
        let glyph = match (st, seen) {
            ("needs_you", _) => "◆",
            ("your_turn", true) => "○",
            ("background", _) => "◐",
            ("working" | "your_turn", _) => "●",
            _ => "◌",
        };
        let mut project: String = s["project"].as_str().unwrap_or("").to_string();
        if project.chars().count() > 22 {
            project = project.chars().take(21).collect::<String>() + "…";
        }
        lines.push(Line::from(vec![
            Span::styled(format!(" {glyph} "), Style::default().fg(color)),
            Span::styled(
                format!(
                    "{:<3}",
                    s["index"]
                        .as_u64()
                        .map(|i| i.to_string())
                        .unwrap_or_default()
                ),
                muted,
            ),
            Span::styled(
                format!("{project:<23}"),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{:<11}", st.replace('_', " ")),
                Style::default().fg(color),
            ),
            Span::styled(
                format!(
                    "{:>5}",
                    s["since"]
                        .as_u64()
                        .map(|t| elapsed(now, t))
                        .unwrap_or_default()
                ),
                muted,
            ),
        ]));
    }
    if n > CLOSE_LIST_MAX {
        lines.push(Line::styled(
            format!("    + {} more", n - CLOSE_LIST_MAX),
            muted,
        ));
    }
    lines.push(Line::default());
    lines.push(Line::styled(
        "Your workspace is saved. In the next deck,",
        muted,
    ));
    lines.push(Line::from(vec![
        Span::styled(
            "Ctrl+Shift+R",
            Style::default().fg(Color::Rgb(0xd8, 0xcf, 0xd0)),
        ),
        Span::styled(" brings these sessions back.", muted),
    ]));
    lines
}

/// Draw the dialog; returns where its two buttons are ("Close deck", "Keep working").
fn draw_close(f: &mut ratatui::Frame, state: &Value, quit: bool, close: bool) -> (Rect, Rect) {
    use ratatui::layout::Margin;

    let body = close_body(state, quit);
    let area = centered(f.area(), 62, body.len() as u16 + 7);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT));
    let inner = block.inner(area).inner(Margin {
        horizontal: 2,
        vertical: 0,
    });
    f.render_widget(block, area);
    let [_, body_area, _, buttons_area, _, keys_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    f.render_widget(Paragraph::new(body), body_area);

    let (close_label, keep_label) = ("   Close deck   ", "  Keep working  ");
    let gap = 3;
    let total = (close_label.len() + gap + keep_label.len()) as u16;
    let x = buttons_area.x + buttons_area.width.saturating_sub(total) / 2;
    let close_rect = Rect {
        x,
        y: buttons_area.y,
        width: (close_label.len() as u16).min(buttons_area.width),
        height: 1,
    };
    let keep_x = x + (close_label.len() + gap) as u16;
    let keep_rect = Rect {
        x: keep_x,
        y: buttons_area.y,
        width: (keep_label.len() as u16).min(buttons_area.right().saturating_sub(keep_x)),
        height: 1,
    };
    let idle = Style::default().bg(Color::Rgb(0x2a, 0x1f, 0x21));
    let close_style = if close {
        Style::default()
            .bg(ACCENT)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        idle.fg(ACCENT)
    };
    let keep_style = if close {
        idle.fg(MUTED)
    } else {
        Style::default()
            .bg(Color::Rgb(0xe6, 0xdc, 0xdd))
            .fg(Color::Rgb(0x1a, 0x12, 0x14))
            .add_modifier(Modifier::BOLD)
    };
    f.render_widget(
        Paragraph::new(Span::styled(close_label, close_style)),
        close_rect,
    );
    f.render_widget(
        Paragraph::new(Span::styled(keep_label, keep_style)),
        keep_rect,
    );

    let key = Style::default().fg(Color::Rgb(0xd8, 0xcf, 0xd0));
    let muted = Style::default().fg(MUTED);
    let keys = Line::from(vec![
        Span::styled("enter", key),
        Span::styled(" choose   ", muted),
        Span::styled("esc", key),
        Span::styled(" keep working   ", muted),
        Span::styled("← →", key),
        Span::styled(" switch", muted),
    ])
    .centered();
    f.render_widget(Paragraph::new(keys), keys_area);
    (close_rect, keep_rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fuzzy_prefers_folder_names() {
        assert!(fuzzy("js", "~/Documents/Github/JobScraper").is_some());
        assert!(fuzzy("xyz", "~/Documents/Github/JobScraper").is_none());
        let a = fuzzy("deck", "~/Documents/Github/claude-deck").unwrap();
        let b = fuzzy("deck", "~/d/e/c/k/other").unwrap();
        assert!(a > b);
    }

    #[test]
    fn encodes_claude_project_dirs() {
        assert!(claude_project_dir(Path::new("/home/u"), "/home/u/My.Proj").ends_with(".claude/projects/-home-u-My-Proj"));
    }

    #[test]
    fn fuzzy_ranks_prefix_then_substring_then_scattered() {
        let prefix = fuzzy("job", "~/code/JobScraper").unwrap();
        let inner = fuzzy("scr", "~/code/JobScraper").unwrap();
        let path_only = fuzzy("code", "~/code/JobScraper").unwrap();
        let scattered = fuzzy("jsr", "~/code/JobScraper").unwrap();
        assert!(prefix > inner && inner > path_only && path_only > scattered, "{prefix} {inner} {path_only} {scattered}");
        assert_eq!(fuzzy("", "anything"), Some(0));
        assert_eq!(fuzzy("JOB", "~/code/jobscraper"), fuzzy("job", "~/code/jobscraper"), "case-insensitive");
        assert!(fuzzy("é", "~/café").is_some());
        assert!(fuzzy("ab", "ba").is_none(), "order matters");
    }

    #[test]
    fn elapsed_reads_like_a_clock() {
        assert_eq!(elapsed(10_000, 10_000), "0s");
        assert_eq!(elapsed(69_000, 10_000), "59s");
        assert_eq!(elapsed(70_000, 10_000), "1m");
        assert_eq!(elapsed(3_600_000, 0), "1h00");
        assert_eq!(elapsed(3_600_000 + 5 * 60_000, 0), "1h05");
        assert_eq!(elapsed(0, 10_000), "0s", "a clock going backwards is not negative");
    }

    #[test]
    fn centered_fits_any_terminal() {
        let r = centered(Rect { x: 0, y: 0, width: 200, height: 50 }, 90, 30);
        assert_eq!((r.x, r.y, r.width, r.height), (55, 10, 90, 30));
        let tiny = centered(Rect { x: 2, y: 1, width: 40, height: 10 }, 90, 30);
        assert_eq!((tiny.x, tiny.y, tiny.width, tiny.height), (2, 1, 40, 10));
    }

    #[test]
    fn the_close_dialog_answers_kitty_with_a_user_var() {
        assert_eq!(base64(b"close"), "Y2xvc2U=");
        assert_eq!(base64(b"keep"), "a2VlcA==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(
            set_user_var("deck_close", "close"),
            "\x1b]1337;SetUserVar=deck_close=Y2xvc2U=\x07"
        );
    }

    fn text(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    #[test]
    fn the_close_dialog_says_what_ends() {
        let s = |i: u64, status: &str| json!({"index": i, "project": format!("p{i}"), "status": status, "seen": true, "since": 0});
        let state = json!({"now": 120_000, "sessions": [s(1, "working"), s(2, "your_turn"), s(3, "background")]});
        let t = text(&close_body(&state, false));
        assert!(t.contains("Close Claude Deck?"));
        assert!(
            t.contains("3 sessions will end.") && t.contains("2 are still working."),
            "{t}"
        );
        assert!(
            t.contains("p1") && t.contains("p3") && t.contains("your turn") && t.contains("2m")
        );
        assert!(t.contains("Ctrl+Shift+R"));

        let one = text(&close_body(
            &json!({"now": 0, "sessions": [s(1, "your_turn")]}),
            true,
        ));
        assert!(
            one.contains("Quit Claude Deck?")
                && one.contains("1 session will end.")
                && !one.contains("still working"),
            "{one}"
        );
        assert!(
            text(&close_body(&json!({"sessions": []}), false)).contains("No sessions are open.")
        );
        // No daemon to ask: still a clear question.
        assert!(text(&close_body(&Value::Null, false)).contains("Every pane in the deck closes"));

        let many: Vec<Value> = (1..=11).map(|i| s(i, "your_turn")).collect();
        let t = text(&close_body(&json!({"now": 0, "sessions": many}), false));
        assert!(
            t.contains("p8") && !t.contains("p9 ") && t.contains("+ 3 more"),
            "{t}"
        );
        let long = json!({"sessions": [{"index": 1, "project": "a-very-long-project-name-indeed", "status": "working"}]});
        assert!(text(&close_body(&long, false)).contains("a-very-long-project-n…"));
    }

    #[test]
    fn status_colors_follow_the_island() {
        assert_eq!(status_color("working", false), GREEN);
        assert_eq!(status_color("needs_you", true), YELLOW);
        assert_eq!(status_color("your_turn", false), RED);
        assert_ne!(status_color("your_turn", true), RED, "seen is dimmer");
        assert_eq!(status_color("background", false), PURPLE);
        assert_eq!(status_color("exited", true), GREY);
        assert_eq!(status_color("???", true), GREY);
    }

    #[test]
    fn ago_reads_like_a_person() {
        assert_eq!(ago_at(1000, 990), "just now");
        assert_eq!(ago_at(10_000, 10_000 - 300), "5 min ago");
        assert_eq!(ago_at(100_000, 100_000 - 7300), "2 h ago");
        assert_eq!(ago_at(1_000_000, 1_000_000 - 90_000), "yesterday");
        assert_eq!(ago_at(1_000_000, 1_000_000 - 3 * 86_400), "3 days ago");
    }

    #[test]
    fn lists_recent_projects_then_roots_then_home() {
        let home = std::env::temp_dir().join(format!("claude-deck-picker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let h = |p: &str| home.join(p).display().to_string();
        for d in ["code/old", "code/fresh", "roots/r1", "roots/r2", "roots/.hidden", ".claude/projects"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::fs::write(home.join("roots/not-a-dir.txt"), "").unwrap();
        // Claude knows three folders: one with transcripts, one without, one deleted.
        let claude_json = json!({"projects": {h("code/old"): {}, h("code/fresh"): {}, h("gone"): {}, "/": {}}});
        std::fs::write(home.join(".claude.json"), claude_json.to_string()).unwrap();
        std::fs::create_dir_all(claude_project_dir(&home, &h("code/fresh"))).unwrap();
        let cfg = Config { project_roots: vec!["~/roots".into(), "~/missing".into(), "~/code".into()], ..Config::default() };

        let got = projects_in(&home, &cfg);
        let names: Vec<(String, bool)> = got.iter().map(|(p, r)| (p.strip_prefix(&h("")).unwrap_or(p).to_string(), *r)).collect();
        assert_eq!(names[0], ("code/fresh".to_string(), true), "used with Claude first");
        assert_eq!(names[1], ("code/old".to_string(), false));
        let rest: Vec<&str> = names[2..].iter().map(|(p, _)| p.as_str()).collect();
        assert!(rest.contains(&"roots/r1") && rest.contains(&"roots/r2"));
        assert!(!rest.iter().any(|p| p.contains("hidden") || p.contains("not-a-dir") || p.contains("gone")));
        assert_eq!(names.iter().filter(|(p, _)| p == "code/old").count(), 1, "no duplicates from the roots");
        assert_eq!(got.last().unwrap().0, home.display().to_string(), "home comes last");
        std::fs::remove_dir_all(&home).unwrap();
    }
}

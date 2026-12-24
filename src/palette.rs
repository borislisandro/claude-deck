//! The command palette (F1, ctrl+shift+o): every session, every workspace and every deck
//! action in one list, narrowed as you type. It runs in an overlay over the pane you were
//! in, which is "this session" for the actions that need one.

use anyhow::{Context, Result};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, ListState, Paragraph};
use serde_json::Value;
use std::time::Duration;

use crate::picker::{ACCENT, MUTED, SELECTED_BAR, SELECTED_BG, centered, fuzzy, status_color};
use crate::proto::{self, Request};
use crate::rail::{Row, glyph, rows};

/// One line of the palette: what it says, a muted hint, and the `claude-deck` command
/// it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label: String,
    pub hint: String,
    /// A session line: its state, for the colored glyph.
    pub status: Option<(String, bool)>,
    pub argv: Vec<String>,
}

fn item(label: impl Into<String>, hint: impl Into<String>, argv: &[&str]) -> Item {
    Item { label: label.into(), hint: hint.into(), status: None, argv: argv.iter().map(|s| s.to_string()).collect() }
}

/// Everything the palette offers, for the deck in `state`: sessions first (in the rail's
/// order), then workspaces, then actions.
pub fn items(state: &Value) -> Vec<Item> {
    let mut out = vec![];
    let near = state["near_window"].as_u64();
    let sessions: Vec<&Value> = state["sessions"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let this = near.and_then(|w| sessions.iter().find(|s| s["kitty_window"].as_u64() == Some(w)).copied());
    let mut workspaces = vec![];
    for row in rows(state, None) {
        // Each session, in the rail's order.
        let sid = match &row {
            Row::Session { sid, .. } => Some(sid.clone()),
            _ => None,
        };
        if let Row::Workspace { number, name, count, .. } = row {
            workspaces.push((number, name, count));
        }
        let Some(s) = sid.and_then(|sid| sessions.iter().find(|s| s["sid"].as_str() == Some(&sid)).copied()) else { continue };
        let status = s["status"].as_str().unwrap_or("").to_string();
        let seen = s["seen"].as_bool().unwrap_or(true);
        let mut label = format!("{} {}", s["index"].as_u64().unwrap_or(0), s["project"].as_str().unwrap_or(""));
        if let Some(t) = s["title"].as_str().filter(|t| !t.is_empty()) {
            label = format!("{label} · {t}");
        }
        let what = s["last_action"].as_str().or(s["branch"].as_str()).unwrap_or("");
        out.push(Item {
            label,
            hint: format!("{} · {what}", status.replace('_', " ")),
            status: Some((status, seen)),
            argv: vec!["activate".into(), "--no-raise".into(), s["sid"].as_str().unwrap_or("").to_string()],
        });
    }
    for (n, name, count) in &workspaces {
        let sessions = if *count == 1 { "1 session".to_string() } else { format!("{count} sessions") };
        out.push(item(format!("Workspace {n}: {name}"), sessions, &["goto-workspace", &n.to_string()]));
    }
    out.push(item("New session…", "pick a project, in a new workspace", &["new", "--near-last", "--pick"]));
    out.push(item("New session in the same folder", "in a new workspace · shift+f4", &["new", "--near-last"]));
    out.push(item("Bring a cloud session here…", "one started on your phone or claude.ai/code", &["new", "--near-last", "--pick", "--cloud"]));
    out.push(item("Talk to Claude", "a new session on what you say · Meta+Space", &["voice"]));
    out.push(item("New session beside this one", "same folder · F5", &["new", "--near-last", "--placement", "vsplit"]));
    out.push(item("New session below this one", "same folder · F6", &["new", "--near-last", "--placement", "hsplit"]));
    out.push(item("Jump to the session waiting longest", "ctrl+shift+space", &["next-waiting"]));
    for (name, what) in [
        ("columns", "side by side"),
        ("rows", "stacked"),
        ("grid", "an even grid"),
        ("main", "this one large, the rest beside it"),
    ] {
        out.push(item(format!("Layout: {name}"), what, &["layout", name]));
    }
    out.push(item("Layout: equalize", "every pane the same size, splits kept", &["layout", "equalize"]));
    out.push(item("Tile every session here", "ctrl+shift+g", &["tile"]));
    out.push(item("Spread sessions into workspaces of their own", "ctrl+shift+u", &["untile"]));
    if let Some(s) = this {
        let sid = s["sid"].as_str().unwrap_or("");
        let project = s["project"].as_str().unwrap_or("this session");
        // While Claude asks something, what is typed would answer it.
        if matches!(s["status"].as_str(), Some("working" | "background" | "your_turn")) {
            out.push(item(format!("Continue {project} on your phone"), "Remote Control: sends /remote-control", &["send", sid, "/remote-control"]));
        }
        for (n, name, _) in &workspaces {
            out.push(item(format!("Move {project} to workspace {n}"), name.clone(), &["move-to", &n.to_string(), "--sid", sid]));
        }
        out.push(item(format!("Move {project} to a workspace of its own"), "shift+f7", &["move-to", "0", "--sid", sid]));
        out.push(item(format!("Close {project}"), "asks first if Claude is busy · f7", &["close", sid]));
    }
    out.push(item("Move this workspace to a window of its own", "for another monitor", &["pop-out"]));
    out.push(item("Narrow or widen the rail", "ctrl+shift+b", &["rail-compact"]));
    out.push(item("Rail wider", "or drag its edge · > in the rail", &["rail-width", "+4"]));
    out.push(item("Rail narrower", "or drag its edge · < in the rail", &["rail-width", "-4"]));
    out.push(item("Rail width: back to the config's", "rail.width", &["rail-width", "reset"]));
    out.push(item("Restore the last workspace", "ctrl+shift+r", &["restore"]));
    out
}

/// The items matching `query`, best first; with no query, all of them in order.
pub fn filter<'a>(all: &'a [Item], query: &str) -> Vec<&'a Item> {
    let mut scored: Vec<(i64, usize, &Item)> = all
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let label = fuzzy(query, &it.label);
            let hint = fuzzy(query, &format!("{} {}", it.label, it.hint)).map(|s| s / 2);
            label.max(hint).map(|s| (s, i, it))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, it)| it).collect()
}

fn draw(f: &mut ratatui::Frame, all: &[Item], query: &str, state: &mut ListState) -> Rect {
    let shown = filter(all, query);
    let area = centered(f.area(), 90, (shown.len() as u16 + 5).clamp(8, 30));
    f.render_widget(ratatui::widgets::Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(" ✻ deck ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [input, list] = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(" › ", Style::default().fg(ACCENT)),
                Span::raw(query.to_string()),
                Span::styled("▏", Style::default().fg(ACCENT)),
            ]),
            Line::from(Span::styled(" ─", Style::default().fg(MUTED))),
        ]),
        input,
    );
    let items: Vec<ListItem> = shown
        .iter()
        .map(|it| {
            let mut spans = vec![];
            match &it.status {
                Some((st, seen)) => spans.push(Span::styled(format!(" {} ", glyph(st, *seen)), Style::default().fg(status_color(st, *seen)))),
                None => spans.push(Span::raw("   ")),
            }
            spans.push(Span::styled(it.label.clone(), Style::default().add_modifier(Modifier::BOLD)));
            // A narrow pane (the overlay can't be wider than the pane it covers): labels only.
            if area.width >= 60 {
                spans.push(Span::styled(format!("  {}", it.hint), Style::default().fg(MUTED)));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    if state.selected().is_none_or(|i| i >= items.len()) {
        state.select((!items.is_empty()).then_some(0));
    }
    f.render_stateful_widget(
        List::new(items)
            .highlight_style(Style::default().bg(SELECTED_BG))
            .highlight_symbol(Span::styled(SELECTED_BAR, Style::default().fg(ACCENT))),
        list,
        state,
    );
    list
}

pub fn run() -> Result<()> {
    use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
    use ratatui::crossterm::execute;

    let v = proto::call(&Request::State, Duration::from_secs(2))?;
    let all = items(&v);
    let mut terminal = ratatui::try_init().context("the palette needs a terminal")?;
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    let mut query = String::new();
    let mut state = ListState::default();
    let mut list_area = Rect::default();
    let chosen = (|| -> Result<Option<Vec<String>>> {
        loop {
            terminal.draw(|f| list_area = draw(f, &all, &query, &mut state))?;
            let shown = filter(&all, &query);
            let pick = |i: Option<usize>| i.and_then(|i| shown.get(i)).map(|it| it.argv.clone());
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                    match k.code {
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if ctrl => return Ok(None),
                        KeyCode::Enter => return Ok(pick(state.selected())),
                        KeyCode::Down | KeyCode::Tab => state.select_next(),
                        KeyCode::Char('n') if ctrl => state.select_next(),
                        KeyCode::Up | KeyCode::BackTab => state.select_previous(),
                        KeyCode::Char('p') if ctrl => state.select_previous(),
                        KeyCode::Backspace => {
                            query.pop();
                            state.select(Some(0));
                        }
                        KeyCode::Char(c) if !ctrl => {
                            query.push(c);
                            state.select(Some(0));
                        }
                        _ => {}
                    }
                }
                Event::Mouse(m) => match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        let a = list_area;
                        if m.column >= a.x && m.column < a.x + a.width && m.row >= a.y && m.row < a.y + a.height {
                            let i = state.offset() + (m.row - a.y) as usize;
                            if i < shown.len() {
                                return Ok(pick(Some(i)));
                            }
                        } else {
                            return Ok(None);
                        }
                    }
                    MouseEventKind::ScrollDown => state.select_next(),
                    MouseEventKind::ScrollUp => state.select_previous(),
                    _ => {}
                },
                _ => {}
            }
        }
    })();
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    if let Some(argv) = chosen? {
        // The overlay closes when we exit; the action runs after, on the pane beneath, and
        // says so itself if it can't.
        let argv: Vec<String> = ["act".to_string(), "--".to_string()].into_iter().chain(argv).collect();
        detached(&argv).context("could not run it")?;
    }
    Ok(())
}

/// `claude-deck act -- <argv>`: run it, and if it fails say why in a notification: the
/// palette that asked for it is gone.
pub fn act(argv: &[String]) -> Result<()> {
    let out = std::process::Command::new(crate::paths::self_exe()).args(argv).stdin(std::process::Stdio::null()).output()?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        let why = why.trim().trim_start_matches("claude-deck: ");
        let _ = crate::notify::note("That didn't work".into(), if why.is_empty() { argv.join(" ") } else { why.to_string() }).join();
        anyhow::bail!("{why}");
    }
    Ok(())
}

/// Run `claude-deck <argv>` in a session of its own: the overlay's terminal closes the
/// moment the palette exits, and would hang up on a child still in it.
pub fn detached(argv: &[String]) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut c = std::process::Command::new(crate::paths::self_exe());
    c.args(argv).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches nothing of the parent's.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state() -> Value {
        json!({
            "near_window": 3,
            "tabs": [{ "id": 1, "windows": [3, 4], "rails": [9] }, { "id": 2, "windows": [5], "rails": [] }],
            "sessions": [
                { "sid": "a", "index": 1, "kitty_window": 3, "project": "api", "status": "working", "seen": true, "since": 0, "last_action": "Running tests" },
                { "sid": "b", "index": 2, "kitty_window": 4, "project": "docs", "status": "needs_you", "seen": false, "since": 0 },
                { "sid": "c", "index": 3, "kitty_window": 5, "project": "infra", "status": "your_turn", "seen": true, "since": 0, "branch": "main" },
            ],
        })
    }

    #[test]
    fn sessions_then_workspaces_then_actions() {
        let all = items(&state());
        assert_eq!(all[0].label, "1 api");
        assert_eq!(all[0].argv, vec!["activate", "--no-raise", "a"]);
        assert_eq!(all[0].hint, "working · Running tests");
        assert_eq!(all[1].status, Some(("needs_you".into(), false)));
        assert_eq!(all[3].label, "Workspace 1: Session group 1");
        assert_eq!(all[3].argv, vec!["goto-workspace", "1"]);
        assert_eq!(all[4].hint, "1 session");
        // "This session" is the pane beneath the overlay: api.
        let mv = all.iter().find(|i| i.label == "Move api to workspace 2").unwrap();
        assert_eq!(mv.argv, vec!["move-to", "2", "--sid", "a"]);
        assert!(all.iter().any(|i| i.label == "Close api" && i.argv == vec!["close", "a"]));
        let phone = |all: &[Item]| all.iter().find(|i| i.label.contains("on your phone")).map(|i| i.argv.clone());
        assert_eq!(phone(&all).unwrap(), vec!["send", "a", "/remote-control"]);
        // Asking you something: it would be typed as the answer.
        let mut asking = state();
        asking["near_window"] = json!(4);
        assert_eq!(phone(&items(&asking)), None);
    }

    #[test]
    fn without_a_session_beneath_there_are_no_session_actions() {
        let mut s = state();
        s["near_window"] = Value::Null;
        let all = items(&s);
        assert!(!all.iter().any(|i| i.label.starts_with("Move api") || i.label.starts_with("Close")));
        assert!(all.iter().any(|i| i.label == "Layout: grid"));
    }

    #[test]
    fn typing_narrows_and_ranks() {
        let all = items(&state());
        assert_eq!(filter(&all, "").len(), all.len());
        assert_eq!(filter(&all, "docs")[0].label, "2 docs");
        assert_eq!(filter(&all, "grid")[0].label, "Layout: grid");
        assert_eq!(filter(&all, "monitor")[0].argv, vec!["pop-out"], "hints are searched too");
        assert!(filter(&all, "zzzz").is_empty());
    }
}

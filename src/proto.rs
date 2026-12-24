//! The daemon's wire protocol: one JSON request line in, one JSON response line out,
//! over a 0600 unix socket in `$XDG_RUNTIME_DIR`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::paths;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// A new tab.
    #[default]
    Tab,
    /// Split the current pane side by side.
    Vsplit,
    /// Split the current pane top and bottom.
    Hsplit,
    /// A separate OS window.
    Window,
}

/// Where a moved pane lands next to another.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
            Side::Top => "top",
            Side::Bottom => "bottom",
        }
    }
}

/// A kitty tab as the watcher reports it: its panes in reading order, and the rail(s)
/// down its left edge, apart.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct TabInfo {
    pub id: u64,
    #[serde(default)]
    pub windows: Vec<u64>,
    #[serde(default)]
    pub rails: Vec<u64>,
    /// The name you gave it (kitty's tab title); empty: none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Zoomed (F8): one pane shown full size, its rail and the others hidden.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zoomed: bool,
    /// The panes showing the project picker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pickers: Vec<u64>,
}

/// The longest name a workspace takes, in characters.
pub const WORKSPACE_NAME_MAX: usize = 60;

/// A workspace's name as it is kept: one line, no control characters, not too long.
pub fn workspace_name(name: &str) -> String {
    let words: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let name: String = words.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(WORKSPACE_NAME_MAX).collect();
    name.trim_end().to_string()
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    // Reports from the pieces running inside kitty.
    /// `claude_pid`: the claude process the hook ran under (absent from older hooks).
    /// `moved`: the conversation runs in Claude's background service, whose `sid` may be
    /// another pane's.
    Hook {
        sid: String,
        kitty_window: Option<u64>,
        payload: Value,
        #[serde(default)]
        claude_pid: Option<u32>,
        #[serde(default)]
        moved: bool,
    },
    /// `interrupt_hook`: this Claude tells us about an Esc itself. `resume`: the conversation
    /// it goes back to. `fresh`: a new one, whatever the pane was on before. `args`: what this
    /// session's Claude is started with besides the config's (a voice session's model).
    Register {
        sid: String,
        kitty_window: Option<u64>,
        cwd: String,
        #[serde(default)]
        interrupt_hook: bool,
        #[serde(default)]
        resume: Option<String>,
        #[serde(default)]
        fresh: bool,
        #[serde(default)]
        args: Vec<String>,
    },
    /// kitty is about to close, because you said so in its dialog: the whole deck, or
    /// (`whole` false) one of its windows.
    Leaving { #[serde(default)] whole: bool },
    Exited { sid: String, code: Option<i32> },
    Focus { kitty_window: u64, focused: bool },
    Closed { kitty_window: u64 },
    /// Every kitty pane in on-screen order (from the watcher), and every tab with its
    /// panes and its rail (absent from an older watcher).
    Order {
        windows: Vec<u64>,
        #[serde(default)]
        tabs: Vec<TabInfo>,
        /// Each pane's title, as Claude sets it: the conversation's topic, without the
        /// spinner in front ("Fix the login redirect").
        #[serde(default)]
        /// Keyed by the pane's id, as a string (JSON keys are).
        titles: std::collections::BTreeMap<String, String>,
    },
    /// The `rate_limits` of a session's status line (from `claude-deck statusline`).
    /// Answers with what the daemon knows of all of them; `sid`: whose report it is.
    Usage { limits: Value, #[serde(default)] sid: Option<String> },

    // Queries.
    State,
    Watch { since: u64 },
    Tail { sid: String, lines: usize },
    /// The text of Claude's latest message in a session ("" before it has said anything).
    Reply { sid: String },
    /// Every tab's panes and where they sit in it (the popup's drop map).
    Panes,

    // Actions, from the keyboard, the panel or notifications.
    Open { cwd: Option<String> },
    Toggle,
    /// `near_last`: beside (and in the folder of) the session you were last in, for
    /// the rail's keys, where the focused pane is the rail.
    New {
        cwd: Option<String>,
        placement: Placement,
        pick: bool,
        #[serde(default)]
        near_last: bool,
        /// A cloud session brought here (`claude --teleport`) instead of a new one.
        #[serde(default)]
        cloud: bool,
    },
    /// Move keyboard focus to the rail of the tab you're in.
    RailFocus,
    /// Narrow the rails to their glyphs and numbers, or back.
    RailCompact,
    /// Set the rails' width: `width` columns, or `delta` more (or fewer); `reset` goes
    /// back to the config's. Kept across restarts.
    RailWidth {
        #[serde(default)]
        width: Option<u16>,
        #[serde(default)]
        delta: Option<i16>,
        #[serde(default)]
        reset: bool,
    },
    /// Lay out the sessions of the tab you're in: a preset (columns, rows, grid, main),
    /// `next` for the one after the last, or `equalize`.
    Layout { name: String },
    /// Move a session (by default the one you were last in) into workspace N (1-based,
    /// as the header and the rail number them); 0 or past the last: a tab of its own.
    MoveTo {
        #[serde(default)]
        sid: Option<String>,
        /// A pane by its kitty window instead (any pane; the rail means the session you
        /// were last in).
        #[serde(default)]
        window: Option<u64>,
        workspace: u32,
    },
    /// Move the workspace you're in out into a window of its own (another monitor).
    PopOut,
    /// Name a workspace (`tab`: its kitty tab); an empty name gives it back the one it gets
    /// by itself.
    RenameWorkspace { tab: u64, name: String },
    /// Say no more of the free limit reset on offer: it is used, or not wanted.
    HideFreeReset,
    /// Go to workspace N (1-based): the session there you were last in, else its first pane.
    GotoWorkspace { n: u32 },
    Activate { sid: String, raise: bool },
    Goto { index: u32 },
    /// `uuid` is the deck's KWin window id, known to the panel; it enables the
    /// task-manager style highlight.
    Peek { sid: String, uuid: Option<String> },
    Unpeek,
    Ack { sid: String },
    NextWaiting { raise: bool },
    Tile,
    Untile,
    /// Spread one kitty tab's panes into tabs of their own.
    UntileTab { tab: u64 },
    /// Move a session's pane to `side` of the pane `next_to` (any tab), or, with no
    /// `next_to`, into a tab of its own.
    Place { sid: String, next_to: Option<u64>, side: Option<Side> },
    /// Move the divider between kitty windows `a` and `b` (`a` before it): `bias` is
    /// the share of the split that holds `a`, from 0 to 1.
    Resize { a: u64, b: u64, bias: f64 },
    /// `force`: no "Claude is still working" question (the panel already asked).
    Close { sid: String, #[serde(default)] force: bool },
    CloseWindow { kitty_window: u64 },
    /// Close a whole kitty tab: every session in it.
    CloseTab { tab: u64 },
    Interrupt { sid: String },
    /// Type a prompt into a session's input box and submit it.
    Send { sid: String, text: String },
    /// `since`: only sessions that began waiting after this (unix ms).
    Digest { #[serde(default)] since: u64 },
    /// `index`: which closed workspace, 0 the most recent.
    Restore {
        #[serde(default)]
        index: usize,
    },
    /// A session in a new tab, in `cwd`, that starts on `prompt` (a voice prompt), with
    /// extra `claude` arguments. `raise`: bring the deck to the front (otherwise it
    /// opens in the background, minimized if the deck had to be started). `sid`: the
    /// session's id, chosen by the caller so it can point at the session later.
    Launch {
        cwd: String,
        prompt: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        raise: bool,
        #[serde(default)]
        sid: Option<String>,
    },
    /// Close the deck and its sessions. A daemon that keeps running stays, ready.
    Quit,
    /// Ask first, as the deck's own close button does, then close it.
    AskQuit,
    /// Close the deck, and stop the daemon too.
    Stop,

    // Speech to text for voice prompts, from the Whisper model the daemon keeps loaded.
    /// Load the model now (if it isn't), so it's ready when the prompt ends. An error
    /// when the daemon doesn't keep it loaded: the voice prompt loads its own.
    SttWarm { model: String, language: String, device: String },
    /// Transcribe a recording (a 16 kHz mono WAV file); answers `{"text": …}`.
    Transcribe { wav: String, hint: String, model: String, language: String, device: String },
}

pub fn connect(timeout: Duration) -> Result<UnixStream> {
    paths::check_owned()?;
    let sock = paths::daemon_socket();
    let stream = UnixStream::connect(&sock).with_context(|| format!("claude-deck is not running ({})", sock.display()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(stream)
}

/// Send one request and wait for its response line.
pub fn call(req: &Request, timeout: Duration) -> Result<Value> {
    let mut stream = connect(timeout)?;
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    let mut reader = BufReader::new(stream);
    let mut resp = String::new();
    reader.read_line(&mut resp).context("no response from the daemon")?;
    let v: Value = serde_json::from_str(resp.trim()).context("bad response from the daemon")?;
    if let Some(err) = v.get("error").and_then(Value::as_str) {
        anyhow::bail!("{err}");
    }
    Ok(v)
}

pub fn daemon_running() -> bool {
    UnixStream::connect(paths::daemon_socket()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(v: Value) -> Request {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn reads_what_the_kitty_watcher_sends() {
        // Exactly the messages watcher.py writes; it is Python, so nothing else checks them.
        assert!(matches!(parse(json!({"op": "focus", "kitty_window": 3, "focused": true})), Request::Focus { kitty_window: 3, focused: true }));
        assert!(matches!(parse(json!({"op": "closed", "kitty_window": 4})), Request::Closed { kitty_window: 4 }));
        match parse(json!({"op": "order", "windows": [3, 1, 2]})) {
            Request::Order { windows, tabs, titles } => {
                assert_eq!(windows, vec![3, 1, 2]);
                assert!(tabs.is_empty(), "an older watcher sends no tabs");
                assert!(titles.is_empty());
            }
            other => panic!("{other:?}"),
        }
        let msg = json!({"op": "order", "windows": [3, 1], "tabs": [{"id": 7, "windows": [3], "rails": [9]}, {"id": 8, "windows": [1], "rails": []}], "titles": {"3": "Fix the login"}});
        match parse(msg) {
            Request::Order { tabs, titles, .. } => {
                assert_eq!(titles.get("3").map(String::as_str), Some("Fix the login"));
                assert_eq!(tabs[0], TabInfo { id: 7, windows: vec![3], rails: vec![9], ..Default::default() });
                assert_eq!(tabs[1].rails, Vec::<u64>::new());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_workspaces_name_is_one_short_line() {
        assert_eq!(workspace_name("  Symlink \t&\nHunter "), "Symlink & Hunter");
        assert_eq!(workspace_name(" \u{1b} "), "");
        assert_eq!(workspace_name(&"é".repeat(200)).chars().count(), WORKSPACE_NAME_MAX);
    }

    #[test]
    fn requests_round_trip() {
        let reqs = [
            Request::Watch { since: 42 },
            Request::New { cwd: Some("/p".into()), placement: Placement::Hsplit, pick: true, near_last: false, cloud: false },
            Request::RailFocus,
            Request::RailCompact,
            Request::RailWidth { width: Some(40), delta: None, reset: false },
            Request::Layout { name: "grid".into() },
            Request::MoveTo { sid: None, window: Some(4), workspace: 2 },
            Request::PopOut,
            Request::GotoWorkspace { n: 1 },
            Request::RenameWorkspace { tab: 3, name: "Games".into() },
            Request::HideFreeReset,
            Request::Place { sid: "s".into(), next_to: Some(9), side: Some(Side::Top) },
            Request::Close { sid: "s".into(), force: true },
            Request::Peek { sid: "s".into(), uuid: None },
            Request::Send { sid: "s".into(), text: "line one\nline 'two'".into() },
            Request::Reply { sid: "s".into() },
            Request::Launch {
                cwd: "/p".into(),
                prompt: "fix it".into(),
                args: vec!["--model".into(), "sonnet".into()],
                raise: false,
                sid: Some("abc".into()),
            },
            Request::Quit,
            Request::AskQuit,
            Request::Stop,
            Request::SttWarm { model: "small.en".into(), language: "en".into(), device: "cpu".into() },
            Request::Transcribe {
                wav: "/r/v.wav".into(),
                hint: "Claude Deck".into(),
                model: "small.en".into(),
                language: "en".into(),
                device: "cpu".into(),
            },
        ];
        for r in reqs {
            let text = serde_json::to_string(&r).unwrap();
            let back: Request = serde_json::from_str(&text).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), text);
        }
        assert_eq!(serde_json::to_value(Request::Unpeek).unwrap(), json!({"op": "unpeek"}));
        assert_eq!(serde_json::to_value(Placement::Vsplit).unwrap(), json!("vsplit"));
    }

    #[test]
    fn an_older_launch_still_parses() {
        // From a voice process of the previous version, during an upgrade.
        let r = parse(json!({"op": "launch", "cwd": "/p", "prompt": "hi"}));
        assert!(matches!(r, Request::Launch { raise: false, sid: None, .. }));
    }

    #[test]
    fn close_defaults_to_asking() {
        assert!(matches!(parse(json!({"op": "close", "sid": "s"})), Request::Close { force: false, .. }));
    }

    #[test]
    fn rejects_unknown_ops() {
        assert!(serde_json::from_value::<Request>(json!({"op": "format_disk"})).is_err());
        assert!(serde_json::from_value::<Request>(json!({"op": "focus"})).is_err(), "missing fields");
    }

    #[test]
    fn sides_name_themselves() {
        for (s, n) in [(Side::Left, "left"), (Side::Right, "right"), (Side::Top, "top"), (Side::Bottom, "bottom")] {
            assert_eq!(s.as_str(), n);
            assert_eq!(serde_json::to_value(s).unwrap(), json!(n));
        }
    }
}

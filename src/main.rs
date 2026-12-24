#![allow(clippy::collapsible_if, clippy::unnecessary_sort_by)]

#[macro_use]
mod logline;
mod config;
mod critter;
mod daemon;
mod dropmap;
mod git;
mod hook;
mod kitty;
mod kwin;
mod locked;
mod motion;
mod notify;
mod paths;
mod palette;
mod picker;
mod pixels;
mod procs;
mod proto;
mod rail;
mod run_session;
mod selftest;
mod sounds;
mod state;
mod usage;
mod voice;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::time::Duration;

use proto::{Placement, Request, Side};

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[derive(Parser)]
#[command(name = "claude-deck", version, about = "A Claude Code terminal deck with a live status island for the KDE Plasma panel")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the deck (starting it if needed); from a project folder, open a session there.
    Open { dir: Option<PathBuf> },
    /// Show or minimize the deck; start it if it isn't running.
    Toggle,
    /// Start a new session.
    New {
        dir: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "tab")]
        placement: Placement,
        /// Show the project picker in the new pane instead of using DIR.
        #[arg(long)]
        pick: bool,
        /// Beside the session you were last in, in its folder (the rail's keys).
        #[arg(long)]
        near_last: bool,
        /// Bring a cloud session here instead (one started on your phone or claude.ai/code).
        #[arg(long)]
        cloud: bool,
    },
    /// List sessions.
    Ls,
    /// Print the full state as JSON (`--once`: wait for a change after --since first).
    Watch {
        #[arg(long, default_value_t = 0)]
        since: u64,
        #[arg(long)]
        once: bool,
    },
    /// Focus a session's pane (and raise the deck).
    Activate {
        sid: String,
        #[arg(long)]
        no_raise: bool,
    },
    /// Focus session number N.
    Goto { index: u32 },
    /// Jump to the session that has waited longest for you.
    NextWaiting {
        #[arg(long)]
        raise: bool,
    },
    /// Temporarily show a session (panel hover).
    Peek {
        sid: String,
        #[arg(long)]
        uuid: Option<String>,
    },
    /// End a peek.
    Unpeek,
    /// Mark a session as seen.
    Ack { sid: String },
    /// Put every session side by side in one tab.
    Tile,
    /// Spread tiled sessions back into their own tabs (`--tab`: only that kitty tab's).
    Untile {
        #[arg(long)]
        tab: Option<u64>,
    },
    /// Move a session's pane beside another pane (`--next-to <kitty window> --side left`),
    /// or into a tab of its own (no `--next-to`).
    Place {
        sid: String,
        #[arg(long)]
        next_to: Option<u64>,
        #[arg(long, value_enum)]
        side: Option<Side>,
    },
    /// Every tab's panes and their place in it, as JSON.
    Panes,
    /// Move the divider between two panes (kitty windows; `a` left of or above it) so
    /// the side holding `a` gets `bias` (0 to 1) of that split.
    Resize { a: u64, b: u64, bias: f64 },
    /// Close a session's pane (asks first if Claude is working, unless --force).
    Close {
        sid: String,
        #[arg(long)]
        force: bool,
    },
    /// Close a whole deck tab (kitty tab id, as in `watch` output) and every session in it.
    CloseTab { tab: u64 },
    #[command(hide = true)]
    CloseWindow { kitty_window: u64 },
    /// Send Esc to a session (interrupts Claude).
    Interrupt { sid: String },
    /// Type a prompt into a session and submit it (not while Claude is asking you something).
    Send {
        sid: String,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        text: Vec<String>,
    },
    /// The text of Claude's latest message in a session (nothing if it hasn't said anything).
    Reply { sid: String },
    /// Last lines of a session's screen.
    Tail {
        sid: String,
        #[arg(long, default_value_t = 8)]
        lines: usize,
    },
    /// One notification listing the sessions waiting for you.
    Digest {
        /// Only those that began waiting after this time (unix milliseconds).
        #[arg(long, default_value_t = 0)]
        since: u64,
    },
    /// Reopen a closed workspace (skips what is already open).
    Restore {
        /// Which one: 0 the last deck's (default), 1 the one before, … up to 9.
        #[arg(default_value_t = 0)]
        index: usize,
    },
    /// List the closed workspaces `restore` can reopen.
    Workspaces,
    /// Close the deck and every session in it. It stays ready in the background.
    Quit {
        /// Ask first, in the deck, as its close button does (what the panel menu runs).
        #[arg(long)]
        ask: bool,
    },
    /// Start in the background without opening the deck, so the island and Meta+Space
    /// are ready (what runs at login).
    Start,
    /// Close the deck and stop running in the background.
    Stop,
    /// Start in the background at login: on, off, or (no argument) show which.
    Autostart {
        #[arg(value_enum)]
        state: Option<Switch>,
    },
    /// The project picker (`--exec`: become a session in the chosen folder).
    Pick {
        #[arg(long)]
        exec: bool,
        #[arg(long, value_enum, default_value = "tab")]
        placement: Placement,
        /// The kitty pane this was opened from: start in its folder.
        #[arg(long, value_name = "WINDOW")]
        from: Option<String>,
        /// Choose the project a cloud session is brought into.
        #[arg(long)]
        cloud: bool,
    },
    /// The session rail down the left of a deck tab (the deck opens it by itself).
    #[command(hide = true)]
    Rail,
    /// Move keyboard focus to the rail of the tab you're in (ctrl+shift+e).
    #[command(hide = true)]
    RailFocus,
    /// Narrow the rails to their glyphs and numbers, or back (ctrl+shift+b).
    RailCompact,
    /// Set the rails' width in columns: 36, +4, -4, or reset (to the config's). Dragging
    /// a rail's edge does the same. Kept across restarts.
    RailWidth {
        #[arg(allow_hyphen_values = true)]
        width: String,
    },
    /// Lay out the sessions of the tab you're in: columns, rows, grid, main, next, or equalize.
    Layout {
        #[arg(value_parser = ["columns", "rows", "grid", "main", "next", "equalize"])]
        name: String,
    },
    /// Move a session (by default the one you're in) into workspace N; 0: a tab of its own.
    MoveTo {
        workspace: u32,
        #[arg(long)]
        sid: Option<String>,
        /// The pane by its kitty window id (what the deck's keys pass).
        #[arg(long)]
        window: Option<u64>,
    },
    /// Move the workspace you're in out into a window of its own.
    PopOut,
    /// Go to workspace N (as the header and the rail number them).
    GotoWorkspace { n: u32 },
    /// The command palette: every session, workspace and deck action, fuzzy-searched (F1).
    Palette,
    /// Run a claude-deck command for someone who can't show its error (the palette): a
    /// notification says it
    #[command(hide = true)]
    Act {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    /// The "close the deck?" dialog kitty opens when the deck window is closed.
    #[command(hide = true)]
    ConfirmClose {
        /// Asked because kitty is quitting, not because one window is closing.
        #[arg(long)]
        quit: bool,
        /// Only these kitty panes close: the deck has another window, which stays.
        #[arg(long, value_delimiter = ',')]
        windows: Option<Vec<u64>>,
    },
    /// What every deck pane runs: claude with the deck's hooks.
    RunSession {
        #[arg(long)]
        sid: Option<String>,
        #[arg(long)]
        resume: Option<String>,
        /// What the first Claude starts on.
        #[arg(long, allow_hyphen_values = true)]
        prompt: Option<String>,
        /// Bring a cloud session here first: its id or link, or none to be asked which.
        #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "SESSION")]
        teleport: Option<String>,
        /// The kitty pane this was opened from: start in its folder.
        #[arg(long, value_name = "WINDOW")]
        from: Option<String>,
        #[arg(last = true)]
        extra: Vec<String>,
    },
    /// Called by Claude Code hooks.
    #[command(hide = true)]
    Hook,
    /// Called by Claude Code as the status line of a deck session: tells the deck
    /// about your usage limits.
    #[command(hide = true)]
    Statusline {
        /// Your own status line command, which is still the one that gets shown.
        #[arg(long)]
        chain: Option<String>,
    },
    /// Run the daemon in the foreground.
    Daemon {
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Fake sessions cycling through every state, without kitty (for panel development).
        #[arg(long)]
        demo: bool,
        /// Take over a running deck kitty (used by `upgrade`).
        #[arg(long, hide = true)]
        adopt_kitty: Option<u32>,
        /// The first pane is a session starting on this prompt (a voice prompt).
        #[arg(long, hide = true, allow_hyphen_values = true)]
        prompt: Option<String>,
        /// Start the deck minimized.
        #[arg(long, hide = true)]
        minimized: bool,
        /// Start without opening the deck: wait in the background, ready for a click on
        /// the island, Meta+C or a voice prompt.
        #[arg(long)]
        background: bool,
        /// Extra `claude` arguments for the --prompt session.
        #[arg(last = true, hide = true)]
        session_args: Vec<String>,
    },
    /// Talk to Claude: listen, and start a session on what you say (Meta+Space).
    /// Run again while listening to send at once.
    Voice {
        #[command(subcommand)]
        action: Option<VoiceCmd>,
        /// Listen to this audio file instead of the microphone (for trying it out).
        #[arg(long, hide = true)]
        audio: Option<PathBuf>,
        /// Print the session it would start instead of starting it.
        #[arg(long, hide = true)]
        dry_run: bool,
    },
    /// Swap in a newly installed claude-deck without closing the deck or its sessions.
    Upgrade,
    /// Check that everything the deck needs is in place.
    Doctor {
        /// Also try the deck's kitty side out in a throwaway, minimized kitty (layouts,
        /// rails, moving panes), without touching the running deck.
        #[arg(long)]
        kitty: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum Switch {
    On,
    Off,
}

#[derive(Subcommand)]
enum VoiceCmd {
    /// Install offline speech to text (faster-whisper) and download its model.
    Setup,
    /// Stop listening without starting anything.
    Cancel,
    /// Show the model voice sessions use, or set it: sonnet, opus, haiku, a full model
    /// id, or "deck" for whatever deck sessions use.
    Model { name: Option<String> },
    /// For the panel: the voice prompt's state as JSON, once it moves past --since.
    Watch {
        #[arg(long, default_value_t = 0)]
        since: u64,
    },
}

/// The daemon went away in the middle of a long poll. An upgrade (or a crash someone recovers
/// from at once) has the next one up within moments: what it says is the news, not "the deck
/// isn't running", which would close the popup and drop what you were writing in it.
fn after_restart() -> Result<Value> {
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        if proto::daemon_running() {
            return call(Request::State);
        }
    }
    anyhow::bail!("the daemon is gone")
}

/// Text from a session on one line of a terminal: without the control characters that could
/// clear the screen or set its title.
fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn call(req: Request) -> Result<Value> {
    proto::call(&req, Duration::from_secs(10))
}

/// Do it; when nothing could be done, say why and fail.
fn ok(req: Request) -> Result<()> {
    let v = call(req)?;
    if v["ok"].as_bool() == Some(false) {
        anyhow::bail!("{}", v["reason"].as_str().unwrap_or("nothing to do"));
    }
    Ok(())
}

/// Reopening many sessions takes a while.
fn restore(index: usize) -> Result<Value> {
    proto::call(&Request::Restore { index }, Duration::from_secs(120))
}

/// Start the daemon in the background (detached from this terminal) and wait for it.
fn start_daemon(cwd: Option<PathBuf>) -> Result<()> {
    start_daemon_with(cwd, &[])
}

/// `start_daemon`, with more `daemon` arguments (`--background`).
pub fn start_daemon_with(cwd: Option<PathBuf>, extra: &[String]) -> Result<()> {
    let mut args = vec!["daemon".to_string()];
    if let Some(cwd) = cwd {
        args.extend(["--cwd".to_string(), cwd.display().to_string()]);
    }
    args.extend(extra.iter().cloned());
    spawn_daemon(&args).context("could not start the daemon")?;
    for _ in 0..50 {
        if proto::daemon_running() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("the daemon did not start; see {}", paths::log_file().display())
}

/// `claude-deck <args>` detached from this terminal (its own session, its output in the
/// log), in the home folder: a daemon that runs for days must not hold on to whatever
/// folder it was started from.
fn spawn_daemon(args: &[String]) -> Result<()> {
    std::fs::create_dir_all(paths::state_dir())?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(paths::log_file())?;
    // In a unit of its own: not the login entry's, nor the pane's that `upgrade` ran in.
    let mut line = kitty::own_scope();
    line.push(paths::self_exe().display().to_string());
    let mut c = std::process::Command::new(&line[0]);
    c.args(&line[1..]).args(args).current_dir(paths::home()).stdin(std::process::Stdio::null()).stdout(log.try_clone()?).stderr(log);
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.spawn()?;
    Ok(())
}

/// Hand the running deck over to this binary: copy the old daemon's sessions,
/// stop it (without letting it close kitty or its sockets), start ourselves adopting
/// the same kitty. With the deck closed, the new daemon simply waits in the background.
fn upgrade() -> Result<()> {
    if !proto::daemon_running() {
        if daemon::socket_owner(&paths::kitty_socket()).is_some() {
            // Its daemon died; a new one finds the open deck by itself.
            start_daemon_with(None, &["--background".to_string()])?;
            println!("the deck was open without its daemon; a new one took it over");
            return reload_kitty_side();
        }
        println!("claude-deck is not running; nothing to upgrade");
        return Ok(());
    }
    let state = call(Request::State)?;
    // By their sockets: the daemon and kitty of this deck, never another's.
    let old = daemon::socket_owner(&paths::daemon_socket()).context("could not find the running daemon")?;
    let kitty_pid = daemon::socket_owner(&paths::kitty_socket());
    // The new kitty files first, whole (the new daemon writes the same again).
    kitty::write_config()?;
    // A daemon that keeps its sessions on disk has them there to the last event; an older one's
    // are as we just read them.
    if kitty_pid.is_some() && !daemon::keeps_sessions(old) {
        std::fs::write(daemon::handoff_file(), serde_json::to_string(&state["sessions"])?)?;
    }
    // SIGKILL on purpose: the old daemon's shutdown would remove kitty's socket.
    unsafe { libc::kill(old as i32, libc::SIGKILL) };
    for _ in 0..50 {
        if !std::path::Path::new(&format!("/proc/{old}")).exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_file(paths::daemon_socket());
    let args: Vec<String> = match kitty_pid {
        // --background: just take it over, without coming to the front.
        Some(pid) => vec!["daemon".into(), "--background".into(), "--adopt-kitty".into(), pid.to_string()],
        None => vec!["daemon".into(), "--background".into()],
    };
    spawn_daemon(&args).context("could not start the new daemon")?;
    for _ in 0..50 {
        if proto::daemon_running() {
            match kitty_pid {
                Some(_) => {
                    println!("upgraded; {} sessions kept", state["sessions"].as_array().map(|a| a.len()).unwrap_or(0));
                    match reload_kitty_side() {
                        Ok(()) => println!("the deck's new keys, rail and look are live (no restart needed)"),
                        Err(e) => println!("{e:#}: the new keys, rail and look come with the deck's next start"),
                    }
                }
                None => println!("upgraded; ready in the background"),
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("the new daemon did not start; see {}", paths::log_file().display())
}

/// `kitty @ <args>` against the deck, from outside the daemon.
fn deck_rc(args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("kitty")
        .arg("@")
        .arg("--to")
        .arg(format!("unix:{}", paths::kitty_socket().display()))
        .args(args)
        .env("KITTY_CONFIG_DIRECTORY", paths::kitty_config_dir())
        .stdin(std::process::Stdio::null())
        .output()
        .context("could not run kitty @")?;
    if !out.status.success() {
        anyhow::bail!("kitty @ {}: {}", args.first().copied().unwrap_or(""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Bring the running deck's kitty up to the new version in place: its config (keys,
/// tab bar, pane headers) and its watcher (the rails, what it tells the daemon). Every
/// pane and what runs in it stays as it is.
fn reload_kitty_side() -> Result<()> {
    deck_rc(&["load-config"])?;
    let watcher = paths::kitty_config_dir().join("watcher.py");
    let r = deck_rc(&["kitten", "deck.py", "hot-reload", &watcher.display().to_string()])?;
    if r != "ok" {
        anyhow::bail!("kitty kept the old watcher ({r})");
    }
    // Each rail is a process of the old binary: closed, the watcher opens them again
    // (within half a second) from the new one. They hold nothing to lose.
    let _ = deck_rc(&["close-window", "--match", "var:deck_role=rail"]);
    Ok(())
}

/// The login autostart entry: starts the daemon in the background, without the deck.
fn autostart_entry(exe: &std::path::Path) -> String {
    let exe = exe.display().to_string();
    // The desktop entry spec's quoting: a path with spaces in double quotes.
    let exe = if exe.contains(' ') { format!("\"{}\"", exe.replace('\\', "\\\\").replace('"', "\\\"")) } else { exe };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Claude Deck\n\
         Comment=Keeps Claude Deck ready in the background: the panel island and Meta+Space voice prompts\n\
         Exec={exe} start\n\
         Icon=claudedeck\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-KDE-autostart-phase=2\n"
    )
}

fn autostart(state: Option<Switch>) -> Result<()> {
    let path = paths::autostart_file();
    match state {
        Some(Switch::On) => {
            std::fs::create_dir_all(path.parent().context("no autostart folder")?)?;
            std::fs::write(&path, autostart_entry(&paths::self_exe()))?;
        }
        Some(Switch::Off) => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        },
        None => {}
    }
    println!("{}", if path.exists() { "on: claude-deck starts in the background at login" } else { "off" });
    Ok(())
}

/// Colors only for a terminal, and never with NO_COLOR set (https://no-color.org).
fn use_color() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// `claude-deck ls`, one line per session.
fn format_ls(v: &Value, color: bool) -> Vec<String> {
    let now = v["now"].as_u64().unwrap_or(0);
    let sessions = v["sessions"].as_array().cloned().unwrap_or_default();
    if sessions.is_empty() {
        return vec!["no sessions".into()];
    }
    let paint = |code: &str, text: &str| if color { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_string() };
    sessions
        .iter()
        .map(|s| {
            let st = s["status"].as_str().unwrap_or("?");
            let (code, dot) = match (st, s["seen"].as_bool().unwrap_or(true)) {
                ("working", _) => ("32", "●"),
                ("needs_you", _) => ("33", "◆"),
                ("your_turn", false) => ("31", "◉"),
                ("your_turn", true) => ("31", "●"),
                ("background", _) => ("35", "◐"),
                _ => ("90", "○"),
            };
            let detail = s["error"].as_str().or(s["last_action"].as_str()).unwrap_or("");
            format!(
                "{} {:>2} {:<20} {:<10} {:>6}  {}  {}",
                paint(code, dot),
                s["index"].as_u64().unwrap_or(0),
                clean(s["project"].as_str().unwrap_or("")),
                st.replace('_', " "),
                picker::elapsed(now, s["since"].as_u64().unwrap_or(now)),
                clean(detail),
                paint("2", s["sid"].as_str().unwrap_or("")),
            )
        })
        .collect()
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Level {
    Ok,
    Warn,
    Fail,
}

/// `claude-deck doctor`: everything the deck relies on, checked in one go.
fn doctor_checks() -> Vec<(Level, String)> {
    use Level::*;
    let mut out = vec![];
    let exe = paths::self_exe();
    out.push((Ok, format!("claude-deck {} ({})", env!("CARGO_PKG_VERSION"), exe.display())));
    let version_of = |cmd: &str| {
        std::process::Command::new(cmd).arg("--version").output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    match version_of("kitty") {
        Some(v) => out.push(kitty_version_check(&v)),
        None => out.push((Fail, "kitty: not found. The deck is a kitty window; install kitty".into())),
    }
    let claude = run_session::find_claude();
    if claude.is_file() {
        out.push((Ok, format!("claude: {}", claude.display())));
    } else {
        out.push((Fail, "claude: not found on PATH, in ~/.local/bin or ~/.claude/local. Install Claude Code".into()));
    }
    match config::Config::try_load() {
        Result::Ok(_) if paths::config_file().exists() => out.push((Ok, format!("config: {}", paths::config_file().display()))),
        Result::Ok(_) => out.push((Ok, "config: defaults (no ~/.config/claude-deck/config.json)".into())),
        Err(e) => out.push((Fail, format!("config: {e}"))),
    }
    if proto::daemon_running() {
        match proto::call(&Request::State, Duration::from_secs(2)) {
            Result::Ok(v) if v["running"].as_bool() == Some(false) => out.push((Ok, "deck: closed, ready in the background (Meta+C opens it)".into())),
            Result::Ok(v) => out.push((Ok, format!("deck: open, {}", v["summary"].as_str().unwrap_or("?")))),
            Err(e) => out.push((Fail, format!("deck: the socket exists but the daemon doesn't answer: {e:#}"))),
        }
        if !paths::hook_settings().exists() {
            out.push((Fail, format!("hooks: {} is missing; sessions report nothing", paths::hook_settings().display())));
        }
        if let Some(caps) = kitty_caps() {
            out.push(caps_check(&caps));
        }
    } else {
        out.push((Warn, "deck: not running (`claude-deck start` readies it in the background; Meta+C opens it)".into()));
    }
    if paths::autostart_file().exists() {
        out.push((Ok, "autostart: ready in the background from login".into()));
    } else {
        out.push((Warn, "autostart: off, so the first click or Meta+Space after login waits for the deck to start (`claude-deck autostart on`)".into()));
    }
    for (tool, why) in [("gdbus", "raising the deck, shortcuts and notification cleanup"), ("kpackagetool6", "installing the panel widget")] {
        if which(tool).is_none() {
            out.push((Warn, format!("{tool}: not found; needed for {why}")));
        }
    }
    let widget = std::process::Command::new("kpackagetool6")
        .args(["-t", "Plasma/Applet", "-s", "com.borislisandro.claudedeck"])
        .output()
        .is_ok_and(|o| o.status.success());
    if widget {
        out.push((Ok, "panel widget: installed".into()));
    } else {
        out.push((Warn, "panel widget: not installed (run packaging/install.sh)".into()));
    }
    let bin_dir = paths::home().join(".local/bin");
    if exe.starts_with(&bin_dir) && !std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d == bin_dir)) {
        out.push((Warn, format!("{} is not on your PATH", bin_dir.display())));
    }
    match voice::readiness(&config::Config::load()) {
        Result::Ok(s) => out.push((Ok, s)),
        Err(s) => out.push((Warn, s)),
    }
    out.push((Ok, format!("log: {}", paths::log_file().display())));
    out
}

/// The kitty versions the deck is known to work with. Older ones lack what it needs
/// (conditional key maps for the rail came in 0.32); newer ones may have moved the
/// internals its kitten uses, which `doctor` then checks in the open deck.
const KITTY_MIN: (u32, u32) = (0, 32);
const KITTY_TESTED: (u32, u32) = (0, 47);

/// "kitty 0.47.1 created by Kovid Goyal" -> (0, 47)
fn kitty_version_check(v: &str) -> (Level, String) {
    match kitty::parse_version(v) {
        Some(ver) if ver < KITTY_MIN => (Level::Fail, format!("{v}: too old, the deck needs kitty {}.{} or newer", KITTY_MIN.0, KITTY_MIN.1)),
        Some(ver) if ver > KITTY_TESTED => (
            Level::Warn,
            format!("{v}: newer than the deck was tested with ({}.{}); if tiling or the rail misbehave, `claude-deck doctor` with the deck open says what kitty moved", KITTY_TESTED.0, KITTY_TESTED.1),
        ),
        _ => (Level::Ok, v.to_string()),
    }
}

/// For the daemon's log at start: what's wrong with this kitty's version, if anything
/// (true: only a warning). None when it's fine or kitty can't be asked.
pub(crate) fn kitty_version_warning() -> Option<(bool, String)> {
    let out = std::process::Command::new("kitty").arg("--version").stdin(std::process::Stdio::null()).output().ok()?;
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    match kitty_version_check(&v) {
        (Level::Ok, _) => None,
        (Level::Warn, msg) => Some((true, msg)),
        (_, msg) => Some((false, msg)),
    }
}

/// Ask the open deck's kitten which kitty internals it found (None: no deck to ask).
fn kitty_caps() -> Option<Value> {
    let sock = paths::kitty_socket();
    if !sock.exists() {
        return None;
    }
    let out = std::process::Command::new("kitty")
        .args(["@", "--to", &format!("unix:{}", sock.display()), "kitten", "deck.py", "caps"])
        .env("KITTY_CONFIG_DIRECTORY", paths::kitty_config_dir())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

/// What a kitty upgrade turned off, from the kitten's caps.
fn caps_check(caps: &Value) -> (Level, String) {
    let missing: Vec<&str> = [
        ("splits_tree", "tiling, layouts and the rail"),
        ("move_window", "moving panes between tabs"),
        ("insert_window", "dropping a pane beside another"),
        ("confirm", "asking before closing a busy session"),
        ("close_hooks", "the deck's own close dialog (kitty asks instead)"),
    ]
    .iter()
    .filter(|(k, _)| caps[*k].as_bool() == Some(false))
    .map(|(_, what)| *what)
    .collect();
    if missing.is_empty() {
        (Level::Ok, "kitty internals: everything the deck's kitten uses is there".into())
    } else {
        (Level::Warn, format!("kitty internals moved; off until the deck catches up: {}", missing.join(", ")))
    }
}

fn which(tool: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(tool)).find(|p| p.is_file())
}

fn format_checks(checks: &[(Level, String)], color: bool) -> Vec<String> {
    checks
        .iter()
        .map(|(level, text)| {
            let (code, mark) = match level {
                Level::Ok => ("32", "✓"),
                Level::Warn => ("33", "!"),
                Level::Fail => ("31", "✗"),
            };
            if color { format!("\x1b[{code}m{mark}\x1b[0m {text}") } else { format!("{mark} {text}") }
        })
        .collect()
}

fn exec_session(dir: &str, args: &[&str]) -> Result<()> {
    std::env::set_current_dir(dir).with_context(|| format!("cd {dir}"))?;
    let err = std::process::Command::new(paths::self_exe()).arg("run-session").args(args).exec();
    Err(err.into())
}

/// Move into the folder of the kitty pane a new pane was opened from (`--from`, which
/// kitty fills in with the pane's id). Without one, or if it can't be found, the
/// folder kitty started us in stays.
fn enter_folder_of(from: Option<&str>) {
    let Some(win) = from.and_then(|w| w.parse::<u64>().ok()) else { return };
    if let Some(dir) = kitty::root_cwd(win) {
        let _ = std::env::set_current_dir(dir);
    }
}

fn run(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Open { dir } => {
            let dir = match dir {
                Some(d) => Some(d.canonicalize()?),
                None => std::env::current_dir().ok(),
            };
            if proto::daemon_running() {
                ok(Request::Open { cwd: dir.map(|d| d.display().to_string()) })
            } else {
                start_daemon(dir)
            }
        }
        Cmd::Toggle => {
            if proto::daemon_running() { ok(Request::Toggle) } else { start_daemon(None) }
        }
        Cmd::New { dir, placement, pick, near_last, cloud } => {
            let dir = dir.map(|d| d.canonicalize()).transpose()?;
            if !proto::daemon_running() {
                if !cloud {
                    // The deck's first pane is a session in `dir`, or the picker.
                    return start_daemon(if pick { None } else { dir });
                }
                start_daemon_with(None, &["--background".to_string()])?;
            }
            let cwd = dir.map(|d| d.display().to_string());
            ok(Request::New { cwd, placement, pick, near_last, cloud })
        }
        Cmd::Ls => {
            for line in format_ls(&call(Request::State)?, use_color()) {
                println!("{line}");
            }
            Ok(())
        }
        Cmd::Doctor { kitty } => {
            let mut checks = doctor_checks();
            if kitty {
                for (ok, what) in selftest::run() {
                    checks.push((if ok { Level::Ok } else { Level::Fail }, format!("kitty test: {what}")));
                }
            }
            for line in format_checks(&checks, use_color()) {
                println!("{line}");
            }
            if checks.iter().any(|(l, _)| *l == Level::Fail) {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::Watch { since, once } => {
            let mut since = since;
            loop {
                let v = if proto::daemon_running() {
                    match proto::call(&Request::Watch { since }, Duration::from_secs(30)).or_else(|_| after_restart()) {
                        Ok(v) => v,
                        Err(_) => serde_json::json!({ "running": false, "rev": 0 }),
                    }
                } else {
                    // Wait (cheaply) for the deck to start, so the panel needn't poll.
                    let mut up = false;
                    for _ in 0..50 {
                        std::thread::sleep(Duration::from_millis(500));
                        if proto::daemon_running() {
                            up = true;
                            break;
                        }
                    }
                    match (up, once) {
                        (true, false) => continue,
                        (true, true) => call(Request::State)?,
                        (false, _) => serde_json::json!({ "running": false, "rev": 0 }),
                    }
                };
                println!("{v}");
                if once {
                    return Ok(());
                }
                since = v["rev"].as_u64().unwrap_or(0);
            }
        }
        Cmd::Activate { sid, no_raise } => ok(Request::Activate { sid, raise: !no_raise }),
        Cmd::Goto { index } => ok(Request::Goto { index }),
        Cmd::NextWaiting { raise } => ok(Request::NextWaiting { raise }),
        Cmd::Peek { sid, uuid } => ok(Request::Peek { sid, uuid }),
        Cmd::Unpeek => ok(Request::Unpeek),
        Cmd::Ack { sid } => ok(Request::Ack { sid }),
        Cmd::Tile => ok(Request::Tile),
        Cmd::Untile { tab: None } => ok(Request::Untile),
        Cmd::Untile { tab: Some(tab) } => ok(Request::UntileTab { tab }),
        Cmd::Place { sid, next_to, side } => ok(Request::Place { sid, next_to, side }),
        Cmd::Resize { a, b, bias } => ok(Request::Resize { a, b, bias }),
        Cmd::Panes => {
            let v = call(Request::Panes)?;
            println!("{}", v["tabs"]);
            Ok(())
        }
        Cmd::Close { sid, force } => ok(Request::Close { sid, force }),
        Cmd::CloseTab { tab } => ok(Request::CloseTab { tab }),
        Cmd::CloseWindow { kitty_window } => ok(Request::CloseWindow { kitty_window }),
        Cmd::Interrupt { sid } => ok(Request::Interrupt { sid }),
        Cmd::Send { sid, text } => ok(Request::Send { sid, text: text.join(" ") }),
        Cmd::Reply { sid } => {
            let v = call(Request::Reply { sid })?;
            let text = v["text"].as_str().unwrap_or("");
            if !text.is_empty() {
                use std::io::IsTerminal;
                if std::io::stdout().is_terminal() {
                    println!("{}", text.lines().map(clean).collect::<Vec<_>>().join("\n"));
                } else {
                    println!("{text}");
                }
            }
            Ok(())
        }
        Cmd::Tail { sid, lines } => {
            let v = call(Request::Tail { sid, lines })?;
            for l in v["lines"].as_array().into_iter().flatten() {
                println!("{}", l.as_str().unwrap_or(""));
            }
            Ok(())
        }
        Cmd::Digest { since } => ok(Request::Digest { since }),
        Cmd::Restore { index } => {
            if !proto::daemon_running() {
                start_daemon_with(None, &["--background".to_string()])?;
            }
            let v = restore(index)?;
            match v["reason"].as_str() {
                Some(why) if v["ok"].as_bool() == Some(false) => anyhow::bail!("{why}"),
                Some(why) => eprintln!("claude-deck: {why}"),
                None => {}
            }
            Ok(())
        }
        Cmd::Workspaces => {
            for (i, w) in daemon::closed_workspaces().iter().enumerate() {
                let names: Vec<String> = w.sessions.iter().map(|s| clean(&s.project)).collect();
                println!("{i}  {:>9}  ({})  {}", picker::ago(w.closed_at), names.len(), names.join(", "));
            }
            Ok(())
        }
        Cmd::Quit { ask } => ok(if ask { Request::AskQuit } else { Request::Quit }),
        Cmd::Start => {
            if proto::daemon_running() {
                return Ok(());
            }
            start_daemon_with(None, &["--background".to_string()])
        }
        Cmd::Stop => {
            if !proto::daemon_running() {
                println!("claude-deck is not running");
                return Ok(());
            }
            ok(Request::Stop)?;
            // Gone once its socket is: `install.sh --uninstall` removes the binary next.
            for _ in 0..120 {
                if !proto::daemon_running() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            anyhow::bail!("the daemon is still running; see {}", paths::log_file().display())
        }
        Cmd::Autostart { state } => autostart(state),
        Cmd::Pick { exec, placement, from, cloud } => {
            enter_folder_of(from.as_deref());
            let mut notice = None;
            loop {
                let (dir, cloud) = match picker::pick(notice.take(), cloud)? {
                    picker::Picked::Project(dir) => (dir, false),
                    picker::Picked::Cloud(dir) => (dir, true),
                    picker::Picked::Restore(index) => {
                        // Whatever didn't come back is said here, not lost with the pane.
                        notice = match restore(index) {
                            Ok(v) => v["reason"].as_str().map(String::from),
                            Err(e) => Some(format!("{e:#}")),
                        };
                        match notice {
                            Some(_) => continue,
                            None => return Ok(()),
                        }
                    }
                    picker::Picked::Cancel => return Ok(()),
                };
                return if exec {
                    exec_session(&dir, if cloud { &["--teleport"] } else { &[] })
                } else {
                    ok(Request::New { cwd: Some(dir), placement, pick: false, near_last: false, cloud })
                };
            }
        }
        Cmd::Rail => rail::run(),
        Cmd::RailFocus => ok(Request::RailFocus),
        Cmd::RailCompact => ok(Request::RailCompact),
        Cmd::RailWidth { width } => {
            let req = match width.as_str() {
                "reset" => Request::RailWidth { width: None, delta: None, reset: true },
                w if w.starts_with('+') || w.starts_with('-') => {
                    let d: i16 = w.parse().context("a width: 36, +4, -4 or reset")?;
                    Request::RailWidth { width: None, delta: Some(d), reset: false }
                }
                w => Request::RailWidth { width: Some(w.parse().context("a width: 36, +4, -4 or reset")?), delta: None, reset: false },
            };
            ok(req)
        }
        Cmd::Layout { name } => ok(Request::Layout { name }),
        Cmd::MoveTo { workspace, sid, window } => ok(Request::MoveTo { sid, window, workspace }),
        Cmd::PopOut => ok(Request::PopOut),
        Cmd::GotoWorkspace { n } => ok(Request::GotoWorkspace { n }),
        Cmd::Palette => palette::run(),
        Cmd::Act { argv } => palette::act(&argv),
        Cmd::ConfirmClose { quit, windows } => picker::confirm_close(quit, windows),
        Cmd::RunSession {
            sid,
            resume,
            prompt,
            teleport,
            from,
            extra,
        } => {
            enter_folder_of(from.as_deref());
            std::process::exit(run_session::run(sid, resume, prompt, teleport, extra))
        }
        Cmd::Hook => {
            hook::run();
            Ok(())
        }
        Cmd::Statusline { chain } => {
            usage::run_statusline(chain);
            Ok(())
        }
        Cmd::Daemon {
            cwd,
            demo,
            adopt_kitty,
            prompt,
            minimized,
            background,
            session_args,
        } => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            rt.block_on(daemon::run(
                demo,
                adopt_kitty,
                background,
                daemon::FirstPane {
                    cwd,
                    prompt,
                    args: session_args,
                    sid: None,
                    minimized,
                    cloud: false,
                },
            ))
        }
        Cmd::Voice {
            action: None,
            audio,
            dry_run,
        } => voice::toggle(voice::Trial { audio, dry_run }),
        Cmd::Voice {
            action: Some(VoiceCmd::Setup),
            ..
        } => voice::setup(),
        Cmd::Voice {
            action: Some(VoiceCmd::Cancel),
            ..
        } => voice::cancel(),
        Cmd::Voice {
            action: Some(VoiceCmd::Model { name }),
            ..
        } => voice::model(name),
        Cmd::Voice {
            action: Some(VoiceCmd::Watch { since }),
            ..
        } => voice::watch(since),
        Cmd::Upgrade => upgrade(),
    }
}

fn main() {
    let cli = Cli::parse();
    let cmd = cli.cmd.unwrap_or(Cmd::Open { dir: None });
    if matches!(cmd, Cmd::Ls | Cmd::Watch { .. } | Cmd::Panes | Cmd::Workspaces | Cmd::Tail { .. } | Cmd::Reply { .. } | Cmd::Doctor { .. }) {
        // These print and are piped (`watch | head`): go quietly when the reader has gone.
        // SAFETY: before any thread starts, back to the default every other program has.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    if let Err(e) = run(cmd) {
        eprintln!("claude-deck: {e:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ls_lines() {
        let v = json!({"now": 200_000, "sessions": [
            {"index": 1, "project": "api", "status": "working", "seen": true, "since": 140_000, "last_action": "Editing a.rs", "sid": "s1"},
            {"index": 2, "project": "web", "status": "your_turn", "seen": false, "since": 0, "error": "rate_limit", "last_action": "Stopped on an error", "sid": "s2"},
        ]});
        let plain = format_ls(&v, false);
        assert_eq!(plain[0], "●  1 api                  working        1m  Editing a.rs  s1");
        assert!(plain[1].starts_with("◉  2 web"), "{}", plain[1]);
        assert!(plain[1].contains("your turn") && plain[1].contains("rate_limit"));
        assert!(plain.iter().all(|l| !l.contains('\x1b')), "no escapes when piped");
        assert!(format_ls(&v, true)[0].starts_with("\x1b[32m●\x1b[0m"));
        assert_eq!(format_ls(&json!({"sessions": []}), false), vec!["no sessions"]);
        assert_eq!(format_ls(&json!({}), false), vec!["no sessions"]);
    }

    #[test]
    fn autostart_starts_in_the_background() {
        let e = autostart_entry(std::path::Path::new("/home/u/.local/bin/claude-deck"));
        assert!(e.starts_with("[Desktop Entry]\n"));
        assert!(e.contains("\nExec=/home/u/.local/bin/claude-deck start\n"), "{e}");
        assert!(e.contains("\nNoDisplay=true\n"));
        assert!(e.lines().all(|l| l == l.trim_start()), "no indentation leaks into the file");
        let spaced = autostart_entry(std::path::Path::new("/home/u/my bin/claude-deck"));
        assert!(spaced.contains("\nExec=\"/home/u/my bin/claude-deck\" start\n"), "{spaced}");
    }

    #[test]
    fn doctor_lines() {
        let checks = [(Level::Ok, "a".to_string()), (Level::Warn, "b".into()), (Level::Fail, "c".into())];
        assert_eq!(format_checks(&checks, false), vec!["✓ a", "! b", "✗ c"]);
        assert!(format_checks(&checks, true)[2].starts_with("\x1b[31m✗"));
    }

    #[test]
    fn kitty_versions_are_checked() {
        assert_eq!(kitty::parse_version("kitty 0.47.1 created by Kovid Goyal"), Some((0, 47)));
        assert_eq!(kitty::parse_version("kitty 1.0 created by Kovid Goyal"), Some((1, 0)));
        assert_eq!(kitty::parse_version("nonsense"), None);
        assert_eq!(kitty_version_check("kitty 0.47.1 created by Kovid Goyal").0, Level::Ok);
        assert_eq!(kitty_version_check("kitty 0.31.0 created by Kovid Goyal").0, Level::Fail);
        assert_eq!(kitty_version_check("kitty 0.48.0 created by Kovid Goyal").0, Level::Warn);
        assert_eq!(kitty_version_check("kitty from the future").0, Level::Ok, "unparseable: not worth a warning");
    }

    #[test]
    fn caps_say_what_a_kitty_upgrade_turned_off() {
        let all = serde_json::json!({"splits_tree": true, "move_window": true, "insert_window": true, "confirm": true, "close_hooks": true});
        assert_eq!(caps_check(&all).0, Level::Ok);
        let some = serde_json::json!({"splits_tree": true, "move_window": false, "insert_window": true, "confirm": true, "close_hooks": false});
        let (level, text) = caps_check(&some);
        assert_eq!(level, Level::Warn);
        assert!(text.contains("moving panes between tabs") && text.contains("close dialog"), "{text}");
    }

    #[test]
    fn cli_parses() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        let c = Cli::try_parse_from(["claude-deck", "place", "abc", "--next-to", "4", "--side", "left"]).unwrap();
        assert!(matches!(c.cmd, Some(Cmd::Place { next_to: Some(4), side: Some(Side::Left), .. })));
        let c = Cli::try_parse_from(["claude-deck", "new", "--placement", "hsplit", "--pick"]).unwrap();
        assert!(matches!(c.cmd, Some(Cmd::New { placement: Placement::Hsplit, pick: true, dir: None, near_last: false, cloud: false })));
        // What the rail's keys run (kitty.conf).
        let c = Cli::try_parse_from(["claude-deck", "new", "--near-last", "--placement", "vsplit"]).unwrap();
        assert!(matches!(c.cmd, Some(Cmd::New { placement: Placement::Vsplit, near_last: true, .. })));
        assert!(matches!(Cli::try_parse_from(["claude-deck", "rail-focus"]).unwrap().cmd, Some(Cmd::RailFocus)));
        assert!(matches!(Cli::try_parse_from(["claude-deck", "rail"]).unwrap().cmd, Some(Cmd::Rail)));
        assert!(matches!(Cli::try_parse_from(["claude-deck", "layout", "main"]).unwrap().cmd, Some(Cmd::Layout { ref name }) if name == "main"));
        assert!(Cli::try_parse_from(["claude-deck", "layout", "spiral"]).is_err());
        assert!(matches!(Cli::try_parse_from(["claude-deck", "move-to", "2"]).unwrap().cmd, Some(Cmd::MoveTo { workspace: 2, sid: None, window: None })));
        let c = Cli::try_parse_from(["claude-deck", "run-session", "--", "--model", "opus"]).unwrap();
        assert!(matches!(c.cmd, Some(Cmd::RunSession { ref extra, .. }) if extra == &["--model", "opus"]));
        assert!(Cli::try_parse_from(["claude-deck", "place", "abc", "--side", "diagonal"]).is_err());
        let c = Cli::try_parse_from(["claude-deck", "send", "abc", "run", "--the", "tests"]).unwrap();
        assert!(matches!(c.cmd, Some(Cmd::Send { ref text, .. }) if text.join(" ") == "run --the tests"));
        assert!(Cli::try_parse_from(["claude-deck", "send", "abc"]).is_err(), "needs text");
        assert!(Cli::try_parse_from(["claude-deck"]).unwrap().cmd.is_none());
        let c = Cli::try_parse_from([
            "claude-deck",
            "run-session",
            "--prompt",
            "fix it",
            "--",
            "--model",
            "sonnet",
        ])
        .unwrap();
        assert!(
            matches!(c.cmd, Some(Cmd::RunSession { prompt: Some(ref p), ref extra, .. }) if p == "fix it" && extra == &["--model", "sonnet"])
        );
        let c = Cli::try_parse_from([
            "claude-deck",
            "daemon",
            "--cwd",
            "/p",
            "--prompt",
            "hi",
            "--minimized",
            "--",
            "--model",
            "opus",
        ])
        .unwrap();
        assert!(
            matches!(c.cmd, Some(Cmd::Daemon { minimized: true, prompt: Some(_), ref session_args, .. }) if session_args == &["--model", "opus"])
        );
        assert!(matches!(Cli::try_parse_from(["claude-deck", "daemon", "--background"]).unwrap().cmd, Some(Cmd::Daemon { background: true, .. })));
        assert!(matches!(Cli::try_parse_from(["claude-deck", "autostart", "on"]).unwrap().cmd, Some(Cmd::Autostart { state: Some(Switch::On) })));
        assert!(matches!(Cli::try_parse_from(["claude-deck", "autostart"]).unwrap().cmd, Some(Cmd::Autostart { state: None })));
        assert!(Cli::try_parse_from(["claude-deck", "autostart", "maybe"]).is_err());
        assert!(matches!(
            Cli::try_parse_from(["claude-deck", "voice"]).unwrap().cmd,
            Some(Cmd::Voice {
                action: None,
                dry_run: false,
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["claude-deck", "voice", "model", "opus"])
                .unwrap()
                .cmd,
            Some(Cmd::Voice {
                action: Some(VoiceCmd::Model { name: Some(_) }),
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["claude-deck", "voice", "watch", "--since", "5"])
                .unwrap()
                .cmd,
            Some(Cmd::Voice {
                action: Some(VoiceCmd::Watch { since: 5 }),
                ..
            })
        ));
    }
}

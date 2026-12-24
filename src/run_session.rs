//! `claude-deck run-session`: what each deck pane runs. Starts `claude` with the
//! deck's hooks, reports the exit, and keeps the pane open with a small menu so a
//! crash or `/exit` never silently loses the pane.

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use crate::config::Config;
use crate::proto::{self, Request};
use crate::{daemon, paths};

/// Markers a parent Claude Code session leaves in the environment. A deck session
/// is a top-level session, so they must not leak into it (Claude would, for
/// example, stop saving its transcript).
pub const PARENT_SESSION_VARS: &[&str] = &[
    "CLAUDECODE", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ID", "CLAUDE_PID",
    "CLAUDE_EFFORT", "CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_BRIDGE_SESSION_ID", "CLAUDE_CODE_SESSION_ATTENDED", "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH", "AI_AGENT",
];

extern "C" fn ignore(_: libc::c_int) {}

pub fn new_sid() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut b);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// `claude` may not be on the PATH a desktop session gives kitty.
pub fn find_claude() -> PathBuf {
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let c = dir.join("claude");
            if c.is_file() {
                return c;
            }
        }
    }
    for c in [".local/bin/claude", ".claude/local/claude", ".npm-global/bin/claude"] {
        let p = paths::home().join(c);
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("claude")
}

/// "2.1.358 (Claude Code)", or the "2.1.358" a versioned install is named by.
pub fn parse_claude_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.split_whitespace().next()?.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

/// The installed Claude Code's version. Its own installer names the file by it; any other
/// install is asked, once per file, and never waited on for long.
pub fn claude_version() -> Option<(u32, u32, u32)> {
    type Known = Option<(PathBuf, Option<std::time::SystemTime>, Option<(u32, u32, u32)>)>;
    static KNOWN: std::sync::Mutex<Known> = std::sync::Mutex::new(None);
    let exe = std::fs::canonicalize(find_claude()).ok()?;
    if let Some(v) = exe.file_name().and_then(|n| parse_claude_version(n.to_str()?)) {
        return Some(v);
    }
    let mtime = std::fs::metadata(&exe).and_then(|m| m.modified()).ok();
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((path, at, v)) = &*known {
        if *path == exe && *at == mtime {
            return *v;
        }
    }
    let v = ask_version(&exe);
    *known = Some((exe, mtime, v));
    v
}

fn ask_version(exe: &std::path::Path) -> Option<(u32, u32, u32)> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = Command::new(exe).arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let end = std::time::Instant::now() + Duration::from_secs(3);
    while child.try_wait().ok()?.is_none() {
        if std::time::Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    parse_claude_version(&out)
}

#[derive(Debug, PartialEq)]
enum Next {
    Resume,
    Fresh,
    Close,
}

/// What a key does in the exit menu. Closing loses the pane, so only `q` closes:
/// Enter (typing into a Claude that just crashed) and Esc (meant as "interrupt")
/// arrive by habit and must not throw the session away.
fn menu_choice(key: ratatui::crossterm::event::KeyCode) -> Option<Next> {
    use ratatui::crossterm::event::KeyCode;
    match key {
        KeyCode::Char('r' | 'R') | KeyCode::Enter => Some(Next::Resume),
        KeyCode::Char('n' | 'N') => Some(Next::Fresh),
        KeyCode::Char('q' | 'Q') => Some(Next::Close),
        _ => None,
    }
}

fn exit_reason(code: Option<i32>) -> String {
    match code {
        Some(0) => "Claude exited.".to_string(),
        Some(127) => "Claude could not be started (is `claude` installed and on your PATH?).".to_string(),
        Some(c) => format!("Claude exited with code {c}."),
        None => "Claude was stopped by a signal.".to_string(),
    }
}

fn menu(code: Option<i32>) -> Next {
    use ratatui::crossterm::event::{Event, KeyEvent, KeyEventKind, read};
    use ratatui::crossterm::terminal;
    let why = exit_reason(code);
    print!("\r\n\x1b[2m────────────────────────────────────────\x1b[0m\r\n  {why}\r\n\r\n  \x1b[1m[r]\x1b[0m or \x1b[1mEnter\x1b[0m resume this conversation   \x1b[1m[n]\x1b[0m start a new one   \x1b[1m[q]\x1b[0m close the pane\r\n");
    let _ = std::io::stdout().flush();
    if terminal::enable_raw_mode().is_err() {
        return Next::Close;
    }
    // What you were typing to a Claude that was already gone is no answer to this: the rest of
    // the word gets its moment, then all of it goes.
    std::thread::sleep(Duration::from_millis(300));
    unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
    let next = loop {
        match read() {
            Ok(Event::Key(KeyEvent { code, kind: KeyEventKind::Press, .. })) => {
                if let Some(next) = menu_choice(code) {
                    break next;
                }
            }
            Ok(_) => continue,
            Err(_) => break Next::Close,
        }
    };
    let _ = terminal::disable_raw_mode();
    println!();
    next
}

/// Whether Claude has a transcript of a conversation (`<claude>/projects/<folder>/<id>.jsonl`).
fn has_transcript(claude_dir: &std::path::Path, id: &str) -> bool {
    let file = format!("{id}.jsonl");
    std::fs::read_dir(claude_dir.join("projects")).into_iter().flatten().flatten().any(|d| d.path().join(&file).is_file())
}

/// A `--resume` that failed at once, for a conversation Claude never saved (nothing was said in
/// it) or has cleaned up: trying again would only say so again.
fn nothing_to_resume(code: Option<i32>, took: Duration, transcript: bool) -> bool {
    !transcript && took < Duration::from_secs(20) && code.is_some_and(|c| c != 0 && c != 127)
}

/// `teleport`: bring a cloud session here first; which one ("": Claude asks). `prompt`: what the first Claude starts on (a voice prompt). Not sent again when the
/// conversation is resumed or a new one started from the exit menu.
pub fn run(
    sid: Option<String>,
    resume: Option<String>,
    prompt: Option<String>,
    mut teleport: Option<String>,
    extra: Vec<String>,
) -> i32 {
    let sid = sid.unwrap_or_else(new_sid);
    let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_else(|_| "/".into());
    let kitty_window: Option<u64> = std::env::var("KITTY_WINDOW_ID").ok().and_then(|w| w.parse().ok());
    let settings = paths::hook_settings();
    if !settings.exists() {
        let _ = std::fs::create_dir_all(paths::runtime_dir());
        let _ = daemon::write_hook_settings();
    }
    let cfg = Config::load();
    let claude = find_claude();

    // Ctrl-C belongs to Claude. A handler (unlike SIG_IGN) resets to the default
    // in the child on exec, so claude still gets its signals normally.
    unsafe {
        libc::signal(libc::SIGINT, ignore as *const () as libc::sighandler_t);
        libc::signal(libc::SIGQUIT, ignore as *const () as libc::sighandler_t);
    }

    let interrupt_hook = std::fs::read_to_string(&settings).is_ok_and(|s| s.contains("\"Interrupt\""));
    let mut prompt = prompt.filter(|p| !p.trim().is_empty());
    // The conversation this pane is on, as last known: what "resume" goes back to
    // should the daemon not answer when Claude exits.
    let mut known_id = resume.clone();
    let mut resume_id = resume;
    let mut continue_last = false;
    // A new conversation in a pane that was on another.
    let mut fresh = false;
    loop {
        let register = Request::Register {
            sid: sid.clone(),
            kitty_window,
            cwd: cwd.clone(),
            interrupt_hook,
            resume: resume_id.clone(),
            fresh: std::mem::take(&mut fresh),
            args: extra.clone(),
        };
        let _ = proto::call(&register, Duration::from_millis(500));
        let mut cmd = Command::new(&claude);
        cmd.arg("--settings").arg(&settings);
        if cfg.remote_control {
            cmd.arg("--remote-control");
        }
        cmd.args(&cfg.claude_args);
        let resuming = resume_id.take();
        if let Some(id) = &resuming {
            cmd.arg("--resume").arg(id);
        } else if let Some(which) = &teleport {
            cmd.arg("--teleport").args(Some(which).filter(|w| !w.is_empty()));
        } else if std::mem::take(&mut continue_last) {
            cmd.arg("--continue");
        }
        cmd.args(&extra);
        // After "--": an option taking several values (`--add-dir a b`, `--allowedTools …`)
        // in the extra arguments would swallow the prompt, and a prompt that is one word
        // like "update" or "doctor" would run that claude subcommand instead.
        if let Some(p) = prompt.take() {
            cmd.arg("--").arg(p);
        }
        cmd.env("CLAUDE_DECK_SID", &sid)
            .env_remove("KITTY_CONFIG_DIRECTORY");
        for v in PARENT_SESSION_VARS {
            cmd.env_remove(v);
        }
        let started = std::time::Instant::now();
        let code = match cmd.status() {
            Ok(st) => st.code(),
            Err(e) => {
                eprintln!("claude-deck: could not start {}: {e}", claude.display());
                Some(127)
            }
        };
        let exited = Request::Exited { sid: sid.clone(), code };
        // A daemon in the middle of something (an upgrade) gets a second, longer chance.
        let resp = proto::call(&exited, Duration::from_millis(500))
            .or_else(|_| proto::call(&exited, Duration::from_secs(2)))
            .ok();
        let claude_id = resp.and_then(|r| r.get("claude_session_id").and_then(|v| v.as_str()).map(String::from));
        if claude_id.is_some() {
            known_id = claude_id;
        }
        if resuming.is_some_and(|id| nothing_to_resume(code, started.elapsed(), has_transcript(&paths::claude_files().0, &id))) {
            println!("\r\n\x1b[2m  Claude has nothing saved of that conversation: starting a new one here.\x1b[0m\r\n");
            known_id = None;
            fresh = true;
            continue;
        }
        // The cloud session is a local conversation from here on.
        if known_id.is_some() {
            teleport = None;
        }
        match menu(code) {
            Next::Resume => match &known_id {
                Some(id) => resume_id = Some(id.clone()),
                // The cloud session never came (the wrong repository, say): ask for it again.
                None if teleport.is_some() => {}
                // Never told which conversation: the folder's latest, which another
                // pane in the same folder may have written since.
                None => continue_last = true,
            },
            Next::Fresh => {
                known_id = None;
                teleport = None;
                fresh = true;
            }
            Next::Close => return 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyCode;

    #[test]
    fn sid_is_a_v4_uuid() {
        let s = new_sid();
        assert_eq!(s.len(), 36);
        assert_eq!(&s[14..15], "4");
        assert!(matches!(&s[19..20], "8" | "9" | "a" | "b"), "RFC 4122 variant");
        assert_eq!(s.matches('-').count(), 4);
        assert_ne!(s, new_sid());
    }

    #[test]
    fn only_q_closes_the_pane() {
        assert_eq!(menu_choice(KeyCode::Char('r')), Some(Next::Resume));
        assert_eq!(menu_choice(KeyCode::Enter), Some(Next::Resume));
        assert_eq!(menu_choice(KeyCode::Char('n')), Some(Next::Fresh));
        assert_eq!(menu_choice(KeyCode::Char('q')), Some(Next::Close));
        assert_eq!(menu_choice(KeyCode::Char('Q')), Some(Next::Close));
        for habit in [KeyCode::Esc, KeyCode::Char('c'), KeyCode::Up, KeyCode::Char(' ')] {
            assert_eq!(menu_choice(habit), None, "{habit:?}");
        }
    }

    #[test]
    fn a_conversation_never_saved_is_not_resumed_for_ever() {
        let s = Duration::from_secs;
        assert!(nothing_to_resume(Some(1), s(2), false));
        assert!(!nothing_to_resume(Some(1), s(2), true), "it is there: something else is wrong");
        assert!(!nothing_to_resume(Some(1), s(60), false), "that one ran");
        assert!(!nothing_to_resume(Some(0), s(2), false));
        assert!(!nothing_to_resume(None, s(2), false), "killed");
        assert!(!nothing_to_resume(Some(127), s(2), false), "no claude at all");

        let dir = std::env::temp_dir().join(format!("claude-deck-tr-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("projects/-p")).unwrap();
        assert!(!has_transcript(&dir, "abc"));
        std::fs::write(dir.join("projects/-p/abc.jsonl"), "").unwrap();
        assert!(has_transcript(&dir, "abc"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_claudes_version() {
        assert_eq!(parse_claude_version("2.1.358 (Claude Code)\n"), Some((2, 1, 358)));
        assert_eq!(parse_claude_version("2.1.358"), Some((2, 1, 358)));
        assert_eq!(parse_claude_version("claude"), None);
        assert_eq!(parse_claude_version("cli.js"), None);
    }

    #[test]
    fn explains_why_claude_stopped() {
        assert_eq!(exit_reason(Some(0)), "Claude exited.");
        assert!(exit_reason(Some(127)).contains("could not be started"));
        assert_eq!(exit_reason(Some(1)), "Claude exited with code 1.");
        assert!(exit_reason(None).contains("signal"));
    }

    #[test]
    fn parent_session_markers_are_claude_ones() {
        // Stripping them must never touch the user's own environment.
        for v in PARENT_SESSION_VARS {
            assert!(v.starts_with("CLAUDE") || *v == "AI_AGENT", "{v}");
        }
    }
}

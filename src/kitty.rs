//! The deck's kitty instance: writing its config, starting it, and remote control.

use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

use crate::paths;

const KITTY_CONF: &str = include_str!("assets/kitty/kitty.conf");
const WATCHER: &str = include_str!("assets/kitty/watcher.py");
const TAB_BAR: &str = include_str!("assets/kitty/tab_bar.py");
const KITTEN: &str = include_str!("assets/kitty/deck.py");
const TITLE_BAR: &str = include_str!("assets/kitty/window_title_bar.py");

/// The kitty window class / Wayland app id of the deck; the panel finds the
/// deck window by it.
pub const APP_ID: &str = "claude-deck";

/// Write the deck's kitty config directory. It includes the user's kitty.conf so
/// fonts, theme and their own keys carry over.
pub fn write_config() -> Result<()> {
    write_config_in(&paths::kitty_config_dir())
}

/// The same, into `dir` (`doctor --kitty` tries it out in a throwaway kitty).
pub fn write_config_in(dir: &Path) -> Result<()> {
    write_config_for(dir, installed_version())
}

/// kitty's version as (major, minor), from `kitty --version` ("kitty 0.47.1 created by…").
pub fn parse_version(v: &str) -> Option<(u32, u32)> {
    let num = v.split_whitespace().nth(1)?;
    let mut it = num.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??))
}

/// The installed kitty's version, asked once, and never waited on for long: a kitty
/// that doesn't answer leaves it unknown (the config as is) rather than holding the
/// daemon up.
pub fn installed_version() -> Option<(u32, u32)> {
    static V: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        use std::io::Read;
        let mut child = std::process::Command::new("kitty")
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let end = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        let mut out = String::new();
        child.stdout.take()?.read_to_string(&mut out).ok()?;
        parse_version(&out)
    })
}

/// Pane headers came with kitty 0.47; an older kitty would complain about the options
/// (in a window of its own when the config is reloaded), so it doesn't get them.
pub fn conf_for(conf: &str, version: Option<(u32, u32)>) -> String {
    if version.is_none_or(|v| v >= (0, 47)) {
        return conf.to_string();
    }
    conf.lines()
        .filter(|l| !l.starts_with("window_title_bar") && !l.starts_with("window_title_template"))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The top bar repeats the rail (its workspaces, the usage limits): hidden while the
/// rail is on, the deck's own bar when it's off.
pub fn tab_bar_style(rail: bool) -> &'static str {
    if rail { "hidden" } else { "custom" }
}

/// Write a file whole or not at all: kitty may read it at any moment (a watcher being
/// hot reloaded, the tab bar after a config reload).
fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn write_config_for(dir: &Path, version: Option<(u32, u32)>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let exe = paths::self_exe();
    let user_conf = paths::home().join(".config/kitty/kitty.conf");
    let user_include = if user_conf.exists() { format!("include {}", user_conf.display()) } else { String::new() };
    let local_conf = paths::config_file().with_file_name("kitty.conf");
    let local_include = if local_conf.exists() { format!("include {}", local_conf.display()) } else { String::new() };
    let conf = KITTY_CONF
        .replace("{{USER_INCLUDE}}", &user_include)
        .replace("{{LOCAL_INCLUDE}}", &local_include)
        .replace("{{DIR}}", &dir.display().to_string())
        .replace("{{EXE}}", &exe.display().to_string())
        .replace("{{TAB_BAR}}", tab_bar_style(crate::config::Config::load().rail.enabled));
    write_atomic(&dir.join("kitty.conf"), &conf_for(&conf, version))?;
    write_atomic(&dir.join("watcher.py"), &WATCHER.replace("{{EXE}}", &exe.display().to_string()))?;
    write_atomic(&dir.join("tab_bar.py"), TAB_BAR)?;
    write_atomic(&dir.join("deck.py"), KITTEN)?;
    write_atomic(&dir.join("window_title_bar.py"), TITLE_BAR)?;
    Ok(())
}

/// `systemd-run …` in front of a command that must live in a unit of its own. Started from the
/// login entry, the daemon, the speech model and kitty would otherwise share one, and systemd
/// ends all of it when one of them runs out of memory. Empty where systemd can't do that.
pub fn own_scope() -> Vec<String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WORKS: AtomicBool = AtomicBool::new(false);
    let scope: Vec<String> = [
        "systemd-run", "--user", "--scope", "--quiet", "--collect", "--slice=app.slice", "--description=Claude Deck",
        // Ends with the desktop session, as the login entry's unit does.
        "-p", "PartOf=graphical-session.target", "-p", "OOMPolicy=continue", "-p", "TimeoutStopSec=10",
    ]
    .map(String::from)
    .to_vec();
    let user_manager = std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| Path::new(&d).join("systemd/private").exists());
    if !user_manager {
        return vec![];
    }
    if !WORKS.load(Ordering::Relaxed) {
        let Ok(mut child) = std::process::Command::new(&scope[0])
            .args(&scope[1..])
            .arg("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return vec![];
        };
        let end = std::time::Instant::now() + Duration::from_secs(2);
        let worked = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.success(),
                Ok(None) if std::time::Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
            }
        };
        if !worked {
            return vec![];
        }
        WORKS.store(true, Ordering::Relaxed);
    }
    scope
}

/// What kitty prints goes to a log of its own, started over when it has grown.
fn kitty_log() -> Stdio {
    let path = paths::kitty_log();
    crate::logline::rotate(&path);
    std::fs::OpenOptions::new().create(true).append(true).open(path).map_or_else(|_| Stdio::null(), Stdio::from)
}

/// Start the deck's kitty with its first pane running `cmd`.
/// `minimized`: start out of the way (a voice prompt shouldn't cover your video).
pub fn spawn(cwd: &Path, cmd: &[String], minimized: bool) -> Result<Child> {
    write_config()?;
    let sock = paths::kitty_socket();
    let _ = std::fs::remove_file(&sock);
    let dir = paths::kitty_config_dir();
    let mut line = own_scope();
    line.push("kitty".into());
    let mut c = Command::new(&line[0]);
    c.args(&line[1..])
        .arg("--class")
        .arg(APP_ID)
        .arg("--listen-on")
        .arg(format!("unix:{}", sock.display()))
        .arg("--config")
        .arg(dir.join("kitty.conf"))
        .arg("--directory")
        .arg(cwd)
        .args(minimized.then_some("--start-as=minimized"))
        .arg("--")
        .args(cmd)
        .env("KITTY_CONFIG_DIRECTORY", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(kitty_log())
        .kill_on_drop(false);
    for v in crate::run_session::PARENT_SESSION_VARS {
        c.env_remove(v);
    }
    c.spawn().context("could not start kitty (is it installed?)")
}

/// Run `kitty @ <args>` against the deck and return stdout.
pub async fn rc(args: &[&str]) -> Result<String> {
    let sock = paths::kitty_socket();
    let fut = Command::new("kitty")
        .arg("@")
        .arg("--to")
        .arg(format!("unix:{}", sock.display()))
        .args(args)
        .env("KITTY_CONFIG_DIRECTORY", paths::kitty_config_dir())
        .stdin(Stdio::null())
        // A kitty that hangs must not collect a process per call.
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(5), fut).await.context("kitty @ timed out")??;
    if !out.status.success() {
        bail!("kitty @ {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Run `kitty @ <args>` with `input` on its stdin (sent as is: no escapes).
pub async fn rc_stdin(args: &[&str], input: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let sock = paths::kitty_socket();
    let mut child = Command::new("kitty")
        .arg("@")
        .arg("--to")
        .arg(format!("unix:{}", sock.display()))
        .args(args)
        .env("KITTY_CONFIG_DIRECTORY", paths::kitty_config_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("could not run kitty @")?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    stdin.write_all(input.as_bytes()).await?;
    drop(stdin);
    let out = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await.context("kitty @ timed out")??;
    if !out.status.success() {
        bail!("kitty @ {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Type a prompt into Claude's input box in a pane and submit it. The text goes in
/// as a bracketed paste, so its newlines stay in the prompt and nothing in it is read
/// as a key; Enter follows on its own, once Claude has taken the paste in.
pub async fn type_prompt(win: u64, text: &str) -> Result<()> {
    let target = format!("--match=id:{win}");
    rc_stdin(&["send-text", &target, "--bracketed-paste=enable", "--stdin"], text).await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    rc(&["send-key", &target, "enter"]).await?;
    Ok(())
}

/// Run a command of the deck kitten inside kitty.
pub async fn kitten(args: &[&str]) -> Result<String> {
    let mut full = vec!["kitten", "deck.py"];
    full.extend_from_slice(args);
    rc(&full).await
}

/// The folder of a pane's first process (run-session in a deck pane, the shell in a
/// plain one): what kitty's `--cwd=root` promises. Kitty 0.47 only honours it when it
/// reports a folder; when it launches, it takes the newest foreground process's, and
/// Claude leaves daemons there (wl-copy sits in /), so a split opened in /. New panes
/// get the pane they were opened from instead and look its folder up here.
pub fn root_cwd(win: u64) -> Option<std::path::PathBuf> {
    let sock = paths::kitty_socket();
    let out = std::process::Command::new("kitty")
        .arg("@")
        .arg("--to")
        .arg(format!("unix:{}", sock.display()))
        .args(["ls", &format!("--match=id:{win}")])
        .env("KITTY_CONFIG_DIRECTORY", paths::kitty_config_dir())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let (pid, cwd) = window_root(&String::from_utf8_lossy(&out.stdout), win)?;
    let dir = pid
        .and_then(|p| std::fs::canonicalize(format!("/proc/{p}/cwd")).ok())
        .or_else(|| cwd.map(Into::into))?;
    dir.is_dir().then_some(dir)
}

/// A window's root process and kitty's idea of its folder, from `kitty @ ls`.
pub fn window_root(ls: &str, win: u64) -> Option<(Option<u64>, Option<String>)> {
    let v: serde_json::Value = serde_json::from_str(ls).ok()?;
    let w = v
        .as_array()?
        .iter()
        .flat_map(|ow| ow["tabs"].as_array().into_iter().flatten())
        .flat_map(|t| t["windows"].as_array().into_iter().flatten())
        .find(|w| w["id"].as_u64() == Some(win))?;
    Some((w["pid"].as_u64(), w["cwd"].as_str().map(String::from)))
}

/// Open a pane running `cmd`. `keep_focus`: the pane opens in the background and focus
/// stays where it was. A session opened for you while you're elsewhere (a voice prompt)
/// must not take kitty's focus: the deck would count that as you looking at it, and
/// stay quiet when it finishes.
pub async fn launch(placement: crate::proto::Placement, cwd: &str, cmd: &[String], near: Option<u64>, keep_focus: bool) -> Result<u64> {
    use crate::proto::Placement::*;
    let mut args: Vec<String> = vec!["launch".into()];
    if keep_focus {
        args.push("--keep-focus".into());
    }
    match placement {
        Tab => args.push("--type=tab".into()),
        Window => args.push("--type=os-window".into()),
        Vsplit => args.extend(["--type=window".into(), "--location=vsplit".into()]),
        Hsplit => args.extend(["--type=window".into(), "--location=hsplit".into()]),
    }
    if let (Some(w), Vsplit | Hsplit) = (near, placement) {
        args.push(format!("--next-to=id:{w}"));
    }
    args.push(format!("--cwd={cwd}"));
    args.extend(cmd.iter().cloned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = rc(&refs).await?;
    out.parse().with_context(|| format!("unexpected kitty launch output: {out}"))
}

/// The visible screen of a pane, trimmed to its last `lines` non-empty lines.
pub async fn tail(win: u64, lines: usize) -> Result<Vec<String>> {
    let text = rc(&["get-text", &format!("--match=id:{win}"), "--extent=screen"]).await?;
    Ok(clean_tail(&text, lines))
}

/// Drop blank lines and the input box Claude draws at the bottom, keep the last `lines`.
pub fn clean_tail(text: &str, lines: usize) -> Vec<String> {
    let mut out: Vec<String> = text
        .lines()
        .map(|l| l.trim_end().to_string())
        .filter(|l| {
            let t = l.trim();
            // Right-aligned status hints ("● high · /effort") are not output.
            if l.len() - l.trim_start().len() > 40 {
                return false;
            }
            !t.is_empty() && !t.chars().all(|c| "─━│┃╭╮╰╯┌┐└┘═ ".contains(c))
        })
        .collect();
    // Claude's prompt box ("> " between two rules) and its hint line sit at the bottom.
    while let Some(last) = out.last() {
        let t = last.trim();
        if t.starts_with('>') || t.starts_with('❯') || t.contains("for shortcuts") || t.starts_with('?') || t.contains("esc to") || t.starts_with("⏵") {
            out.pop();
        } else {
            break;
        }
    }
    let n = out.len();
    out.split_off(n.saturating_sub(lines))
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_top_bar_gives_way_to_the_rail() {
        assert_eq!(tab_bar_style(true), "hidden");
        assert_eq!(tab_bar_style(false), "custom", "no rail: the bar is how you get around");
        assert!(KITTY_CONF.contains("tab_bar_style {{TAB_BAR}}"));
    }

    #[test]
    fn an_older_kitty_gets_no_pane_header_options() {
        let new = conf_for(KITTY_CONF, Some((0, 47)));
        assert!(new.contains("window_title_bar top") && new.contains("window_title_template"));
        assert_eq!(conf_for(KITTY_CONF, None), KITTY_CONF, "unknown: as is");
        let old = conf_for(KITTY_CONF, Some((0, 40)));
        assert!(old.lines().all(|l| !l.starts_with("window_title_bar") && !l.starts_with("window_title_template")));
        assert!(old.contains("enabled_layouts splits,stack"), "the rest stays");
        assert_eq!(parse_version("kitty 0.47.1 created by Kovid Goyal"), Some((0, 47)));
    }

    use super::*;

    #[test]
    fn tail_skips_prompt_box() {
        let screen = "● Ran the tests\n  ⎿ 12 passed\n\n──────────\n> \n──────────\n  ? for shortcuts\n";
        assert_eq!(clean_tail(screen, 5), vec!["● Ran the tests", "  ⎿ 12 passed"]);
        assert_eq!(clean_tail(screen, 1), vec!["  ⎿ 12 passed"]);
    }

    #[test]
    fn tail_drops_claude_chrome() {
        let pad = " ".repeat(60);
        let screen = format!(
            "╭────╮\n│ hi │\n╰────╯\n● Edited api.ts   \n{pad}● high · /effort\n━━━━━━\n❯ draft prompt\n  ⏵⏵ auto mode on · esc to interrupt\n"
        );
        assert_eq!(clean_tail(&screen, 10), vec!["│ hi │", "● Edited api.ts"]);
        assert!(clean_tail("", 5).is_empty());
        assert!(clean_tail("\n\n  \n", 5).is_empty());
        assert!(clean_tail("one\ntwo", 0).is_empty());
    }

    #[test]
    fn finds_a_windows_root() {
        let ls = r#"[{"tabs":[{"windows":[{"id":4,"pid":10,"cwd":"/a"}]},{"windows":[{"id":5,"pid":11,"cwd":"/b"}]}]}]"#;
        assert_eq!(window_root(ls, 5), Some((Some(11), Some("/b".into()))));
        assert_eq!(window_root(ls, 9), None);
        assert_eq!(window_root("not json", 5), None);
    }

    #[test]
    fn new_panes_name_the_pane_they_come_from() {
        // Every key that opens a session beside or after a pane must pass it along:
        // kitty's own --cwd=root is not to be trusted (see root_cwd).
        for line in KITTY_CONF.lines().filter(|l| l.starts_with("map ") && l.contains("--cwd=root")) {
            assert!(line.contains("--from @active-kitty-window-id"), "{line}");
        }
    }

    #[test]
    fn writes_the_deck_config() {
        // The template's placeholders must all be filled in.
        for p in ["{{USER_INCLUDE}}", "{{LOCAL_INCLUDE}}", "{{DIR}}", "{{EXE}}"] {
            assert!(KITTY_CONF.contains(p), "{p}");
        }
        assert!(KITTY_CONF.contains("allow_remote_control socket-only"));
        assert!(KITTY_CONF.contains("watcher {{DIR}}/watcher.py"));
        for asset in [WATCHER, TAB_BAR, KITTEN, TITLE_BAR] {
            assert!(asset.contains("Generated by claude-deck"));
        }
        // The watcher opens the close dialog through the deck's own binary.
        assert!(WATCHER.contains("_EXE = '{{EXE}}'"));
        assert!(
            !WATCHER.replace("{{EXE}}", "").contains("{{"),
            "the watcher's only placeholder is {{EXE}}"
        );
    }
}

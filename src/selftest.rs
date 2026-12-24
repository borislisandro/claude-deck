//! `claude-deck doctor --kitty`: try the deck's kitty side out for real. A throwaway,
//! minimized kitty starts with the deck's own config, watcher and kitten, in a private
//! runtime folder (so nothing it does reaches the running deck or its daemon), and every
//! kitten operation the deck relies on runs against it. A kitty upgrade that moved what
//! the deck uses shows up here as a named failure, not as a deck that quietly misbehaves.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::kitty;

/// The throwaway kitty's window class: never the deck's, which the island and KWin
/// scripts look for.
const CLASS: &str = "claude-deck-doctor";

/// A tab of a `kitty @ ls`: its id and its windows, each with whether it is a rail.
type Tabs = Vec<(u64, Vec<(u64, bool)>)>;

struct Sandbox {
    dir: PathBuf,
    kitty: Option<Child>,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Some(mut k) = self.kitty.take() {
            let _ = k.kill();
            let _ = k.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Sandbox {
    fn sock(&self) -> PathBuf {
        self.dir.join("kitty.sock")
    }

    fn conf_dir(&self) -> PathBuf {
        self.dir.join("kitty")
    }

    fn rc(&self, args: &[&str]) -> Result<String> {
        let out = Command::new("kitty")
            .arg("@")
            .arg("--to")
            .arg(format!("unix:{}", self.sock().display()))
            .args(args)
            .env("KITTY_CONFIG_DIRECTORY", self.conf_dir())
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn kitten(&self, args: &[&str]) -> Result<String> {
        let mut full = vec!["kitten", "deck.py"];
        full.extend_from_slice(args);
        self.rc(&full)
    }

    /// Every tab: (tab id, [(window id, is a rail)]).
    fn tabs(&self) -> Result<Tabs> {
        let v: Value = serde_json::from_str(&self.rc(&["ls"])?)?;
        Ok(tabs_in_ls(&v))
    }
}

/// The tabs of a `kitty @ ls`, each with its windows and which of them are rails.
pub fn tabs_in_ls(v: &Value) -> Tabs {
    v.as_array()
        .into_iter()
        .flatten()
        .flat_map(|ow| ow["tabs"].as_array().into_iter().flatten())
        .filter_map(|t| {
            let wins = t["windows"]
                .as_array()?
                .iter()
                .filter_map(|w| Some((w["id"].as_u64()?, w["user_vars"]["deck_role"].as_str() == Some("rail"))))
                .collect();
            Some((t["id"].as_u64()?, wins))
        })
        .collect()
}

/// Wait up to `secs` for `cond`.
fn wait_for(secs: u64, mut cond: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    false
}

/// The Wayland socket as an absolute path: the sandbox moves XDG_RUNTIME_DIR, which a
/// bare name like "wayland-0" is relative to.
fn wayland_display() -> Option<String> {
    let d = std::env::var("WAYLAND_DISPLAY").ok().filter(|d| !d.is_empty())?;
    if Path::new(&d).is_absolute() {
        return Some(d);
    }
    let rt = std::env::var("XDG_RUNTIME_DIR").ok()?;
    Some(Path::new(&rt).join(d).display().to_string())
}

fn start() -> Result<Sandbox> {
    // Short: a socket's path has little room. Ours alone: kitty runs code from it, so one
    // somebody else made is never used.
    let dir = PathBuf::from("/tmp").join(format!("cdk-{}-{:x}", std::process::id(), crate::now_ms() & 0xff_ffff));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&dir).with_context(|| format!("make {}", dir.display()))?;
    let rt = dir.join("rt");
    std::fs::create_dir_all(rt.join("claude-deck"))?;
    let mut sb = Sandbox { dir, kitty: None };
    kitty::write_config_in(&sb.conf_dir())?;
    // What the daemon would say: rails on. The watcher reads it from here.
    std::fs::write(rt.join("claude-deck/state.json"), r#"{"rev":1,"windows":{},"rail":{"enabled":true,"width":20}}"#)?;
    let mut c = Command::new("kitty");
    c.arg("--class")
        .arg(CLASS)
        .arg("--listen-on")
        .arg(format!("unix:{}", sb.sock().display()))
        .arg("--config")
        .arg(sb.conf_dir().join("kitty.conf"))
        .arg("--start-as=minimized")
        .args(["--", "sleep", "120"])
        .env("KITTY_CONFIG_DIRECTORY", sb.conf_dir())
        .env("XDG_RUNTIME_DIR", &rt)
        .env_remove("KITTY_LISTEN_ON")
        .env_remove("KITTY_WINDOW_ID")
        .env_remove("CLAUDE_DECK_SID")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(w) = wayland_display() {
        c.env("WAYLAND_DISPLAY", w);
    }
    sb.kitty = Some(c.spawn().context("could not start kitty")?);
    if !wait_for(10, || sb.rc(&["ls"]).is_ok()) {
        bail!("the test kitty did not start (no display?)");
    }
    Ok(sb)
}

/// Run every check; (passed, what).
pub fn run() -> Vec<(bool, String)> {
    let mut out = vec![];
    let sb = match start() {
        Ok(sb) => sb,
        Err(e) => return vec![(false, format!("kitty sandbox: {e:#}"))],
    };
    let mut check = |name: &str, r: Result<String>| match r {
        Ok(detail) => out.push((true, if detail.is_empty() { name.to_string() } else { format!("{name}: {detail}") })),
        Err(e) => out.push((false, format!("{name}: {e:#}"))),
    };

    check("internals (caps)", (|| {
        let caps: Value = serde_json::from_str(&sb.kitten(&["caps"])?)?;
        let off: Vec<&str> = ["splits_tree", "move_window", "insert_window", "confirm", "close_hooks"]
            .into_iter()
            .filter(|k| caps[*k].as_bool() != Some(true))
            .collect();
        if !off.is_empty() {
            bail!("missing: {}", off.join(", "));
        }
        Ok(caps["version"].as_str().unwrap_or("").to_string())
    })());

    let first = sb.tabs().ok().and_then(|t| t.first().and_then(|(_, w)| w.first().map(|w| w.0)));
    check("the watcher opens a rail", (|| {
        if !wait_for(6, || sb.tabs().is_ok_and(|t| t.iter().all(|(_, w)| w.iter().filter(|x| x.1).count() == 1))) {
            bail!("no rail after 6 s");
        }
        Ok(String::new())
    })());

    let second = first.and_then(|f| sb.rc(&["launch", "--location=vsplit", &format!("--next-to=id:{f}"), "sleep", "120"]).ok());
    check("trees leave the rail out", (|| {
        let (Some(a), Some(b)) = (first, second.as_deref()) else { bail!("could not open a second pane") };
        let v: Value = serde_json::from_str(&sb.kitten(&["layout"])?)?;
        let mut wins: Vec<String> = v["windows"].as_object().context("no windows")?.keys().cloned().collect();
        wins.sort();
        let mut want = vec![a.to_string(), b.to_string()];
        want.sort();
        if wins != want {
            bail!("panes {wins:?}, expected {want:?}");
        }
        let tree = v["trees"].as_object().and_then(|t| t.values().next()).context("no split tree")?;
        if tree["one"].is_object() || tree["two"].is_object() {
            bail!("unexpected tree {tree}");
        }
        Ok(String::new())
    })());

    for preset in ["rows", "grid", "main", "columns"] {
        check(&format!("layout {preset}"), (|| {
            let r = sb.kitten(&["preset", preset])?;
            if r != preset {
                bail!("{r}");
            }
            Ok(String::new())
        })());
    }
    check("equalize", sb.kitten(&["equalize"]).and_then(|r| if r == "ok" { Ok(String::new()) } else { bail!("{r}") }));

    check("moving a pane to a tab of its own (and its new rail)", (|| {
        let b = second.as_deref().context("no second pane")?;
        sb.rc(&["detach-window", &format!("--match=id:{b}"), "--target-tab=new"])?;
        if !wait_for(6, || sb.tabs().is_ok_and(|t| t.len() == 2 && t.iter().all(|(_, w)| w.iter().filter(|x| x.1).count() == 1))) {
            bail!("expected two tabs, each with one rail: {:?}", sb.tabs().unwrap_or_default());
        }
        Ok(String::new())
    })());

    check("placing a pane beside another", (|| {
        let (Some(a), Some(b)) = (first, second.as_deref()) else { bail!("no panes") };
        let r = sb.kitten(&["place", b, &a.to_string(), "right"])?;
        if r != "ok" {
            bail!("{r}");
        }
        // Its old tab, now only a rail, closes.
        if !wait_for(6, || sb.tabs().is_ok_and(|t| t.len() == 1)) {
            bail!("the emptied tab stayed: {:?}", sb.tabs().unwrap_or_default());
        }
        Ok(String::new())
    })());

    check("a closed rail comes back", (|| {
        let rail = sb.tabs()?.into_iter().flat_map(|(_, w)| w).find(|w| w.1).context("no rail")?.0;
        sb.rc(&["close-window", &format!("--match=id:{rail}")])?;
        if !wait_for(6, || sb.tabs().is_ok_and(|t| t.iter().flat_map(|(_, w)| w).any(|w| w.1 && w.0 != rail))) {
            bail!("no new rail after 6 s");
        }
        Ok(String::new())
    })());
    drop(sb);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_tabs_and_rails_from_ls() {
        let ls = json!([{ "tabs": [
            { "id": 1, "windows": [{ "id": 3, "user_vars": {} }, { "id": 4, "user_vars": { "deck_role": "rail" } }] },
            { "id": 2, "windows": [{ "id": 5 }] },
        ]}]);
        assert_eq!(tabs_in_ls(&ls), vec![(1, vec![(3, false), (4, true)]), (2, vec![(5, false)])]);
        assert!(tabs_in_ls(&json!("nope")).is_empty());
    }
}

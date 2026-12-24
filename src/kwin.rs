//! Raising and highlighting the deck window through KWin. A KWin script runs
//! inside the compositor, so activation is never blocked by focus-stealing
//! prevention: it works from the panel, from a notification, from a shortcut.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::{Mutex, OnceCell, oneshot};

use crate::kitty::APP_ID;
use crate::paths;

static LOCK: Mutex<()> = Mutex::const_new(());
static SEQ: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// Show and focus the deck.
    Activate,
    /// Focus the deck, or minimize it if it is already the active window.
    Toggle,
}

/// Finds the deck's window. There can be several (a workspace popped out into its own):
/// `title` says which, as part of its caption; without one, or when none matches, the
/// topmost.
fn find_deck(title: Option<&str>) -> String {
    let title = serde_json::to_string(title.unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"const list = workspace.windowList ? workspace.windowList() : workspace.clientList();
    const isDeck = w => w.resourceClass == "{APP_ID}" || w.resourceName == "{APP_ID}";
    const order = workspace.stackingOrder || list;
    const decks = list.filter(isDeck).sort((a, b) => order.indexOf(b) - order.indexOf(a));
    const title = {title};
    const named = title ? decks.filter(w => String(w.caption).indexOf(title) >= 0) : [];
"#
    )
}

fn script(mode: Mode, title: Option<&str>) -> String {
    let action = match mode {
        Mode::Activate => "w.minimized = false; workspace.activeWindow = w;",
        Mode::Toggle => "if (workspace.activeWindow === w && !w.minimized) { w.minimized = true; } else { w.minimized = false; workspace.activeWindow = w; }",
    };
    let find = find_deck(title);
    format!(
        r#"(function () {{
    {find}
    const w = named[0] || decks.find(d => d === workspace.activeWindow) || decks.find(d => !d.minimized) || decks[0];
    if (w) {{
        {action}
    }}
}})();
"#
    )
}

async fn gdbus(args: &[&str]) -> Result<String> {
    // A hung KWin would otherwise hold each call (and the lock around it) for D-Bus's 25 s.
    let out = Command::new("gdbus")
        .args(["call", "--session", "--timeout", "2"])
        .args(args)
        .output()
        .await
        .context("gdbus not found")?;
    if !out.status.success() {
        anyhow::bail!("gdbus: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `title`: which of the deck's windows, when there are several (see `find_deck`).
pub async fn window(mode: Mode, title: Option<&str>) -> Result<()> {
    // In the order they were asked for.
    let _guard = LOCK.lock().await;
    run(script(mode, title)).await
}

/// Load and run a one-off KWin script; it is unloaded a moment later.
async fn run(js: String) -> Result<()> {
    let name = format!("claude-deck-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
    let path = paths::runtime_dir().join(format!("{name}.js"));
    tokio::fs::write(&path, js).await?;
    let path_s = path.display().to_string();
    let loaded = gdbus(&[
        "--dest", "org.kde.KWin", "--object-path", "/Scripting",
        "--method", "org.kde.kwin.Scripting.loadScript", &path_s, &name,
    ])
    .await;
    let is_loaded = loaded.is_ok();
    let result = async {
        let out = loaded?;
        // "(3,)" -> 3
        let id: i64 = out.trim_matches(|c: char| !c.is_ascii_digit() && c != '-').parse().context("loadScript id")?;
        if id < 0 {
            anyhow::bail!("KWin refused the script");
        }
        gdbus(&[
            "--dest", "org.kde.KWin", "--object-path", &format!("/Scripting/Script{id}"),
            "--method", "org.kde.kwin.Script.run",
        ])
        .await?;
        Ok(())
    }
    .await;
    tokio::spawn(async move {
        if is_loaded {
            // Give the script a moment to run before unloading it.
            tokio::time::sleep(Duration::from_millis(150)).await;
            let _ = gdbus(&["--dest", "org.kde.KWin", "--object-path", "/Scripting", "--method", "org.kde.kwin.Scripting.unloadScript", &name]).await;
        }
        let _ = tokio::fs::remove_file(&path).await;
    });
    result
}

/// What a KWin script finds out comes back over D-Bus: the script calls this object
/// on the daemon's own connection (by its unique name, so a second daemon, as in an
/// upgrade, never answers for the first).
struct Reports;

static WAITING: std::sync::Mutex<Option<HashMap<String, oneshot::Sender<bool>>>> = std::sync::Mutex::new(None);
static BUS: OnceCell<zbus::Connection> = OnceCell::const_new();

#[zbus::interface(name = "org.claudedeck.Reports")]
impl Reports {
    fn deck_shown(&self, token: &str, shown: bool) {
        let tx = WAITING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).remove(token);
        if let Some(tx) = tx {
            let _ = tx.send(shown);
        }
    }
}

async fn bus() -> Result<&'static zbus::Connection> {
    BUS.get_or_try_init(|| async {
        zbus::connection::Builder::session()?.serve_at("/claudedeck", Reports)?.build().await.context("D-Bus session bus")
    })
    .await
}

/// The script behind `deck_shown`. Covered means one window over the deck hides at
/// least half of it (panels, notifications and the like don't count). With several deck
/// windows and no telling which one is meant, all of them must be in view.
fn shown_script(bus: &str, token: &str, title: Option<&str>) -> String {
    let find = find_deck(title);
    format!(
        r#"(function () {{
    {find}
    const desk = workspace.currentDesktop;
    const here = w => (w.onAllDesktops || (w.desktops ? w.desktops.indexOf(desk) >= 0 : (w.desktop == desk || w.desktop == -1)))
        && (!w.activities || w.activities.length == 0 || w.activities.indexOf(workspace.currentActivity) >= 0);
    const inView = deck => {{
        if (deck.minimized || !here(deck)) return false;
        const g = deck.frameGeometry;
        const at = order.indexOf(deck);
        let hidden = 0;
        for (const w of order.slice(at + 1)) {{
            if (isDeck(w) || w.minimized || !(w.normalWindow || w.dialog) || !here(w)) continue;
            const o = w.frameGeometry;
            const dx = Math.min(g.x + g.width, o.x + o.width) - Math.max(g.x, o.x);
            const dy = Math.min(g.y + g.height, o.y + o.height) - Math.max(g.y, o.y);
            if (dx > 0 && dy > 0) hidden = Math.max(hidden, dx * dy);
        }}
        return at >= 0 && g.width * g.height > 0 && hidden < g.width * g.height / 2;
    }};
    const meant = named.length == 1 ? named : decks;
    const shown = meant.length > 0 && meant.every(inView);
    callDBus("{bus}", "/claudedeck", "org.claudedeck.Reports", "DeckShown", "{token}", shown);
}})();
"#
    )
}

/// The longest a notification waits for KWin to say whether the deck is in view.
const SHOWN_WAIT: Duration = Duration::from_millis(1200);
/// KWin's last answer, by the window asked about, and when it gave it.
type Answer = Option<(Option<String>, Instant, Option<bool>)>;
static SHOWN: Mutex<Answer> = Mutex::const_new(None);

/// Whether the deck window (the one titled `title`, if there are several) is in front of you:
/// on the current desktop and activity, not minimized, and not mostly covered by another
/// window. None: KWin didn't say. Several sessions finishing at once share one answer, so a
/// KWin that hangs holds them all up once, not one after another.
pub async fn deck_shown(title: Option<&str>) -> Option<bool> {
    let mut last = SHOWN.lock().await;
    if let Some((about, at, answer)) = &*last {
        if about.as_deref() == title && at.elapsed() < Duration::from_millis(500) {
            return *answer;
        }
    }
    let answer = tokio::time::timeout(SHOWN_WAIT, ask_shown(title)).await.ok().flatten();
    *last = Some((title.map(String::from), Instant::now(), answer));
    answer
}

async fn ask_shown(title: Option<&str>) -> Option<bool> {
    let conn = bus().await.ok()?;
    let name = conn.unique_name()?.to_string();
    let token = format!("t{}", SEQ.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel();
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(token.clone(), tx);
    let js = shown_script(&name, &token, title);
    // On its own, so that giving up on the answer still unloads the script.
    tokio::spawn(async move {
        let ran = run(js).await;
        if ran.is_ok() {
            tokio::time::sleep(SHOWN_WAIT).await;
        }
        // Not going to be answered any more (dropping it says so).
        WAITING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).remove(&token);
    });
    rx.await.ok()
}

/// Whether the screen is locked: whatever it shows, nobody is looking. No answer: no.
pub async fn screen_locked() -> bool {
    let ask = async {
        let conn = bus().await.ok()?;
        let name = Some("org.freedesktop.ScreenSaver");
        let reply = conn.call_method(name, "/org/freedesktop/ScreenSaver", name, "GetActive", &()).await.ok()?;
        reply.body().deserialize::<bool>().ok()
    };
    tokio::time::timeout(Duration::from_secs(1), ask).await.ok().flatten().unwrap_or(false)
}

/// The task-manager hover effect: every other window fades so `uuid` shows.
/// An empty list ends the highlight.
pub async fn highlight(uuids: &[String]) -> Result<()> {
    let list: Vec<String> = uuids
        .iter()
        .filter(|u| u.chars().all(|c| c.is_ascii_hexdigit() || "{}-".contains(c)))
        .map(|u| format!("'{u}'"))
        .collect();
    let arg = format!("@as [{}]", list.join(", "));
    gdbus(&[
        "--dest", "org.kde.KWin", "--object-path", "/org/kde/KWin/HighlightWindow",
        "--method", "org.kde.KWin.HighlightWindow.highlightWindows", &arg,
    ])
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_cannot_break_out_of_the_script() {
        let js = script(Mode::Activate, Some("say \"hi\"; }\nworkspace.x()"));
        assert!(js.contains(r#"const title = "say \"hi\"; }\nworkspace.x()";"#), "{js}");
        assert!(script(Mode::Toggle, None).contains(r#"const title = "";"#));
        assert!(shown_script(":1.2", "t1", None).contains(r#""DeckShown", "t1", shown"#));
    }
}

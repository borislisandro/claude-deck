//! Raising and highlighting the deck window through KWin. A KWin script runs
//! inside the compositor, so activation is never blocked by focus-stealing
//! prevention: it works from the panel, from a notification, from a shortcut.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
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

fn script(mode: Mode) -> String {
    let action = match mode {
        Mode::Activate => "w.minimized = false; workspace.activeWindow = w;",
        Mode::Toggle => "if (workspace.activeWindow === w && !w.minimized) { w.minimized = true; } else { w.minimized = false; workspace.activeWindow = w; }",
    };
    format!(
        r#"(function () {{
    const list = workspace.windowList ? workspace.windowList() : workspace.clientList();
    for (const w of list) {{
        if (w.resourceClass == "{APP_ID}" || w.resourceName == "{APP_ID}") {{
            {action}
            return;
        }}
    }}
}})();
"#
    )
}

async fn gdbus(args: &[&str]) -> Result<String> {
    // A hung KWin would otherwise hold each call (and the lock around it) for D-Bus's 25 s.
    let out = Command::new("gdbus")
        .args(["call", "--session", "--timeout", "3"])
        .args(args)
        .output()
        .await
        .context("gdbus not found")?;
    if !out.status.success() {
        anyhow::bail!("gdbus: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub async fn window(mode: Mode) -> Result<()> {
    run(script(mode)).await
}

/// Load, run and unload a one-off KWin script.
async fn run(js: String) -> Result<()> {
    let _guard = LOCK.lock().await;
    let name = format!("claude-deck-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
    let path = paths::runtime_dir().join(format!("{name}.js"));
    tokio::fs::write(&path, js).await?;
    let path_s = path.display().to_string();
    let loaded = gdbus(&[
        "--dest", "org.kde.KWin", "--object-path", "/Scripting",
        "--method", "org.kde.kwin.Scripting.loadScript", &path_s, &name,
    ])
    .await;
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
    // Give the script a moment to run before unloading it.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let _ = gdbus(&["--dest", "org.kde.KWin", "--object-path", "/Scripting", "--method", "org.kde.kwin.Scripting.unloadScript", &name]).await;
    let _ = tokio::fs::remove_file(&path).await;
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
/// least half of it (panels, notifications and the like don't count).
fn shown_script(bus: &str, token: &str) -> String {
    format!(
        r#"(function () {{
    const list = workspace.windowList ? workspace.windowList() : workspace.clientList();
    const isDeck = w => w.resourceClass == "{APP_ID}" || w.resourceName == "{APP_ID}";
    const desk = workspace.currentDesktop;
    const here = w => (w.onAllDesktops || (w.desktops ? w.desktops.indexOf(desk) >= 0 : (w.desktop == desk || w.desktop == -1)))
        && (!w.activities || w.activities.length == 0 || w.activities.indexOf(workspace.currentActivity) >= 0);
    let shown = false;
    const deck = list.find(isDeck);
    if (deck && !deck.minimized && here(deck)) {{
        const g = deck.frameGeometry;
        const order = workspace.stackingOrder;
        const at = order.indexOf(deck);
        let hidden = 0;
        for (const w of order.slice(at + 1)) {{
            if (isDeck(w) || w.minimized || !(w.normalWindow || w.dialog) || !here(w)) continue;
            const o = w.frameGeometry;
            const dx = Math.min(g.x + g.width, o.x + o.width) - Math.max(g.x, o.x);
            const dy = Math.min(g.y + g.height, o.y + o.height) - Math.max(g.y, o.y);
            if (dx > 0 && dy > 0) hidden = Math.max(hidden, dx * dy);
        }}
        shown = at >= 0 && g.width * g.height > 0 && hidden < g.width * g.height / 2;
    }}
    callDBus("{bus}", "/claudedeck", "org.claudedeck.Reports", "DeckShown", "{token}", shown);
}})();
"#
    )
}

/// Whether the deck window is in front of you: on the current desktop and activity, not
/// minimized, and not mostly covered by another window. None: KWin didn't say.
pub async fn deck_shown() -> Option<bool> {
    let conn = bus().await.ok()?;
    let name = conn.unique_name()?.to_string();
    let token = format!("t{}", SEQ.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel();
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(token.clone(), tx);
    let ran = run(shown_script(&name, &token)).await;
    let answer = match ran {
        Ok(()) => tokio::time::timeout(std::time::Duration::from_millis(1500), rx).await.ok().and_then(Result::ok),
        Err(_) => None,
    };
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).remove(&token);
    answer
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

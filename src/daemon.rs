//! The deck daemon: owns the session store, the deck's kitty process and the
//! socket that hooks, kitty and the panel talk to.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, mpsc, watch};

use crate::config::Config;
use crate::kwin::{self, Mode};
use crate::locked::Locked;
use crate::proto::{Placement, Request};
use crate::state::{Session, Status, Store, Transition};
use crate::{git, kitty, notify, now_ms, paths, usage};

const HOOK_EVENTS: &[&str] = &[
    "SessionStart", "SessionEnd", "UserPromptSubmit", "PreToolUse", "PostToolUse",
    "PostToolUseFailure", "PermissionRequest", "PermissionDenied", "Notification",
    "Stop", "StopFailure", "PreCompact", "SubagentStart", "SubagentStop", "Elicitation",
    "ElicitationResult",
];

struct Shared {
    store: Mutex<Store>,
    rev: watch::Sender<u64>,
    cfg: LiveConfig,
    /// Wakes the task that mirrors state into kitty (tab colors, workspace file).
    sync: Notify,
    /// A notification's Open action: the sid to jump to.
    open_tx: mpsc::UnboundedSender<String>,
    usage: Mutex<usage::Tracker>,
    /// The deck's kitty, while the deck is open.
    kitty_pid: Mutex<Option<u32>>,
    /// The deck is closing (or closed, or the daemon exiting): what its panes do now is
    /// the deck going away, not news, and its workspace is no longer saved.
    closing: AtomicBool,
    /// Counts decks opening and closing, so work that waited across one (a workspace
    /// save) can tell that the deck it was for is gone.
    epoch: AtomicU64,
    /// `stop`: exit once the deck has closed, whatever `keep_running` says.
    stopping: AtomicBool,
    /// Opening the deck, one at a time: two quick clicks must not start two kittys.
    deck_lock: tokio::sync::Mutex<()>,
    /// The Whisper model, kept loaded for voice prompts.
    stt: crate::voice::SttHost,
    /// The rails are narrowed to their glyphs (ctrl+shift+b), until toggled back.
    rail_compact: AtomicBool,
    /// The rail's width as you set it, in columns; 0: the config's.
    rail_width: std::sync::atomic::AtomicU16,
    demo: bool,
}

type Sh = Arc<Shared>;

impl Shared {
    /// The settings as the config file says now.
    fn cfg(&self) -> Config {
        self.cfg.get()
    }

    fn deck_open(&self) -> bool {
        self.kitty_pid.locked().is_some()
    }
}

/// The config file, read again whenever it changes: the daemon runs for days, and an
/// edit shouldn't wait for a restart.
struct LiveConfig(Mutex<(Config, Option<SystemTime>)>);

impl LiveConfig {
    fn load() -> LiveConfig {
        LiveConfig(Mutex::new((Config::load(), config_mtime())))
    }

    fn get(&self) -> Config {
        let mtime = config_mtime();
        let mut c = self.0.locked();
        if c.1 != mtime {
            *c = (Config::load(), mtime);
        }
        c.0.clone()
    }
}

fn config_mtime() -> Option<SystemTime> {
    std::fs::metadata(paths::config_file()).and_then(|m| m.modified()).ok()
}

/// One saved pane of the workspace.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct SavedSession {
    pub cwd: String,
    pub claude_session_id: Option<String>,
    pub project: String,
    /// Panes that shared a kitty tab share this number.
    pub group: u64,
    /// On a tab's first pane: how the tab was split, as kitty's splits tree
    /// ({h, bias, one, two}) with, at the leaves, each pane's place among the
    /// tab's saved panes (0 for this one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<Value>,
}

pub fn load_workspace() -> Vec<SavedSession> {
    std::fs::read_to_string(paths::workspace_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// How many closed workspaces are kept.
pub const HISTORY_LEN: usize = 10;

/// A workspace an earlier deck closed with.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ClosedWorkspace {
    /// When it was last saved (unix seconds): when that deck closed.
    pub closed_at: u64,
    pub sessions: Vec<SavedSession>,
}

/// The closed workspaces, newest first.
pub fn load_history() -> Vec<ClosedWorkspace> {
    std::fs::read_to_string(paths::workspace_history_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// A starting deck files the workspace the last one closed with into the history,
/// before its first session overwrites it. Picking a project instead of restoring
/// then loses nothing: the picker keeps offering the last few workspaces.
fn archive_workspace() {
    let saved = load_workspace();
    let closed_at = std::fs::metadata(paths::workspace_file())
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let history = push_history(load_history(), ClosedWorkspace { closed_at, sessions: saved });
    if let Ok(body) = serde_json::to_string_pretty(&history) {
        let _ = write_atomic(&paths::workspace_history_file(), body.as_bytes());
    }
}

/// The history with `ws` in front. A workspace of the same conversations as one
/// already kept (restored, then closed again) replaces it instead of adding a copy.
pub fn push_history(mut history: Vec<ClosedWorkspace>, ws: ClosedWorkspace) -> Vec<ClosedWorkspace> {
    if ws.sessions.is_empty() {
        return history;
    }
    let ident = |w: &ClosedWorkspace| {
        let mut v: Vec<(String, Option<String>)> = w.sessions.iter().map(|s| (s.cwd.clone(), s.claude_session_id.clone())).collect();
        v.sort();
        v
    };
    let id = ident(&ws);
    history.retain(|h| ident(h) != id);
    history.insert(0, ws);
    history.truncate(HISTORY_LEN);
    history
}

/// The `--settings` file every deck session runs with: `<exe> hook` on every event.
/// `user_statusline`: the status line command the user already has, which keeps being
/// shown (the deck's own only taps the usage numbers from it).
pub fn hook_settings_json(exe: &Path, user_statusline: Option<&str>) -> Value {
    let exe_q = sh_quote(&exe.display().to_string());
    let cmd = format!("{exe_q} hook");
    let mut hooks = serde_json::Map::new();
    for ev in HOOK_EVENTS {
        hooks.insert((*ev).to_string(), json!([{ "hooks": [{ "type": "command", "command": cmd, "timeout": 5 }] }]));
    }
    let mut statusline = format!("{exe_q} statusline");
    if let Some(user) = user_statusline {
        statusline.push_str(&format!(" --chain {}", sh_quote(user)));
    }
    json!({ "hooks": hooks, "statusLine": { "type": "command", "command": statusline } })
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The status line command in the user's own Claude settings, if any.
pub fn user_statusline() -> Option<String> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| paths::home().join(".claude"));
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).ok()?).ok()?;
    let sl = v.get("statusLine")?;
    (sl.get("type").and_then(Value::as_str) == Some("command")).then(|| sl.get("command")?.as_str().map(String::from))?
}

pub fn write_hook_settings() -> Result<PathBuf> {
    let path = paths::hook_settings();
    write_atomic(&path, serde_json::to_string_pretty(&hook_settings_json(&paths::self_exe(), user_statusline().as_deref()))?.as_bytes())?;
    Ok(path)
}

/// Write through a temporary file and a rename, so a reader (or a crash) never
/// sees half a file.
pub fn write_atomic(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Take the daemon's single-instance lock. None when another daemon holds it.
/// Two `claude-deck` started at once (a double-pressed Meta+C) would otherwise both
/// start a daemon, the second unlinking the first one's socket: two decks, one lost.
/// The kernel drops the lock when the process dies, however it dies.
pub fn acquire_lock(path: &Path) -> Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path).with_context(|| format!("open {}", path.display()))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(f));
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(err).with_context(|| format!("lock {}", path.display()))
    }
}

pub fn ensure_runtime_dir() -> Result<()> {
    let dir = paths::runtime_dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    std::fs::create_dir_all(paths::state_dir())?;
    Ok(())
}

/// What the deck's first pane runs when the deck starts: a session in `cwd` (the
/// project picker when there is none, or it is the home folder), or a session starting
/// on `prompt` (a voice prompt).
#[derive(Debug, Default, Clone)]
pub struct FirstPane {
    pub cwd: Option<PathBuf>,
    pub prompt: Option<String>,
    /// Extra `claude` arguments (the voice model).
    pub args: Vec<String>,
    /// The prompted session's id.
    pub sid: Option<String>,
    /// Start the deck minimized.
    pub minimized: bool,
}

impl FirstPane {
    /// The folder kitty starts in and the first pane's command.
    pub fn command(&self) -> (PathBuf, Vec<String>) {
        let exe = paths::self_exe().display().to_string();
        let dir = self.cwd.clone().unwrap_or_else(paths::home);
        let cmd = if let Some(p) = &self.prompt {
            prompted_session(p, &self.args, self.sid.as_deref())
        } else if self.cwd.as_deref().is_some_and(|c| c != paths::home()) {
            vec![exe, "run-session".into()]
        } else {
            vec![exe, "pick".into(), "--exec".into()]
        };
        (dir, cmd)
    }
}

/// The command of a pane that runs a session starting on `prompt`.
fn prompted_session(prompt: &str, args: &[String], sid: Option<&str>) -> Vec<String> {
    let mut cmd = vec![paths::self_exe().display().to_string(), "run-session".into()];
    if let Some(sid) = sid {
        cmd.extend(["--sid".into(), sid.into()]);
    }
    cmd.extend(["--prompt".into(), prompt.into(), "--".into()]);
    cmd.extend(args.iter().cloned());
    cmd
}

/// The daemon. Unless `background`, it opens the deck at once, its first pane as
/// `first_pane` says; in the background it waits to be asked (a click on the island,
/// Meta+C, a voice prompt). `adopt_kitty`: take over a running deck (an upgrade).
pub async fn run(demo: bool, adopt_kitty: Option<u32>, background: bool, first_pane: FirstPane) -> Result<()> {
    ensure_runtime_dir()?;
    // Held until the process exits.
    let Some(_lock) = acquire_lock(&paths::runtime_dir().join("daemon.lock"))? else {
        anyhow::bail!("claude-deck is already running");
    };
    let sock = paths::daemon_socket();
    if UnixStream::connect(&sock).await.is_ok() {
        anyhow::bail!("claude-deck is already running");
    }
    // The files kitty and Claude read, before anyone can ask for a deck (or an upgrade
    // can reload kitty from them): a daemon that answers has written them.
    write_hook_settings()?;
    kitty::write_config()?;
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).with_context(|| format!("bind {}", sock.display()))?;
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;

    let (open_tx, mut open_rx) = mpsc::unbounded_channel::<String>();
    // Revisions start at the clock, so a restarted daemon never goes backwards for
    // a panel still long-polling with the old revision. The long poll waits on the
    // channel, so it starts there too: at 0, a panel that knows nothing yet ("--since
    // 0") would wait for the first change, and a daemon waiting in the background
    // may not see one for hours (the island would say it isn't running meanwhile).
    let mut store = Store::default();
    store.rev = now_ms();
    let (rev_tx, _) = watch::channel(store.rev);
    if adopt_kitty.is_some() {
        // Taking over from the previous daemon: its sessions were handed over in a file.
        if let Ok(text) = std::fs::read_to_string(handoff_file()) {
            if let Ok(sessions) = serde_json::from_str::<Vec<Session>>(&text) {
                store.adopt(sessions);
            }
        }
        let _ = std::fs::remove_file(handoff_file());
    }
    let sh: Sh = Arc::new(Shared {
        store: Mutex::new(store),
        rev: rev_tx,
        cfg: LiveConfig::load(),
        sync: Notify::new(),
        open_tx,
        usage: Mutex::new(if demo { usage::Tracker::default() } else { usage::Tracker::load() }),
        kitty_pid: Mutex::new(None),
        // No deck yet; the demo's make-believe one is open from the start.
        closing: (!demo).into(),
        epoch: 0.into(),
        stopping: false.into(),
        deck_lock: tokio::sync::Mutex::new(()),
        stt: crate::voice::SttHost::default(),
        rail_compact: load_rail().1.into(),
        rail_width: load_rail().0.into(),
        demo,
    });
    write_state_file(&sh);
    // Whatever a previous daemon left on screen can no longer be clicked or withdrawn.
    notify::clear_leftovers();

    if demo {
        supervise("demo", sh.clone(), demo_loop);
    } else {
        if let Some(pid) = adopt_kitty {
            adopt_deck(&sh, pid).await;
        } else if !background {
            spawn_deck(&sh, first_pane)?;
        }
        supervise("sync", sh.clone(), sync_loop);
        supervise("interrupt", sh.clone(), interrupt_loop);
        supervise("model", sh.clone(), model_loop);
        supervise("focus", sh.clone(), focus_loop);
        supervise("background", sh.clone(), background_loop);
        supervise("layout", sh.clone(), layout_loop);
        warm_stt(&sh);
        supervise("stt", sh.clone(), stt_loop);
    }
    supervise("reminder", sh.clone(), reminder_loop);
    supervise("usage", sh.clone(), usage_loop);

    let sh_open = sh.clone();
    tokio::spawn(async move {
        while let Some(sid) = open_rx.recv().await {
            let _ = activate(&sh_open, &sid, true).await;
        }
    });

    let sh_sig = sh.clone();
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).unwrap();
        let mut int = signal(SignalKind::interrupt()).unwrap();
        tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
        save_workspace(&sh_sig);
        shutdown();
    });

    eprintln!("claude-deck daemon listening on {}", sock.display());
    if !demo {
        // A kitty the deck wasn't tested with: say so where you'd look when something's off.
        tokio::task::spawn_blocking(|| {
            if let Some((warn, msg)) = crate::kitty_version_warning() {
                eprintln!("kitty: {msg}{}", if warn { "" } else { " (the deck won't work)" });
            }
        });
    }
    loop {
        let (stream, _) = listener.accept().await?;
        let sh = sh.clone();
        tokio::spawn(async move {
            if let Err(e) = serve(sh, stream).await {
                // Fire-and-forget clients (the kitty watcher) hang up without reading.
                if !is_hangup(&e) {
                    eprintln!("client: {e:#}");
                }
            }
        });
    }
}

/// Keep the running deck an upgrade took over: pick up the new kitty config live,
/// follow its process, and give back what its sessions were owed.
async fn adopt_deck(sh: &Sh, pid: u32) {
    *sh.kitty_pid.locked() = Some(pid);
    sh.closing.store(false, SeqCst);
    let epoch = sh.epoch.fetch_add(1, SeqCst) + 1;
    let conf = paths::kitty_config_dir().join("kitty.conf").display().to_string();
    if let Err(e) = kitty::rc(&["load-config", &conf]).await {
        eprintln!("load-config: {e:#}");
    }
    let sh2 = sh.clone();
    tokio::spawn(async move {
        while Path::new(&format!("/proc/{pid}")).exists() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        eprintln!("adopted kitty {pid} exited");
        deck_gone(&sh2, epoch);
    });
    changed(sh, vec![]);
    // What waited on you at the upgrade gets its notification back, now with a daemon behind it.
    if sh.cfg().notify {
        let st = sh.store.locked();
        for s in st.sessions.iter().filter(|s| !s.seen && s.status.wants_attention()) {
            notify::session(s, &notify::label(s, &st.sessions), false, sh.open_tx.clone());
        }
    }
    let sids: Vec<String> = sh.store.locked().sessions.iter().map(|s| s.sid.clone()).collect();
    for sid in sids {
        spawn_model_refresh(sh, &sid);
    }
    spawn_tab_refresh(sh);
}

/// Start the deck's kitty, its first pane as `first` says.
fn spawn_deck(sh: &Sh, first: FirstPane) -> Result<()> {
    // Fresh hooks (the binary may have moved, your status line changed) for its sessions.
    if let Err(e) = write_hook_settings() {
        eprintln!("hook settings: {e:#}");
    }
    archive_workspace();
    let (dir, cmd) = first.command();
    let mut child = kitty::spawn(&dir, &cmd, first.minimized)?;
    *sh.kitty_pid.locked() = child.id();
    sh.closing.store(false, SeqCst);
    let epoch = sh.epoch.fetch_add(1, SeqCst) + 1;
    let sh2 = sh.clone();
    tokio::spawn(async move {
        let status = child.wait().await;
        eprintln!("kitty exited: {status:?}");
        deck_gone(&sh2, epoch);
    });
    // The island wakes up (the picker is open, no sessions yet).
    sh.store.locked().rev += 1;
    changed(sh, vec![]);
    Ok(())
}

/// Open the deck if it isn't open. True if it had to be started, with `first` as its
/// first pane; false if it was open already (the caller then does its own thing in it).
async fn ensure_deck(sh: &Sh, first: FirstPane) -> Result<bool> {
    if sh.demo {
        return Ok(false);
    }
    let _one_at_a_time = sh.deck_lock.lock().await;
    // A deck on its way out (quit a moment ago) is let go first: it can't be raised.
    for _ in 0..40 {
        if !sh.deck_open() || !sh.closing.load(SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if sh.deck_open() {
        return Ok(false);
    }
    if sh.stopping.load(SeqCst) {
        anyhow::bail!("claude-deck is stopping");
    }
    spawn_deck(sh, first)?;
    Ok(true)
}

/// The deck's kitty is gone. A daemon that keeps running forgets the deck's sessions
/// (the next deck files them into the workspace history) and waits, ready.
fn deck_gone(sh: &Sh, epoch: u64) {
    if sh.epoch.load(SeqCst) != epoch {
        return;
    }
    sh.closing.store(true, SeqCst);
    if sh.stopping.load(SeqCst) || !sh.cfg().keep_running {
        shutdown();
    }
    sh.epoch.fetch_add(1, SeqCst);
    *sh.kitty_pid.locked() = None;
    let sids = sh.store.locked().deck_closed();
    *LAYOUT.locked() = None;
    TREES.locked().clear();
    SAVED_TREES.locked().clear();
    let _ = std::fs::remove_file(paths::kitty_socket());
    for sid in &sids {
        notify::dismiss(sid);
    }
    changed(sh, vec![]);
    eprintln!("the deck closed; waiting in the background");
}

/// Save the workspace and close the deck's kitty (its exit does the rest).
async fn close_deck(sh: &Sh) {
    // The latest splits, resized since kitty last said.
    let _ = tokio::time::timeout(Duration::from_secs(2), refresh_tabs(sh)).await;
    save_workspace(sh);
    archive_workspace();
    sh.closing.store(true, SeqCst);
    if let Some(pid) = *sh.kitty_pid.locked() {
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    }
}

/// Load the Whisper model now, so the first voice prompt doesn't wait for it.
fn warm_stt(sh: &Sh) {
    let v = sh.cfg().voice;
    if !v.keep_loaded || !v.stt_command.is_empty() || !crate::voice::python().exists() {
        return;
    }
    let sh = sh.clone();
    tokio::spawn(async move {
        if let Err(e) = sh.stt.warm(&crate::voice::SttKey::of(&v)).await {
            eprintln!("voice: {e:#}");
        }
    });
}

/// The model kept loaded goes once the settings no longer want it kept (until then it
/// would hold its memory until the daemon restarts).
async fn stt_loop(sh: Sh) {
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    loop {
        tick.tick().await;
        let v = sh.cfg().voice;
        if !v.keep_loaded || !v.stt_command.is_empty() {
            sh.stt.unload();
        }
    }
}

/// Wait for a kitty that was just started to take remote control.
async fn wait_for_kitty() -> Result<()> {
    for _ in 0..100 {
        if kitty::rc(&["ls"]).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!("the deck's kitty did not start")
}

/// Every window id in `kitty @ ls` output, in its order.
pub fn windows_in_ls(ls: &str) -> Vec<u64> {
    let Ok(v) = serde_json::from_str::<Value>(ls) else { return vec![] };
    v.as_array()
        .into_iter()
        .flatten()
        .flat_map(|os| os["tabs"].as_array().into_iter().flatten())
        .flat_map(|t| t["windows"].as_array().into_iter().flatten())
        .filter_map(|w| w["id"].as_u64())
        .collect()
}

pub fn handoff_file() -> PathBuf {
    paths::runtime_dir().join("handoff.json")
}

/// The pid of the process listening on a Unix socket (the kernel's SO_PEERCRED): which
/// daemon and which kitty are *this* deck's, however many claude-decks run (a test
/// deck, `doctor --kitty`), where a search by command line could pick another's.
pub fn socket_owner(path: &std::path::Path) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let stream = std::os::unix::net::UnixStream::connect(path).ok()?;
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred and len are valid for the kernel to write the credentials into.
    let r = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len)
    };
    (r == 0 && cred.pid > 0).then_some(cred.pid as u32)
}

/// Run a background loop for as long as the daemon lives: if it panics, say so and
/// start it again, instead of leaving the deck without (say) its reminders until restart.
fn supervise<F, Fut>(name: &'static str, sh: Sh, make: F)
where
    F: Fn(Sh) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        loop {
            match tokio::spawn(make(sh.clone())).await {
                Ok(()) => return,
                Err(e) if e.is_panic() => {
                    eprintln!("the {name} loop panicked; restarting it");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(_) => return,
            }
        }
    });
}

fn shutdown() -> ! {
    for p in [paths::daemon_socket(), paths::kitty_socket(), paths::runtime_dir().join("state.json")] {
        let _ = std::fs::remove_file(p);
    }
    std::process::exit(0);
}

fn is_hangup(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe))
}

async fn serve(sh: Sh, stream: UnixStream) -> Result<()> {
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => handle(&sh, req).await.unwrap_or_else(|e| json!({ "error": format!("{e:#}") })),
            Err(e) => json!({ "error": format!("bad request: {e}") }),
        };
        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        // Fire-and-forget clients (hooks) may already be gone; that's fine.
        if w.write_all(out.as_bytes()).await.is_err() {
            break;
        }
    }
    Ok(())
}

/// Everything the panel needs to draw the island.
fn state_json(sh: &Sh) -> Value {
    let st = sh.store.locked();
    let c = st.counts();
    let focused = st.focused_sid();
    json!({
        // The deck is open. The daemon answering at all means it is ready in the background.
        "running": sh.demo || sh.deck_open(),
        "resident": true,
        "demo": sh.demo,
        "rev": st.rev,
        "now": now_ms(),
        "summary": st.summary(),
        "counts": { "working": c[0], "needs_you": c[1], "your_turn": c[2], "exited": c[3], "background": c[4] },
        "usage": sh.usage.locked().json(),
        "unseen": st.sessions.iter().filter(|s| !s.seen).count(),
        "focused_sid": focused,
        "sessions": st.sessions,
        // The deck's tabs (workspaces) left to right, each with its panes and its rail.
        "tabs": st.tabs,
        "focused_window": st.focused_window,
        // The session pane "this session" means while focus is on the rail or an overlay.
        "near_window": st.near_session_window(),
    })
}

/// A compact rail's width: a state glyph and a session number.
const RAIL_COMPACT: u16 = 6;
/// The widest a rail may be set.
const RAIL_MAX: u16 = 100;

/// The rails' width: narrow when compact, else as you set it, else the config's.
fn rail_width(compact: bool, set: u16, config: u16) -> u16 {
    if compact {
        RAIL_COMPACT
    } else if set > 0 {
        set.clamp(8, RAIL_MAX)
    } else {
        config.max(8)
    }
}

/// The width a `rail-width` request asks for, from the one in use now; 0 means the
/// config's again.
fn new_rail_width(now: u16, width: Option<u16>, delta: Option<i16>, reset: bool) -> u16 {
    if reset {
        return 0;
    }
    let want = match (width, delta) {
        (Some(w), _) => i32::from(w),
        (None, Some(d)) => i32::from(now) + i32::from(d),
        (None, None) => i32::from(now),
    };
    want.clamp(8, i32::from(RAIL_MAX)) as u16
}

/// The rail as you last left it: the width you set (0: the config's) and whether it's
/// narrowed to glyphs. Kept across restarts in rail.json.
fn load_rail() -> (u16, bool) {
    let v = std::fs::read_to_string(crate::paths::rail_file())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null);
    rail_from(&v)
}

fn rail_from(v: &Value) -> (u16, bool) {
    let width = v["width"].as_u64().map(|w| w.min(u64::from(RAIL_MAX)) as u16).unwrap_or(0);
    (width, v["compact"].as_bool().unwrap_or(false))
}

fn rail_json(width: u16, compact: bool) -> Option<Value> {
    let mut v = serde_json::Map::new();
    if width > 0 {
        v.insert("width".into(), json!(width));
    }
    if compact {
        v.insert("compact".into(), json!(true));
    }
    (!v.is_empty()).then_some(Value::Object(v))
}

fn save_rail(width: u16, compact: bool) {
    let path = crate::paths::rail_file();
    let Some(v) = rail_json(width, compact) else {
        let _ = std::fs::remove_file(path);
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, v.to_string());
}

/// The compact per-window state the kitty tab bar reads.
fn write_state_file(sh: &Sh) {
    let st = sh.store.locked();
    let windows: serde_json::Map<String, Value> = st
        .sessions
        .iter()
        .filter_map(|s| {
            s.kitty_window.map(|w| {
                (w.to_string(), json!({ "status": s.status, "seen": s.seen, "since": s.since, "index": s.index, "project": s.project, "title": s.title, "model": s.model, "branch": s.branch }))
            })
        })
        .collect();
    let focused = st.focused_window.filter(|w| st.by_window(*w).is_some()).or(st.last_session_window);
    let rev = st.rev;
    drop(st);
    let usage: serde_json::Map<String, Value> = sh
        .usage
        .locked()
        .json()
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.get("used")?.clone())))
        .collect();
    let rail = sh.cfg().rail;
    let width = rail_width(sh.rail_compact.load(SeqCst), sh.rail_width.load(SeqCst), rail.width);
    let body = json!({
        "rev": rev,
        "windows": windows,
        "focused": focused,
        "usage": usage,
        // The watcher keeps every tab's rail by this (see watcher.py).
        "rail": { "enabled": rail.enabled && !sh.demo, "width": width },
    })
    .to_string();
    let _ = write_atomic(&paths::runtime_dir().join("state.json"), body.as_bytes());
}

/// Publish a change: wake watchers, refresh kitty, announce transitions.
///
/// What is worth a notification: a session that starts waiting on you (needs you,
/// or finished) while you are not in front of the deck. In front of it the tab bar,
/// the island and the pane itself already say so, and a popup would be noise.
fn changed(sh: &Sh, transitions: Vec<Transition>) {
    let (rev, nothing_waiting) = {
        let st = sh.store.locked();
        (st.rev, !st.sessions.iter().any(|s| !s.seen && s.status.wants_attention()))
    };
    sh.rev.send_replace(rev);
    write_state_file(sh);
    sh.sync.notify_one();
    if nothing_waiting {
        notify::dismiss_digest();
    }
    let cfg = if transitions.is_empty() { None } else { Some(sh.cfg()) };
    for t in transitions {
        let cfg = cfg.as_ref().expect("loaded for transitions");
        let (session, all, in_deck, looking) = {
            let st = sh.store.locked();
            let session = st.get(&t.sid).cloned();
            let looking = session.as_ref().is_some_and(|s| st.looking_at(s));
            (session, st.sessions.clone(), st.user_in_deck(), looking)
        };
        let Some(s) = session else { continue };
        if t.to.wants_attention() && !t.seen {
            if in_deck {
                // An older notification for this session (it needed you, now it is done)
                // would be wrong by now. In the deck its tab says so: no new one.
                notify::dismiss(&t.sid);
            }
            let note = cfg.notify && !in_deck;
            let sound = cfg.sounds.then(|| if t.to == Status::NeedsYou { cfg.sound_needs_you.clone() } else { cfg.sound_your_turn.clone() });
            if !note && sound.is_none() {
                continue;
            }
            let (sh, label, to) = (sh.clone(), notify::label(&s, &all), t.to);
            tokio::spawn(async move {
                // Nothing for a session you have on screen: you can see it already.
                if on_screen(&sh, s.kitty_window).await {
                    return;
                }
                // Looking took a moment: you may have gone to it meanwhile.
                if !sh.store.locked().get(&s.sid).is_some_and(|now| now.status == to && !now.seen) {
                    return;
                }
                if note {
                    notify::session(&s, &label, false, sh.open_tx.clone());
                }
                if let Some(sound) = sound {
                    notify::sound(&sound);
                }
            });
        } else if t.to == Status::Exited && matches!(t.from, Status::Working | Status::NeedsYou) {
            notify::dismiss(&t.sid);
            if cfg.notify && !looking {
                announce_exit(sh, t.sid.clone());
            }
        } else if t.seen || t.to == Status::Working {
            notify::dismiss(&t.sid);
        }
    }
}

/// The sessions that began waiting on you (unseen) at or after `since`.
pub fn waiting_since(sessions: &[Session], since: u64) -> Vec<Session> {
    sessions.iter().filter(|s| !s.seen && s.status.wants_attention() && s.since >= since).cloned().collect()
}

/// Claude died under a session that was busy or waiting on you, and you were not there.
/// Deliberately slow: closing the deck closes every pane and Claude "exits" in each,
/// which is not news. By the time we look again, a closed pane or a quitting deck says so.
fn announce_exit(sh: &Sh, sid: String) {
    let sh = sh.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if sh.closing.load(SeqCst) {
            return;
        }
        let (session, all, looking) = {
            let st = sh.store.locked();
            let s = st.get(&sid).cloned();
            let looking = s.as_ref().is_some_and(|s| st.looking_at(s));
            (s, st.sessions.clone(), looking)
        };
        let Some(s) = session else { return };
        if s.status == Status::Exited && !looking {
            notify::crashed(&s, &notify::label(&s, &all), sh.open_tx.clone());
        }
    });
}

fn acked(sh: &Sh, sid: Option<String>) {
    if let Some(sid) = sid {
        notify::dismiss(&sid);
    }
    changed(sh, vec![]);
}

fn refresh_branch(sh: &Sh, sid: &str) {
    let cwd = sh.store.locked().get(sid).map(|s| s.cwd.clone());
    if let Some(cwd) = cwd {
        let branch = git::branch(Path::new(&cwd));
        sh.store.locked().set_branch(sid, branch);
    }
}

fn sid_for_window(sh: &Sh, win: u64) -> Option<String> {
    sh.store.locked().by_window(win).map(|s| s.sid.clone())
}

fn window_of(sh: &Sh, sid: &str) -> Option<u64> {
    sh.store.locked().get(sid).and_then(|s| s.kitty_window)
}

async fn activate(sh: &Sh, sid: &str, raise: bool) -> Result<Value> {
    let win = window_of(sh, sid).context("no such session")?;
    {
        let mut st = sh.store.locked();
        st.peeking = false;
    }
    let _ = kwin::highlight(&[]).await;
    kitty::kitten(&["focus", &win.to_string()]).await?;
    if raise {
        kwin::window(Mode::Activate).await?;
    }
    // Jumping to a session is looking at it.
    let did = sh.store.locked().ack_sid(sid);
    if did {
        acked(sh, Some(sid.to_string()));
    }
    Ok(json!({ "ok": true }))
}

/// `near_last`: the new pane goes beside the session you were last in (the focused
/// pane may be the rail), and starts in its folder unless `cwd` says otherwise.
async fn new_session(sh: &Sh, cwd: Option<String>, placement: Placement, pick: bool, near_last: bool) -> Result<Value> {
    let exe = paths::self_exe().display().to_string();
    let (near, near_cwd) = {
        let st = sh.store.locked();
        let near = if near_last { st.near_session_window() } else { st.focused_window };
        (near, near.and_then(|w| st.by_window(w)).map(|s| s.cwd.clone()))
    };
    let cwd = cwd.or(near_cwd.filter(|_| near_last)).unwrap_or_else(|| paths::home().display().to_string());
    let cmd: Vec<String> = if pick { vec![exe, "pick".into(), "--exec".into()] } else { vec![exe, "run-session".into()] };
    let win = kitty::launch(placement, &cwd, &cmd, near, false).await?;
    Ok(json!({ "ok": true, "kitty_window": win }))
}

async fn handle(sh: &Sh, req: Request) -> Result<Value> {
    let now = now_ms();
    match req {
        Request::Hook { sid, kitty_window, payload, claude_pid } => {
            let event = payload.get("hook_event_name").and_then(Value::as_str).unwrap_or("").to_string();
            // Whether the turn that ends leaves work running decides between red and purple.
            let shells = (event == "Stop")
                .then(|| claude_pid.or_else(|| sh.store.locked().get(&sid).and_then(|s| s.claude_pid)))
                .flatten()
                .map(crate::procs::background_shells);
            let t = {
                let mut st = sh.store.locked();
                if let Some(shells) = shells {
                    st.set_shells(&sid, shells);
                }
                let t = st.apply_hook(&sid, kitty_window, &payload, now);
                if let Some(pid) = claude_pid {
                    st.set_claude_pid(&sid, pid);
                }
                t
            };
            if matches!(event.as_str(), "SessionStart" | "Stop" | "UserPromptSubmit") {
                refresh_branch(sh, &sid);
            }
            // Each reply records its model; that also catches a /model switch.
            if matches!(event.as_str(), "Stop" | "StopFailure" | "SessionStart") {
                spawn_model_refresh(sh, &sid);
            }
            changed(sh, t.into_iter().collect());
            Ok(json!({ "ok": true }))
        }
        Request::Usage { limits } => {
            let moved = {
                let mut t = sh.usage.locked();
                let moved = usage::parse(&limits).into_iter().fold(false, |m, (k, w)| t.observe(k, w, now) | m);
                if moved && !sh.demo {
                    t.save();
                }
                moved
            };
            if moved {
                usage_changed(sh);
            }
            Ok(json!({ "ok": true }))
        }
        Request::Register { sid, kitty_window, cwd } => {
            sh.store.locked().register(&sid, kitty_window, &cwd, now);
            refresh_branch(sh, &sid);
            changed(sh, vec![]);
            spawn_tab_refresh(sh);
            Ok(json!({ "ok": true, "settings": paths::hook_settings() }))
        }
        Request::Exited { sid, code } => {
            let t = sh.store.locked().exited(&sid, code, now);
            changed(sh, t.into_iter().collect());
            let claude_id = sh.store.locked().get(&sid).and_then(|s| s.claude_session_id.clone());
            Ok(json!({ "ok": true, "claude_session_id": claude_id }))
        }
        Request::Focus { kitty_window, focused } => {
            let sid = sid_for_window(sh, kitty_window);
            let (did_ack, moved) = {
                let mut st = sh.store.locked();
                st.expire_peek(now);
                let (rev, before) = (st.rev, st.focused_sid().map(String::from));
                st.focus_changed(kitty_window, focused);
                (st.rev != rev, st.focused_sid() != before.as_deref())
            };
            if did_ack {
                acked(sh, sid);
            } else if moved {
                // Focus alone changes "focused_sid" for the panel. Focus moving between
                // shells and pickers changes nothing it shows, so it isn't woken for that.
                sh.store.locked().rev += 1;
                changed(sh, vec![]);
            }
            Ok(json!({ "ok": true }))
        }
        Request::Closed { kitty_window } => {
            let removed = sh.store.locked().window_closed(kitty_window);
            if let Some(s) = removed {
                notify::dismiss(&s.sid);
                changed(sh, vec![]);
            }
            Ok(json!({ "ok": true }))
        }
        Request::Order { windows, tabs, titles } => {
            // The watcher sends this on every change and again every few seconds (so a
            // daemon that just started learns the tabs): only a change costs anything.
            let (moved, renamed) = {
                let mut st = sh.store.locked();
                let moved = !tabs.is_empty() && st.tabs != tabs;
                if moved {
                    st.tabs = tabs;
                    st.rev += 1;
                }
                (moved, st.set_titles(&titles))
            };
            let reordered = sh.store.locked().set_order(windows);
            if moved || renamed || reordered {
                changed(sh, vec![]);
            }
            if moved || reordered {
                // Something moved in kitty; find out which tab each pane is in now.
                spawn_tab_refresh(sh);
            }
            Ok(json!({ "ok": true }))
        }
        Request::State => Ok(state_json(sh)),
        Request::Watch { since } => {
            let mut rx = sh.rev.subscribe();
            if *rx.borrow() <= since {
                let _ = tokio::time::timeout(Duration::from_secs(25), rx.wait_for(|r| *r > since)).await;
            }
            Ok(state_json(sh))
        }
        Request::Tail { sid, lines } => {
            let win = window_of(sh, &sid).context("no such session")?;
            let lines = if sh.demo { demo_tail(&sid) } else { kitty::tail(win, lines.clamp(1, 40)).await? };
            Ok(json!({ "ok": true, "lines": lines }))
        }
        Request::Open { cwd } => {
            let cwd = cwd.filter(|c| Path::new(c) != paths::home());
            if ensure_deck(sh, FirstPane { cwd: cwd.clone().map(PathBuf::from), ..FirstPane::default() }).await? {
                return Ok(json!({ "ok": true }));
            }
            if let Some(cwd) = cwd {
                let existing = sh.store.locked().sessions.iter().find(|s| s.cwd == cwd).map(|s| s.sid.clone());
                match existing {
                    Some(sid) => return activate(sh, &sid, true).await,
                    None => {
                        new_session(sh, Some(cwd), Placement::Tab, false, false).await?;
                    }
                }
            }
            kwin::window(Mode::Activate).await?;
            Ok(json!({ "ok": true }))
        }
        Request::Toggle => {
            if ensure_deck(sh, FirstPane::default()).await? {
                return Ok(json!({ "ok": true }));
            }
            kwin::window(Mode::Toggle).await?;
            Ok(json!({ "ok": true }))
        }
        Request::New { cwd, placement, pick, near_last } => {
            // No deck: it opens with this session (or the picker) as its first pane.
            let first = FirstPane { cwd: if pick { None } else { cwd.clone().map(PathBuf::from) }, ..FirstPane::default() };
            if ensure_deck(sh, first).await? {
                return Ok(json!({ "ok": true }));
            }
            let r = new_session(sh, cwd, placement, pick, near_last).await?;
            kwin::window(Mode::Activate).await?;
            Ok(r)
        }
        Request::RailFocus => {
            // From a session: into its tab's rail. From the rail: back to the session.
            let (rail, back) = {
                let st = sh.store.locked();
                let here = st.focused_window.or(st.last_session_window);
                let rail = here.and_then(|w| st.rail_of(w));
                let on_rail = rail.is_some() && rail == st.focused_window;
                (rail, on_rail.then(|| st.near_session_window()).flatten())
            };
            match (rail, back) {
                (_, Some(win)) => kitty::kitten(&["focus", &win.to_string()]).await?,
                (Some(rail), None) => kitty::kitten(&["focus", &rail.to_string()]).await?,
                (None, None) => return Ok(json!({ "ok": false, "reason": "this tab has no rail" })),
            };
            Ok(json!({ "ok": true }))
        }
        Request::Activate { sid, raise } => activate(sh, &sid, raise).await,
        Request::Goto { index } => {
            let sid = sh.store.locked().sessions.iter().find(|s| s.index == index).map(|s| s.sid.clone());
            match sid {
                Some(sid) => activate(sh, &sid, false).await,
                None => Ok(json!({ "ok": false })),
            }
        }
        Request::Peek { sid, uuid } => {
            let win = window_of(sh, &sid).context("no such session")?;
            // Before the kitten runs: the focus changes it causes must not count as looking.
            sh.store.locked().start_peek(now);
            if let Err(e) = kitty::kitten(&["peek", &win.to_string()]).await {
                sh.store.locked().peeking = false;
                return Err(e);
            }
            if let Some(u) = uuid {
                let _ = kwin::highlight(&[u]).await;
            }
            Ok(json!({ "ok": true }))
        }
        Request::Unpeek => {
            let was = std::mem::replace(&mut sh.store.locked().peeking, false);
            if was {
                let _ = kwin::highlight(&[]).await;
                kitty::kitten(&["unpeek"]).await?;
            }
            Ok(json!({ "ok": true }))
        }
        Request::Ack { sid } => {
            if sh.store.locked().ack_sid(&sid) {
                acked(sh, Some(sid));
            }
            Ok(json!({ "ok": true }))
        }
        Request::NextWaiting { raise } => {
            let sid = sh.store.locked().next_waiting().map(|s| s.sid.clone());
            match sid {
                Some(sid) => activate(sh, &sid, raise).await,
                None => {
                    if raise && !ensure_deck(sh, FirstPane::default()).await? {
                        kwin::window(Mode::Activate).await?;
                    }
                    Ok(json!({ "ok": false, "reason": "nothing is waiting" }))
                }
            }
        }
        Request::Tile | Request::Untile => {
            let tile = matches!(req, Request::Tile);
            let wins: Vec<String> = sh.store.locked().sessions.iter().filter_map(|s| s.kitty_window).map(|w| w.to_string()).collect();
            let mut args = vec![if tile { "tile" } else { "untile" }];
            args.extend(wins.iter().map(String::as_str));
            kitty::kitten(&args).await?;
            Ok(json!({ "ok": true }))
        }
        Request::UntileTab { tab } => {
            // Every pane but the first into a tab of its own, through public remote
            // control; the kitten when the watcher hasn't said what the tab holds.
            let panes = sh.store.locked().tabs.iter().find(|t| t.id == tab).map(|t| t.windows.clone());
            match panes {
                Some(panes) => {
                    for w in panes.iter().skip(1) {
                        kitty::rc(&["detach-window", &format!("--match=id:{w}"), "--target-tab=new"]).await?;
                    }
                }
                None => {
                    kitty::kitten(&["untile-tab", &tab.to_string()]).await?;
                }
            }
            spawn_tab_refresh(sh);
            Ok(json!({ "ok": true }))
        }
        Request::Place { sid, next_to, side } => {
            let win = window_of(sh, &sid).context("no such session")?;
            match next_to {
                Some(dest) => {
                    let side = side.unwrap_or(crate::proto::Side::Right).as_str();
                    kitty::kitten(&["place", &win.to_string(), &dest.to_string(), side]).await?;
                }
                None => to_own_tab(sh, win).await?,
            }
            spawn_tab_refresh(sh);
            Ok(json!({ "ok": true }))
        }
        Request::RailWidth { width, delta, reset } => {
            let now = {
                let rail = sh.cfg().rail;
                rail_width(false, sh.rail_width.load(SeqCst), rail.width)
            };
            let set = new_rail_width(now, width, delta, reset);
            sh.rail_width.store(set, SeqCst);
            sh.rail_compact.store(false, SeqCst);
            save_rail(set, false);
            sh.store.locked().rev += 1;
            changed(sh, vec![]);
            let rail = sh.cfg().rail;
            Ok(json!({ "ok": true, "width": rail_width(false, set, rail.width) }))
        }
        Request::RailCompact => {
            let compact = !sh.rail_compact.fetch_xor(true, SeqCst);
            save_rail(sh.rail_width.load(SeqCst), compact);
            sh.store.locked().rev += 1;
            changed(sh, vec![]);
            Ok(json!({ "ok": true, "compact": sh.rail_compact.load(SeqCst) }))
        }
        Request::Layout { name } => {
            let tab = {
                let st = sh.store.locked();
                st.near_session_window().or(st.focused_window).and_then(|w| st.tab_of(w)).map(|(_, t)| t.id)
            };
            let tab = tab.map(|t| t.to_string()).unwrap_or_default();
            let out = if name == "equalize" {
                kitty::kitten(&["equalize", &tab]).await?
            } else {
                kitty::kitten(&["preset", &name, &tab]).await?
            };
            if out.starts_with("error") || out == "missing" {
                anyhow::bail!("layout {name}: {out}");
            }
            spawn_tab_refresh(sh);
            Ok(json!({ "ok": true, "layout": out }))
        }
        Request::MoveTo { sid, window, workspace } => {
            let (win, target) = {
                let st = sh.store.locked();
                let pane = window.filter(|w| st.tabs.iter().any(|t| t.windows.contains(w)));
                let win = match &sid {
                    Some(sid) => st.get(sid).and_then(|s| s.kitty_window),
                    None => pane.or_else(|| st.near_session_window()),
                }
                .context("no session to move")?;
                (win, st.move_target(win, workspace))
            };
            match target {
                Err(()) => return Ok(json!({ "ok": false, "reason": "it is in that workspace already" })),
                Ok(Some(dest)) => {
                    kitty::kitten(&["place", &win.to_string(), &dest.to_string(), "right"]).await?;
                }
                Ok(None) => to_own_tab(sh, win).await?,
            }
            spawn_tab_refresh(sh);
            Ok(json!({ "ok": true }))
        }
        Request::GotoWorkspace { n } => {
            let win = {
                let st = sh.store.locked();
                let tab = (n as usize).checked_sub(1).and_then(|i| st.tabs.get(i)).context("no such workspace")?;
                let last = st.last_session_window.filter(|w| tab.windows.contains(w));
                last.or_else(|| tab.windows.first().copied()).context("that workspace is empty")?
            };
            kitty::kitten(&["focus", &win.to_string()]).await?;
            let sid = sid_for_window(sh, win);
            if let Some(sid) = sid {
                if sh.store.locked().ack_sid(&sid) {
                    acked(sh, Some(sid));
                }
            }
            Ok(json!({ "ok": true }))
        }
        Request::PopOut => {
            let tab = {
                let st = sh.store.locked();
                st.near_session_window().or(st.focused_window).and_then(|w| st.tab_of(w)).map(|(_, t)| t.id)
            };
            let tab = tab.context("no workspace to move out")?;
            // Public remote control: the tab, its rail and its splits, into a new OS window.
            kitty::rc(&["detach-tab", &format!("--match=id:{tab}")]).await?;
            spawn_tab_refresh(sh);
            Ok(json!({ "ok": true }))
        }
        Request::Resize { a, b, bias } => {
            if !(0.0..=1.0).contains(&bias) {
                anyhow::bail!("the share must be between 0 and 1");
            }
            let out = kitty::kitten(&["resize", &a.to_string(), &b.to_string(), &format!("{bias:.4}")]).await?;
            if out.trim() != "ok" {
                anyhow::bail!("kitty could not resize: {}", out.trim());
            }
            spawn_tab_refresh(sh);
            Ok(json!({ "ok": true }))
        }
        Request::Panes => {
            if sh.demo {
                return Ok(json!({ "ok": true, "tabs": [] }));
            }
            let out = kitty::kitten(&["panes"]).await?;
            let tabs: Value = serde_json::from_str(&out).context("bad panes output from kitty")?;
            Ok(json!({ "ok": true, "tabs": tabs }))
        }
        Request::Close { sid, force } => {
            let (win, status) = {
                let st = sh.store.locked();
                let s = st.get(&sid).context("no such session")?;
                (s.kitty_window.context("session has no pane")?, s.status)
            };
            close_window(win, if force { Status::Exited } else { status }).await
        }
        Request::CloseTab { tab } => {
            kitty::rc(&["close-tab", &format!("--match=id:{tab}")]).await?;
            Ok(json!({ "ok": true }))
        }
        Request::CloseWindow { kitty_window } => {
            // The close key (F7, Ctrl+Shift+W): always ask, Enter confirms.
            let (busy, name) = {
                let st = sh.store.locked();
                match st.by_window(kitty_window) {
                    Some(s) => (matches!(s.status, Status::Working | Status::Background), format!("#{} {}", s.index, s.project)),
                    None => (false, String::new()),
                }
            };
            let mode = if busy { "ask-working" } else { "ask" };
            kitty::kitten(&["close", &kitty_window.to_string(), mode, &name]).await?;
            Ok(json!({ "ok": true }))
        }
        Request::Interrupt { sid } => {
            let win = window_of(sh, &sid).context("no such session")?;
            kitty::rc(&["send-key", &format!("--match=id:{win}"), "escape"]).await?;
            Ok(json!({ "ok": true }))
        }
        Request::Reply { sid } => {
            if sh.demo {
                return Ok(json!({ "ok": true, "text": demo_reply(&sid) }));
            }
            let path = sh.store.locked().get(&sid).context("no such session")?.transcript_path.clone();
            let text = match path {
                Some(p) => tokio::task::spawn_blocking(move || transcript_last_reply(Path::new(&p))).await?.unwrap_or_default(),
                None => String::new(),
            };
            Ok(json!({ "ok": true, "text": text }))
        }
        Request::Send { sid, text } => {
            let (win, status) = {
                let st = sh.store.locked();
                let s = st.get(&sid).context("no such session")?;
                (s.kitty_window.context("the session has no pane")?, s.status)
            };
            check_sendable(status, &text)?;
            kitty::type_prompt(win, text.trim()).await?;
            // Answering a session is looking at it.
            if sh.store.locked().ack_sid(&sid) {
                acked(sh, Some(sid));
            }
            Ok(json!({ "ok": true }))
        }
        Request::Digest { since } => {
            // Only what began waiting while you were away: a session that has been red since
            // this morning is not news every time a video leaves fullscreen.
            let (waiting, all): (Vec<Session>, Vec<Session>) = {
                let st = sh.store.locked();
                (waiting_since(&st.sessions, since), st.sessions.clone())
            };
            let n = waiting.len();
            if sh.cfg().notify {
                notify::digest(&waiting, &all, sh.open_tx.clone());
            }
            Ok(json!({ "ok": true, "waiting": n }))
        }
        Request::Restore { index } => restore(sh, index).await,
        Request::Launch {
            cwd,
            prompt,
            args,
            raise,
            sid,
        } => {
            if sh.demo {
                anyhow::bail!("not in the demo");
            }
            // No deck: it starts with this session, minimized unless it is to be raised.
            let first = FirstPane {
                cwd: Some(PathBuf::from(&cwd)),
                prompt: Some(prompt.clone()),
                args: args.clone(),
                sid: sid.clone(),
                minimized: !raise,
            };
            if ensure_deck(sh, first).await? {
                return Ok(json!({ "ok": true }));
            }
            let cmd = prompted_session(&prompt, &args, sid.as_deref());
            let win = kitty::launch(Placement::Tab, &cwd, &cmd, None, !raise).await?;
            if raise {
                kwin::window(Mode::Activate).await?;
            }
            Ok(json!({ "ok": true, "kitty_window": win }))
        }
        Request::AskQuit => {
            if sh.demo || !sh.deck_open() {
                return Ok(json!({ "ok": true }));
            }
            // kitty's quit, which the watcher turns into the deck's own dialog (or, should
            // that hook be missing, kitty's prompt): the window comes up to show it.
            kwin::window(Mode::Activate).await?;
            kitty::rc(&["action", "quit"]).await?;
            Ok(json!({ "ok": true }))
        }
        Request::Quit | Request::Stop => {
            let stop = matches!(req, Request::Stop);
            if stop {
                sh.stopping.store(true, SeqCst);
            }
            if sh.demo || !sh.deck_open() {
                // Nothing to close. Without a deck the daemon stays only to keep running.
                if stop || sh.demo || !sh.cfg().keep_running {
                    tokio::spawn(async {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        shutdown();
                    });
                }
                return Ok(json!({ "ok": true }));
            }
            close_deck(sh).await;
            if stop {
                // kitty's exit ends the daemon; should kitty hang, it ends anyway.
                tokio::spawn(async {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    shutdown();
                });
            }
            Ok(json!({ "ok": true }))
        }
        Request::SttWarm { model, language, device } => {
            if sh.demo || !sh.cfg().voice.keep_loaded {
                anyhow::bail!("the deck doesn't keep the speech model loaded");
            }
            sh.stt.warm(&crate::voice::SttKey { model, language, device }).await?;
            Ok(json!({ "ok": true }))
        }
        Request::Transcribe { wav, hint, model, language, device } => {
            let key = crate::voice::SttKey { model, language, device };
            let text = sh.stt.transcribe(&key, Path::new(&wav), &hint).await?;
            Ok(json!({ "ok": true, "text": text }))
        }
    }
}

/// Move a pane out into a tab of its own (nothing if it's alone in its tab already),
/// through kitty's public remote control; the kitten only if that fails.
async fn to_own_tab(sh: &Sh, win: u64) -> Result<()> {
    let alone = sh.store.locked().tab_of(win).is_some_and(|(_, t)| t.windows.len() < 2);
    if alone {
        return Ok(());
    }
    let r = kitty::rc(&["detach-window", &format!("--match=id:{win}"), "--target-tab=new"]).await;
    if let Err(e) = r {
        eprintln!("detach-window: {e:#}; asking the kitten");
        kitty::kitten(&["place", &win.to_string(), "tab"]).await?;
    }
    Ok(())
}

async fn close_window(win: u64, status: Status) -> Result<Value> {
    // Closing the pane also stops what Claude left running in the background.
    let st = if matches!(status, Status::Working | Status::Background) { "working" } else { "idle" };
    kitty::kitten(&["close", &win.to_string(), st]).await?;
    Ok(json!({ "ok": true }))
}

/// Reopen a closed workspace (`index` 0: the one the last deck closed with): each
/// saved tab again, its panes split as they were, each resuming its Claude conversation.
async fn restore(sh: &Sh, index: usize) -> Result<Value> {
    // With the deck closed it opens on the picker, which the restored tabs then replace.
    let picker = if ensure_deck(sh, FirstPane::default()).await? {
        wait_for_kitty().await?;
        kitty::rc(&["ls"]).await.ok().and_then(|ls| windows_in_ls(&ls).first().copied())
    } else {
        None
    };
    let r = restore_into_deck(sh, index).await;
    if let (Some(win), Ok(v)) = (picker, &r) {
        if v["opened"].as_u64().unwrap_or(0) > 0 {
            let _ = kitty::rc(&["close-window", &format!("--match=id:{win}")]).await;
        }
    }
    r
}

async fn restore_into_deck(sh: &Sh, index: usize) -> Result<Value> {
    let Some(saved) = load_history().into_iter().nth(index).map(|w| w.sessions) else {
        return Ok(json!({ "ok": false, "reason": "no saved workspace" }));
    };
    let saved = {
        let st = sh.store.locked();
        still_closed(&saved, &st.sessions)
    };
    if saved.is_empty() {
        return Ok(json!({ "ok": false, "reason": "the saved workspace is already open" }));
    }
    let exe = paths::self_exe().display().to_string();
    let mut opened = 0;
    for tab in saved_tabs(&saved) {
        // Every pane of the tab first (side by side), then the tab is split as saved.
        let mut wins: Vec<Option<u64>> = Vec::with_capacity(tab.len());
        let mut last_win: Option<u64> = None;
        for s in &tab {
            let mut cmd = vec![exe.clone(), "run-session".into()];
            if let Some(id) = &s.claude_session_id {
                cmd.extend(["--resume".into(), id.clone()]);
            }
            let placement = if last_win.is_some() { Placement::Vsplit } else { Placement::Tab };
            match kitty::launch(placement, &s.cwd, &cmd, last_win, false).await {
                Ok(w) => {
                    last_win = Some(w);
                    wins.push(Some(w));
                    opened += 1;
                }
                Err(e) => {
                    eprintln!("restore {}: {e:#}", s.cwd);
                    wins.push(None);
                }
            }
        }
        if let Some(tree) = tab.first().and_then(|s| s.split.as_ref()).and_then(|t| tree_to_windows(t, &wins)) {
            if let Err(e) = kitty::kitten(&["arrange", &tree.to_string()]).await {
                eprintln!("restore: arranging a tab: {e:#}");
            }
        }
    }
    Ok(json!({ "ok": true, "opened": opened }))
}

/// The saved panes by tab, in the order each tab first appears. The split tree
/// was saved on a tab's first pane; it stays there.
fn saved_tabs(saved: &[SavedSession]) -> Vec<Vec<SavedSession>> {
    let mut tabs: Vec<Vec<SavedSession>> = vec![];
    for s in saved {
        match tabs.iter_mut().find(|t| t[0].group == s.group) {
            Some(t) => t.push(s.clone()),
            None => tabs.push(vec![s.clone()]),
        }
    }
    tabs
}

/// Map a tree's leaves through `f`; a leaf mapped to None drops out and its sibling
/// takes its place. None if nothing is left.
fn map_tree(t: &Value, f: &dyn Fn(u64) -> Option<u64>) -> Option<Value> {
    if let Some(leaf) = t.as_u64() {
        return f(leaf).map(Value::from);
    }
    let one = t.get("one").and_then(|n| map_tree(n, f));
    let two = t.get("two").and_then(|n| map_tree(n, f));
    match (one, two) {
        (Some(one), Some(two)) => Some(json!({
            "h": t.get("h").and_then(Value::as_bool).unwrap_or(true),
            "bias": t.get("bias").and_then(Value::as_f64).unwrap_or(0.5),
            "one": one,
            "two": two,
        })),
        (one, two) => one.or(two),
    }
}

/// A saved tree (pane places at the leaves) with the restored windows at the
/// leaves instead. None when there is nothing to split (fewer than two panes).
fn tree_to_windows(tree: &Value, wins: &[Option<u64>]) -> Option<Value> {
    let t = map_tree(tree, &|i| wins.get(i as usize).copied().flatten())?;
    t.is_object().then_some(t)
}

/// The saved panes that aren't open right now. Restoring twice (Ctrl+Shift+R, the
/// panel menu) would otherwise resume each conversation in a second pane, two
/// Claudes writing one transcript.
pub fn still_closed(saved: &[SavedSession], open: &[Session]) -> Vec<SavedSession> {
    let ids: HashSet<&str> = open.iter().filter_map(|s| s.claude_session_id.as_deref()).collect();
    let cwds: HashSet<&str> = open.iter().map(|s| s.cwd.as_str()).collect();
    saved
        .iter()
        .filter(|s| match &s.claude_session_id {
            Some(id) => !ids.contains(id.as_str()),
            // Never prompted: nothing to resume, only a folder; one session there is enough.
            None => !cwds.contains(s.cwd.as_str()),
        })
        .cloned()
        .collect()
}

fn save_workspace(sh: &Sh) {
    // With no deck there is nothing to save, and an empty list would wipe the last one.
    if sh.demo || !sh.deck_open() {
        return;
    }
    let layout = LAYOUT.locked().clone().unwrap_or_default();
    let trees = TREES.locked().clone();
    let st = sh.store.locked();
    let mut saved: Vec<SavedSession> = st
        .sessions
        .iter()
        .filter(|s| s.status != Status::Exited)
        .map(|s| {
            // Panes in one kitty tab share their tab id; unknown panes get a tab of their own.
            let group = s.kitty_window.and_then(|w| layout.get(&w).copied()).unwrap_or(s.index as u64 + 10_000);
            SavedSession { cwd: s.cwd.clone(), claude_session_id: s.claude_session_id.clone(), project: s.project.clone(), group, split: None }
        })
        .collect();
    let windows: Vec<Option<u64>> = st.sessions.iter().filter(|s| s.status != Status::Exited).map(|s| s.kitty_window).collect();
    drop(st);
    attach_splits(&mut saved, &windows, &trees);
    *SAVED_TREES.locked() = trees;
    if let Ok(body) = serde_json::to_string_pretty(&saved) {
        let _ = write_atomic(&paths::workspace_file(), body.as_bytes());
    }
}

/// Put each tab's split tree on its first saved pane, its leaves turned from kitty
/// windows into places among the tab's saved panes. `windows[i]` is `saved[i]`'s pane.
/// A tree with panes the workspace doesn't save (a plain shell) is left out: the
/// tab then comes back side by side, as before trees were saved.
pub fn attach_splits(saved: &mut [SavedSession], windows: &[Option<u64>], trees: &BTreeMap<u64, Value>) {
    let tabs: Vec<u64> = {
        let mut seen = vec![];
        for s in saved.iter() {
            if !seen.contains(&s.group) {
                seen.push(s.group);
            }
        }
        seen
    };
    for group in tabs {
        let members: Vec<usize> = (0..saved.len()).filter(|&i| saved[i].group == group).collect();
        if members.len() < 2 {
            continue;
        }
        let Some(tree) = trees.get(&group) else { continue };
        let place: HashMap<u64, u64> = members
            .iter()
            .enumerate()
            .filter_map(|(k, &i)| Some((windows.get(i).copied().flatten()?, k as u64)))
            .collect();
        let mut leaves = vec![];
        tree_leaves(tree, &mut leaves);
        if leaves.len() != members.len() || leaves.iter().any(|w| !place.contains_key(w)) {
            continue;
        }
        saved[members[0]].split = map_tree(tree, &|w| place.get(&w).copied());
    }
}

fn tree_leaves(t: &Value, out: &mut Vec<u64>) {
    if let Some(leaf) = t.as_u64() {
        out.push(leaf);
    } else {
        for k in ["one", "two"] {
            if let Some(n) = t.get(k) {
                tree_leaves(n, out);
            }
        }
    }
}

/// kitty window id -> tab id, as last read from kitty.
static LAYOUT: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);
/// kitty tab id -> its splits tree (window ids at the leaves), as last read from kitty.
static TREES: Mutex<BTreeMap<u64, Value>> = Mutex::new(BTreeMap::new());

/// Ask kitty which tab every pane is in and how each tab is split, and group the
/// sessions accordingly.
async fn refresh_tabs(sh: &Sh) {
    let Ok(out) = kitty::kitten(&["layout"]).await else { return };
    let Ok(v) = serde_json::from_str::<Value>(&out) else { return };
    // {windows, trees}; an older kitten (before an upgrade restarts kitty) sends the windows alone.
    let (windows, trees) = match v.get("windows") {
        Some(w) => (w.clone(), v.get("trees").cloned().unwrap_or_default()),
        None => (v, Value::Null),
    };
    let map: HashMap<u64, u64> = windows
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(w, info)| Some((w.parse().ok()?, info.get("tab")?.as_u64()?)))
        .collect();
    let trees: BTreeMap<u64, Value> = trees
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(t, tree)| Some((t.parse().ok()?, tree.clone())))
        .collect();
    let did = sh.store.locked().set_tabs(&map);
    *LAYOUT.locked() = Some(map);
    *TREES.locked() = trees;
    if did {
        changed(sh, vec![]);
    }
}

/// The trees the workspace file was last written with.
static SAVED_TREES: Mutex<BTreeMap<u64, Value>> = Mutex::new(BTreeMap::new());

/// The panes of every tab's tree, sorted: unchanged while splits are only resized.
fn tree_panes(trees: &BTreeMap<u64, Value>) -> Vec<u64> {
    let mut out = vec![];
    for t in trees.values() {
        tree_leaves(t, &mut out);
    }
    out.sort_unstable();
    out
}

/// Resizing a split in kitty tells the daemon nothing; look every so often, so the
/// saved workspace keeps the sizes even when the deck is closed from kitty.
async fn layout_loop(sh: Sh) {
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    loop {
        tick.tick().await;
        if sh.closing.load(SeqCst) {
            continue;
        }
        refresh_tabs(&sh).await;
        let (now, saved) = (TREES.locked().clone(), SAVED_TREES.locked().clone());
        if now != saved && tree_panes(&now) == tree_panes(&saved) && !sh.closing.load(SeqCst) {
            // Only sizes or directions changed: panes opening or closing (perhaps the
            // whole deck quitting) are saved by the sync loop, once that has settled.
            save_workspace(&sh);
        }
    }
}

/// Coalesces bursts of order changes into one tab refresh.
static TAB_REFRESH_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn spawn_tab_refresh(sh: &Sh) {
    if TAB_REFRESH_PENDING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let sh = sh.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        TAB_REFRESH_PENDING.store(false, std::sync::atomic::Ordering::SeqCst);
        refresh_tabs(&sh).await;
    });
}

/// Find the session's model: its transcript's latest reply, or, for a session that
/// hasn't replied yet, the "Sonnet 5.5 with high effort" line of Claude's banner.
fn spawn_model_refresh(sh: &Sh, sid: &str) {
    let (path, win) = {
        let st = sh.store.locked();
        let Some(s) = st.get(sid) else { return };
        (s.transcript_path.clone(), s.kitty_window)
    };
    let sh = sh.clone();
    let sid = sid.to_string();
    tokio::spawn(async move {
        let mut model = None;
        if let Some(path) = path {
            model = tokio::task::spawn_blocking(move || transcript_last_model(Path::new(&path)).ok().flatten()).await.ok().flatten();
        }
        if model.is_none() {
            if let Some(win) = win {
                if let Ok(text) = kitty::rc(&["get-text", &format!("--match=id:{win}"), "--extent=all"]).await {
                    model = banner_model(&text);
                }
            }
        }
        if let Some(model) = model {
            if sh.store.locked().set_model(&sid, &model) {
                changed(&sh, vec![]);
            }
        }
    });
}

/// "Sonnet 5.5 with high effort · Claude Pro" (Claude's startup banner) -> "Sonnet 5.5".
pub fn banner_model(screen: &str) -> Option<String> {
    for line in screen.lines().take(40) {
        let words: Vec<&str> = line.split_whitespace().collect();
        for (i, w) in words.iter().enumerate() {
            let family = w.trim_matches(|c: char| !c.is_alphanumeric());
            if matches!(family, "Opus" | "Sonnet" | "Haiku" | "Fable") {
                if let Some(v) = words.get(i + 1) {
                    let v = v.trim_end_matches(|c: char| !c.is_ascii_digit());
                    if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.') {
                        return Some(format!("{family} {v}"));
                    }
                }
            }
        }
    }
    None
}

/// The model of the latest real reply in a transcript (Claude's own canned
/// messages say "<synthetic>" and are skipped).
pub fn transcript_last_model(path: &Path) -> Result<Option<String>> {
    scan_back(path, 1024 * 1024, |line| {
        // "/model" answers at once with "Set model to `Sonnet 5.5` …" and fires no hook;
        // waiting for the next reply would leave the old model on screen until then.
        if line.contains("Set model to") {
            if let Some(m) = set_model_notice(line) {
                return Some(m);
            }
        }
        if !line.contains("\"assistant\"") {
            return None;
        }
        let v = serde_json::from_str::<Value>(line).ok()?;
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            return None;
        }
        v.pointer("/message/model").and_then(Value::as_str).filter(|m| !m.starts_with('<')).map(String::from)
    })
}

/// The model named by a transcript record of the `/model` command
/// ("<local-command-stdout>Set model to `Haiku 5.5` and saved as your default…").
fn set_model_notice(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let content = v.pointer("/message/content").and_then(Value::as_str)?;
    let rest = content.split_once("Set model to")?.1;
    let rest = rest.split("</local-command-stdout>").next()?;
    let rest = rest.split(" and saved").next()?.replace('`', "");
    let name = rest.trim().trim_end_matches('.').trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// `/model` fires no hook, so watch the transcripts: whenever one grows, look again
/// at which model the session is on.
async fn model_loop(sh: Sh) {
    let mut sizes: HashMap<String, u64> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_millis(1000));
    loop {
        tick.tick().await;
        let all: Vec<(String, String)> = {
            let st = sh.store.locked();
            st.sessions.iter().filter_map(|s| s.transcript_path.clone().map(|p| (s.sid.clone(), p))).collect()
        };
        let live: HashSet<&String> = all.iter().map(|(s, _)| s).collect();
        sizes.retain(|k, _| live.contains(k));
        for (sid, path) in &all {
            let Ok(meta) = tokio::fs::metadata(path).await else { continue };
            let len = meta.len();
            if sizes.insert(sid.clone(), len).is_some_and(|p| p != len) {
                spawn_model_refresh(&sh, sid);
            }
        }
    }
}

/// Mirrors the store into kitty: tab tint per status and the
/// saved workspace. Runs serially so kitty never gets a burst of commands.
async fn sync_loop(sh: Sh) {
    let mut applied: HashMap<TintTarget, &'static str> = HashMap::new();
    let mut last_sessions: Vec<(String, Option<u64>, Option<String>)> = vec![];
    let mut deck_epoch = 0;
    let mut border: Option<&'static str> = None;
    loop {
        sh.sync.notified().await;
        // Coalesce bursts (a tool call fires Pre and Post within milliseconds).
        tokio::time::sleep(Duration::from_millis(120)).await;
        if sh.closing.load(SeqCst) {
            continue;
        }
        let epoch = sh.epoch.load(SeqCst);
        if epoch != deck_epoch {
            // Another deck: a new kitty numbers its tabs from 1 again, none tinted yet.
            deck_epoch = epoch;
            applied.clear();
            last_sessions.clear();
            border = None;
        }
        // The focused pane's border takes its session's state color.
        let want_border = {
            let st = sh.store.locked();
            border_color(st.focused_window.and_then(|w| st.by_window(w)))
        };
        if border != Some(want_border) {
            let r = kitty::rc(&["set-colors", "--all", "--configured", &format!("active_border_color={want_border}")]).await;
            if r.is_ok() {
                border = Some(want_border);
            }
        }
        let (wanted, sessions) = {
            let st = sh.store.locked();
            let sessions: Vec<_> = st.sessions.iter().map(|s| (s.sid.clone(), s.kitty_window, s.claude_session_id.clone())).collect();
            (tab_tints(&st.sessions), sessions)
        };
        if sh.cfg().color_tabs {
            // Untint first what no longer wants it (its session left the tab or closed),
            // then tint, so a session dragged into another tab leaves no stale color behind.
            let stale: Vec<TintTarget> = applied.keys().filter(|t| !wanted.contains_key(t)).copied().collect();
            for target in stale {
                if applied.remove(&target) != Some(NO_TINT) {
                    let _ = kitty::rc(&["set-tab-color", &target.matcher(), &format!("inactive_bg={NO_TINT}")]).await;
                }
            }
            for (target, tint) in wanted {
                if applied.get(&target) != Some(&tint) {
                    let r = kitty::rc(&["set-tab-color", &target.matcher(), &format!("inactive_bg={tint}")]).await;
                    if r.is_ok() {
                        applied.insert(target, tint);
                    }
                }
            }
        }
        if sessions != last_sessions {
            refresh_tabs(&sh).await;
            last_sessions = sessions;
            // A pane closing may be the whole deck quitting; wait to be sure before
            // dropping it from the saved workspace.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            // Every pane gone is what a kitty taking its time to quit (a logout) looks
            // like too; a deck closed on purpose saves for itself (close_deck), so the
            // last workspace is only kept here, never emptied.
            let any_left = sh.store.locked().sessions.iter().any(|s| s.status != Status::Exited);
            if any_left && !sh.closing.load(SeqCst) && sh.epoch.load(SeqCst) == epoch {
                save_workspace(&sh);
            }
        }
    }
}

const NO_TINT: &str = "NONE";

/// The focused pane's border: its session's state color, or the deck's accent for a
/// pane that isn't a session (a picker, a shell, the rail).
pub fn border_color(s: Option<&Session>) -> &'static str {
    match s.map(|s| (s.status, s.seen)) {
        Some((Status::Working, _)) => "#5fbf7a",
        Some((Status::NeedsYou, _)) => "#f5a524",
        Some((Status::YourTurn, false)) => "#ff5a6a",
        Some((Status::YourTurn, true)) => "#a8505a",
        Some((Status::Background, _)) => "#b04cff",
        Some((Status::Exited, _)) => "#7a6a6c",
        None => "#d97757",
    }
}

/// What a tab tint is applied to: the kitty tab, or, before the daemon knows the
/// pane's tab, the tab holding that pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TintTarget {
    Tab(u64),
    Window(u64),
}

impl TintTarget {
    fn matcher(self) -> String {
        match self {
            TintTarget::Tab(t) => format!("--match=id:{t}"),
            TintTarget::Window(w) => format!("--match=window_id:{w}"),
        }
    }
}

/// The inactive-tab background for a session: tinted only while it wants you.
fn session_tint(s: &Session) -> (u8, &'static str) {
    match (s.status, s.seen) {
        (Status::NeedsYou, _) => (0, "#4a3208"),
        (Status::YourTurn, false) => (1, "#4a141b"),
        _ => (2, NO_TINT),
    }
}

/// One tint per tab, from its most urgent session. A tab holding a waiting session
/// and a working one stays tinted, whichever kitty happened to be told last.
pub fn tab_tints(sessions: &[Session]) -> HashMap<TintTarget, &'static str> {
    let mut best: HashMap<TintTarget, (u8, &'static str)> = HashMap::new();
    for s in sessions {
        let Some(w) = s.kitty_window else { continue };
        let target = s.tab.map(TintTarget::Tab).unwrap_or(TintTarget::Window(w));
        let tint = session_tint(s);
        best.entry(target).and_modify(|b| *b = (*b).min(tint)).or_insert(tint);
    }
    best.into_iter().map(|(t, (_, tint))| (t, tint)).collect()
}

/// A session the interrupt loop keeps an eye on.
struct Watched {
    sid: String,
    path: Option<String>,
    win: Option<u64>,
    last_event: u64,
    /// Waiting on you (no spinner to look for), as opposed to working.
    waiting: bool,
}

/// Claude fires no hook when you stop it with Esc, so a session would stay green.
/// Two signals catch it:
///  - the transcript gets a "[Request interrupted by user]" record (when Claude had
///    already started answering);
///  - Claude's footer stops saying "esc to interrupt". This also covers cancelling
///    before any reply, which leaves no trace in the transcript (the prompt just goes
///    back into the input box).
async fn interrupt_loop(sh: Sh) {
    let mut sizes: HashMap<String, u64> = HashMap::new();
    // Per session: whether Claude has answered this turn yet.
    let mut turns: HashMap<String, bool> = HashMap::new();
    let mut footer = FooterWatch::default();
    let mut tick = tokio::time::interval(Duration::from_millis(700));
    loop {
        tick.tick().await;
        let now = now_ms();
        // Esc at a permission prompt stops the turn too, and nothing says so either; a
        // session waiting on you is watched through its transcript (it has no spinner).
        let working: Vec<Watched> = {
            let st = sh.store.locked();
            st.sessions
                .iter()
                .filter(|s| matches!(s.status, Status::Working | Status::NeedsYou))
                .map(|s| Watched {
                    sid: s.sid.clone(),
                    path: s.transcript_path.clone(),
                    win: s.kitty_window,
                    last_event: s.last_event,
                    waiting: s.status == Status::NeedsYou,
                })
                .collect()
        };
        let live: HashSet<&String> = working.iter().map(|w| &w.sid).collect();
        sizes.retain(|k, _| live.contains(k));
        turns.retain(|k, _| live.contains(k));
        footer.retain(&live);
        for Watched { sid, path, win, last_event, waiting } in &working {
            let mut stopped = false;
            // Whether Claude has written anything this turn, as of the last look at the file.
            let mut answered = false;
            if let Some(path) = path {
                if let Ok(meta) = tokio::fs::metadata(path).await {
                    let len = meta.len();
                    let prev = sizes.insert(sid.clone(), len);
                    if prev != Some(len) {
                        // Off the async workers: a long transcript can take a while to read.
                        let p = path.clone();
                        let turn = tokio::task::spawn_blocking(move || transcript_turn(Path::new(&p)))
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .unwrap_or(Turn::NotYet);
                        // A waiting session's interrupt may already be in the file when it
                        // is first looked at; a working one's can only come later (what is
                        // there at first is the last turn's).
                        stopped = turn == Turn::Interrupted && (*waiting || prev.is_some());
                        answered = turn == Turn::Answered;
                        turns.insert(sid.clone(), answered);
                    } else {
                        answered = turns.get(sid).copied().unwrap_or(false);
                    }
                }
            }
            // Give a fresh turn a moment to draw its spinner before trusting the screen.
            // Once Claude has answered, an Esc leaves its mark in the transcript, so the
            // screen is only needed before that: long thinking, a scrolled-back pane or a
            // tall task list hide the spinner, and must not put a busy session to sleep.
            if !stopped && !*waiting && !answered && now.saturating_sub(*last_event) > 1500 {
                if let Some(win) = win {
                    if let Ok(text) = kitty::rc(&["get-text", &format!("--match=id:{win}"), "--extent=screen"]).await {
                        stopped = footer.look(sid, &text);
                    }
                }
            }
            if stopped {
                footer.forget(sid);
                let t = sh.store.locked().interrupted(sid, now_ms());
                changed(&sh, t.into_iter().collect());
            }
        }
    }
}

/// The kitty window that has keyboard focus, from `kitty @ ls`. `None` inside the
/// `Some`: kitty is not the focused app. The outer `None`: the output made no sense.
/// kitty marks the last focused pane of *every* tab "is_focused", so only the tab that
/// shows counts (else, from the first tab, the second one's pane would win).
pub fn focused_in_ls(ls: &str) -> Option<Option<u64>> {
    let v: Value = serde_json::from_str(ls).ok()?;
    let mut found = None;
    for os in v.as_array()? {
        for tab in os.get("tabs").and_then(Value::as_array).into_iter().flatten() {
            if tab.get("is_active").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            for w in tab.get("windows").and_then(Value::as_array).into_iter().flatten() {
                if w.get("is_focused").and_then(Value::as_bool) == Some(true) {
                    found = w.get("id").and_then(Value::as_u64);
                }
            }
        }
    }
    Some(found)
}

/// Where a pane stands, from `kitty @ ls`: whether it is drawn (its tab is the one
/// showing, and no stack layout puts another pane over it), and whether kitty has the
/// keyboard. None: no such pane.
#[derive(Debug, PartialEq)]
pub struct PaneView {
    pub drawn: bool,
    pub kitty_focused: bool,
}

pub fn pane_view_in_ls(ls: &str, win: u64) -> Option<PaneView> {
    let v: Value = serde_json::from_str(ls).ok()?;
    let yes = |o: &Value, k: &str| o.get(k).and_then(Value::as_bool) == Some(true);
    for os in v.as_array()? {
        for tab in os.get("tabs").and_then(Value::as_array).into_iter().flatten() {
            for w in tab.get("windows").and_then(Value::as_array).into_iter().flatten() {
                if w.get("id").and_then(Value::as_u64) == Some(win) {
                    let stacked = tab.get("layout").and_then(Value::as_str) == Some("stack");
                    return Some(PaneView {
                        drawn: yes(tab, "is_active") && (!stacked || yes(w, "is_active")),
                        kitty_focused: yes(os, "is_focused"),
                    });
                }
            }
        }
    }
    None
}

/// Whether a session is on screen right now: its pane is drawn, and the deck window is
/// in front of you, because it has the keyboard or (KWin says) it is shown on this
/// desktop, not minimized and not mostly covered. In doubt, it is not: a notification
/// too many beats one never sent.
async fn on_screen(sh: &Sh, win: Option<u64>) -> bool {
    let Some(win) = win.filter(|_| !sh.demo) else { return false };
    let Ok(ls) = kitty::rc(&["ls"]).await else { return false };
    match pane_view_in_ls(&ls, win) {
        Some(PaneView { drawn: true, kitty_focused: true }) => true,
        Some(PaneView { drawn: true, kitty_focused: false }) => kwin::deck_shown().await.unwrap_or(false),
        _ => false,
    }
}

/// Focus reports from the watcher are fire-and-forget (kitty must never wait for us), so
/// one that gets lost would leave the daemon believing in a focus that is long gone, or
/// not noticing that you came back. Both are costly: sessions "seen" because the daemon
/// thinks you are still there, and notifications that never come. Whenever focus matters
/// (the deck seems focused, or something waits unseen), ask kitty itself, and correct a
/// disagreement that persists across two looks.
async fn focus_loop(sh: Sh) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut suspect: Option<(Option<u64>, Option<u64>)> = None;
    loop {
        tick.tick().await;
        if sh.demo || sh.closing.load(SeqCst) {
            continue;
        }
        let (believed, matters) = {
            let st = sh.store.locked();
            let unseen = st.sessions.iter().any(|s| !s.seen && s.status.wants_attention());
            (st.focused_window, st.focused_window.is_some() || unseen)
        };
        if !matters {
            suspect = None;
            continue;
        }
        let Ok(ls) = kitty::rc(&["ls"]).await else { continue };
        let Some(actual) = focused_in_ls(&ls) else { continue };
        if actual == believed {
            suspect = None;
            continue;
        }
        if suspect != Some((believed, actual)) {
            suspect = Some((believed, actual));
            continue;
        }
        suspect = None;
        let mut st = sh.store.locked();
        // The panel peeking moves focus inside kitty without anyone looking.
        if st.peeking {
            continue;
        }
        eprintln!("focus: daemon believed {believed:?}, kitty says {actual:?}; correcting");
        if let Some(w) = believed {
            st.focus_changed(w, false);
        }
        if let Some(w) = actual {
            st.focus_changed(w, true);
        }
        st.rev += 1;
        drop(st);
        changed(&sh, vec![]);
    }
}

/// Decides from looks at working sessions' screens when Claude stopped without a
/// hook (Esc before it answered).
#[derive(Default)]
pub struct FooterWatch {
    /// Idle looks in a row, per session.
    idle: HashMap<String, u32>,
    /// Claude's busy footer has been seen at all. Until then its absence proves
    /// nothing: a Claude version that words it differently must not turn every busy
    /// session red after two looks (and silence its notifications, as an interrupt
    /// counts as seen).
    footer_known: bool,
}

impl FooterWatch {
    /// One look at a working session's screen; true when Claude has stopped.
    pub fn look(&mut self, sid: &str, screen: &str) -> bool {
        let n = self.idle.entry(sid.to_string()).or_insert(0);
        // Scrolled back through the conversation, the spinner is off screen: such a
        // look proves nothing either way.
        if screen.to_lowercase().contains("jump to bottom") {
            return false;
        }
        if screen_shows_busy(screen) {
            self.footer_known = true;
            *n = 0;
            return false;
        }
        *n += 1;
        // Two looks in a row, so a redraw between tool calls can't fool it.
        self.footer_known && *n >= 2
    }

    pub fn forget(&mut self, sid: &str) {
        self.idle.remove(sid);
    }

    pub fn retain(&mut self, live: &HashSet<&String>) {
        self.idle.retain(|k, _| live.contains(k));
    }
}

/// Whether Claude's screen says it is busy: its footer ("… esc to interrupt") or its
/// spinner line ("✽ Skedaddling… (12s · thinking)"). Both, because a status line (the
/// deck uses one to learn about usage limits) makes Claude drop the footer's hint.
/// The spinner is looked for anywhere: a task list, agents or a tip under it can push
/// it far from the bottom, and its shape is specific enough not to need the place.
pub fn screen_shows_busy(screen: &str) -> bool {
    let near: Vec<&str> = screen.lines().rev().filter(|l| !l.trim().is_empty()).take(8).collect();
    near.iter().any(|l| l.to_lowercase().contains("esc to interrupt")) || screen.lines().any(is_spinner)
}

/// The frames Claude's spinner cycles through.
const SPINNER_FRAMES: &[char] = &['·', '✢', '✳', '✶', '✻', '✽', '*'];

/// "✽ Skedaddling… (12s · ↓ 1.2k tokens)": a frame, the verb (or the task at hand)
/// and an ellipsis, then the time so far in parentheses. The time is missing early in
/// a turn ("✻ Thinking…", "✻ Thinking… (thinking)") and whenever the pane is too narrow
/// for it, so the line is known by its frame at the very start of the line: Claude's
/// prose is indented, its tool calls start with "●", and a finished turn's line
/// ("✻ Cooked for 4s") has no ellipsis. The line is gone as soon as the turn ends or
/// is cancelled.
fn is_spinner(line: &str) -> bool {
    let mut chars = line.chars();
    if chars.next().is_some_and(|c| SPINNER_FRAMES.contains(&c)) && chars.next() == Some(' ') {
        let rest = chars.as_str();
        if rest.starts_with(|c: char| c.is_alphabetic()) && rest.contains('…') {
            return true;
        }
    }
    line.match_indices("… (").any(|(i, m)| {
        let rest = &line[i + m.len()..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        digits > 0 && matches!(rest[digits..].chars().next(), Some('s' | 'm' | 'h'))
    })
}

/// Where a turn stands, from the end of its transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The conversation ends with the user interrupting.
    Interrupted,
    /// Claude has written something this turn (a message, or a tool's result). From
    /// here on an Esc always leaves "[Request interrupted by user]" behind.
    Answered,
    /// Nothing from Claude yet this turn, or nothing to tell.
    NotYet,
}

/// Where the current turn stands, from the transcript's last real message (Claude's
/// bookkeeping records keep being appended after it): the user's prompt, Claude's
/// reply or a tool's result, or the interrupt marker.
pub fn transcript_turn(path: &Path) -> Result<Turn> {
    let turn = scan_back(path, 512 * 1024, |line| {
        let v = serde_json::from_str::<Value>(line).ok()?;
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let kind = v.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("user" | "assistant")) {
            return None;
        }
        if line.contains("[Request interrupted by user") {
            return Some(Turn::Interrupted);
        }
        let tool_result = v.pointer("/message/content").and_then(Value::as_array).is_some_and(|c| {
            c.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        });
        Some(if kind == Some("assistant") || tool_result { Turn::Answered } else { Turn::NotYet })
    })?;
    Ok(turn.unwrap_or(Turn::NotYet))
}

/// The first record, from the end of a transcript, that `pick` makes something of.
/// Records can be huge (a request blob holds the whole request: over a megabyte in a
/// long session; a tool result can carry images), so a fixed window can hold nothing
/// but the tail of one of them; a cut record doesn't parse. When nothing turns up, the
/// window grows until it covers the file.
fn scan_back<T>(path: &Path, start: u64, mut pick: impl FnMut(&str) -> Option<T>) -> Result<Option<T>> {
    let len = std::fs::metadata(path)?.len();
    let mut window = start.max(1);
    loop {
        let text = read_tail(path, window)?;
        if let Some(found) = text.lines().rev().find_map(&mut pick) {
            return Ok(Some(found));
        }
        if window >= len {
            return Ok(None);
        }
        window = window.saturating_mul(4);
    }
}

/// The last `max` bytes of a file (a transcript only grows; what matters is at the end).
/// A record cut in half at the start doesn't parse and is skipped by the readers.
fn read_tail(path: &Path, max: u64) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(max)))?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// The text of Claude's latest message in a transcript, or "" when it hasn't said
/// anything yet (only tool calls, or nothing at all). Claude writes one record per
/// content block, all sharing the message id; the message's text blocks are joined.
/// Subagents' messages and Claude's own canned ones ("<synthetic>") are skipped.
pub fn transcript_last_reply(path: &Path) -> Result<String> {
    let text = read_tail(path, 4 * 1024 * 1024)?;
    let mut target: Option<String> = None;
    let mut parts: Vec<String> = vec![];
    for line in text.lines().rev() {
        if !line.contains("\"assistant\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("type").and_then(Value::as_str) != Some("assistant")
            || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || v.pointer("/message/model").and_then(Value::as_str).is_some_and(|m| m.starts_with('<'))
        {
            continue;
        }
        let id = v.pointer("/message/id").and_then(Value::as_str).unwrap_or("").to_string();
        if target.as_ref().is_some_and(|t| *t != id) {
            break;
        }
        let texts: Vec<String> = v
            .pointer("/message/content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        if texts.is_empty() {
            continue;
        }
        target = Some(id);
        for t in texts.into_iter().rev() {
            parts.insert(0, t);
        }
    }
    Ok(parts.join("\n\n"))
}

/// Whether a prompt can be typed into a session now. A permission question is on
/// screen while it needs you: typed text would answer that instead.
pub fn check_sendable(status: Status, text: &str) -> Result<()> {
    if text.trim().is_empty() {
        anyhow::bail!("nothing to send");
    }
    match status {
        Status::NeedsYou => anyhow::bail!("Claude is asking you something; answer it in the deck"),
        Status::Exited => anyhow::bail!("the session has exited"),
        _ => Ok(()),
    }
}

/// Which sessions are owed a reminder (first) and a phone ping (second) at `now`.
/// Marks the reminders as given; `phoned` remembers the pings already sent. A wait that
/// matured while you were in the deck is marked done without bothering you.
pub fn reminders_due(
    sessions: &mut [Session],
    phoned: &mut HashSet<(String, u64)>,
    now: u64,
    remind: u64,
    phone: u64,
    in_deck: bool,
) -> (Vec<Session>, Vec<Session>) {
    let (mut due, mut phone_due) = (vec![], vec![]);
    for s in sessions.iter_mut() {
        if s.seen || !s.status.wants_attention() {
            continue;
        }
        let waited = now.saturating_sub(s.since);
        if remind > 0 && !s.reminded && waited >= remind && s.status == Status::NeedsYou {
            s.reminded = true;
            if !in_deck {
                due.push(s.clone());
            }
        }
        if phone > 0 && waited >= phone && !in_deck && phoned.insert((s.sid.clone(), s.since)) {
            phone_due.push(s.clone());
        }
    }
    (due, phone_due)
}

/// A session the background loop looks in on: what it needs to see what still runs.
struct BgWatched {
    sid: String,
    pid: Option<u32>,
    win: Option<u64>,
    transcript: Option<String>,
    agent_ids: Vec<String>,
}

/// Follow the sessions waiting on background work: what still runs, and when it has
/// all finished without Claude picking up, that it is your turn after all.
async fn background_loop(sh: Sh) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tick.tick().await;
        let waiting: Vec<BgWatched> = {
            let st = sh.store.locked();
            st.sessions
                .iter()
                .filter(|s| s.status == Status::Background)
                .map(|s| BgWatched {
                    sid: s.sid.clone(),
                    pid: s.claude_pid,
                    win: s.kitty_window,
                    transcript: s.transcript_path.clone(),
                    agent_ids: s.bg_agents.iter().map(|a| a.id.clone()).collect(),
                })
                .collect()
        };
        if waiting.is_empty() {
            continue;
        }
        let mut looked: Vec<(String, Vec<String>, Vec<String>, bool)> = vec![];
        for BgWatched { sid, pid, win, transcript, agent_ids } in waiting {
            // An agent that handed its report back is not running, whatever its hooks said.
            let done = match transcript {
                Some(t) if !agent_ids.is_empty() => {
                    let ids = agent_ids.clone();
                    tokio::task::spawn_blocking(move || crate::procs::finished_agents(&t, &ids)).await.unwrap_or_default()
                }
                _ => vec![],
            };
            let agents = agent_ids.iter().any(|id| !done.contains(id));
            let shells = match pid {
                Some(pid) => tokio::task::spawn_blocking(move || crate::procs::background_shells(pid)).await.unwrap_or_default(),
                None => vec![],
            };
            // Once nothing runs any more, has Claude woken up to look at the results?
            let mut busy = false;
            if shells.is_empty() && !agents {
                if let Some(win) = win {
                    if let Ok(text) = kitty::rc(&["get-text", &format!("--match=id:{win}"), "--extent=screen"]).await {
                        busy = screen_shows_busy(&text);
                    }
                }
            }
            looked.push((sid, done, shells, busy));
        }
        let now = now_ms();
        let (mut any, mut ts) = (false, vec![]);
        {
            let mut st = sh.store.locked();
            for (sid, done, shells, busy) in looked {
                st.forget_agents(&sid, &done);
                let (moved, t) = st.settle(&sid, shells, busy, now);
                any |= moved;
                ts.extend(t);
            }
        }
        if any {
            changed(&sh, ts);
        }
    }
}

/// Re-notify (and optionally ping the phone) for sessions left waiting unseen.
///
/// The reminder is for a session that is *blocked* on you, because that is work standing
/// still. A session that merely finished loses nothing by waiting, and its first
/// notification is still in Plasma's history. Nothing is sent while you are in front of
/// the deck: the tinted tab and the island are in your face already.
async fn reminder_loop(sh: Sh) {
    let mut phoned: HashSet<(String, u64)> = HashSet::new();
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    loop {
        tick.tick().await;
        let now = now_ms();
        let cfg = sh.cfg();
        let remind = cfg.remind_after_min.saturating_mul(60_000);
        let phone = cfg.kdeconnect_after_min.saturating_mul(60_000);
        let (due, phone_due, all);
        {
            let mut st = sh.store.locked();
            let in_deck = st.user_in_deck();
            // Forget pings for waits that are over.
            phoned.retain(|(sid, since)| st.get(sid).is_some_and(|s| s.since == *since && !s.seen));
            (due, phone_due) = reminders_due(&mut st.sessions, &mut phoned, now, remind, phone, in_deck);
            all = st.sessions.clone();
        }
        for s in due {
            if cfg.notify && !on_screen(&sh, s.kitty_window).await {
                notify::session(&s, &notify::label(&s, &all), true, sh.open_tx.clone());
            }
        }
        for s in phone_due {
            if on_screen(&sh, s.kitty_window).await {
                continue;
            }
            notify::kdeconnect(format!("Claude: {} — {} ({} min)", notify::label(&s, &all), s.status.label(), now.saturating_sub(s.since) / 60_000));
        }
    }
}

/// Say so when a usage limit resets. The windows come from the sessions' status lines
/// (see `usage`); the clock is the daemon's own, so it works with no session open.
async fn usage_loop(sh: Sh) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tick.tick().await;
        let now = now_ms();
        let cfg = sh.cfg();
        let (resets, others, moved) = {
            let mut t = sh.usage.locked();
            let before = t.clone();
            let resets = t.due(now, cfg.usage_reset_min_percent as f64, 60 * 60_000);
            let others: Vec<_> = usage::Kind::ALL.iter().filter_map(|k| t.get(*k).map(|w| (*k, w))).collect();
            // Windows that reset quietly are forgotten too.
            let moved = *t != before;
            if moved && !sh.demo {
                t.save();
            }
            (resets, others, moved)
        };
        if moved {
            usage_changed(&sh);
        }
        if resets.is_empty() {
            continue;
        }
        // One notification even when both windows reset together (the weekly one
        // takes the 5-hour one with it): lead with the bigger.
        let lead = resets.iter().max_by_key(|r| r.kind).unwrap();
        let other = others.into_iter().find(|(k, _)| *k != lead.kind);
        let (summary, mut body) = usage::announcement(lead, other, now);
        if let Some(r) = resets.iter().find(|r| r.kind != lead.kind) {
            body.push_str(&format!("
The {} limit reset too.", r.kind.long()));
        }
        eprintln!("usage: {summary}");
        if cfg.notify && cfg.notify_usage_reset {
            notify::usage_reset(summary.clone(), body);
        }
        if cfg.sounds && cfg.notify_usage_reset {
            notify::sound(&cfg.sound_usage_reset);
        }
        if cfg.kdeconnect_after_min > 0 && cfg.notify_usage_reset {
            notify::kdeconnect(summary);
        }
    }
}

/// The usage windows moved: a new revision, so the panel's long-poll wakes and takes
/// the new state (it ignores a state whose revision it has already seen).
fn usage_changed(sh: &Sh) {
    sh.store.locked().rev += 1;
    changed(sh, vec![]);
}

// ---------------------------------------------------------------------------
// Demo mode: fake sessions cycling through every state, for building the panel
// widget without real Claude sessions.

fn demo_reply(sid: &str) -> String {
    format!(
        "Session {sid} is done.\n\n## What changed\n\n- `src/main.rs`: the new **reply** command\n- 4 tests added\n\nAll 42 tests pass. Want me to open a PR?"
    )
}

fn demo_tail(sid: &str) -> Vec<String> {
    vec![
        format!("● Session {sid}: reading the codebase"),
        "  ⎿  Read 3 files".into(),
        "● Update(src/main.rs)".into(),
        "  ⎿  Updated src/main.rs with 4 additions".into(),
        "● All 42 tests pass.".into(),
    ]
}

async fn demo_loop(sh: Sh) {
    let projects = ["JobScraper", "claude-deck", "rv32-core"];
    {
        let mut st = sh.store.locked();
        for (i, p) in projects.iter().enumerate() {
            st.register(&format!("demo{}", i + 1), Some(1000 + i as u64), &format!("/home/demo/{p}"), now_ms() - 60_000 * (i as u64 + 1));
            st.set_branch(&format!("demo{}", i + 1), Some("main".into()));
        }
    }
    changed(&sh, vec![]);
    let script: &[(&str, Value)] = &[
        ("demo1", json!({"hook_event_name": "UserPromptSubmit", "prompt": "Fix the flaky scraper test"})),
        ("demo2", json!({"hook_event_name": "UserPromptSubmit", "prompt": "Add the hover peek"})),
        ("demo1", json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "cargo test"}})),
        ("demo2", json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "rm -rf target"}})),
        ("demo3", json!({"hook_event_name": "UserPromptSubmit", "prompt": "Review the ALU"})),
        ("demo1", json!({"hook_event_name": "Stop"})),
        ("demo2", json!({"hook_event_name": "PostToolUse", "tool_name": "Bash"})),
        ("demo3", json!({"hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion", "tool_input": {}})),
        // Its turn ends with a build left running: purple, not red.
        ("demo2", json!({"hook_event_name": "demo:shells", "shells": ["npm run build"]})),
        ("demo2", json!({"hook_event_name": "Stop"})),
        ("demo3", json!({"hook_event_name": "PostToolUse", "tool_name": "AskUserQuestion"})),
        ("demo3", json!({"hook_event_name": "StopFailure", "error": "rate_limit"})),
    ];
    let mut i = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let (sid, p) = &script[i % script.len()];
        let win = 1000 + sid[4..].parse::<u64>().unwrap_or(1) - 1;
        if p["hook_event_name"] == "demo:shells" {
            let shells = p["shells"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
            sh.store.locked().set_shells(sid, shells);
            i += 1;
            continue;
        }
        let t = sh.store.locked().apply_hook(sid, Some(win), p, now_ms());
        changed(&sh, t.into_iter().collect());
        i += 1;
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn rail_widths_you_set_win_until_reset() {
        assert_eq!(rail_width(false, 0, 28), 28, "the config's");
        assert_eq!(rail_width(false, 40, 28), 40, "yours");
        assert_eq!(rail_width(true, 40, 28), RAIL_COMPACT);
        assert_eq!(rail_width(false, 500, 28), RAIL_MAX);
        assert_eq!(new_rail_width(28, Some(40), None, false), 40);
        assert_eq!(new_rail_width(28, None, Some(4), false), 32);
        assert_eq!(new_rail_width(10, None, Some(-8), false), 8, "never narrower than 8");
        assert_eq!(new_rail_width(40, None, None, true), 0, "reset: the config's again");
    }

    #[test]
    fn the_rail_is_kept_as_you_left_it() {
        for (width, compact) in [(40, false), (0, true), (36, true)] {
            let v = rail_json(width, compact).unwrap();
            assert_eq!(rail_from(&v), (width, compact));
        }
        assert_eq!(rail_json(0, false), None, "nothing of yours: no file");
        assert_eq!(rail_from(&json!({ "width": 40 })), (40, false), "a file from before compact was kept");
        assert_eq!(rail_from(&Value::Null), (0, false));
    }

    #[test]
    fn a_socket_names_the_process_listening_on_it() {
        let dir = std::env::temp_dir().join(format!("cd-owner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sock");
        let _ = std::fs::remove_file(&path);
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert_eq!(socket_owner(&path), Some(std::process::id()));
        assert_eq!(socket_owner(&dir.join("none.sock")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn the_focused_border_takes_the_sessions_color() {
        let mut st = Store::default();
        st.register("a", Some(3), "/p", 1);
        let mut s = st.get("a").unwrap().clone();
        assert_eq!(border_color(Some(&s)), "#a8505a", "a new session: your turn, seen");
        s.seen = false;
        assert_eq!(border_color(Some(&s)), "#ff5a6a");
        s.status = Status::NeedsYou;
        assert_eq!(border_color(Some(&s)), "#f5a524");
        assert_eq!(border_color(None), "#d97757", "a pane that isn't a session: the accent");
    }

    #[test]
    fn detects_interrupt_at_transcript_end() {
        let dir = std::env::temp_dir().join(format!("claude-deck-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        std::fs::write(&p, "{\"type\":\"assistant\"}\n{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}}\n").unwrap();
        assert_eq!(transcript_turn(&p).unwrap(), Turn::Interrupted);
        std::fs::write(&p, "{\"type\":\"user\",\"text\":\"[Request interrupted by user]\"}\n{\"type\":\"assistant\"}\n").unwrap();
        assert_ne!(transcript_turn(&p).unwrap(), Turn::Interrupted);
        // Bookkeeping records after the marker don't hide it.
        std::fs::write(&p, "{\"type\":\"assistant\"}\n{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}}\n{\"type\":\"last-prompt\"}\n{\"type\":\"mode\"}\nnot json\n{\"type\":\"bridge-session\"}\n").unwrap();
        assert_eq!(transcript_turn(&p).unwrap(), Turn::Interrupted);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_the_last_real_model() {
        let dir = std::env::temp_dir().join(format!("claude-deck-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        std::fs::write(&p, concat!(
            "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5-5\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-sonnet-5-5\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"model\":\"<synthetic>\"}}\n",
            "{\"type\":\"last-prompt\"}\n",
        )).unwrap();
        assert_eq!(transcript_last_model(&p).unwrap().as_deref(), Some("claude-sonnet-5-5"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn model_switch_shows_before_the_next_reply() {
        let dir = std::env::temp_dir().join(format!("claude-deck-modelcmd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        std::fs::write(&p, concat!(
            "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5-5\"}}\n",
            "{\"type\":\"user\",\"message\":{\"content\":\"<local-command-stdout>Set model to `Sonnet 5.5` and saved as your default for new sessions</local-command-stdout>\"}}\n",
            "{\"type\":\"last-prompt\"}\n",
        )).unwrap();
        let m = transcript_last_model(&p).unwrap().unwrap();
        assert_eq!(crate::state::friendly_model(&m), "Sonnet 5.5");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_the_model_from_the_banner() {
        let screen = " ▐▛███▜▌   Claude Code v2.1.319\n▝▜█████▛▘  Sonnet 5.5 with high effort · Claude Pro\n  ▘▘ ▝▝    ~/x\n";
        assert_eq!(banner_model(screen).as_deref(), Some("Sonnet 5.5"));
        assert_eq!(banner_model("Opus 5 · Claude Max").as_deref(), Some("Opus 5"));
        assert_eq!(banner_model("nothing here").as_deref(), None);
        // Prose mentioning a model without a version is not the banner.
        assert_eq!(banner_model("I like Sonnet poems").as_deref(), None);
    }

    #[test]
    fn reads_claude_busy_footer() {
        let busy = "● Writing\n\n✻ Thinking… (12s)\n────\n❯ \n────\n  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt\n";
        let idle = "● Done\n────\n❯ test\n────\n  ⏵⏵ auto mode on (shift+tab to cycle)\n";
        assert!(screen_shows_busy(busy));
        assert!(!screen_shows_busy(idle));
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("claude-deck-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn hook_settings_cover_every_event() {
        let v = hook_settings_json(Path::new("/opt/claude-deck"), None);
        for ev in HOOK_EVENTS {
            let h = &v["hooks"][ev][0]["hooks"][0];
            assert_eq!(h["command"], "'/opt/claude-deck' hook", "{ev}");
            assert_eq!((h["type"].as_str(), h["timeout"].as_u64()), (Some("command"), Some(5)));
        }
        assert_eq!(v["hooks"].as_object().unwrap().len(), HOOK_EVENTS.len());
    }

    #[test]
    fn every_event_the_state_machine_reads_is_registered() {
        // An event Claude isn't told to send never arrives, however well it is handled:
        // without SubagentStop, a turn that used a subagent ended purple, not red.
        let read = [
            "SessionStart", "SessionEnd", "UserPromptSubmit", "PreToolUse", "PostToolUse",
            "PostToolUseFailure", "PermissionRequest", "PermissionDenied", "Notification",
            "Stop", "StopFailure", "PreCompact", "SubagentStart", "SubagentStop",
            "Elicitation", "ElicitationResult",
        ];
        for ev in read {
            assert!(HOOK_EVENTS.contains(&ev), "{ev} is handled in state.rs but not registered");
        }
    }

    #[test]
    fn hook_command_survives_the_shell() {
        // Claude runs the command through sh; a quote or space in the path must not break it.
        let exe = "/tmp/it's a dir/claude-deck";
        let v = hook_settings_json(Path::new(exe), None);
        let cmd = v["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
        let quoted = cmd.strip_suffix(" hook").unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(format!("printf %s {quoted}")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), exe);
    }

    #[test]
    fn deck_sessions_report_usage_and_keep_your_status_line() {
        let v = hook_settings_json(Path::new("/opt/claude-deck"), None);
        assert_eq!(v["statusLine"]["type"], "command");
        assert_eq!(v["statusLine"]["command"], "'/opt/claude-deck' statusline");

        // Yours stays the one that is shown, whatever quotes it contains.
        let mine = r#"echo "it's $(date +%Y)""#;
        let v = hook_settings_json(Path::new("/opt/claude-deck"), Some(mine));
        let cmd = v["statusLine"]["command"].as_str().unwrap();
        let rest = cmd.strip_prefix("'/opt/claude-deck' statusline --chain ").unwrap();
        let out = std::process::Command::new("sh").arg("-c").arg(format!("printf %s {rest}")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), mine);
    }

    #[test]
    fn finds_your_status_line() {
        let d = tmpdir("statusline");
        let read = |body: &str| {
            std::fs::write(d.join("settings.json"), body).unwrap();
            // CLAUDE_CONFIG_DIR is process-wide; this is the only test that sets it.
            unsafe { std::env::set_var("CLAUDE_CONFIG_DIR", &d) };
            user_statusline()
        };
        assert_eq!(read(r#"{"statusLine": {"type": "command", "command": "~/bin/sl.sh", "padding": 0}}"#).as_deref(), Some("~/bin/sl.sh"));
        assert_eq!(read(r#"{"model": "opus"}"#), None);
        assert_eq!(read("not json"), None);
        assert_eq!(read(r#"{"statusLine": {"type": "other"}}"#), None);
    }

    #[test]
    fn writes_atomically() {
        let d = tmpdir("atomic");
        let p = d.join("f.json");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        // No temporary files left behind.
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        assert!(write_atomic(&d.join("missing/f.json"), b"x").is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn only_one_daemon_holds_the_lock() {
        let d = tmpdir("lock");
        let p = d.join("daemon.lock");
        let first = acquire_lock(&p).unwrap();
        assert!(first.is_some());
        assert!(acquire_lock(&p).unwrap().is_none(), "second daemon must not start");
        drop(first);
        // Another test forking at that moment holds a copy of the descriptor until its
        // child execs (the lock is close-on-exec); give that a moment.
        let again = (0..100).find_map(|_| acquire_lock(&p).unwrap().or_else(|| {
            std::thread::sleep(Duration::from_millis(10));
            None
        }));
        assert!(again.is_some(), "free again once the holder is gone");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_first_pane_follows_why_the_deck_opened() {
        let exe = paths::self_exe().display().to_string();
        let (dir, cmd) = FirstPane::default().command();
        assert_eq!((dir, cmd), (paths::home(), vec![exe.clone(), "pick".into(), "--exec".into()]), "a click: the picker");
        let home = FirstPane { cwd: Some(paths::home()), ..FirstPane::default() };
        assert_eq!(home.command().1[1], "pick", "the home folder is no project");
        let proj = FirstPane { cwd: Some("/p/api".into()), ..FirstPane::default() };
        assert_eq!(proj.command(), (PathBuf::from("/p/api"), vec![exe.clone(), "run-session".into()]));
        let voice = FirstPane {
            cwd: Some(paths::home()),
            prompt: Some("fix it".into()),
            args: vec!["--model".into(), "sonnet".into()],
            sid: Some("s1".into()),
            minimized: true,
        };
        assert_eq!(voice.command().1[1..], ["run-session", "--sid", "s1", "--prompt", "fix it", "--", "--model", "sonnet"], "a voice prompt, even from home");
        assert_eq!(prompted_session("hi", &[], None)[1..], ["run-session", "--prompt", "hi", "--"]);
    }

    #[test]
    fn lists_kittys_windows_in_order() {
        let ls = r#"[{"tabs":[{"windows":[{"id":1},{"id":4}]},{"windows":[{"id":2}]}]},{"tabs":[{"windows":[{"id":9}]}]}]"#;
        assert_eq!(windows_in_ls(ls), vec![1, 4, 2, 9]);
        assert!(windows_in_ls("not json").is_empty());
        assert!(windows_in_ls("[]").is_empty());
    }

    #[test]
    fn hangups_are_not_errors() {
        let reset = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let pipe = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
        assert!(is_hangup(&reset) && is_hangup(&pipe));
        assert!(!is_hangup(&anyhow::anyhow!("bad request")));
    }

    fn session(sid: &str, win: u64, tab: Option<u64>, status: Status, seen: bool) -> Session {
        let mut st = Store::default();
        st.register(sid, Some(win), "/p/x", 1);
        let mut s = st.sessions.remove(0);
        s.tab = tab;
        s.status = status;
        s.seen = seen;
        s
    }

    #[test]
    fn a_tab_takes_its_most_urgent_tint() {
        let sessions = vec![
            session("a", 1, Some(10), Status::Working, true),
            session("b", 2, Some(10), Status::NeedsYou, false),
            session("c", 3, Some(10), Status::YourTurn, false),
            session("d", 4, Some(20), Status::YourTurn, false),
            session("e", 5, Some(20), Status::Working, true),
            session("f", 6, Some(30), Status::YourTurn, true),
            session("g", 7, None, Status::YourTurn, false),
        ];
        let t = tab_tints(&sessions);
        assert_eq!(t[&TintTarget::Tab(10)], "#4a3208", "needs you beats your turn and working");
        assert_eq!(t[&TintTarget::Tab(20)], "#4a141b", "a working neighbour doesn't hide an unseen your-turn");
        assert_eq!(t[&TintTarget::Tab(30)], NO_TINT, "seen");
        assert_eq!(t[&TintTarget::Window(7)], "#4a141b", "tab not known yet");
        assert_eq!(t.len(), 4);
        assert_eq!(TintTarget::Tab(10).matcher(), "--match=id:10");
        assert_eq!(TintTarget::Window(7).matcher(), "--match=window_id:7");
    }

    #[test]
    fn restore_skips_what_is_already_open() {
        let saved = vec![
            SavedSession { cwd: "/p/a".into(), claude_session_id: Some("c-a".into()), project: "a".into(), group: 1, split: None },
            SavedSession { cwd: "/p/b".into(), claude_session_id: Some("c-b".into()), project: "b".into(), group: 1, split: None },
            SavedSession { cwd: "/p/c".into(), claude_session_id: None, project: "c".into(), group: 2, split: None },
            SavedSession { cwd: "/p/d".into(), claude_session_id: None, project: "d".into(), group: 3, split: None },
        ];
        let mut open_a = session("x", 1, None, Status::YourTurn, true);
        open_a.claude_session_id = Some("c-a".into());
        let mut open_c = session("y", 2, None, Status::YourTurn, true);
        open_c.cwd = "/p/c".into();
        let left: Vec<String> = still_closed(&saved, &[open_a, open_c]).into_iter().map(|s| s.project).collect();
        assert_eq!(left, vec!["b", "d"]);
        assert_eq!(still_closed(&saved, &[]).len(), 4);
    }

    #[test]
    fn footer_watch_needs_two_idle_looks() {
        let busy = "✻ Thinking… (3s)\n  ⏵⏵ auto mode on · esc to interrupt\n";
        let idle = "● Done\n❯ \n";
        let mut w = FooterWatch::default();
        assert!(!w.look("a", busy));
        assert!(!w.look("a", idle), "one idle look could be a redraw");
        assert!(!w.look("a", busy), "busy again resets");
        assert!(!w.look("a", idle));
        assert!(w.look("a", idle));
        w.forget("a");
        assert!(!w.look("a", idle), "counting starts over");
    }

    #[test]
    fn footer_watch_ignores_a_scrolled_back_pane() {
        let mut w = FooterWatch::default();
        assert!(!w.look("a", "✻ Thinking… (3s)\n  esc to interrupt\n"));
        let scrolled = "  4. Sends hold the state lock.  Jump to bottom (ctrl+End) ↓ freeze.\n────\n❯ \n────\n  footer\n";
        for _ in 0..5 {
            assert!(!w.look("a", scrolled), "the spinner is merely off screen");
        }
    }

    #[test]
    fn spinner_far_above_a_task_list_still_counts() {
        let mut screen = String::from("✻ Imagining… (2m 4s · ↓ 6.3k tokens · thinking)\n");
        for i in 0..20 {
            screen.push_str(&format!("  ◻ task {i}\n"));
        }
        screen.push_str("────\n❯ \n────\n  5h 9% (4h 53m)\n  ⏵⏵ auto mode on · ← 1 agent\n");
        assert!(screen_shows_busy(&screen));
    }

    #[test]
    fn spinner_without_its_timer() {
        // Early in a turn, or in a pane too narrow for the time, there is only the verb.
        for line in ["✻ Thinking…", "✻ Thinking… (thinking)", "* Imagining…", "· Fixing the parser bug…", "✢ Compacting conversation…"] {
            assert!(screen_shows_busy(&format!("● Earlier answer\n\n{line}\n────\n❯ \n────\n  5h 9% (4h 53m)\n")), "{line}");
        }
        // Not spinners: a tool call, a finished turn, indented prose, a bare bullet.
        for line in ["● Running 2 shell commands…", "✻ Cooked for 3m 2s · done 10:50 PM", "  * Loading… is what it said", "* …", "· "] {
            assert!(!screen_shows_busy(&format!("{line}\n────\n❯ \n────\n  footer\n")), "{line}");
        }
    }

    #[test]
    fn transcript_turn_tells_whether_claude_answered_this_turn() {
        let d = tmpdir("turn");
        let p = d.join("t.jsonl");
        let before = "{\"type\":\"user\",\"message\":{\"content\":\"old prompt\"}}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\"}]}}\n";
        // The new prompt, then bookkeeping: nothing from Claude yet this turn.
        let prompt = "{\"type\":\"user\",\"message\":{\"content\":\"new prompt\"}}\n{\"type\":\"last-prompt\"}\n";
        std::fs::write(&p, format!("{before}{prompt}")).unwrap();
        assert_eq!(transcript_turn(&p).unwrap(), Turn::NotYet);
        // A tool's result (Claude is thinking about it) counts as answered.
        let result = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\"}]}}\n{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"content\":\"x\"}]}}\n{\"type\":\"mode\"}\n";
        std::fs::write(&p, format!("{before}{prompt}{result}")).unwrap();
        assert_eq!(transcript_turn(&p).unwrap(), Turn::Answered);
        // A subagent's records say nothing about the main conversation.
        let side = "{\"type\":\"assistant\",\"isSidechain\":true}\n";
        std::fs::write(&p, format!("{before}{prompt}{side}")).unwrap();
        assert_eq!(transcript_turn(&p).unwrap(), Turn::NotYet);
        let esc = "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}}\n";
        std::fs::write(&p, format!("{before}{prompt}{result}{esc}")).unwrap();
        assert_eq!(transcript_turn(&p).unwrap(), Turn::Interrupted);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn transcript_turn_sees_past_a_huge_request_blob() {
        // A long session's request blob outgrows any fixed window. Mid-turn, while a
        // tool runs, it follows the tool call: the turn must still read as answered,
        // or the screen alone decides and a busy session falls asleep.
        let d = tmpdir("turn-blob");
        let p = d.join("t.jsonl");
        let call = "{\"type\":\"user\",\"message\":{\"content\":\"prompt\"}}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\"}]}}\n";
        let blob = format!("{{\"type\":\"api-request-blob\",\"message\":{{\"role\":\"assistant\",\"content\":\"{}\"}}}}\n", "x".repeat(3 * 1024 * 1024));
        std::fs::write(&p, format!("{call}{blob}{{\"type\":\"api-request\"}}\n{{\"type\":\"attachment\"}}\n")).unwrap();
        assert_eq!(transcript_turn(&p).unwrap(), Turn::Answered);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn footer_watch_fails_safe_on_an_unknown_footer() {
        // A Claude whose footer we can't read: never call it stopped.
        let mut w = FooterWatch::default();
        for _ in 0..10 {
            assert!(!w.look("a", "  Working (press Esc to stop)\n"));
        }
        // Once the footer has been seen anywhere, an idle screen means stopped.
        assert!(!w.look("b", "… esc to interrupt"));
        assert!(w.look("a", "❯ "));
        let live_b = "b".to_string();
        w.retain(&HashSet::from([&live_b]));
        assert!(!w.idle.contains_key("a"));
    }

    #[test]
    fn busy_without_the_footer_hint() {
        // A status line replaces the footer's "esc to interrupt"; the spinner still shows.
        let screen = "✽ Skedaddling… (1s · thinking)\n  ⎿  Tip: Use /theme\n────\n❯ \n────\n  5h 9% (4h 53m) · 7d 38% (3d 15h)\n  ⏵⏵ auto mode on (shift+tab to cycle) · ← 1 agent\n";
        assert!(screen_shows_busy(screen));
        assert!(screen_shows_busy("✢ Cooking… (1m 5s · ↓ 3.1k tokens)\n────\n❯ \n────\n  footer\n"));
        // Finished, or cancelled with Esc: no spinner, no hint.
        assert!(!screen_shows_busy("✻ Churned for 4s · done\n────\n❯ \n────\n  5h 9% (4h 53m)\n  ⏵⏵ auto mode on\n"));
        assert!(!screen_shows_busy("  ⎿  Interrupted · What should Claude do instead?\n────\n❯ \n────\n  ⏵⏵ auto mode on\n"));
        // Prose that merely has an ellipsis and parentheses is not a spinner.
        assert!(!screen_shows_busy("Wait… (this is fine)\n(see below)\n────\n❯ \n────\n  x\n"));
    }

    #[test]
    fn busy_footer_only_counts_near_the_bottom() {
        // Claude quoting the phrase high up in its answer isn't the footer.
        let mut screen = String::from("the footer says esc to interrupt\n");
        for i in 0..20 {
            screen.push_str(&format!("line {i}\n"));
        }
        assert!(!screen_shows_busy(&screen));
        assert!(screen_shows_busy("x\n\n\n  ESC TO INTERRUPT\n\n\n"));
        assert!(!screen_shows_busy(""));
    }

    #[test]
    fn transcript_readers_cope_with_odd_files() {
        let d = tmpdir("transcripts");
        assert!(transcript_turn(&d.join("missing.jsonl")).is_err());
        assert!(transcript_last_model(&d.join("missing.jsonl")).is_err());
        let p = d.join("t.jsonl");
        std::fs::write(&p, "").unwrap();
        assert_ne!(transcript_turn(&p).unwrap(), Turn::Interrupted);
        assert_eq!(transcript_last_model(&p).unwrap(), None);
        // A huge record before the end: only the tail is read, the answer is still found.
        let big = format!("{{\"type\":\"assistant\",\"message\":{{\"model\":\"claude-opus-5-5\",\"content\":\"{}\"}}}}\n", "x".repeat(3 << 20));
        std::fs::write(&p, format!("{big}{{\"type\":\"assistant\",\"message\":{{\"model\":\"claude-haiku-5-5\"}}}}\n")).unwrap();
        assert_eq!(transcript_last_model(&p).unwrap().as_deref(), Some("claude-haiku-5-5"));
        assert_ne!(transcript_turn(&p).unwrap(), Turn::Interrupted);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn reads_the_last_reply() {
        let d = tmpdir("replies");
        let p = d.join("t.jsonl");
        let rec = |id: &str, blocks: &str| format!("{{\"type\":\"assistant\",\"message\":{{\"id\":\"{id}\",\"model\":\"claude-opus-5-5\",\"content\":[{blocks}]}}}}\n");
        let text = |t: &str| format!("{{\"type\":\"text\",\"text\":\"{t}\"}}");
        let tool = "{\"type\":\"tool_use\",\"name\":\"Bash\"}";
        // Nothing said yet: tool calls only.
        std::fs::write(&p, rec("m1", tool)).unwrap();
        assert_eq!(transcript_last_reply(&p).unwrap(), "");
        // The latest message wins; its blocks (one record each) are joined in order.
        let body = [
            rec("m1", &text("Looking around")),
            rec("m2", "{\"type\":\"thinking\",\"thinking\":\"hm\"}"),
            rec("m2", &text("Done.")),
            rec("m2", tool),
            rec("m2", &text("All tests pass.")),
            "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\"}]}}\n".into(),
            rec("m3", tool),
            "{\"type\":\"assistant\",\"isSidechain\":true,\"message\":{\"id\":\"s\",\"content\":[{\"type\":\"text\",\"text\":\"subagent\"}]}}\n".into(),
            "{\"type\":\"assistant\",\"message\":{\"id\":\"x\",\"model\":\"<synthetic>\",\"content\":[{\"type\":\"text\",\"text\":\"No response requested.\"}]}}\n".into(),
            "{\"type\":\"last-prompt\"}\nnot json\n".into(),
        ]
        .concat();
        std::fs::write(&p, body).unwrap();
        assert_eq!(transcript_last_reply(&p).unwrap(), "Done.\n\nAll tests pass.");
        assert!(transcript_last_reply(&d.join("missing.jsonl")).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn prompts_go_only_where_they_land_in_the_input_box() {
        assert!(check_sendable(Status::YourTurn, "fix it").is_ok());
        assert!(check_sendable(Status::Working, "and then this").is_ok(), "Claude queues it");
        assert!(check_sendable(Status::NeedsYou, "yes").is_err(), "would answer the permission question");
        assert!(check_sendable(Status::Exited, "hello").is_err());
        assert!(check_sendable(Status::YourTurn, "  \n ").is_err());
    }

    #[test]
    fn a_tabs_splits_are_saved_by_pane_place_and_restored_onto_new_windows() {
        let pane = |cwd: &str, group| SavedSession { cwd: cwd.into(), claude_session_id: None, project: cwd.into(), group, split: None };
        let mut saved = vec![pane("/a", 7), pane("/b", 8), pane("/c", 7), pane("/d", 7)];
        let windows = vec![Some(11), Some(12), Some(13), Some(14)];
        // Tab 7: /a on the left, /c over /d on the right.
        let tree = json!({"h": true, "bias": 0.7, "one": 11, "two": {"h": false, "bias": 0.25, "one": 13, "two": 14}});
        attach_splits(&mut saved, &windows, &BTreeMap::from([(7, tree)]));
        let split = saved[0].split.clone().expect("the tab's first pane carries its split");
        assert_eq!(split, json!({"h": true, "bias": 0.7, "one": 0, "two": {"h": false, "bias": 0.25, "one": 1, "two": 2}}));
        assert!(saved[1].split.is_none() && saved[2].split.is_none());

        // The file keeps it, and old files without it still load.
        let text = serde_json::to_string(&saved).unwrap();
        let back: Vec<SavedSession> = serde_json::from_str(&text).unwrap();
        assert_eq!(back[0].split, Some(split.clone()));
        let old: Vec<SavedSession> = serde_json::from_str(r#"[{"cwd":"/a","claude_session_id":null,"project":"a","group":1}]"#).unwrap();
        assert!(old[0].split.is_none());

        // Restored: tabs in order of first appearance, the tree on the new windows.
        let tabs = saved_tabs(&back);
        assert_eq!(tabs.iter().map(|t| t.iter().map(|s| s.cwd.as_str()).collect::<Vec<_>>()).collect::<Vec<_>>(),
            vec![vec!["/a", "/c", "/d"], vec!["/b"]]);
        let t = tree_to_windows(&split, &[Some(21), Some(22), Some(23)]).unwrap();
        assert_eq!(t, json!({"h": true, "bias": 0.7, "one": 21, "two": {"h": false, "bias": 0.25, "one": 22, "two": 23}}));
        // A pane that failed to open: its sibling takes its place.
        let t = tree_to_windows(&split, &[Some(21), None, Some(23)]).unwrap();
        assert_eq!(t, json!({"h": true, "bias": 0.7, "one": 21, "two": 23}));
        assert!(tree_to_windows(&split, &[Some(21), None, None]).is_none());
    }

    #[test]
    fn a_split_with_an_unsaved_pane_is_not_saved() {
        let pane = |cwd: &str| SavedSession { cwd: cwd.into(), claude_session_id: None, project: cwd.into(), group: 7, split: None };
        let mut saved = vec![pane("/a"), pane("/b")];
        // Window 99 is a plain shell, not a session.
        let tree = json!({"h": true, "bias": 0.5, "one": 11, "two": {"h": false, "bias": 0.5, "one": 12, "two": 99}});
        attach_splits(&mut saved, &[Some(11), Some(12)], &BTreeMap::from([(7, tree)]));
        assert!(saved[0].split.is_none());
    }

    #[test]
    fn closed_workspaces_keep_the_last_ten_without_copies() {
        let ws = |t: u64, cwds: &[&str]| ClosedWorkspace {
            closed_at: t,
            sessions: cwds.iter().map(|c| SavedSession { cwd: (*c).into(), claude_session_id: Some(format!("id{c}")), project: (*c).into(), group: 1, split: None }).collect(),
        };
        let mut h = vec![];
        for i in 0..12 {
            h = push_history(h, ws(i, &[&format!("/p{i}")]));
        }
        assert_eq!(h.len(), HISTORY_LEN);
        assert_eq!(h[0].closed_at, 11, "newest first");
        // The same conversations again (restored, closed again): moved to the front, not copied.
        h = push_history(h, ws(20, &["/p5"]));
        assert_eq!(h.len(), HISTORY_LEN);
        assert_eq!((h[0].closed_at, h.iter().filter(|w| w.sessions[0].cwd == "/p5").count()), (20, 1));
        // An empty deck closing keeps what was there.
        assert_eq!(push_history(h.clone(), ws(30, &[])).len(), HISTORY_LEN);
        assert_eq!(push_history(h, ws(30, &[]))[0].closed_at, 20);
    }

    #[test]
    fn workspace_files_round_trip() {
        let saved = vec![SavedSession { cwd: "/p/a".into(), claude_session_id: Some("c".into()), project: "a".into(), group: 3, split: None }];
        let text = serde_json::to_string_pretty(&saved).unwrap();
        let back: Vec<SavedSession> = serde_json::from_str(&text).unwrap();
        assert_eq!((back[0].cwd.as_str(), back[0].group), ("/p/a", 3));
    }

    #[test]
    fn finds_the_focused_window_in_kitty_ls() {
        let ls = |a: bool, b: bool| {
            json!([{"id": 1, "is_focused": a, "tabs": [{"id": 2, "windows": [
                {"id": 5, "is_focused": false}, {"id": 6, "is_focused": b}]}]}]).to_string()
        };
        assert_eq!(focused_in_ls(&ls(true, true)), Some(Some(6)));
        // kitty is not the focused app: no window has focus.
        assert_eq!(focused_in_ls(&ls(false, false)), Some(None));
        assert_eq!(focused_in_ls("[]"), Some(None));
        assert_eq!(focused_in_ls("not json"), None);
        assert_eq!(focused_in_ls("{}"), None);
        // kitty says "is_focused" for the last pane of a tab that isn't showing, too.
        let tabs = |showing: u64| {
            json!([{"id": 1, "is_focused": true, "tabs": [
                {"id": 2, "is_active": showing == 2, "windows": [{"id": 5, "is_focused": true}]},
                {"id": 3, "is_active": showing == 3, "windows": [{"id": 6, "is_focused": true}]}]}]).to_string()
        };
        assert_eq!(focused_in_ls(&tabs(2)), Some(Some(5)), "the first tab shows");
        assert_eq!(focused_in_ls(&tabs(3)), Some(Some(6)));
    }

    #[test]
    fn a_pane_is_on_screen_only_in_the_tab_that_shows() {
        // Tab 2 shows panes 5 and 6 side by side (6 focused); tab 3, behind it, holds 7.
        let ls = |focused: bool, layout: &str| {
            json!([{"id": 1, "is_focused": focused, "tabs": [
                {"id": 2, "is_active": true, "layout": layout, "windows": [
                    {"id": 5, "is_active": false}, {"id": 6, "is_active": true}]},
                {"id": 3, "is_active": false, "layout": "splits", "windows": [
                    {"id": 7, "is_active": true}]}]}]).to_string()
        };
        let view = |drawn, kitty_focused| Some(PaneView { drawn, kitty_focused });
        // The pane beside the one you type in is on screen too.
        assert_eq!(pane_view_in_ls(&ls(true, "splits"), 5), view(true, true));
        assert_eq!(pane_view_in_ls(&ls(true, "splits"), 6), view(true, true));
        // A tab behind is not, whatever its own active pane.
        assert_eq!(pane_view_in_ls(&ls(true, "splits"), 7), view(false, true));
        // Zoomed in (stack): only the active pane shows.
        assert_eq!(pane_view_in_ls(&ls(true, "stack"), 5), view(false, true));
        assert_eq!(pane_view_in_ls(&ls(true, "stack"), 6), view(true, true));
        // Another app has the keyboard: drawn, but whether you see it is KWin's to say.
        assert_eq!(pane_view_in_ls(&ls(false, "splits"), 5), view(true, false));
        assert_eq!(pane_view_in_ls(&ls(true, "splits"), 99), None);
        assert_eq!(pane_view_in_ls("not json", 5), None);
    }

    #[test]
    fn the_digest_counts_only_what_began_waiting_while_away() {
        let mut old = session("old", 1, None, Status::YourTurn, false);
        old.since = 1_000;
        let mut fresh = session("fresh", 2, None, Status::NeedsYou, false);
        fresh.since = 5_000;
        let mut seen = session("seen", 3, None, Status::YourTurn, true);
        seen.since = 6_000;
        let mut busy = session("busy", 4, None, Status::Working, true);
        busy.since = 7_000;
        let all = vec![old, fresh, seen, busy];
        let sids = |v: Vec<Session>| v.into_iter().map(|s| s.sid).collect::<Vec<_>>();
        assert_eq!(sids(waiting_since(&all, 0)), ["old", "fresh"]);
        assert_eq!(sids(waiting_since(&all, 4_000)), ["fresh"], "red since this morning is not news");
        assert!(waiting_since(&all, 9_000).is_empty());
    }

    #[test]
    fn reminders_are_for_blocked_sessions_and_never_while_you_are_in_the_deck() {
        let mut blocked = session("blocked", 1, None, Status::NeedsYou, false);
        blocked.since = 1_000;
        let mut done = session("done", 2, None, Status::YourTurn, false);
        done.since = 1_000;
        let mut seen = session("seen", 3, None, Status::NeedsYou, true);
        seen.since = 1_000;
        let mut fresh = session("fresh", 4, None, Status::NeedsYou, false);
        fresh.since = 290_000;
        let mut all = vec![blocked, done, seen, fresh];
        let (mut phoned, five_min, now) = (HashSet::new(), 300_000, 301_000);

        // In the deck: nothing, but the wait counts as reminded (no pop as you leave). A
        // phone ping is for being away from the computer: it is not held back for later.
        let (due, phone) = reminders_due(&mut all, &mut phoned, now, five_min, five_min, true);
        assert!(due.is_empty() && phone.is_empty());
        assert!(all[0].reminded);
        let (due, _) = reminders_due(&mut all, &mut phoned, now, five_min, 0, false);
        assert!(due.is_empty(), "already counted");

        // Away: only the blocked one, once. The finished one gets no reminder, but does get a phone ping.
        let mut all = vec![all[0].clone(), all[1].clone(), all[2].clone(), all[3].clone()];
        all[0].reminded = false;
        let (due, phone) = reminders_due(&mut all, &mut phoned, now, five_min, five_min, false);
        let names = |v: &[Session]| v.iter().map(|s| s.sid.clone()).collect::<Vec<_>>();
        assert_eq!(names(&due), [all[0].sid.clone()]);
        assert_eq!(names(&phone), [all[0].sid.clone(), all[1].sid.clone()]);
        let (due, phone) = reminders_due(&mut all, &mut phoned, now + 10_000, five_min, five_min, false);
        assert!(due.is_empty() && phone.is_empty(), "once per wait");
        // Switched off.
        let (due, phone) = reminders_due(&mut all, &mut HashSet::new(), now, 0, 0, false);
        assert!(due.is_empty() && phone.is_empty());
    }
}

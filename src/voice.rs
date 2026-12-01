//! Voice prompts: press Meta+Space anywhere, say what you want, and a deck session
//! starts on it.
//!
//! `claude-deck voice` (the shortcut) becomes a short-lived process that listens
//! through `parec`, notices when you stop talking, turns the recording into text
//! with a local Whisper model (`stt.py`, faster-whisper, loaded while you talk) and
//! starts a session on it, in the project you named. Nothing leaves the machine
//! except the prompt itself, which goes to Claude like any other.
//!
//! The panel draws all of it: it long-polls this process (`voice watch`) on its own
//! socket, for the phase and the microphone levels. Pressing the shortcut again
//! sends what you said at once; `voice cancel` drops it.

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream as StdStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};

use crate::config::{self, Config};
use crate::locked::Locked;
use crate::proto::{self, Request};
use crate::{now_ms, paths, picker};

const STT_PY: &str = include_str!("assets/voice/stt.py");
/// The start chime (`make_chime.py` renders it).
const LISTEN_WAV: &[u8] = include_bytes!("assets/voice/listen.wav");
/// `voice.sound_listen` naming the chime above.
pub const BUILTIN_LISTEN: &str = "deck:listen";

/// One level frame: 50 ms of 16 kHz mono.
pub const FRAME_MS: u64 = 50;
const RATE: u32 = 16_000;
const FRAME_SAMPLES: usize = (RATE as u64 * FRAME_MS / 1000) as usize;
/// How many recent levels a watcher gets: 2.4 s, enough to catch up after a slow poll.
const LEVELS_KEPT: usize = 48;

pub fn socket() -> PathBuf {
    paths::runtime_dir().join("voice.sock")
}

/// `~/.local/share/claude-deck/voice`: the Whisper environment and its helper.
pub fn voice_dir() -> PathBuf {
    paths::data_dir().join("voice")
}

pub fn python() -> PathBuf {
    voice_dir().join("env/bin/python")
}

fn helper() -> PathBuf {
    voice_dir().join("stt.py")
}

/// The helper as this binary knows it, rewritten when it changed (after an upgrade).
fn write_helper() -> Result<PathBuf> {
    let p = helper();
    if std::fs::read_to_string(&p).ok().as_deref() != Some(STT_PY) {
        std::fs::create_dir_all(voice_dir())?;
        std::fs::write(&p, STT_PY)?;
    }
    Ok(p)
}

// ---- Hearing when you start and stop talking -------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// Nothing yet.
    Waiting,
    /// You are talking (or pausing between words).
    Speaking,
    /// You stopped: a long enough pause after speech, or the longest prompt.
    Ended,
    /// You never started.
    NoSpeech,
}

/// Energy-based speech detection on 50 ms frames, against a noise floor it learns as
/// it goes (minimum statistics: quiet frames pull it down at once, it creeps up
/// slowly), so it works in a quiet room and next to a fan alike.
pub struct Vad {
    floor: f32,
    t_ms: u64,
    started: bool,
    loud_run: u32,
    speech_ms: u64,
    silent_ms: u64,
    silence_ms: u64,
    wait_ms: u64,
    max_ms: u64,
}

impl Vad {
    /// The first frames may hold the start chime: they don't count as speech.
    const GRACE_MS: u64 = 250;

    pub fn new(silence_ms: u64, wait_ms: u64, max_ms: u64) -> Vad {
        Vad { floor: 0.0, t_ms: 0, started: false, loud_run: 0, speech_ms: 0, silent_ms: 0, silence_ms, wait_ms, max_ms }
    }

    pub fn floor(&self) -> f32 {
        self.floor.max(-75.0)
    }

    pub fn heard_speech(&self) -> bool {
        self.started
    }

    /// One frame's level, in dBFS.
    pub fn feed(&mut self, db: f32) -> Heard {
        self.t_ms += FRAME_MS;
        if self.t_ms == FRAME_MS || db < self.floor {
            self.floor = db;
        } else {
            self.floor += 0.05; // 1 dB a second
        }
        let floor = self.floor();
        let on = (floor + 12.0).max(-48.0);
        let off = (floor + 7.0).max(-52.0);
        if db > on && self.t_ms > Self::GRACE_MS {
            self.loud_run += 1;
        } else {
            self.loud_run = 0;
        }
        if !self.started {
            if self.loud_run >= 2 {
                self.started = true;
                self.speech_ms = 2 * FRAME_MS;
            } else if self.t_ms >= self.wait_ms.min(self.max_ms) {
                return Heard::NoSpeech;
            }
        } else if db > off {
            self.silent_ms = 0;
            self.speech_ms += FRAME_MS;
        } else {
            self.silent_ms += FRAME_MS;
        }
        if self.started && (self.t_ms >= self.max_ms || (self.silent_ms >= self.silence_ms && self.speech_ms >= 250)) {
            return Heard::Ended;
        }
        if self.started { Heard::Speaking } else { Heard::Waiting }
    }

    /// How loud a frame is for the panel's meter, 0 to 1: how far above the floor.
    pub fn meter(&self, db: f32) -> f32 {
        (((db - self.floor()) - 4.0) / 30.0).clamp(0.0, 1.0)
    }
}

pub fn frame_db(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return -90.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum / samples.len() as f64).sqrt();
    (20.0 * (rms.max(1.0) / 32768.0).log10()) as f32
}

pub fn wav_bytes(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&RATE.to_le_bytes());
    b.extend_from_slice(&(RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

// ---- Which project you meant -------------------------------------------------

fn words(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

fn within_one_edit(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Greater => i += 1,
            std::cmp::Ordering::Less => j += 1,
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    edits + (a.len() - i) + (b.len() - j) <= 1
}

/// The project a prompt names, out of `projects` (folders, most relevant first).
/// "In claude deck, fix …" finds ~/code/claude-deck, however Whisper spaced or
/// hyphenated it. A long name matches anywhere (and survives one misheard letter);
/// a short one ("api", "docs") only right after "in", "on", "for" …, or before
/// "project" / "repo", so "update the docs" doesn't wander off into a docs folder.
pub fn route(text: &str, projects: &[String]) -> Option<String> {
    let said = words(text);
    let mut best: Option<(usize, &String)> = None;
    for p in projects {
        let Some(name) = Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let target: String = words(&name).concat();
        if target.len() < 3 {
            continue;
        }
        let long = target.len() >= 6;
        let found = (0..said.len()).any(|i| {
            (i + 1..=said.len().min(i + 4)).any(|j| {
                let joined = said[i..j].concat();
                let same = joined == target || (target.len() >= 8 && within_one_edit(&joined, &target));
                if !same {
                    return false;
                }
                let before = i.checked_sub(1).map(|k| said[k].as_str());
                let after = said.get(j).map(String::as_str);
                long || matches!(before, Some("in" | "on" | "for" | "at" | "inside" | "into" | "to"))
                    || matches!(after, Some("project" | "repo" | "repository" | "folder"))
            })
        });
        if found && best.is_none_or(|(len, _)| target.len() > len) {
            best = Some((target.len(), p));
        }
    }
    best.map(|(_, p)| p.clone())
}

/// Words Whisper should expect. Written as a sentence, with names spelled the way
/// they are said: Whisper copies the hint's style, and "claude-deck, api, …" has it
/// hyphenating whole sentences.
pub fn whisper_hint(projects: &[String]) -> String {
    let names: Vec<String> =
        projects.iter().filter_map(|p| Path::new(p).file_name()).map(|n| n.to_string_lossy().replace(['-', '_', '.'], " ")).take(20).collect();
    format!("Talking to Claude Code about my projects: Claude Deck, {}.", names.join(", "))
}

/// What Whisper says to silence.
fn is_filler(text: &str) -> bool {
    let w = words(text).join(" ");
    w.is_empty() || ["you", "thank you", "thanks", "thanks for watching", "thank you for watching", "bye", "okay"].contains(&w.as_str())
}

/// A prompt as Claude gets it: trimmed, and never mistaken for an option.
pub fn clean_prompt(text: &str) -> String {
    text.trim().trim_start_matches(['-', '—', '–']).trim().to_string()
}

// ---- Pausing what plays --------------------------------------------------------

fn gdbus(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("gdbus").arg("call").arg("--session").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Media players that are playing now (MPRIS). KDE Connect's are your phone's: left alone.
fn playing_players() -> Vec<String> {
    let Some(names) = gdbus(&["--dest", "org.freedesktop.DBus", "--object-path", "/org/freedesktop/DBus", "--method", "org.freedesktop.DBus.ListNames"]) else {
        return vec![];
    };
    names
        .split(['\'', '"'])
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2.") && !n.contains("kdeconnect"))
        .filter(|n| {
            gdbus(&[
                "--dest",
                n,
                "--object-path",
                "/org/mpris/MediaPlayer2",
                "--method",
                "org.freedesktop.DBus.Properties.Get",
                "org.mpris.MediaPlayer2.Player",
                "PlaybackStatus",
            ])
            .is_some_and(|s| s.contains("Playing"))
        })
        .map(String::from)
        .collect()
}

fn player(name: &str, method: &str) {
    let m = format!("org.mpris.MediaPlayer2.Player.{method}");
    gdbus(&["--dest", name, "--object-path", "/org/mpris/MediaPlayer2", "--method", &m]);
}

/// Pauses what plays for as long as it lives, then plays it again.
struct MediaPause(Vec<String>);

impl MediaPause {
    fn start(enabled: bool) -> MediaPause {
        if !enabled {
            return MediaPause(vec![]);
        }
        let players = playing_players();
        for p in &players {
            player(p, "Pause");
        }
        MediaPause(players)
    }

    fn resume(&mut self) {
        for p in self.0.drain(..) {
            player(&p, "Play");
        }
    }
}

impl Drop for MediaPause {
    fn drop(&mut self) {
        self.resume();
    }
}

/// The file to play for a `sound_*` setting: the built-in chime is written out first.
fn sound_file(setting: &str) -> Option<PathBuf> {
    if setting == BUILTIN_LISTEN {
        let p = voice_dir().join("listen.wav");
        if std::fs::read(&p).ok().as_deref() != Some(LISTEN_WAV) {
            std::fs::create_dir_all(voice_dir()).ok()?;
            std::fs::write(&p, LISTEN_WAV).ok()?;
        }
        return Some(p);
    }
    let p = PathBuf::from(config::expand_tilde(setting));
    (!setting.is_empty() && p.exists()).then_some(p)
}

fn chime(enabled: bool, setting: &str) {
    let Some(path) = enabled.then(|| sound_file(setting)).flatten() else {
        return;
    };
    if let Ok(mut child) = std::process::Command::new("pw-play")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || child.wait());
    }
}

// ---- What the panel sees -------------------------------------------------------

#[derive(Serialize, Clone, Debug, Default)]
pub struct State {
    pub seq: u64,
    /// listening · transcribing · starting · done · error · canceled
    pub phase: String,
    /// You have started talking.
    pub heard: bool,
    /// The latest meter levels (0 to 1), oldest first; `level_seq` counts every frame.
    pub levels: Vec<f32>,
    pub level_seq: u64,
    /// What you said, once transcribed.
    pub text: String,
    /// Where the session goes: the project's folder name, and its path.
    pub project: String,
    pub cwd: String,
    pub model: String,
    /// Why it stopped, for "error".
    pub message: String,
    /// When listening began (unix ms).
    pub started: u64,
}

struct Shared {
    state: Mutex<State>,
    rev: watch::Sender<u64>,
    ctl: mpsc::UnboundedSender<Control>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Control {
    /// Stop listening and send what was said.
    Finish,
    Cancel,
}

impl Shared {
    fn update(&self, f: impl FnOnce(&mut State)) {
        let seq = {
            let mut st = self.state.locked();
            f(&mut st);
            st.seq += 1;
            st.seq
        };
        self.rev.send_replace(seq);
    }
}

async fn serve(sh: Arc<Shared>, stream: UnixStream) -> Result<()> {
    let (r, mut w) = stream.into_split();
    let mut lines = tokio::io::BufReader::new(r).lines();
    while let Some(line) = lines.next_line().await? {
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let resp = match req["op"].as_str() {
            Some("watch") => {
                let since = req["since"].as_u64().unwrap_or(0);
                let mut rx = sh.rev.subscribe();
                if *rx.borrow() <= since {
                    let _ = tokio::time::timeout(Duration::from_secs(25), rx.wait_for(|r| *r > since)).await;
                }
                // While listening every frame is a change: gather a few per answer, so
                // the panel isn't started twenty times a second.
                if sh.state.locked().phase == "listening" {
                    tokio::time::sleep(Duration::from_millis(70)).await;
                }
                serde_json::to_value(sh.state.locked().clone())?
            }
            Some("finish") => {
                let _ = sh.ctl.send(Control::Finish);
                json!({ "ok": true })
            }
            Some("cancel") => {
                let _ = sh.ctl.send(Control::Cancel);
                json!({ "ok": true })
            }
            _ => json!({ "error": "bad request" }),
        };
        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        if w.write_all(out.as_bytes()).await.is_err() {
            break;
        }
    }
    Ok(())
}

// ---- The client side -------------------------------------------------------------

fn ask(op: Value, timeout: Duration) -> Result<Value> {
    let mut s = StdStream::connect(socket())?;
    s.set_read_timeout(Some(timeout))?;
    let mut line = op.to_string();
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut resp = String::new();
    BufReader::new(s).read_line(&mut resp)?;
    Ok(serde_json::from_str(resp.trim())?)
}

/// `voice watch`: for the panel. Waits (cheaply) for a voice prompt to begin, then
/// answers with its state as soon as it moves past `since`; after 25 s with nothing,
/// `{"phase": "idle"}`.
pub fn watch(since: u64) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        if let Ok(v) = ask(json!({ "op": "watch", "since": since }), Duration::from_secs(30)) {
            println!("{v}");
            return Ok(());
        }
        if Instant::now() >= deadline {
            println!("{}", json!({ "phase": "idle", "seq": since }));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

pub fn cancel() -> Result<()> {
    ask(json!({ "op": "cancel" }), Duration::from_secs(2)).map(|_| ()).context("no voice prompt is listening")
}

/// For trying voice prompts out without a microphone or a deck.
#[derive(Debug, Default, Clone)]
pub struct Trial {
    /// Listen to this file (played in real time) instead of the microphone.
    pub audio: Option<PathBuf>,
    /// Print the session instead of starting it.
    pub dry_run: bool,
}

/// The shortcut: start listening, or, while listening, send what was said.
pub fn toggle(trial: Trial) -> Result<()> {
    if ask(json!({ "op": "finish" }), Duration::from_secs(2)).is_ok() {
        return Ok(());
    }
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    rt.block_on(listen(trial))
}

// ---- Listening ---------------------------------------------------------------------

/// The Whisper helper, started at once so the model loads while you talk.
struct Stt {
    child: tokio::process::Child,
    out: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
}

impl Stt {
    async fn start(v: &config::Voice) -> Result<Stt> {
        let py = python();
        if !py.exists() {
            anyhow::bail!("Voice isn't set up yet. Run: claude-deck voice setup");
        }
        let script = write_helper()?;
        let mut child = tokio::process::Command::new(py)
            .arg(script)
            .args(["--model", &v.stt_model, "--language", &v.language, "--device", &v.stt_device])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("could not start the speech-to-text helper")?;
        let out = tokio::io::BufReader::new(child.stdout.take().context("no stdout")?).lines();
        Ok(Stt { child, out })
    }

    async fn transcribe(&mut self, wav: &Path, hint: &str) -> Result<String> {
        let req = json!({ "wav": wav, "hint": hint }).to_string() + "\n";
        self.child.stdin.as_mut().context("no stdin")?.write_all(req.as_bytes()).await?;
        // "ready" comes first, unless the model failed to load.
        loop {
            let line = self.out.next_line().await?.context("the speech-to-text helper stopped")?;
            let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            if let Some(e) = v["error"].as_str() {
                anyhow::bail!("{e}");
            }
            if let Some(t) = v["text"].as_str() {
                return Ok(t.to_string());
            }
        }
    }
}

/// A user-configured speech-to-text command ("{wav}" is the recording).
async fn run_stt_command(cmd: &[String], wav: &Path) -> Result<String> {
    let w = wav.display().to_string();
    let args: Vec<String> = cmd.iter().map(|a| config::expand_tilde(&a.replace("{wav}", &w))).collect();
    let out = tokio::process::Command::new(&args[0]).args(&args[1..]).output().await.with_context(|| format!("could not run {}", args[0]))?;
    if !out.status.success() {
        anyhow::bail!("{} failed: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).split_whitespace().collect::<Vec<_>>().join(" "))
}

fn recorder(audio: Option<&Path>) -> Result<tokio::process::Child> {
    if let Some(file) = audio {
        let mut c = tokio::process::Command::new("ffmpeg");
        c.args(["-loglevel", "error", "-re", "-i"]).arg(file).args(["-f", "s16le", "-ar", "16000", "-ac", "1", "-"]);
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).kill_on_drop(true);
        return c.spawn().context("could not run ffmpeg");
    }
    let mut parec = tokio::process::Command::new("parec");
    parec.args(["--raw", "--rate=16000", "--channels=1", "--format=s16le", "--latency-msec=50", "--client-name=Claude Deck", "--stream-name=Voice prompt"]);
    let mut pw = tokio::process::Command::new("pw-record");
    pw.args(["--rate", "16000", "--channels", "1", "--format", "s16", "--media-name", "Voice prompt", "-"]);
    for mut c in [parec, pw] {
        c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
        if let Ok(child) = c.spawn() {
            return Ok(child);
        }
    }
    anyhow::bail!("no way to record: install pulseaudio-utils (parec) or pipewire (pw-record)")
}

fn short_model(m: &str) -> String {
    let mut c = m.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

async fn listen(trial: Trial) -> Result<()> {
    std::fs::create_dir_all(paths::runtime_dir())?;
    let Some(_lock) = crate::daemon::acquire_lock(&paths::runtime_dir().join("voice.lock"))? else {
        return Ok(()); // a second press racing the first: the first one listens
    };
    let sock = socket();
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).with_context(|| format!("bind {}", sock.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
    }

    let cfg = Config::load();
    let v = cfg.voice.clone();
    let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel();
    let start = now_ms();
    let state = State { seq: start, phase: "listening".into(), model: short_model(&v.model), started: start, ..State::default() };
    let (rev, _) = watch::channel(start);
    let sh = Arc::new(Shared { state: Mutex::new(state), rev, ctl: ctl_tx });

    let sh2 = sh.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let sh = sh2.clone();
            tokio::spawn(async move {
                let _ = serve(sh, stream).await;
            });
        }
    });

    let outcome = hear_and_start(&sh, &cfg, &mut ctl_rx, &trial).await;
    match outcome {
        Ok(true) => {}
        Ok(false) => sh.update(|s| s.phase = "canceled".into()),
        Err(e) => {
            eprintln!("claude-deck voice: {e:#}");
            sh.update(|s| {
                s.phase = "error".into();
                s.message = format!("{e:#}");
            });
        }
    }
    // Long enough for the panel to see how it ended, and show it.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let _ = std::fs::remove_file(&sock);
    Ok(())
}

/// Ok(false): canceled.
async fn hear_and_start(sh: &Arc<Shared>, cfg: &Config, ctl: &mut mpsc::UnboundedReceiver<Control>, trial: &Trial) -> Result<bool> {
    let v = &cfg.voice;
    let mut stt = if v.stt_command.is_empty() { Some(Stt::start(v).await?) } else { None };
    let mut media = MediaPause::start(v.pause_media && trial.audio.is_none());
    chime(v.sounds && trial.audio.is_none(), &v.sound_listen);

    let mut rec = recorder(trial.audio.as_deref())?;
    let mut pcm = rec.stdout.take().context("no audio")?;
    let mut vad = Vad::new(v.silence_ms, v.wait_s * 1000, v.max_s * 1000);
    let mut samples: Vec<i16> = Vec::with_capacity(RATE as usize * 10);
    let mut buf = vec![0u8; FRAME_SAMPLES * 2];
    let mut levels: Vec<f32> = vec![];
    let ended = loop {
        tokio::select! {
            r = pcm.read_exact(&mut buf) => {
                if r.is_err() {
                    if trial.audio.is_none() {
                        anyhow::bail!("the microphone stopped");
                    }
                    // The file is over: silence from here on.
                    tokio::time::sleep(Duration::from_millis(FRAME_MS)).await;
                    buf.fill(0);
                }
                let frame: Vec<i16> = buf.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
                let db = frame_db(&frame);
                samples.extend_from_slice(&frame);
                let heard = vad.feed(db);
                levels.push(vad.meter(db));
                if levels.len() > LEVELS_KEPT {
                    levels.remove(0);
                }
                let (lv, speaking) = (levels.clone(), vad.heard_speech());
                sh.update(|s| {
                    s.levels = lv;
                    s.level_seq += 1;
                    s.heard = speaking;
                });
                match heard {
                    Heard::Ended => break true,
                    Heard::NoSpeech => break false,
                    _ => {}
                }
            }
            c = ctl.recv() => match c {
                // Pressed again before saying anything: nothing to send.
                Some(Control::Finish) => break vad.heard_speech(),
                _ => return Ok(false),
            }
        }
    };
    let _ = rec.kill().await;
    media.resume();
    if !ended {
        anyhow::bail!("I didn't hear anything");
    }

    sh.update(|s| {
        s.phase = "transcribing".into();
        s.levels.clear();
    });
    let wav = paths::runtime_dir().join("voice-prompt.wav");
    std::fs::write(&wav, wav_bytes(&samples))?;
    let projects: Vec<String> = picker::projects(cfg).into_iter().map(|(p, _)| p).filter(|p| Path::new(p) != paths::home()).collect();
    let hint = whisper_hint(&projects);
    let heard = tokio::select! {
        r = async {
            match stt.as_mut() {
                Some(stt) => tokio::time::timeout(Duration::from_secs(90), stt.transcribe(&wav, &hint)).await.context("speech to text took too long")?,
                None => run_stt_command(&v.stt_command, &wav).await,
            }
        } => r?,
        Some(Control::Cancel) = ctl.recv() => return Ok(false),
    };
    let _ = std::fs::remove_file(&wav);
    drop(stt);
    let text = clean_prompt(&heard);
    if is_filler(&text) {
        anyhow::bail!("I didn't catch that");
    }

    let cwd = route(&text, &projects).unwrap_or_else(|| config::expand_tilde(&v.default_dir));
    let project = Path::new(&cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "~".into());
    sh.update(|s| {
        s.phase = "starting".into();
        s.text = text.clone();
        s.cwd = cwd.clone();
        s.project = if Path::new(&cwd) == paths::home() { "~".into() } else { project };
    });
    let mut args: Vec<String> = vec![];
    if !v.model.is_empty() {
        args.extend(["--model".to_string(), v.model.clone()]);
    }
    args.extend(v.claude_args.iter().cloned());
    if trial.dry_run {
        println!("{}", json!({ "cwd": cwd, "prompt": text, "args": args, "open_deck": v.open_deck }));
    } else {
        let (cwd2, text2, open) = (cwd.clone(), text.clone(), v.open_deck);
        tokio::task::spawn_blocking(move || start_session(&cwd2, &text2, args, open)).await??;
    }
    chime(v.sounds && trial.audio.is_none(), &v.sound_done);
    sh.update(|s| s.phase = "done".into());
    Ok(true)
}

/// A new deck session in `cwd` that starts on `prompt`: a tab in the running deck, or
/// the first pane of a new one (minimized unless `open`).
fn start_session(cwd: &str, prompt: &str, args: Vec<String>, open: bool) -> Result<()> {
    if proto::daemon_running() {
        proto::call(&Request::Launch { cwd: cwd.into(), prompt: prompt.into(), args, raise: open }, Duration::from_secs(10))?;
        return Ok(());
    }
    let mut extra = vec!["--prompt".to_string(), prompt.to_string()];
    if !open {
        extra.push("--minimized".into());
    }
    extra.push("--".into());
    extra.extend(args);
    crate::start_daemon_with(Some(PathBuf::from(cwd)), &extra)
}

// ---- Setup -------------------------------------------------------------------------

/// `claude-deck voice model [NAME]`: prints the model voice sessions use, or sets it.
/// "deck" (or "") means whatever deck sessions use. The next Meta+Space picks it up.
pub fn model(name: Option<String>) -> Result<()> {
    if let Some(name) = name {
        let name = name.trim();
        let value = if name == "deck" { "" } else { name };
        Config::set(&["voice", "model"], json!(value)).map_err(anyhow::Error::msg)?;
    }
    let cfg = Config::try_load().map_err(anyhow::Error::msg)?;
    println!("{}", if cfg.voice.model.is_empty() { "deck" } else { &cfg.voice.model });
    Ok(())
}

/// `claude-deck voice setup`: a private Python with faster-whisper, and the model
/// downloaded, so the first prompt doesn't wait. With `uv` it brings its own Python
/// 3.12; without it, the system's python3 makes the environment.
pub fn setup() -> Result<()> {
    let cfg = Config::load();
    let dir = voice_dir();
    std::fs::create_dir_all(&dir)?;
    let env = dir.join("env");
    let run = |c: &mut std::process::Command| -> Result<()> {
        let st = c.status().with_context(|| format!("could not run {:?}", c.get_program()))?;
        if !st.success() {
            anyhow::bail!("{:?} failed", c.get_program());
        }
        Ok(())
    };
    let has_uv = std::process::Command::new("uv").arg("--version").output().is_ok_and(|o| o.status.success());
    if !python().exists() {
        println!("Making a Python environment for speech to text in {}", env.display());
        if has_uv {
            run(std::process::Command::new("uv").args(["venv", "--quiet", "--python", "3.12"]).arg(&env))?;
        } else {
            run(std::process::Command::new("python3").args(["-m", "venv"]).arg(&env))?;
        }
    }
    println!("Installing faster-whisper (offline speech to text)…");
    if has_uv {
        run(std::process::Command::new("uv").args(["pip", "install", "--quiet", "faster-whisper"]).env("VIRTUAL_ENV", &env))?;
    } else {
        run(std::process::Command::new(env.join("bin/pip")).args(["install", "--quiet", "faster-whisper"]))?;
    }
    let script = write_helper()?;
    println!("Downloading the {} model…", cfg.voice.stt_model);
    let out =
        std::process::Command::new(python()).arg(script).args(["--model", &cfg.voice.stt_model, "--device", &cfg.voice.stt_device, "--warmup"]).output()?;
    let line = String::from_utf8_lossy(&out.stdout);
    if !line.contains("\"ready\"") {
        anyhow::bail!("the model did not load: {}{}", line.trim(), String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or(""));
    }
    println!("Voice prompts are ready: press Meta+Space and talk.");
    Ok(())
}

/// For `doctor`: what voice prompts still need, if anything.
pub fn readiness(cfg: &Config) -> std::result::Result<String, String> {
    let rec = ["parec", "pw-record"].into_iter().find(|t| std::process::Command::new(t).arg("--version").output().is_ok());
    let Some(rec) = rec else {
        return Err("no recorder: install pulseaudio-utils (parec)".into());
    };
    if !cfg.voice.stt_command.is_empty() {
        return Ok(format!("voice: {rec}, speech to text by {}", cfg.voice.stt_command[0]));
    }
    if !python().exists() {
        return Err("voice: not set up (run `claude-deck voice setup` for Meta+Space prompts)".into());
    }
    Ok(format!(
        "voice: {rec}, Whisper {} on {}, sessions on {}",
        cfg.voice.stt_model,
        cfg.voice.stt_device,
        if cfg.voice.model.is_empty() { "the default model" } else { &cfg.voice.model }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(vad: &mut Vad, db: f32, ms: u64) -> Heard {
        let mut h = Heard::Waiting;
        for _ in 0..ms / FRAME_MS {
            h = vad.feed(db);
            if matches!(h, Heard::Ended | Heard::NoSpeech) {
                break;
            }
        }
        h
    }

    #[test]
    fn hears_speech_then_the_pause_after_it() {
        let mut vad = Vad::new(1000, 8000, 60_000);
        assert_eq!(feed(&mut vad, -60.0, 500), Heard::Waiting);
        assert_eq!(feed(&mut vad, -25.0, 1500), Heard::Speaking);
        // A short pause between words doesn't end it.
        assert_eq!(feed(&mut vad, -60.0, 600), Heard::Speaking);
        assert_eq!(feed(&mut vad, -22.0, 800), Heard::Speaking);
        assert_eq!(feed(&mut vad, -60.0, 1100), Heard::Ended);
    }

    #[test]
    fn gives_up_when_nobody_talks() {
        let mut vad = Vad::new(1000, 3000, 60_000);
        assert_eq!(feed(&mut vad, -55.0, 2900), Heard::Waiting);
        assert_eq!(feed(&mut vad, -55.0, 200), Heard::NoSpeech);
        assert!(!vad.heard_speech());
    }

    #[test]
    fn a_noisy_room_is_not_speech() {
        // A fan at -38 dB, with a little flutter, never counts as talking.
        let mut vad = Vad::new(1000, 3000, 60_000);
        let mut h = Heard::Waiting;
        for i in 0..70 {
            h = vad.feed(-38.0 + (i % 3) as f32);
            if h != Heard::Waiting {
                break;
            }
        }
        assert_eq!(h, Heard::NoSpeech);
        // Over the same fan, speech is still heard.
        let mut vad = Vad::new(1000, 8000, 60_000);
        feed(&mut vad, -38.0, 500);
        assert_eq!(feed(&mut vad, -20.0, 300), Heard::Speaking);
    }

    #[test]
    fn the_start_chime_is_not_speech() {
        let mut vad = Vad::new(1000, 8000, 60_000);
        assert_eq!(vad.feed(-60.0), Heard::Waiting);
        assert_eq!(vad.feed(-15.0), Heard::Waiting);
        assert_eq!(vad.feed(-15.0), Heard::Waiting);
        assert!(!vad.heard_speech());
    }

    #[test]
    fn talking_right_away_still_counts() {
        // Already talking at the first frame: the floor starts high, and the first
        // breath between words brings it down.
        let mut vad = Vad::new(1000, 8000, 60_000);
        feed(&mut vad, -22.0, 400);
        vad.feed(-58.0);
        assert_eq!(feed(&mut vad, -22.0, 300), Heard::Speaking);
    }

    #[test]
    fn the_longest_prompt_ends_it() {
        let mut vad = Vad::new(1000, 8000, 3000);
        feed(&mut vad, -60.0, 300);
        assert_eq!(feed(&mut vad, -20.0, 5000), Heard::Ended);
    }

    #[test]
    fn meter_is_relative_to_the_room() {
        let mut vad = Vad::new(1000, 8000, 60_000);
        feed(&mut vad, -50.0, 500);
        assert_eq!(vad.meter(-50.0), 0.0);
        assert!(vad.meter(-30.0) > 0.4);
        assert_eq!(vad.meter(0.0), 1.0);
    }

    #[test]
    fn frame_levels() {
        assert_eq!(frame_db(&[]), -90.0);
        assert!(frame_db(&[0; 800]) < -89.0);
        let loud: Vec<i16> = (0..800).map(|i| if i % 2 == 0 { 16384 } else { -16384 }).collect();
        assert!((frame_db(&loud) - -6.02).abs() < 0.1);
    }

    #[test]
    fn wav_header() {
        let b = wav_bytes(&[1, -1, 300]);
        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 36 + 6);
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(b[40..44].try_into().unwrap()), 6);
        assert_eq!(b.len(), 50);
        assert_eq!(&b[44..46], &1i16.to_le_bytes());
    }

    fn projects() -> Vec<String> {
        ["/h/code/claude-deck", "/h/code/api", "/h/code/docs", "/h/code/my_website", "/h/code/x"].iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn routes_to_the_project_you_name() {
        let p = projects();
        assert_eq!(route("In Claude Deck, fix the flaky test", &p).as_deref(), Some("/h/code/claude-deck"));
        assert_eq!(route("in claude-deck add a voice mode", &p).as_deref(), Some("/h/code/claude-deck"));
        assert_eq!(route("open claudedeck and run the tests", &p).as_deref(), Some("/h/code/claude-deck"));
        assert_eq!(route("in Claude Beck, fix it", &p).as_deref(), Some("/h/code/claude-deck"), "one misheard letter");
        assert_eq!(route("update the footer on my website", &p).as_deref(), Some("/h/code/my_website"));
        assert_eq!(route("in the api, add pagination", &p), None, "'the' between");
        assert_eq!(route("in api add pagination", &p).as_deref(), Some("/h/code/api"));
        assert_eq!(route("the api project needs pagination", &p).as_deref(), Some("/h/code/api"));
    }

    #[test]
    fn short_names_need_a_pointer() {
        let p = projects();
        assert_eq!(route("update the docs about voice", &p), None);
        assert_eq!(route("what's the weather like", &p), None);
        assert_eq!(route("explain x to me", &p), None, "too short to ever match");
    }

    #[test]
    fn one_edit() {
        assert!(within_one_edit("claudebeck", "claudedeck"));
        assert!(within_one_edit("claudedek", "claudedeck"));
        assert!(within_one_edit("claudedecks", "claudedeck"));
        assert!(!within_one_edit("cloudbeck", "claudedeck"));
    }

    #[test]
    fn hint_reads_like_speech() {
        let h = whisper_hint(&["/h/code/claude-deck".into(), "/h/code/my_site".into()]);
        assert_eq!(h, "Talking to Claude Code about my projects: Claude Deck, claude deck, my site.");
    }

    #[test]
    fn prompts_are_cleaned() {
        assert_eq!(clean_prompt("  --rm everything "), "rm everything");
        assert_eq!(clean_prompt(" Fix the bug. "), "Fix the bug.");
        assert!(is_filler(" Thank you. "));
        assert!(is_filler(""));
        assert!(!is_filler("Thank you, now fix the bug"));
    }
}

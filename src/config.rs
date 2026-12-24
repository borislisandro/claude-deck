//! `~/.config/claude-deck/config.json` — daemon-side settings. Everything visual
//! lives in the panel widget's own settings page.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct Config {
    /// Desktop notification when a session turns yellow or red while you are not looking.
    pub notify: bool,
    /// Notify again after this many minutes unseen (0 = never).
    pub remind_after_min: u64,
    /// Push to your phone through KDE Connect after this many minutes unseen (0 = never).
    pub kdeconnect_after_min: u64,
    /// A short sound when a session needs you (a question, a plan to approve, a
    /// permission) and when it finishes (your turn), each its own so you can tell them
    /// apart without looking: "deck:question" and "deck:done" are the deck's own, any
    /// other value a sound file. Never for a session you have on screen.
    pub sounds: bool,
    pub sound_needs_you: String,
    pub sound_your_turn: String,
    /// Say so when a usage limit (5-hour or weekly) resets. With `sounds`, play
    /// `sound_usage_reset`; with `kdeconnect_after_min`, ping your phone too.
    pub notify_usage_reset: bool,
    /// Only for a window that was at least this full (percent) when it reset: nobody
    /// wants to hear every five hours about a limit they never came near.
    pub usage_reset_min_percent: u64,
    pub sound_usage_reset: String,
    /// Tint the kitty tab of a session that is waiting on you.
    pub color_tabs: bool,
    /// Extra arguments for every `claude` started by the deck, e.g. ["--model", "opus"].
    pub claude_args: Vec<String>,
    /// Every deck session can be followed and answered from your phone or claude.ai/code
    /// (Claude Code's Remote Control, `--remote-control`). While connected, Anthropic
    /// stores the conversation.
    pub remote_control: bool,
    /// Folders whose subfolders show up in the project picker, beside the projects
    /// Claude has been used in. None by default.
    pub project_roots: Vec<String>,
    /// Keep running in the background when the deck closes (and from login, with the
    /// autostart entry), so the island and Meta+Space are always ready. Off, the
    /// daemon exits with the deck, as it used to.
    pub keep_running: bool,
    /// Voice prompts (Meta+Space): see `Voice`.
    pub voice: Voice,
    /// The session rail along the left of every deck tab: see `Rail`.
    pub rail: Rail,
}

/// The session rail: a list of every workspace and session down the left edge of each
/// deck tab, clickable, kept in place by the deck like a window manager would.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Rail {
    /// Off: the deck is plain kitty tabs and splits, as before the rail.
    pub enabled: bool,
    /// Its width in columns (at least 8).
    pub width: u16,
    /// The island's pixel critters beside each session, and one for the whole deck in
    /// the header (kitty's graphics). Off: state glyphs instead.
    pub critters: bool,
}

impl Default for Rail {
    fn default() -> Self {
        Rail { enabled: true, width: 28, critters: true }
    }
}

/// Voice prompts: press Meta+Space anywhere, say what you want, and a new deck
/// session starts on it.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct Voice {
    /// The model voice sessions run with (`--model`); "" for whatever deck sessions use.
    pub model: String,
    /// Extra `claude` arguments for voice sessions only, after `claude_args`.
    pub claude_args: Vec<String>,
    /// Where a voice session starts when you don't name a project.
    pub default_dir: String,
    /// Bring the deck to the front when a voice session starts. Off, it starts in a
    /// tab of its own and the island shows it, so whatever you were watching stays put.
    pub open_deck: bool,
    /// The Whisper model: tiny.en, base.en, small.en, medium.en (English), or
    /// tiny, base, small, medium, large-v3 (any language).
    pub stt_model: String,
    /// What you speak: "en", "pt", … or "auto".
    pub language: String,
    /// "cpu", "cuda", or "auto" (CUDA if its libraries are installed).
    pub stt_device: String,
    /// Your own speech to text instead: a command whose output is the transcript, with
    /// "{wav}" standing for the recording (16 kHz mono WAV).
    pub stt_command: Vec<String>,
    /// The daemon keeps the Whisper model loaded between prompts (about half a gigabyte
    /// of memory for small.en), so a prompt is transcribed the moment you stop talking.
    /// Off, each prompt loads the model while you talk.
    pub keep_loaded: bool,
    /// A pause this long (ms) ends what you're saying.
    pub silence_ms: u64,
    /// Stop listening if you haven't started talking after this many seconds.
    pub wait_s: u64,
    /// The longest a prompt may be, in seconds.
    pub max_s: u64,
    /// Pause music and videos (anything that plays through MPRIS) while listening.
    pub pause_media: bool,
    /// A chime when listening starts and when the session starts. "deck:listen" is the
    /// deck's own start chime; any other value is a sound file.
    pub sounds: bool,
    pub sound_listen: String,
    pub sound_done: String,
}

impl Default for Voice {
    fn default() -> Self {
        Voice {
            model: "sonnet".into(),
            claude_args: vec![],
            default_dir: "~".into(),
            open_deck: false,
            stt_model: "small.en".into(),
            language: "en".into(),
            stt_device: "cpu".into(),
            stt_command: vec![],
            keep_loaded: true,
            silence_ms: 1300,
            wait_s: 8,
            max_s: 90,
            pause_media: true,
            sounds: true,
            sound_listen: crate::sounds::LISTEN.into(),
            sound_done: "/usr/share/sounds/ocean/stereo/outcome-success.oga".into(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            notify: true,
            remind_after_min: 5,
            kdeconnect_after_min: 0,
            sounds: true,
            sound_needs_you: crate::sounds::QUESTION.into(),
            sound_your_turn: crate::sounds::DONE.into(),
            notify_usage_reset: true,
            usage_reset_min_percent: 80,
            sound_usage_reset: "/usr/share/sounds/freedesktop/stereo/service-login.oga".into(),
            color_tabs: true,
            claude_args: vec![],
            remote_control: false,
            project_roots: vec![],
            keep_running: true,
            voice: Voice::default(),
            rail: Rail::default(),
        }
    }
}

impl Config {
    /// Unknown keys are ignored; missing keys take their defaults.
    pub fn parse(text: &str) -> Result<Config, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// The config file, or the defaults. A broken file is reported (in the daemon log,
    /// or in the pane) rather than silently ignored, and the defaults are used.
    pub fn load() -> Config {
        Config::try_load().unwrap_or_else(|e| {
            eprintln!("claude-deck: {e}; using the defaults");
            Config::default()
        })
    }

    pub fn try_load() -> Result<Config, String> {
        let path = crate::paths::config_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => Config::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Sets one setting in the config file, keeping everything else in it as it was.
    pub fn set(keys: &[&str], value: serde_json::Value) -> Result<(), String> {
        let path = crate::paths::config_file();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".into(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let text = set_in(&text, keys, value).map_err(|e| format!("{}: {e}", path.display()))?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)
            .and_then(|_| std::fs::rename(&tmp, &path))
            .map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// `text` (a config file) with `keys` set to `value`; the result must still be a config.
fn set_in(text: &str, keys: &[&str], value: serde_json::Value) -> Result<String, String> {
    let mut root: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut at = &mut root;
    for k in &keys[..keys.len() - 1] {
        let obj = at.as_object_mut().ok_or("not a JSON object")?;
        at = obj
            .entry(k.to_string())
            .or_insert_with(|| serde_json::json!({}));
    }
    at.as_object_mut()
        .ok_or("not a JSON object")?
        .insert(keys[keys.len() - 1].to_string(), value);
    Config::parse(&root.to_string()).map_err(|e| e.to_string())?;
    Ok(serde_json::to_string_pretty(&root).map_err(|e| e.to_string())? + "\n")
}

pub fn expand_tilde(p: &str) -> String {
    expand_tilde_in(&crate::paths::home(), p)
}

/// "~/x" -> "<home>/x". Only a leading "~" or "~/" is the home folder; "~bob" is left alone.
pub fn expand_tilde_in(home: &std::path::Path, p: &str) -> String {
    if p == "~" {
        return home.display().to_string();
    }
    match p.strip_prefix("~/") {
        Some(rest) => home.join(rest).display().to_string(),
        None => p.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn partial_config_keeps_defaults() {
        let c = Config::parse(r#"{"sounds": true, "claude_args": ["--model", "opus"], "unknown_key": 1}"#).unwrap();
        assert!(c.sounds);
        assert_eq!(c.claude_args, vec!["--model", "opus"]);
        assert!(c.notify && c.color_tabs);
        assert_eq!((c.remind_after_min, c.kdeconnect_after_min), (5, 0));
        assert!(c.project_roots.is_empty(), "no folder of anyone's in particular");
        assert!(c.notify_usage_reset);
        assert_eq!(c.usage_reset_min_percent, 80);
        assert!(c.keep_running && c.voice.keep_loaded, "ready in the background by default");
        let d = Config::default();
        assert!(d.sounds, "a session finishing or asking is heard by default");
        assert_ne!(d.sound_needs_you, d.sound_your_turn, "and the two sound different");
        assert!(Config::parse("{}").is_ok());
    }

    #[test]
    fn partial_voice_section_keeps_defaults() {
        let c = Config::parse(r#"{"voice": {"model": "opus", "open_deck": true}}"#).unwrap();
        assert_eq!(c.voice.model, "opus");
        assert!(c.voice.open_deck);
        assert_eq!(c.voice.stt_model, "small.en");
        assert_eq!(c.voice.silence_ms, 1300);
        assert!(c.voice.pause_media && c.voice.stt_command.is_empty());
        assert_eq!(Config::parse("{}").unwrap().voice.model, "sonnet");
        assert_eq!(
            Config::parse("{}").unwrap().voice.sound_listen,
            "deck:listen"
        );
    }

    #[test]
    fn broken_config_is_an_error() {
        assert!(Config::parse(r#"{"notify": "yes"}"#).is_err(), "wrong type");
        assert!(Config::parse(r#"{"notify": true,}"#).is_err(), "trailing comma");
        assert!(Config::parse(r#"{"remind_after_min": -1}"#).is_err());
    }

    #[test]
    fn expands_the_home_folder() {
        let home = Path::new("/home/u");
        assert_eq!(expand_tilde_in(home, "~/code"), "/home/u/code");
        assert_eq!(expand_tilde_in(home, "~"), "/home/u");
        assert_eq!(expand_tilde_in(home, "/abs/~x"), "/abs/~x");
        assert_eq!(expand_tilde_in(home, "~bob/x"), "~bob/x");
        assert_eq!(expand_tilde_in(home, ""), "");
    }

    #[test]
    fn setting_one_key_keeps_the_rest() {
        let before = "{\n  \"sounds\": true,\n  \"claude_args\": [\"--verbose\"],\n  \"voice\": {\"open_deck\": true}\n}";
        let after = set_in(before, &["voice", "model"], serde_json::json!("opus")).unwrap();
        let c = Config::parse(&after).unwrap();
        assert_eq!(c.voice.model, "opus");
        assert!(c.sounds && c.voice.open_deck);
        assert_eq!(c.claude_args, vec!["--verbose"]);
        // The file's own order stays.
        assert!(after.find("sounds").unwrap() < after.find("claude_args").unwrap());
        assert!(after.find("open_deck").unwrap() < after.find("model").unwrap());
        // A section that isn't there yet is made.
        let fresh = set_in("{}", &["voice", "model"], serde_json::json!("")).unwrap();
        assert_eq!(Config::parse(&fresh).unwrap().voice.model, "");
        // A value of the wrong type is refused.
        assert!(set_in("{}", &["voice", "model"], serde_json::json!(3)).is_err());
    }
}

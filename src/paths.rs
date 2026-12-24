use std::path::PathBuf;

fn env_dir(var: &str, fallback: impl FnOnce() -> PathBuf) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(fallback)
}

pub fn home() -> PathBuf {
    env_dir("HOME", || PathBuf::from("/"))
}

fn uid() -> u32 {
    // SAFETY: always succeeds, touches nothing.
    unsafe { libc::getuid() }
}

/// `$XDG_RUNTIME_DIR/claude-deck`: sockets and generated settings (tmpfs, per-user, 0700).
/// Without the variable, where systemd puts it, else a folder in /tmp (`check_owned`).
pub fn runtime_dir() -> PathBuf {
    env_dir("XDG_RUNTIME_DIR", || {
        let run = PathBuf::from(format!("/run/user/{}", uid()));
        if run.is_dir() { run } else { PathBuf::from(format!("/tmp/claude-deck-{}", uid())) }
    })
    .join("claude-deck")
}

/// Anyone can make a folder in /tmp first and then swap what is in it: what the deck runs
/// and talks to must be in one of ours. Fine for one that doesn't exist.
pub fn check_owned() -> anyhow::Result<()> {
    let dir = runtime_dir();
    let Some(parent) = dir.parent().filter(|p| p.starts_with("/tmp") && p.parent() == Some(std::path::Path::new("/tmp"))) else { return Ok(()) };
    owned(parent, uid())
}

fn owned(dir: &std::path::Path, uid: u32) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() && m.uid() == uid && m.mode() & 0o022 == 0 => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => anyhow::bail!("{} is not a folder only you can write to: not using it (is XDG_RUNTIME_DIR unset?)", dir.display()),
    }
}

pub fn daemon_socket() -> PathBuf {
    runtime_dir().join("daemon.sock")
}

/// The usage windows the daemon remembers, so a restart or a reboot keeps waiting for the reset.
pub fn usage_file() -> PathBuf {
    state_dir().join("usage.json")
}

/// The free limit reset you used, or don't want to hear of (`usage::FreeReset`).
pub fn free_reset_file() -> PathBuf {
    state_dir().join("free-reset.json")
}

/// The sessions as they are now: a daemon that dies leaves them here for the next one, which
/// takes the still open deck over with them.
pub fn sessions_file() -> PathBuf {
    runtime_dir().join("sessions.json")
}

pub fn kitty_socket() -> PathBuf {
    runtime_dir().join("kitty.sock")
}

pub fn hook_settings() -> PathBuf {
    runtime_dir().join("settings.json")
}

/// `~/.local/share/claude-deck`: the kitty config, watcher and kitten, written from the binary.
pub fn data_dir() -> PathBuf {
    env_dir("XDG_DATA_HOME", || home().join(".local/share")).join("claude-deck")
}

pub fn kitty_config_dir() -> PathBuf {
    data_dir().join("kitty")
}

/// `~/.local/state/claude-deck`: the saved workspace and the daemon log.
pub fn state_dir() -> PathBuf {
    env_dir("XDG_STATE_HOME", || home().join(".local/state")).join("claude-deck")
}

/// The rail's width as you last set it (dragging its edge, or `rail-width`).
pub fn rail_file() -> PathBuf {
    state_dir().join("rail.json")
}

pub fn workspace_file() -> PathBuf {
    state_dir().join("workspace.json")
}

/// The workspaces of earlier decks, newest first.
pub fn workspace_history_file() -> PathBuf {
    state_dir().join("workspace-history.json")
}

pub fn log_file() -> PathBuf {
    state_dir().join("daemon.log")
}

/// What the deck's kitty has to say (its warnings, its last words).
pub fn kitty_log() -> PathBuf {
    state_dir().join("kitty.log")
}

/// Claude Code's own folder and its `.claude.json` (which lists the projects it was used in),
/// moved by `CLAUDE_CONFIG_DIR` as Claude moves them.
pub fn claude_files() -> (PathBuf, PathBuf) {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map(PathBuf::from) {
        Some(dir) => (dir.clone(), dir.join(".claude.json")),
        None => (home().join(".claude"), home().join(".claude.json")),
    }
}

fn config_home() -> PathBuf {
    env_dir("XDG_CONFIG_HOME", || home().join(".config"))
}

/// Plasma's settings: how fast its animations are.
pub fn kdeglobals() -> PathBuf {
    config_home().join("kdeglobals")
}

pub fn config_file() -> PathBuf {
    config_home().join("claude-deck/config.json")
}

/// The login autostart entry that starts the daemon in the background.
pub fn autostart_file() -> PathBuf {
    config_home().join("autostart/claude-deck.desktop")
}

pub fn self_exe() -> PathBuf {
    std::env::current_exe().map(undeleted).unwrap_or_else(|_| PathBuf::from("claude-deck"))
}

/// A binary replaced while it runs is "/path/claude-deck (deleted)" to the kernel. The new one
/// is at the path without that.
fn undeleted(exe: PathBuf) -> PathBuf {
    let there = exe.to_str().and_then(|p| p.strip_suffix(" (deleted)")).map(PathBuf::from).filter(|p| p.is_file());
    there.unwrap_or(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn somebody_elses_folder_is_not_used() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("claude-deck-owned-{}", std::process::id()));
        assert!(owned(&d, uid()).is_ok(), "not there yet");
        std::fs::create_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(owned(&d, uid()).is_ok());
        assert!(owned(&d, uid() + 1).is_err());
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(owned(&d, uid()).is_err(), "anyone may write");
        std::fs::remove_dir(&d).unwrap();
        std::os::unix::fs::symlink("/tmp", &d).unwrap();
        assert!(owned(&d, uid()).is_err(), "a link");
        std::fs::remove_file(&d).unwrap();
    }

    #[test]
    fn a_replaced_binary_is_found_where_it_was() {
        let dir = std::env::temp_dir().join(format!("claude-deck-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("claude-deck");
        let gone = PathBuf::from(format!("{} (deleted)", exe.display()));
        assert_eq!(undeleted(gone.clone()), gone, "nothing there instead");
        std::fs::write(&exe, "").unwrap();
        assert_eq!(undeleted(gone), exe);
        assert_eq!(undeleted(exe.clone()), exe);
        let _ = std::fs::remove_dir_all(dir);
    }
}

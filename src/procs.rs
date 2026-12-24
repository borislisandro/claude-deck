//! What Claude has running, read from `/proc`.
//!
//! Claude Code runs each Bash command in a shell of its own, a direct child of the
//! claude process, wrapped as `bash -c 'source <snapshot> … && eval '<command>' < /dev/null
//! && pwd -P >| <cwd file>'`. A foreground command's shell is gone by the time the turn
//! ends, so whatever such shell is still alive then runs in the background.

use std::path::Path;

/// The pid of the claude process that `pid` (a hook of deck session `sid`) runs under:
/// the ancestor whose parent is the deck's `run-session`, started for that session.
pub fn claude_ancestor(pid: u32, sid: &str) -> Option<u32> {
    claude_ancestor_in(Path::new("/proc"), pid, sid)
}

fn claude_ancestor_in(proc: &Path, mut pid: u32, sid: &str) -> Option<u32> {
    let marker = format!("CLAUDE_DECK_SID={sid}");
    for _ in 0..8 {
        let parent = parent_of(proc, pid)?;
        if parent <= 1 {
            return None;
        }
        let cmdline = std::fs::read(proc.join(parent.to_string()).join("cmdline")).ok()?;
        if cmdline.split(|b| *b == 0).any(|a| a == b"run-session") {
            // Not some other session's claude that this process merely runs under.
            let env = std::fs::read(proc.join(pid.to_string()).join("environ")).unwrap_or_default();
            return env.split(|b| *b == 0).any(|v| v == marker.as_bytes()).then_some(pid);
        }
        pid = parent;
    }
    None
}

/// Whether `pid` runs under Claude Code's own background service (`claude daemon`, which
/// hosts conversations sent to the background). There is one for all panes, started by
/// whichever pane first needed it, so what it inherited (a deck session's id) says nothing
/// about the conversations in it.
pub fn in_claude_service(pid: u32) -> bool {
    in_claude_service_in(Path::new("/proc"), pid)
}

fn in_claude_service_in(proc: &Path, mut pid: u32) -> bool {
    for _ in 0..8 {
        let Some(parent) = parent_of(proc, pid).filter(|p| *p > 1) else { return false };
        let Ok(cmdline) = std::fs::read(proc.join(parent.to_string()).join("cmdline")) else { return false };
        let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
        if args.iter().any(|a| *a == b"run-session") {
            return false;
        }
        if args.iter().skip(1).take(2).any(|a| matches!(*a, b"bg-spare" | b"bg-pty-host")) || args.get(1..3) == Some(&[b"daemon", b"run"]) {
            return true;
        }
        pid = parent;
    }
    false
}

fn parent_of(proc: &Path, pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
    // "pid (comm) state ppid …"; comm may hold spaces and parentheses.
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// The commands of the Bash tool shells running under the claude process `pid`,
/// oldest first. Empty if the process is gone.
///
/// A shell need not be `pid`'s own child: a conversation sent to the background runs on
/// in a `claude bg-spare` under the `claude daemon` that `pid` started, and its shells hang
/// there. So this looks through all of `pid`'s descendants, but not inside a tool shell
/// (its subshells carry the same command line, and are part of that one command).
pub fn background_shells(pid: u32) -> Vec<String> {
    background_shells_in(Path::new("/proc"), pid)
}

fn background_shells_in(proc: &Path, pid: u32) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(proc) else { return vec![] };
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    for child in dir.flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()) {
        if let Some(parent) = parent_of(proc, child) {
            children.entry(parent).or_default().push(child);
        }
    }
    let mut found: Vec<(u32, String)> = vec![];
    let mut todo = vec![pid];
    while let Some(p) = todo.pop() {
        for &child in children.get(&p).into_iter().flatten() {
            let raw = std::fs::read(proc.join(child.to_string()).join("cmdline")).unwrap_or_default();
            match tool_command(&raw) {
                Some(cmd) => found.push((child, cmd)),
                None => todo.push(child),
            }
        }
    }
    found.sort_by_key(|(child, _)| *child);
    found.into_iter().map(|(_, c)| c).collect()
}

/// Which of the subagents `ids` of the conversation in `transcript` have finished, by
/// the `finished` flag Claude writes into each agent's `<session>/subagents/agent-<id>.meta.json`
/// when it hands its report back. A SubagentStop hook can go missing (an agent resumed with
/// SendMessage, say); this file does not.
pub fn finished_agents(transcript: &str, ids: &[String]) -> Vec<String> {
    let path = Path::new(transcript);
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem()) else { return vec![] };
    let agents = dir.join(stem).join("subagents");
    ids.iter()
        .filter(|id| {
            let meta = std::fs::read(agents.join(format!("agent-{id}.meta.json"))).ok();
            meta.and_then(|m| serde_json::from_slice::<serde_json::Value>(&m).ok())
                .is_some_and(|v| v.get("finished").and_then(serde_json::Value::as_bool) == Some(true))
        })
        .cloned()
        .collect()
}

/// The command a Bash tool shell runs, from its NUL-separated command line, or None
/// for any other process (an MCP server, a hook, the status line).
pub fn tool_command(cmdline: &[u8]) -> Option<String> {
    let args: Vec<String> = cmdline.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    // `bash -c <script>`, or `-c -l <script>`: the script comes last.
    if !args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c')) {
        return None;
    }
    let script = args.last()?;
    if !(script.contains("pwd -P >|") || script.contains("shell-snapshots")) {
        return None;
    }
    let cmd = script
        .find("eval '")
        .map(|i| &script[i + 6..])
        .and_then(|rest| rest.rfind("' < /dev/null").or_else(|| rest.rfind('\'')).map(|j| rest[..j].replace("'\"'\"'", "'").replace("'\\''", "'")))
        .unwrap_or_default();
    let line = cmd.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
    Some(if line.is_empty() { "a shell command".into() } else { line })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(cmd: &str) -> Vec<u8> {
        let script = format!(
            "source /home/u/.claude/shell-snapshots/snapshot-bash-1-x.sh 2>/dev/null || true && shopt -u extglob 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| /tmp/claude-a705-cwd",
            cmd.replace('\'', "'\\''")
        );
        [b"/bin/bash".as_slice(), b"-c", script.as_bytes()].join(&0u8)
    }

    #[test]
    fn an_agent_is_finished_when_its_meta_file_says_so() {
        let dir = std::env::temp_dir().join(format!("claude-deck-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let agents = dir.join("conv").join("subagents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("agent-done.meta.json"), br#"{"requestShape":"foreground","finished":true}"#).unwrap();
        std::fs::write(agents.join("agent-busy.meta.json"), br#"{"requestShape":"background"}"#).unwrap();
        let ids: Vec<String> = ["done", "busy", "unknown"].map(String::from).to_vec();
        let transcript = dir.join("conv.jsonl");
        assert_eq!(finished_agents(transcript.to_str().unwrap(), &ids), vec!["done".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_the_command_out_of_the_wrapper() {
        assert_eq!(tool_command(&wrapped("sleep 45; echo done")).as_deref(), Some("sleep 45; echo done"));
        assert_eq!(tool_command(&wrapped("echo 'it'\\''s' && cargo build")).as_deref(), Some("echo 'it'\\''s' && cargo build"));
        assert_eq!(tool_command(&wrapped("echo 'hi'")).as_deref(), Some("echo 'hi'"));
        // Newer Claude Code quotes a quote as '"'"'.
        let raw = [b"/bin/bash".as_slice(), b"-c", b"source x 2>/dev/null && eval 'cat <<'\"'\"'EOF'\"'\"'' < /dev/null && pwd -P >| /tmp/claude-1-cwd"].join(&0u8);
        assert_eq!(tool_command(&raw).as_deref(), Some("cat <<'EOF'"));
        assert_eq!(tool_command(&wrapped("\n  cd x\n  make\n")).as_deref(), Some("cd x"));
    }

    #[test]
    fn other_children_are_not_background_work() {
        let mcp = [b"/home/u/.local/bin/uv".as_slice(), b"tool", b"uvx", b"mcp-for-blender"].join(&0u8);
        assert_eq!(tool_command(&mcp), None);
        let hook = [b"/bin/sh".as_slice(), b"-c", b"claude-deck hook"].join(&0u8);
        assert_eq!(tool_command(&hook), None);
        assert_eq!(tool_command(b""), None);
    }

    #[test]
    fn an_unusual_wrapper_still_counts() {
        let raw = [b"/bin/zsh".as_slice(), b"-c", b"-l", b"something odd && pwd -P >| /tmp/claude-1-cwd"].join(&0u8);
        assert_eq!(tool_command(&raw).as_deref(), Some("a shell command"));
    }

    /// A fake /proc: claude (20) under run-session (10), with a hook shell, a hook,
    /// a background shell and an MCP server under it.
    fn fake_proc(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("claude-deck-procs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let add = |pid: u32, ppid: u32, comm: &str, cmdline: Vec<u8>| {
            let d = dir.join(pid.to_string());
            std::fs::create_dir(&d).unwrap();
            std::fs::write(d.join("environ"), b"HOME=/home/u\0CLAUDE_DECK_SID=s-1\0").unwrap();
            std::fs::write(d.join("stat"), format!("{pid} ({comm}) S {ppid} 1 1 0")).unwrap();
            std::fs::write(d.join("cmdline"), cmdline).unwrap();
        };
        add(10, 1, "claude-deck", [b"/bin/claude-deck".as_slice(), b"run-session"].join(&0u8));
        add(20, 10, "claude", [b"/bin/claude".as_slice(), b"--settings", b"x.json"].join(&0u8));
        add(31, 20, "sh", [b"/bin/sh".as_slice(), b"-c", b"claude-deck hook"].join(&0u8));
        add(32, 31, "claude-deck (x)", [b"claude-deck".as_slice(), b"hook"].join(&0u8));
        add(41, 20, "bash", wrapped("cargo build --release"));
        add(40, 20, "bash", wrapped("npm run dev"));
        add(50, 20, "uv", [b"uv".as_slice(), b"tool", b"uvx", b"mcp"].join(&0u8));
        add(60, 41, "cargo", [b"cargo".as_slice(), b"build"].join(&0u8));
        // A subshell of a tool shell has its command line: not a second shell.
        add(61, 40, "bash", wrapped("npm run dev"));
        // A conversation sent to the background: claude daemon > bg-pty-host > bg-spare > shell.
        add(70, 20, "claude", [b"claude".as_slice(), b"daemon", b"run"].join(&0u8));
        add(71, 70, "claude", [b"claude".as_slice(), b"bg-pty-host"].join(&0u8));
        add(72, 71, "claude", [b"claude".as_slice(), b"bg-spare"].join(&0u8));
        add(80, 72, "bash", wrapped("python tools/release.py publish"));
        dir
    }

    #[test]
    fn finds_the_claude_a_hook_runs_under() {
        let p = fake_proc("ancestor");
        assert_eq!(claude_ancestor_in(&p, 32, "s-1"), Some(20));
        assert_eq!(claude_ancestor_in(&p, 31, "s-1"), Some(20));
        assert_eq!(claude_ancestor_in(&p, 32, "s-2"), None, "another session's claude");
        assert_eq!(claude_ancestor_in(&p, 10, "s-1"), None, "not under a deck session");
        assert_eq!(claude_ancestor_in(&p, 999, "s-1"), None);
        assert!(in_claude_service_in(&p, 80), "under the bg-spare");
        assert!(!in_claude_service_in(&p, 32) && !in_claude_service_in(&p, 60));
        let _ = std::fs::remove_dir_all(p);
    }

    #[test]
    fn lists_the_background_shells_of_one_claude() {
        let p = fake_proc("shells");
        assert_eq!(background_shells_in(&p, 20), vec!["npm run dev", "cargo build --release", "python tools/release.py publish"]);
        assert!(background_shells_in(&p, 999).is_empty());
        let _ = std::fs::remove_dir_all(p);
    }
}

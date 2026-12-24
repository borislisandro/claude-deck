//! The session state machine. Pure: no I/O, no clocks — callers pass `now` in
//! milliseconds — so every transition is unit-testable from recorded hook payloads.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Claude is thinking or running tools (green).
    Working,
    /// Claude is blocked on you: a permission prompt, a question, a plan to approve (yellow).
    NeedsYou,
    /// The turn ended; Claude waits for your next prompt (red).
    YourTurn,
    /// The turn ended, but Claude left work running (a background shell or agent) and
    /// comes back by itself when it finishes. Nothing to do for you yet (purple).
    Background,
    /// The claude process ended (grey).
    Exited,
}

impl Status {
    pub fn wants_attention(self) -> bool {
        matches!(self, Status::NeedsYou | Status::YourTurn)
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Working => "working",
            Status::NeedsYou => "needs you",
            Status::YourTurn => "your turn",
            Status::Background => "in background",
            Status::Exited => "exited",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Session {
    /// The deck's own id for this session; stable across `/clear` and resumes.
    pub sid: String,
    /// 1-based creation order, used for the island order and `ctrl+N`.
    pub index: u32,
    pub kitty_window: Option<u64>,
    pub cwd: String,
    pub project: String,
    pub branch: Option<String>,
    pub status: Status,
    /// When the session entered `status`, in unix milliseconds.
    pub since: u64,
    /// False while a yellow/red state has not been looked at yet.
    pub seen: bool,
    pub error: Option<String>,
    pub last_action: Option<String>,
    pub last_prompt: Option<String>,
    pub claude_session_id: Option<String>,
    pub transcript_path: Option<String>,
    pub exit_code: Option<i32>,
    pub created: u64,
    /// Reminder already sent for the current unseen state.
    #[serde(default)]
    pub reminded: bool,
    /// When the last hook event arrived, in unix milliseconds.
    #[serde(default)]
    pub last_event: u64,
    /// The model Claude is answering with, as Claude names it ("claude-sonnet-5-5").
    #[serde(default)]
    pub model_id: Option<String>,
    /// The same, for people ("Sonnet 5.5").
    #[serde(default)]
    pub model: Option<String>,
    /// What the conversation is about, as Claude titles its pane ("Fix the login").
    #[serde(default)]
    pub title: Option<String>,
    /// The kitty tab holding this session's pane, and that tab's 1-based position.
    #[serde(default)]
    pub tab: Option<u64>,
    #[serde(default)]
    pub tab_index: Option<u32>,
    /// What the pending "needs you" is about (a tool name). Lets events from other
    /// work going on at the same time (a background subagent) leave it alone.
    /// Serialized so an `upgrade` hands it over with the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_tool: Option<String>,
    /// The claude process behind the session, as its hooks report it.
    #[serde(default)]
    pub claude_pid: Option<u32>,
    /// Shell commands Claude has running in the background, from its process tree.
    #[serde(default)]
    pub bg_shells: Vec<String>,
    /// Subagents started and not finished. Those still going when a turn ends run in
    /// the background.
    #[serde(default)]
    pub bg_agents: Vec<Agent>,
    /// Other work Claude says is still running that no process or agent file shows (a
    /// workflow, a cloud session, a shell out of our sight). Only Claude can say it ended:
    /// it wakes up for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bg_tasks: Vec<String>,
    /// Claude itself said, when the turn ended, what is still running (its Stop hook's
    /// `background_tasks`), so nothing has to be guessed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bg_known: bool,
    /// Every shell Claude listed was found among its processes, by its command: any other
    /// shell in the process tree (another pane's moved conversation) isn't this session's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    bg_match: bool,
    /// When the background work was last seen to have all finished, while Claude has
    /// not picked up yet.
    #[serde(default)]
    pub bg_done: Option<u64>,
    /// Its Claude reports an Esc through the `Interrupt` hook: no need to watch its screen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupt_hook: bool,
    /// The command a pending Bash permission is about: once it runs, you said yes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_command: Option<String>,
    /// A notification for the current state was held back (you were in the deck, or had
    /// the pane on screen). Sent later, should you leave without looking.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owed: bool,
    /// Your phone was pinged about the current state.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub phoned: bool,
    /// When you were first told about the current state (unix ms); reminders count from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notified: Option<u64>,
    /// What its Claude was started with besides the config's arguments, for a restore.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// What each Agent call is about, until its SubagentStart names the agent.
    #[serde(default, skip_serializing_if = "std::collections::VecDeque::is_empty")]
    agent_queue: std::collections::VecDeque<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Agent {
    pub id: String,
    /// For people: the Agent call's description, or the agent's type.
    pub what: String,
    /// When anything was last heard from it (unix ms).
    pub last: u64,
}

impl Session {
    pub fn has_background(&self) -> bool {
        !self.bg_shells.is_empty() || !self.bg_agents.is_empty() || !self.bg_tasks.is_empty()
    }

    /// Take over what Claude said is still running when its turn ended. `bg_shells` holds
    /// what the process tree showed at that moment.
    fn take_tasks(&mut self, tasks: &[Value], now: u64) {
        let text = |t: &Value, k: &str| t.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let (mut commands, mut agents, mut others) = (vec![], vec![], vec![]);
        for t in tasks {
            if !matches!(text(t, "status").as_str(), "" | "running" | "pending") {
                continue;
            }
            let (kind, id, about) = (text(t, "type"), text(t, "id"), text(t, "description"));
            let command = first_line(&text(t, "command"), 300);
            if kind == "subagent" && !id.is_empty() {
                let known = self.bg_agents.iter().find(|a| a.id == id).cloned();
                let what = [about, text(t, "agent_type"), "agent".into()].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
                agents.push(known.unwrap_or(Agent { id, what, last: now }));
            } else if !command.is_empty() {
                commands.push(command);
            } else {
                others.push([about, kind, "a task".into()].into_iter().find(|s| !s.is_empty()).unwrap_or_default());
            }
        }
        let seen = std::mem::take(&mut self.bg_shells);
        self.bg_match = commands.iter().all(|c| seen.iter().any(|s| same_command(s, c)));
        if self.bg_match {
            self.bg_shells = commands;
        } else if !seen.is_empty() {
            // Shells are there, but not under the commands Claude named: trust the processes.
            self.bg_shells = seen;
        } else {
            others.extend(commands);
        }
        self.bg_agents = agents;
        self.bg_tasks = others;
        self.bg_known = true;
    }

    /// Of the shells in the process tree, those that are this session's.
    fn own_shells(&self, seen: Vec<String>) -> Vec<String> {
        if !self.bg_match {
            return seen;
        }
        seen.into_iter().filter(|s| self.bg_shells.iter().any(|c| same_command(s, c))).collect()
    }

    /// "Waiting on cargo build", "Waiting on 3 background tasks".
    fn waiting_text(&self) -> String {
        let n = self.bg_shells.len() + self.bg_agents.len() + self.bg_tasks.len();
        match (self.bg_shells.first().or(self.bg_tasks.first()), self.bg_agents.first()) {
            _ if n > 1 => format!("Waiting on {n} background tasks"),
            (Some(cmd), _) => format!("Waiting on {}", truncate(cmd, 50)),
            (None, Some(a)) => format!("Waiting on agent: {}", truncate(&a.what, 44)),
            (None, None) => "Background work finished".into(),
        }
    }
}

/// Whether two first lines are of the same command; either may have been cut short.
fn same_command(a: &str, b: &str) -> bool {
    let cut = |s: &str| s.strip_suffix('…').map(String::from);
    match (cut(a), cut(b)) {
        (None, None) => a == b,
        (Some(a), None) => b.starts_with(&a),
        (None, Some(b)) => a.starts_with(&b),
        (Some(a), Some(b)) => a.starts_with(&b) || b.starts_with(&a),
    }
}

/// How long a background agent may stay silent before it is presumed gone (its
/// SubagentStop was lost). Its next tool call brings it back.
pub const AGENT_QUIET_MS: u64 = 15 * 60_000;
/// How long Claude gets to pick up after its background work finished before the
/// session counts as waiting on you. It wakes up within a second when it does.
pub const BG_GRACE_MS: u64 = 10_000;

/// What an MCP server's question is recorded as in `pending_tool`: it has no tool name.
const ELICITATION: &str = "\u{0}elicitation";

/// A status change the daemon may want to announce (notification, sound, phone).
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    pub sid: String,
    pub from: Status,
    pub to: Status,
    pub seen: bool,
}

#[derive(Default, Debug)]
pub struct Store {
    pub sessions: Vec<Session>,
    /// Bumped on every visible change; `watch --since` long-polls on it.
    pub rev: u64,
    /// The kitty window that has keyboard focus inside a focused OS window.
    pub focused_window: Option<u64>,
    /// The session pane focused last. Stays when focus moves to the rail, so the rail's
    /// keys (F5: split beside it) know which session they mean.
    pub last_session_window: Option<u64>,
    /// Every kitty tab, left to right, with its panes and its rail (from the watcher).
    pub tabs: Vec<crate::proto::TabInfo>,
    /// While the panel is peeking, focus changes inside kitty are not the user looking.
    pub peeking: bool,
    /// When the current peek started (unix ms); a peek nobody ended expires.
    pub peek_started: u64,
    next_index: u32,
    /// Every kitty pane in on-screen order; sessions are kept (and numbered) in it.
    order: Vec<u64>,
    /// Sessions whose pane was closed. Claude's last hooks (SessionEnd) arrive after
    /// the pane is gone and must not bring the session back.
    closed: std::collections::HashSet<String>,
}

/// Longest a hover peek is trusted to last without an unpeek.
pub const PEEK_MAX_MS: u64 = 30_000;

pub fn project_name(cwd: &str) -> String {
    let trimmed = cwd.trim_end_matches('/');
    match trimmed.rsplit('/').next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => "/".to_string(),
    }
}

fn first_line(s: &str, max: usize) -> String {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    truncate(line, max)
}

/// "claude-sonnet-5-5" -> "Sonnet 5.5", "claude-opus-4-1-20250805" -> "Opus 4.1",
/// "claude-3-5-sonnet-20241022" -> "Sonnet 3.5", "claude-fable-5-1[1m]" -> "Fable 5.1 (1M)".
/// Anything unrecognised is shown as Claude reported it.
pub fn friendly_model(id: &str) -> String {
    let lower = id.trim().to_lowercase();
    let (base, ctx) = match lower.find('[') {
        Some(i) => (&lower[..i], Some(lower[i..].trim_matches(|c| c == '[' || c == ']').to_uppercase())),
        None => (lower.as_str(), None),
    };
    // '@' and ':' separate Vertex dates ("…-4-5@20250929") and Bedrock revisions ("…-v1:0").
    let parts: Vec<&str> = base.split(['-', '_', '.', ' ', '@', ':']).filter(|p| !p.is_empty()).collect();
    let Some(at) = parts.iter().position(|p| matches!(*p, "opus" | "sonnet" | "haiku" | "fable")) else {
        return id.trim().to_string();
    };
    let family = parts[at];
    // The version is the run of short numbers right after the family ("sonnet-4-5"), or,
    // in older ids, right before it ("3-5-sonnet"). Dates and revisions are not part of it.
    let is_version = |p: &&&str| p.len() <= 2 && p.chars().all(|c| c.is_ascii_digit());
    let mut nums: Vec<&str> = parts[at + 1..].iter().take_while(is_version).copied().collect();
    if nums.is_empty() {
        nums = parts[..at].iter().rev().take_while(is_version).copied().collect();
        nums.reverse();
    }
    let mut name = format!("{}{}", family[..1].to_uppercase(), &family[1..]);
    if !nums.is_empty() {
        name.push(' ');
        name.push_str(&nums.join("."));
    }
    if let Some(c) = ctx.filter(|c| !c.is_empty()) {
        name.push_str(&format!(" ({c})"));
    }
    name
}

/// A pane's title without the spinner or mark Claude puts in front ("✳ Fix the login").
pub fn topic(title: &str) -> &str {
    title.trim_start_matches(|c: char| !(c.is_alphanumeric() || "([{\"'#@./~_-".contains(c))).trim()
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A short, human description of a tool call: "Editing api.ts", "Running cargo test".
pub fn describe_tool(tool: &str, input: &Value) -> String {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    match tool {
        "Bash" => {
            let desc = s("description");
            if !desc.is_empty() {
                truncate(desc, 60)
            } else {
                format!("Running {}", truncate(first_line(s("command"), 200).as_str(), 50))
            }
        }
        "Edit" | "MultiEdit" => format!("Editing {}", basename(s("file_path"))),
        "Write" => format!("Writing {}", basename(s("file_path"))),
        "NotebookEdit" => format!("Editing {}", basename(s("notebook_path"))),
        "Read" => format!("Reading {}", basename(s("file_path"))),
        "Grep" => format!("Searching for {}", truncate(s("pattern"), 40)),
        "Glob" => format!("Finding {}", truncate(s("pattern"), 40)),
        "WebFetch" => "Reading a web page".to_string(),
        "WebSearch" => format!("Searching the web: {}", truncate(s("query"), 40)),
        "Task" | "Agent" => {
            let d = s("description");
            if d.is_empty() { "Running an agent".into() } else { format!("Agent: {}", truncate(d, 50)) }
        }
        "TodoWrite" => "Updating the todo list".to_string(),
        "AskUserQuestion" => match first_line(s("question"), 200).as_str() {
            "" => "Asking you a question".to_string(),
            q => format!("Asking: {}", truncate(q, 100)),
        },
        "ExitPlanMode" => "Plan ready for your review".to_string(),
        t if t.starts_with("mcp__") => {
            let mut parts = t.splitn(3, "__").skip(1);
            let server = parts.next().unwrap_or("");
            let name = parts.next().unwrap_or("");
            format!("Using {server} · {name}")
        }
        t => format!("Using {t}"),
    }
}

impl Store {
    pub fn get(&self, sid: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.sid == sid)
    }

    pub fn get_mut(&mut self, sid: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.sid == sid)
    }

    pub fn by_window(&self, win: u64) -> Option<&Session> {
        self.sessions.iter().find(|s| s.kitty_window == Some(win))
    }

    fn is_looking_at(&self, s: &Session) -> bool {
        self.looking_at(s)
    }

    /// Whether you are looking at this session's pane right now.
    pub fn looking_at(&self, s: &Session) -> bool {
        !self.peeking && s.kitty_window.is_some() && s.kitty_window == self.focused_window
    }

    /// Whether the deck has your keyboard: some pane of it is focused (and the panel is
    /// not merely peeking at one).
    pub fn user_in_deck(&self) -> bool {
        !self.peeking && self.focused_window.is_some()
    }

    /// The deck closed while the daemon stays in the background: every session, its
    /// pane order and focus go with it. The revision keeps counting up, so the panel's
    /// long poll sees the change.
    pub fn deck_closed(&mut self) -> Vec<String> {
        let sids = self.sessions.iter().map(|s| s.sid.clone()).collect();
        let rev = self.rev;
        *self = Store::default();
        self.rev = rev + 1;
        sids
    }

    /// Which conversation a pane that just registered is on: `resume`, or none yet when it
    /// starts afresh. Neither: what it was on before.
    pub fn set_conversation(&mut self, sid: &str, resume: Option<String>, fresh: bool) {
        let Some(s) = self.get_mut(sid) else { return };
        if (fresh || resume.is_some()) && s.claude_session_id != resume {
            s.claude_session_id = resume;
            s.transcript_path = None;
            s.title = None;
        }
    }

    /// A session pane started (from `run-session`). Re-registering an existing sid
    /// (resume after an exit) keeps its place in the order.
    pub fn register(&mut self, sid: &str, kitty_window: Option<u64>, cwd: &str, now: u64) {
        self.rev += 1;
        self.closed.remove(sid);
        if let Some(s) = self.get_mut(sid) {
            s.kitty_window = kitty_window.or(s.kitty_window);
            s.cwd = cwd.to_string();
            s.project = project_name(cwd);
            s.status = Status::YourTurn;
            s.seen = true;
            s.since = now;
            s.exit_code = None;
            s.error = None;
            // Nothing heard from this Claude yet (it may be at its trust question).
            s.last_event = 0;
            return;
        }
        self.next_index += 1;
        self.sessions.push(Session {
            sid: sid.to_string(),
            index: self.next_index,
            kitty_window,
            cwd: cwd.to_string(),
            project: project_name(cwd),
            branch: None,
            status: Status::YourTurn,
            since: now,
            seen: true,
            error: None,
            last_action: None,
            last_prompt: None,
            claude_session_id: None,
            transcript_path: None,
            exit_code: None,
            created: now,
            reminded: false,
            last_event: 0,
            args: vec![],
            model_id: None,
            model: None,
            title: None,
            tab: None,
            tab_index: None,
            pending_tool: None,
            claude_pid: None,
            bg_shells: vec![],
            bg_agents: vec![],
            bg_tasks: vec![],
            bg_known: false,
            bg_match: false,
            bg_done: None,
            interrupt_hook: false,
            pending_command: None,
            owed: false,
            phoned: false,
            notified: None,
            agent_queue: Default::default(),
        });
        self.renumber();
    }

    /// Panes not yet in the order (just opened) go last, oldest first.
    fn renumber(&mut self) {
        let order = &self.order;
        self.sessions.sort_by_key(|s| {
            let pos = s.kitty_window.and_then(|w| order.iter().position(|x| *x == w)).unwrap_or(usize::MAX);
            (pos, s.created)
        });
        for (i, s) in self.sessions.iter_mut().enumerate() {
            s.index = i as u32 + 1;
        }
        self.next_index = self.sessions.len() as u32;
    }

    /// Record the model a session is using. True if it changed.
    pub fn set_model(&mut self, sid: &str, id: &str) -> bool {
        let id = id.trim();
        // Claude labels its own canned messages (errors, interrupts) "<synthetic>".
        if id.is_empty() || id.starts_with('<') {
            return false;
        }
        let Some(s) = self.get_mut(sid) else { return false };
        if s.model_id.as_deref() == Some(id) {
            return false;
        }
        s.model_id = Some(id.to_string());
        s.model = Some(friendly_model(id));
        self.rev += 1;
        true
    }

    /// Which kitty tab each pane is in (window id -> tab id). Tabs are numbered in
    /// on-screen order, which the sessions are already sorted by. True if it changed.
    pub fn set_tabs(&mut self, tabs: &std::collections::HashMap<u64, u64>) -> bool {
        let mut seen: Vec<u64> = vec![];
        let mut changed = false;
        for s in self.sessions.iter_mut() {
            let tab = s.kitty_window.and_then(|w| tabs.get(&w).copied());
            let tab_index = tab.map(|t| match seen.iter().position(|x| *x == t) {
                Some(i) => i as u32 + 1,
                None => {
                    seen.push(t);
                    seen.len() as u32
                }
            });
            if s.tab != tab || s.tab_index != tab_index {
                s.tab = tab;
                s.tab_index = tab_index;
                changed = true;
            }
        }
        if changed {
            self.rev += 1;
        }
        changed
    }

    /// Take over sessions from a previous daemon (`claude-deck upgrade`). They arrive in
    /// that daemon's on-screen order; keep it until kitty reports the order again (it only
    /// does when something moves).
    pub fn adopt(&mut self, sessions: Vec<Session>) {
        self.order = sessions.iter().filter_map(|s| s.kitty_window).collect();
        self.sessions = sessions;
        self.renumber();
        self.rev += 1;
    }

    /// kitty reported the on-screen order of its panes. True if the island order changed.
    /// Take in the panes' titles (topics); true if a session's changed. A title that
    /// says nothing (empty, "claude", the project's own name) leaves none.
    pub fn set_titles(&mut self, titles: &std::collections::BTreeMap<String, String>) -> bool {
        let mut changed = false;
        for s in &mut self.sessions {
            let Some(raw) = s.kitty_window.and_then(|w| titles.get(&w.to_string())) else { continue };
            let t = topic(raw);
            let lower = t.to_lowercase();
            let says_nothing = t.is_empty() || matches!(lower.as_str(), "claude" | "claude code") || lower == s.project.to_lowercase();
            let title = (!says_nothing).then(|| t.to_string());
            if s.title != title {
                s.title = title;
                changed = true;
            }
        }
        if changed {
            self.rev += 1;
        }
        changed
    }

    pub fn set_order(&mut self, windows: Vec<u64>) -> bool {
        if self.order == windows {
            return false;
        }
        self.order = windows;
        let before: Vec<(String, u32)> = self.sessions.iter().map(|s| (s.sid.clone(), s.index)).collect();
        self.renumber();
        let after: Vec<(String, u32)> = self.sessions.iter().map(|s| (s.sid.clone(), s.index)).collect();
        if before != after {
            self.rev += 1;
            true
        } else {
            false
        }
    }

    fn set_status(&mut self, sid: &str, to: Status, now: u64) -> Option<Transition> {
        let looking = self.get(sid).map(|s| self.is_looking_at(s)).unwrap_or(false);
        let s = self.get_mut(sid)?;
        let from = s.status;
        if from == to {
            return None;
        }
        s.status = to;
        s.since = now;
        s.reminded = false;
        s.owed = false;
        s.phoned = false;
        s.notified = None;
        // Working and Exited need no attention; the attention states are seen only
        // if you are looking at that pane when they arrive.
        s.seen = !to.wants_attention() || looking;
        if to != Status::YourTurn {
            s.error = None;
        }
        if to != Status::NeedsYou {
            s.pending_tool = None;
            s.pending_command = None;
        }
        if to != Status::Background {
            s.bg_done = None;
            s.bg_tasks.clear();
        }
        if to == Status::Exited {
            s.bg_shells.clear();
            s.bg_agents.clear();
            s.agent_queue.clear();
        }
        Some(Transition { sid: sid.to_string(), from, to, seen: s.seen })
    }

    /// Apply one Claude Code hook payload. Unknown sessions are adopted, so a hook
    /// that races ahead of `register` is not lost.
    pub fn apply_hook(&mut self, sid: &str, kitty_window: Option<u64>, p: &Value, now: u64) -> Option<Transition> {
        let event = p.get("hook_event_name").and_then(Value::as_str).unwrap_or("");
        let cwd = p.get("cwd").and_then(Value::as_str).unwrap_or("");
        if sid.is_empty() || self.closed.contains(sid) {
            return None;
        }
        if self.get(sid).is_none() {
            if event == "SessionEnd" {
                return None;
            }
            self.register(sid, kitty_window, if cwd.is_empty() { "/" } else { cwd }, now);
        }
        self.rev += 1;
        {
            let s = self.get_mut(sid)?;
            if let Some(id) = p.get("session_id").and_then(Value::as_str) {
                s.claude_session_id = Some(id.to_string());
            }
            if let Some(t) = p.get("transcript_path").and_then(Value::as_str) {
                s.transcript_path = Some(t.to_string());
            }
            if kitty_window.is_some() {
                s.kitty_window = kitty_window;
            }
            s.last_event = now;
        }
        let tool = p.get("tool_name").and_then(Value::as_str).unwrap_or("");
        let input = p.get("tool_input").cloned().unwrap_or(Value::Null);
        let status = self.get(sid).map(|s| s.status);
        // A conversation that ended stays ended until it is started again (`register`,
        // or a new SessionStart): a hook still in flight must not bring it back to life.
        if status == Some(Status::Exited) && !matches!(event, "SessionStart" | "UserPromptSubmit") {
            return None;
        }
        // A subagent's tool calls say nothing about a prompt the main agent (or another
        // subagent) is waiting on you for: with parallel agents, they must not turn a
        // pending yellow back to green and withdraw its notification.
        let agent_id = p.get("agent_id").and_then(Value::as_str).filter(|a| !a.is_empty());
        let from_subagent = agent_id.is_some();
        // The turn is over and Claude said nothing of this agent was left running: it is one
        // of Claude's own helpers (it suggests a next prompt, say), and changes nothing.
        let helper = status == Some(Status::YourTurn)
            && self.get(sid).is_some_and(|s| s.bg_known && !s.bg_agents.iter().any(|a| Some(a.id.as_str()) == agent_id));
        if let (Some(id), Some(s)) = (agent_id, self.get_mut(sid)) {
            if helper && matches!(event, "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "SubagentStart" | "SubagentStop") {
                return None;
            }
            if event == "SubagentStop" {
                s.bg_agents.retain(|a| a.id != id);
            } else if let Some(a) = s.bg_agents.iter_mut().find(|a| a.id == id) {
                a.last = now;
            } else {
                // A new agent (SubagentStart), or one we lost track of that just spoke up.
                let what = match s.agent_queue.pop_front() {
                    Some(d) if event == "SubagentStart" => d,
                    other => {
                        if let Some(d) = other {
                            s.agent_queue.push_front(d);
                        }
                        p.get("agent_type").and_then(Value::as_str).unwrap_or("agent").to_string()
                    }
                };
                s.bg_agents.push(Agent { id: id.to_string(), what, last: now });
            }
        }
        // An agent at work after the turn ended runs in the background: Claude will be
        // back when it is done, so nothing waits on you. Its tool calls are not the main
        // conversation working again.
        if from_subagent
            && matches!(status, Some(Status::YourTurn | Status::Background))
            && matches!(event, "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "SubagentStart" | "SubagentStop")
        {
            let t = if status == Some(Status::YourTurn) && event != "SubagentStop" { self.set_status(sid, Status::Background, now) } else { None };
            if let Some(s) = self.get_mut(sid) {
                if s.status == Status::Background {
                    s.last_action = Some(s.waiting_text());
                }
            }
            return t;
        }
        if from_subagent && status == Some(Status::NeedsYou) {
            let pending = self.get(sid).and_then(|s| s.pending_tool.clone());
            let unrelated = pending.as_deref().is_some_and(|w| w != tool);
            if unrelated && matches!(event, "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "SubagentStart") {
                return None;
            }
        }
        let set_action = |store: &mut Store, a: String| {
            if let Some(s) = store.get_mut(sid) {
                s.last_action = Some(a);
            }
        };
        match event {
            "SessionStart" => {
                let model = match p.get("model") {
                    Some(Value::String(m)) => Some(m.clone()),
                    Some(Value::Object(o)) => o.get("id").or(o.get("display_name")).and_then(Value::as_str).map(String::from),
                    _ => None,
                };
                if let Some(m) = model {
                    self.set_model(sid, &m);
                }
                let source = p.get("source").and_then(Value::as_str).unwrap_or("startup");
                // Auto-compaction restarts the session mid-turn; work continues.
                if source == "compact" {
                    return None;
                }
                let t = self.set_status(sid, Status::YourTurn, now);
                if let Some(s) = self.get_mut(sid) {
                    s.seen = true;
                    // A conversation resumed (or brought from the cloud) in another folder: the
                    // pane is about that one now. Only here: a hook's folder otherwise follows
                    // Claude's own `cd`s.
                    if source == "resume" && cwd != s.cwd && std::path::Path::new(cwd).is_dir() {
                        s.cwd = cwd.to_string();
                        s.project = project_name(cwd);
                    }
                    if matches!(source, "clear" | "resume") {
                        s.last_action = None;
                        s.last_prompt = None;
                        s.bg_agents.clear();
                        s.agent_queue.clear();
                    }
                }
                t.map(|mut t| { t.seen = true; t })
            }
            "UserPromptSubmit" => {
                if let Some(prompt) = p.get("prompt").and_then(Value::as_str) {
                    // Background work that ended wakes Claude with a prompt of its own.
                    let woken = prompt.trim_start().starts_with("<task-notification>");
                    let line = first_line(prompt, 80);
                    if let Some(s) = self.get_mut(sid) {
                        if !woken {
                            s.last_prompt = Some(line);
                        }
                        s.last_action = Some(if woken { "Picking up background results" } else { "Thinking" }.into());
                    }
                }
                self.set_status(sid, Status::Working, now)
            }
            "PreToolUse" => {
                set_action(self, describe_tool(tool, &input));
                if matches!(tool, "Agent" | "Task") && !from_subagent {
                    let d = input.get("description").and_then(Value::as_str).unwrap_or("").trim();
                    if let Some(s) = self.get_mut(sid) {
                        s.agent_queue.push_back(if d.is_empty() { "agent".into() } else { d.to_string() });
                        // A call whose agent never started (denied, failed) leaves no trace.
                        while s.agent_queue.len() > 8 {
                            s.agent_queue.pop_front();
                        }
                    }
                }
                if matches!(tool, "AskUserQuestion" | "ExitPlanMode") {
                    let t = self.set_status(sid, Status::NeedsYou, now);
                    self.set_pending(sid, tool);
                    t
                } else {
                    self.set_status(sid, Status::Working, now)
                }
            }
            "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" | "ElicitationResult" | "SubagentStart" => {
                if let Some(s) = self.get_mut(sid) {
                    if let Some(rest) = s.last_action.as_deref().and_then(|a| a.strip_prefix("Wants to: ")) {
                        s.last_action = Some(rest.to_string());
                    }
                }
                self.set_status(sid, Status::Working, now)
            }
            "PreCompact" => {
                set_action(self, "Compacting the conversation".into());
                self.set_status(sid, Status::Working, now)
            }
            // `/compact` typed by you is no turn: no Stop follows. One in the middle of a turn
            // ("auto") changes nothing, the turn goes on.
            "PostCompact" => {
                if from_subagent || p.get("trigger").and_then(Value::as_str) != Some("manual") {
                    return None;
                }
                let waiting = self.get(sid).filter(|s| s.has_background()).map(Session::waiting_text);
                set_action(self, waiting.clone().unwrap_or_else(|| "Compacted the conversation".into()));
                self.set_status(sid, if waiting.is_some() { Status::Background } else { Status::YourTurn }, now)
            }
            // You (or something) stopped the turn. At the terminal, you are looking at it.
            "Interrupt" if from_subagent => None,
            "Interrupt" => {
                let is = |k: &str, want: &str| p.get(k).and_then(Value::as_str).is_none_or(|v| v == want);
                let here = is("source", "user") && is("via", "terminal");
                self.stopped(sid, here, now)
            }
            "PermissionRequest" => {
                let what = describe_tool(tool, &input);
                // Questions and plans read fine on their own; tools get "Wants to:".
                set_action(self, if matches!(tool, "AskUserQuestion" | "ExitPlanMode") { what } else { format!("Wants to: {what}") });
                let t = self.set_status(sid, Status::NeedsYou, now);
                self.set_pending(sid, tool);
                let command = first_line(input.get("command").and_then(Value::as_str).unwrap_or(""), 300);
                if let Some(s) = self.get_mut(sid) {
                    // One running already (in the background) says nothing about this one.
                    let running = s.bg_shells.iter().any(|c| same_command(c, &command));
                    s.pending_command = (tool == "Bash" && !command.is_empty() && !running).then_some(command);
                }
                t
            }
            "Elicitation" => {
                set_action(self, "An MCP server is asking you something".into());
                let t = self.set_status(sid, Status::NeedsYou, now);
                self.set_pending(sid, ELICITATION);
                t
            }
            "Notification" => {
                let kind = p.get("notification_type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "permission_prompt" | "elicitation_dialog" => {
                        // Usually already NeedsYou via PermissionRequest; keep the
                        // more specific action text if we have it.
                        if self.get(sid).map(|s| s.status) != Some(Status::NeedsYou) {
                            if let Some(m) = p.get("message").and_then(Value::as_str) {
                                set_action(self, truncate(m, 70));
                            }
                        }
                        self.set_status(sid, Status::NeedsYou, now)
                    }
                    // Claude has been idle at the prompt for a while; make sure we show red.
                    // But never over a question that is still open: that wait is not idleness.
                    // Nor over background work: Claude is idle because it waits on that.
                    "idle_prompt" if !matches!(status, Some(Status::NeedsYou | Status::Background)) => self.set_status(sid, Status::YourTurn, now),
                    _ => None,
                }
            }
            "Stop" => {
                // Work Claude left running brings it back by itself: the turn is over, but the
                // session isn't done, and it is not your turn. Claude (2.1.3xx on) lists that
                // work; before, it is what the hooks and the process tree said.
                let tasks = p.get("background_tasks").and_then(Value::as_array);
                if let Some(s) = self.get_mut(sid) {
                    match tasks {
                        Some(tasks) => s.take_tasks(tasks, now),
                        None => (s.bg_known, s.bg_match) = (false, false),
                    }
                }
                let waiting = self.get(sid).filter(|s| s.has_background()).map(Session::waiting_text);
                set_action(self, waiting.clone().unwrap_or_else(|| "Finished".into()));
                self.set_status(sid, if waiting.is_some() { Status::Background } else { Status::YourTurn }, now)
            }
            "StopFailure" => {
                let err = p.get("error").map(|e| match e {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                });
                let t = self.set_status(sid, Status::YourTurn, now);
                if let Some(s) = self.get_mut(sid) {
                    s.error = Some(truncate(err.as_deref().unwrap_or("API error"), 80));
                    s.last_action = Some("Stopped on an error".into());
                }
                t
            }
            "SessionEnd" => {
                let reason = p.get("reason").and_then(Value::as_str).unwrap_or("");
                // `/clear` and `/resume` end one Claude session and start another in the same pane.
                if matches!(reason, "clear" | "resume") {
                    return None;
                }
                self.set_status(sid, Status::Exited, now)
            }
            _ => None,
        }
    }

    /// Record which claude process runs a session (its hooks report it).
    pub fn set_claude_pid(&mut self, sid: &str, pid: u32) {
        if let Some(s) = self.get_mut(sid) {
            s.claude_pid = Some(pid);
        }
    }

    /// What the process tree says Claude has running in the background right now.
    pub fn set_shells(&mut self, sid: &str, shells: Vec<String>) {
        if let Some(s) = self.get_mut(sid) {
            if s.bg_shells != shells {
                s.bg_shells = shells;
                self.rev += 1;
            }
        }
    }

    /// Re-check a session that waits on background work, with a fresh look at its
    /// shells and whether its screen shows Claude busy. When the work has all finished,
    /// Claude wakes up by itself to look at the results (no hook says so; its spinner
    /// does); if it has not after [`BG_GRACE_MS`], it is your turn after all. True if
    /// anything visible changed.
    pub fn settle(&mut self, sid: &str, shells: Vec<String>, busy: bool, now: u64) -> (bool, Option<Transition>) {
        let Some(s) = self.get_mut(sid) else { return (false, None) };
        if s.status != Status::Background {
            return (false, None);
        }
        let agents = s.bg_agents.len();
        // An agent running one long command is silent too, but its shell is there.
        if shells.is_empty() {
            s.bg_agents.retain(|a| now.saturating_sub(a.last) < AGENT_QUIET_MS);
        }
        let shells = s.own_shells(shells);
        let mut changed = s.bg_shells != shells || s.bg_agents.len() != agents;
        s.bg_shells = shells;
        if s.has_background() {
            changed |= s.bg_done.take().is_some();
        } else if busy {
            s.last_event = now;
            self.rev += 1;
            let t = self.set_status(sid, Status::Working, now);
            if let Some(s) = self.get_mut(sid) {
                s.last_action = Some("Picking up background results".into());
            }
            return (true, t);
        } else {
            match s.bg_done {
                None => {
                    s.bg_done = Some(now);
                    changed = true;
                }
                Some(done) if now.saturating_sub(done) >= BG_GRACE_MS => {
                    self.rev += 1;
                    let t = self.set_status(sid, Status::YourTurn, now);
                    if let Some(s) = self.get_mut(sid) {
                        s.last_action = Some("Background work finished".into());
                    }
                    return (true, t);
                }
                Some(_) => {}
            }
        }
        if changed {
            s.last_action = Some(s.waiting_text());
            self.rev += 1;
        }
        (changed, None)
    }

    /// The computer slept for `ms`: that silence was not the agents'.
    pub fn slept(&mut self, ms: u64) {
        for a in self.sessions.iter_mut().flat_map(|s| s.bg_agents.iter_mut()) {
            a.last = a.last.saturating_add(ms);
        }
    }

    /// The command a pending Bash permission is about is running among `shells`: you said
    /// yes. No hook says so until it ends, which can be a long build later.
    pub fn approved(&mut self, sid: &str, shells: &[String], now: u64) -> Option<Transition> {
        let s = self.get(sid).filter(|s| s.status == Status::NeedsYou)?;
        let command = s.pending_command.as_deref()?;
        if !shells.iter().any(|c| same_command(c, command)) {
            return None;
        }
        let action = s.last_action.as_deref().map(|a| a.strip_prefix("Wants to: ").unwrap_or(a).to_string());
        self.rev += 1;
        let t = self.set_status(sid, Status::Working, now);
        if let Some(s) = self.get_mut(sid) {
            s.last_action = action;
        }
        t
    }

    /// Forget background agents that are known to have finished (see
    /// [`crate::procs::finished_agents`]) although no SubagentStop said so.
    pub fn forget_agents(&mut self, sid: &str, ids: &[String]) {
        let Some(s) = self.get_mut(sid) else { return };
        let before = s.bg_agents.len();
        s.bg_agents.retain(|a| !ids.contains(&a.id));
        if s.bg_agents.len() != before {
            self.rev += 1;
        }
    }

    fn set_pending(&mut self, sid: &str, tool: &str) {
        if let Some(s) = self.get_mut(sid) {
            s.pending_tool = Some(tool.to_string());
        }
    }

    /// The claude process in a pane exited (reported by `run-session`).
    pub fn exited(&mut self, sid: &str, code: Option<i32>, now: u64) -> Option<Transition> {
        self.rev += 1;
        let t = self.set_status(sid, Status::Exited, now);
        if let Some(s) = self.get_mut(sid) {
            s.exit_code = code;
            s.last_action = Some(match code {
                Some(0) | None => "Exited".into(),
                Some(c) => format!("Exited with code {c}"),
            });
        }
        t
    }

    /// The user pressed Esc mid-turn: Claude stops without a Stop hook. They are
    /// at the keyboard, so the red state counts as seen.
    pub fn interrupted(&mut self, sid: &str, now: u64) -> Option<Transition> {
        self.stopped(sid, true, now)
    }

    /// The turn was stopped; `here`: by you, at this keyboard.
    fn stopped(&mut self, sid: &str, here: bool, now: u64) -> Option<Transition> {
        // Esc at a permission prompt or a question stops the turn just the same.
        if !matches!(self.get(sid).map(|s| s.status), Some(Status::Working | Status::NeedsYou)) {
            return None;
        }
        self.rev += 1;
        let t = self.set_status(sid, Status::YourTurn, now);
        if let Some(s) = self.get_mut(sid) {
            s.seen |= here;
            s.last_action = Some("Interrupted".into());
            // Esc stops the agents of the turn, and no SubagentStop says so. A background
            // agent that survives is tracked again at its next tool call.
            s.bg_agents.clear();
            s.agent_queue.clear();
        }
        t.map(|mut t| { t.seen |= here; t })
    }

    /// The session whose pane has keyboard focus, if any.
    pub fn focused_sid(&self) -> Option<&str> {
        self.focused_window.and_then(|w| self.by_window(w)).map(|s| s.sid.as_str())
    }

    pub fn start_peek(&mut self, now: u64) {
        self.peeking = true;
        self.peek_started = now;
    }

    /// End a peek nobody ended: the panel may have died mid-hover, or a slow `peek`
    /// may have landed after the click that ended it. Until then focus changes would
    /// never count as looking, so nothing would turn seen. True if it expired.
    pub fn expire_peek(&mut self, now: u64) -> bool {
        if self.peeking && now.saturating_sub(self.peek_started) > PEEK_MAX_MS {
            self.peeking = false;
            return true;
        }
        false
    }

    /// Focus moved inside kitty. `focused` already accounts for the OS window's focus.
    pub fn focus_changed(&mut self, win: u64, focused: bool) {
        if focused {
            self.focused_window = Some(win);
            if self.by_window(win).is_some() {
                self.last_session_window = Some(win);
            }
            if !self.peeking {
                self.ack_window(win);
            }
        } else if self.focused_window == Some(win) {
            self.focused_window = None;
        }
    }

    pub fn ack_window(&mut self, win: u64) -> bool {
        let Some(s) = self.sessions.iter_mut().find(|s| s.kitty_window == Some(win)) else {
            return false;
        };
        if s.seen {
            return false;
        }
        s.seen = true;
        self.rev += 1;
        true
    }

    pub fn ack_sid(&mut self, sid: &str) -> bool {
        let Some(s) = self.get_mut(sid) else { return false };
        if s.seen {
            return false;
        }
        s.seen = true;
        self.rev += 1;
        true
    }

    /// The session pane the rail's keys act on: the focused one, else the one focused
    /// last (focus is on the rail), else the first of the tab the rail is in.
    pub fn near_session_window(&self) -> Option<u64> {
        let open = |w: &u64| self.by_window(*w).is_some();
        if let Some(w) = self.focused_window.filter(open) {
            return Some(w);
        }
        if let Some(w) = self.last_session_window.filter(open) {
            return Some(w);
        }
        let rail = self.focused_window?;
        let tab = self.tabs.iter().find(|t| t.rails.contains(&rail))?;
        tab.windows.iter().copied().find(open)
    }

    /// The tab holding `win` (a pane or a rail), and its 0-based place.
    pub fn tab_of(&self, win: u64) -> Option<(usize, &crate::proto::TabInfo)> {
        self.tabs.iter().enumerate().find(|(_, t)| t.windows.contains(&win) || t.rails.contains(&win))
    }

    /// Where moving pane `win` into workspace `n` (1-based) puts it: beside that
    /// workspace's first pane, in a tab of its own (None: `n` is 0 or past the last), or
    /// nowhere (Err: it's there already).
    pub fn move_target(&self, win: u64, n: u32) -> Result<Option<u64>, ()> {
        let Some(tab) = (n as usize).checked_sub(1).and_then(|i| self.tabs.get(i)) else {
            return Ok(None);
        };
        if tab.windows.contains(&win) {
            return Err(());
        }
        Ok(tab.windows.first().copied())
    }

    /// The rail of the tab holding `win` (a pane or a rail).
    pub fn rail_of(&self, win: u64) -> Option<u64> {
        let tab = self.tabs.iter().find(|t| t.windows.contains(&win) || t.rails.contains(&win))?;
        tab.rails.first().copied()
    }

    /// The pane was closed: the session is gone from the deck.
    pub fn window_closed(&mut self, win: u64) -> Option<Session> {
        // Out of its tab now, not at the watcher's next order: the rail and the
        // header never show a pane that is gone.
        for t in &mut self.tabs {
            t.windows.retain(|w| *w != win);
        }
        let pos = self.sessions.iter().position(|s| s.kitty_window == Some(win))?;
        let s = self.sessions.remove(pos);
        self.closed.insert(s.sid.clone());
        if self.focused_window == Some(win) {
            self.focused_window = None;
        }
        self.renumber();
        self.rev += 1;
        Some(s)
    }

    pub fn set_branch(&mut self, sid: &str, branch: Option<String>) {
        if let Some(s) = self.get_mut(sid) {
            if s.branch != branch {
                s.branch = branch;
                self.rev += 1;
            }
        }
    }

    /// The unseen session that has waited longest, needs-you before your-turn.
    pub fn next_waiting(&self) -> Option<&Session> {
        let rank = |s: &Session| match s.status {
            Status::NeedsYou => 0,
            Status::YourTurn => 1,
            _ => 2,
        };
        self.sessions
            .iter()
            .filter(|s| s.status.wants_attention())
            .min_by_key(|s| (s.seen, rank(s), s.since))
    }

    pub fn counts(&self) -> [usize; 5] {
        let mut c = [0; 5];
        for s in &self.sessions {
            c[match s.status {
                Status::Working => 0,
                Status::NeedsYou => 1,
                Status::YourTurn => 2,
                Status::Exited => 3,
                Status::Background => 4,
            }] += 1;
        }
        c
    }

    /// "2 working · 1 needs you" — used for the kitty OS window title.
    pub fn summary(&self) -> String {
        let c = self.counts();
        let parts: Vec<String> = [
            (c[0], Status::Working),
            (c[1], Status::NeedsYou),
            (c[2], Status::YourTurn),
            (c[4], Status::Background),
            (c[3], Status::Exited),
        ]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, st)| format!("{n} {}", st.label()))
        .collect();
        if parts.is_empty() { "no sessions".into() } else { parts.join(" · ") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_closed_deck_forgets_its_sessions_but_not_the_revision() {
        let mut st = Store::default();
        st.register("a", Some(1), "/p/a", 10);
        st.register("b", Some(2), "/p/b", 10);
        st.focus_changed(2, true);
        let rev = st.rev;
        let mut gone = st.deck_closed();
        gone.sort();
        assert_eq!(gone, vec!["a", "b"]);
        assert!(st.sessions.is_empty() && st.focused_window.is_none() && !st.user_in_deck());
        assert!(st.rev > rev, "the panel's long poll must see it");
        // The next deck numbers its sessions from 1 again.
        st.register("c", Some(1), "/p/c", 20);
        assert_eq!(st.get("c").unwrap().index, 1);
    }

    fn hook(event: &str, extra: Value) -> Value {
        let mut v = json!({
            "hook_event_name": event,
            "session_id": "c-1",
            "cwd": "/home/u/proj",
            "transcript_path": "/home/u/.claude/projects/x/c-1.jsonl",
        });
        if let (Value::Object(m), Value::Object(e)) = (&mut v, extra) {
            m.extend(e);
        }
        v
    }

    fn store_with_session() -> Store {
        let mut st = Store::default();
        st.register("s1", Some(7), "/home/u/proj", 1000);
        st
    }

    #[test]
    fn full_lifecycle() {
        let mut st = store_with_session();
        let s = st.get("s1").unwrap();
        assert_eq!((s.status, s.seen, s.index), (Status::YourTurn, true, 1));
        assert_eq!(s.project, "proj");

        st.apply_hook("s1", Some(7), &hook("SessionStart", json!({"source": "startup"})), 1100);
        assert_eq!(st.get("s1").unwrap().status, Status::YourTurn);

        let t = st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "\n  fix the tests\nplease"})), 2000);
        assert_eq!(t.unwrap().to, Status::Working);
        assert_eq!(st.get("s1").unwrap().last_prompt.as_deref(), Some("fix the tests"));

        st.apply_hook("s1", Some(7), &hook("PreToolUse", json!({"tool_name": "Edit", "tool_input": {"file_path": "/a/src/api.ts"}})), 2100);
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Editing api.ts"));

        let t = st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "cargo test"}})), 2200).unwrap();
        assert_eq!((t.from, t.to, t.seen), (Status::Working, Status::NeedsYou, false));
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Wants to: Running cargo test"));

        // A duplicate Notification for the same prompt is not a new transition.
        assert!(st.apply_hook("s1", Some(7), &hook("Notification", json!({"notification_type": "permission_prompt", "message": "x"})), 2250).is_none());

        let t = st.apply_hook("s1", Some(7), &hook("PostToolUse", json!({"tool_name": "Bash"})), 2300).unwrap();
        assert_eq!(t.to, Status::Working);
        assert!(st.get("s1").unwrap().seen);

        let t = st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 3000).unwrap();
        assert_eq!((t.to, t.seen), (Status::YourTurn, false));
        assert_eq!(st.get("s1").unwrap().since, 3000);

        assert!(st.ack_window(7));
        assert!(st.get("s1").unwrap().seen);
        assert!(!st.ack_window(7), "acking twice is not a change");

        let t = st.apply_hook("s1", Some(7), &hook("SessionEnd", json!({"reason": "prompt_input_exit"})), 4000).unwrap();
        assert_eq!((t.to, t.seen), (Status::Exited, true));
    }

    #[test]
    fn stop_while_looking_is_already_seen() {
        let mut st = store_with_session();
        st.focus_changed(7, true);
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "hi"})), 2000);
        let t = st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 3000).unwrap();
        assert!(t.seen);
    }

    #[test]
    fn peeking_does_not_count_as_looking() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "hi"})), 2000);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 3000);
        st.peeking = true;
        st.focus_changed(7, true);
        assert!(!st.get("s1").unwrap().seen);
        st.peeking = false;
        st.focus_changed(7, true);
        assert!(st.get("s1").unwrap().seen);
    }

    #[test]
    fn ask_user_question_and_plan_need_you() {
        let mut st = store_with_session();
        for tool in ["AskUserQuestion", "ExitPlanMode"] {
            st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
            let t = st.apply_hook("s1", Some(7), &hook("PreToolUse", json!({"tool_name": tool, "tool_input": {}})), 2).unwrap();
            assert_eq!(t.to, Status::NeedsYou, "{tool}");
        }
    }

    #[test]
    fn clear_keeps_the_deck_session() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "a"})), 10);
        assert!(st.apply_hook("s1", Some(7), &hook("SessionEnd", json!({"reason": "clear"})), 20).is_none());
        let mut start = hook("SessionStart", json!({"source": "clear"}));
        start["session_id"] = json!("c-2");
        st.apply_hook("s1", Some(7), &start, 30);
        let s = st.get("s1").unwrap();
        assert_eq!(st.sessions.len(), 1);
        assert_eq!(s.claude_session_id.as_deref(), Some("c-2"));
        assert_eq!(s.status, Status::YourTurn);
        assert!(s.seen);
        assert!(s.last_prompt.is_none());
    }

    #[test]
    fn compaction_does_not_end_the_turn() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "a"})), 10);
        st.apply_hook("s1", Some(7), &hook("PreCompact", json!({"trigger": "auto"})), 20);
        st.apply_hook("s1", Some(7), &hook("SessionStart", json!({"source": "compact"})), 30);
        assert_eq!(st.get("s1").unwrap().status, Status::Working);
    }

    #[test]
    fn stop_failure_keeps_the_error() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "a"})), 10);
        st.apply_hook("s1", Some(7), &hook("StopFailure", json!({"error": "rate_limit"})), 20);
        let s = st.get("s1").unwrap();
        assert_eq!((s.status, s.error.as_deref()), (Status::YourTurn, Some("rate_limit")));
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "again"})), 30);
        assert!(st.get("s1").unwrap().error.is_none());
    }

    #[test]
    fn unknown_session_is_adopted_from_a_hook() {
        let mut st = Store::default();
        st.apply_hook("zz", Some(3), &hook("UserPromptSubmit", json!({"prompt": "a"})), 10);
        let s = st.get("zz").unwrap();
        assert_eq!((s.status, s.project.as_str(), s.kitty_window), (Status::Working, "proj", Some(3)));
    }

    #[test]
    fn interrupt_turns_working_into_seen_red() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "a"})), 10);
        let t = st.interrupted("s1", 20).unwrap();
        assert_eq!((t.to, t.seen), (Status::YourTurn, true));
        assert!(st.interrupted("s1", 30).is_none());
    }

    #[test]
    fn next_waiting_prefers_unseen_then_needs_you_then_oldest() {
        let mut st = Store::default();
        st.register("a", Some(1), "/p/a", 1);
        st.register("b", Some(2), "/p/b", 2);
        st.register("c", Some(3), "/p/c", 3);
        for (sid, w) in [("a", 1), ("b", 2), ("c", 3)] {
            st.apply_hook(sid, Some(w), &hook("UserPromptSubmit", json!({"prompt": "x"})), 10);
        }
        st.apply_hook("a", Some(1), &hook("Stop", json!({})), 100);
        st.apply_hook("b", Some(2), &hook("Stop", json!({})), 50);
        assert_eq!(st.next_waiting().unwrap().sid, "b");
        st.apply_hook("c", Some(3), &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {}})), 200);
        assert_eq!(st.next_waiting().unwrap().sid, "c");
        st.ack_sid("c");
        assert_eq!(st.next_waiting().unwrap().sid, "b");
    }

    #[test]
    fn closing_a_window_renumbers() {
        let mut st = Store::default();
        st.register("a", Some(1), "/p/a", 1);
        st.register("b", Some(2), "/p/b", 2);
        st.window_closed(1);
        assert_eq!(st.sessions.len(), 1);
        assert_eq!(st.get("b").unwrap().index, 1);
        assert_eq!(st.summary(), "1 your turn");
    }

    #[test]
    fn late_hooks_do_not_revive_a_closed_pane() {
        let mut st = store_with_session();
        st.window_closed(7);
        assert!(st.apply_hook("s1", Some(7), &hook("SessionEnd", json!({"reason": "other"})), 10).is_none());
        assert!(st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 11).is_none());
        assert!(st.sessions.is_empty());
        // A SessionEnd from a session we never knew doesn't create one either.
        st.apply_hook("zz", Some(9), &hook("SessionEnd", json!({"reason": "other"})), 12);
        assert!(st.sessions.is_empty());
    }

    #[test]
    fn sessions_follow_the_on_screen_order() {
        let mut st = Store::default();
        st.register("a", Some(1), "/p/a", 1);
        st.register("b", Some(2), "/p/b", 2);
        st.register("c", Some(3), "/p/c", 3);
        // Tab of c moved first, b's pane left of a's.
        assert!(st.set_order(vec![3, 9, 2, 1]));
        let order: Vec<(&str, u32)> = st.sessions.iter().map(|s| (s.sid.as_str(), s.index)).collect();
        assert_eq!(order, vec![("c", 1), ("b", 2), ("a", 3)]);
        assert!(!st.set_order(vec![3, 9, 2, 1]), "same order is no change");
        // A new pane not yet reported goes last.
        st.register("d", Some(4), "/p/d", 4);
        assert_eq!(st.get("d").unwrap().index, 4);
    }

    #[test]
    fn names_models_for_people() {
        assert_eq!(friendly_model("claude-sonnet-5-5"), "Sonnet 5.5");
        assert_eq!(friendly_model("claude-opus-4-1-20250805"), "Opus 4.1");
        assert_eq!(friendly_model("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(friendly_model("claude-fable-5-1[1m]"), "Fable 5.1 (1M)");
        assert_eq!(friendly_model("claude-haiku-5-5"), "Haiku 5.5");
        assert_eq!(friendly_model("some-other-model"), "some-other-model");
    }

    #[test]
    fn tracks_models_from_hooks_and_ignores_synthetic() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("SessionStart", json!({"source": "startup", "model": "claude-opus-5-5"})), 10);
        assert_eq!(st.get("s1").unwrap().model.as_deref(), Some("Opus 5.5"));
        assert!(!st.set_model("s1", "<synthetic>"));
        assert!(st.set_model("s1", "claude-sonnet-5-5"));
        assert_eq!(st.get("s1").unwrap().model.as_deref(), Some("Sonnet 5.5"));
        assert!(!st.set_model("s1", "claude-sonnet-5-5"));
    }

    #[test]
    fn numbers_tabs_in_screen_order() {
        let mut st = Store::default();
        st.register("a", Some(1), "/p/a", 1);
        st.register("b", Some(2), "/p/b", 2);
        st.register("c", Some(3), "/p/c", 3);
        st.set_order(vec![2, 3, 1]);
        let tabs = std::collections::HashMap::from([(1, 50), (2, 70), (3, 70)]);
        assert!(st.set_tabs(&tabs));
        let got: Vec<(&str, Option<u32>)> = st.sessions.iter().map(|s| (s.sid.as_str(), s.tab_index)).collect();
        assert_eq!(got, vec![("b", Some(1)), ("c", Some(1)), ("a", Some(2))]);
        assert!(!st.set_tabs(&tabs));
    }

    #[test]
    fn describes_tools() {
        assert_eq!(describe_tool("Bash", &json!({"command": "cargo test --all\nmore"})), "Running cargo test --all");
        assert_eq!(describe_tool("Bash", &json!({"command": "x", "description": "Run the suite"})), "Run the suite");
        assert_eq!(describe_tool("mcp__github__create_pr", &json!({})), "Using github · create_pr");
        assert_eq!(describe_tool("Grep", &json!({"pattern": "foo"})), "Searching for foo");
        assert_eq!(project_name("/home/u/proj/"), "proj");
        assert_eq!(project_name("/"), "/");
    }

    #[test]
    fn describes_every_known_tool() {
        let cases = [
            ("Write", json!({"file_path": "/a/b/new.rs"}), "Writing new.rs"),
            ("MultiEdit", json!({"file_path": "/a/b/x.py"}), "Editing x.py"),
            ("NotebookEdit", json!({"notebook_path": "/n/a.ipynb"}), "Editing a.ipynb"),
            ("Read", json!({"file_path": "/etc/hosts"}), "Reading hosts"),
            ("Glob", json!({"pattern": "**/*.rs"}), "Finding **/*.rs"),
            ("WebFetch", json!({"url": "https://x"}), "Reading a web page"),
            ("WebSearch", json!({"query": "kitty splits"}), "Searching the web: kitty splits"),
            ("Task", json!({"description": "Find callers"}), "Agent: Find callers"),
            ("Agent", json!({}), "Running an agent"),
            ("TodoWrite", json!({}), "Updating the todo list"),
            ("AskUserQuestion", json!({}), "Asking you a question"),
            ("ExitPlanMode", json!({}), "Plan ready for your review"),
            ("SomethingNew", json!({}), "Using SomethingNew"),
        ];
        for (tool, input, want) in cases {
            assert_eq!(describe_tool(tool, &input), want, "{tool}");
        }
        // Missing inputs never panic.
        assert_eq!(describe_tool("Edit", &Value::Null), "Editing ");
        let long = "x".repeat(500);
        assert!(describe_tool("Bash", &json!({"command": long})).chars().count() <= 60);
    }

    #[test]
    fn truncates_by_characters_not_bytes() {
        assert_eq!(truncate("héllo wörld", 5), "héll…");
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("abc", 0), "…");
        assert_eq!(first_line("\n\n   \n  second line  \nthird", 80), "second line");
        assert_eq!(first_line("", 80), "");
    }

    #[test]
    fn names_cloud_provider_model_ids() {
        // Vertex AI and Bedrock spell the same models differently.
        assert_eq!(friendly_model("claude-sonnet-4-5@20250929"), "Sonnet 4.5");
        assert_eq!(friendly_model("us.anthropic.claude-sonnet-4-5-20250929-v1:0"), "Sonnet 4.5");
        assert_eq!(friendly_model("anthropic.claude-3-haiku-20240307-v1:0"), "Haiku 3");
        assert_eq!(friendly_model("claude-opus-4"), "Opus 4");
        assert_eq!(friendly_model("  Claude-Opus-5-5  "), "Opus 5.5");
        assert_eq!(friendly_model("opus"), "Opus");
        assert_eq!(friendly_model("claude-sonnet-5-5[]"), "Sonnet 5.5");
    }

    #[test]
    fn session_start_reads_model_objects() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("SessionStart", json!({"model": {"id": "claude-haiku-5-5", "display_name": "Haiku"}})), 10);
        assert_eq!(st.get("s1").unwrap().model.as_deref(), Some("Haiku 5.5"));
        st.apply_hook("s1", Some(7), &hook("SessionStart", json!({"model": {"display_name": "Opus 5.5"}})), 20);
        assert_eq!(st.get("s1").unwrap().model.as_deref(), Some("Opus 5.5"));
        // Empty and synthetic ids are ignored.
        assert!(!st.set_model("s1", "  "));
        assert!(!st.set_model("nope", "claude-opus-5-5"), "unknown session");
    }

    #[test]
    fn permission_flow_strips_wants_to_once_answered() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Write", "tool_input": {"file_path": "/x/a.rs"}})), 20);
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Wants to: Writing a.rs"));
        for event in ["PostToolUse", "PostToolUseFailure", "PermissionDenied"] {
            st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Write", "tool_input": {"file_path": "/x/a.rs"}})), 30);
            let t = st.apply_hook("s1", Some(7), &hook(event, json!({})), 40).unwrap();
            assert_eq!(t.to, Status::Working, "{event}");
            assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Writing a.rs"), "{event}");
        }
        // Questions and plans are not "Wants to:".
        st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "ExitPlanMode", "tool_input": {}})), 50);
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Plan ready for your review"));
    }

    #[test]
    fn notifications_and_elicitations() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        let t = st.apply_hook("s1", Some(7), &hook("Notification", json!({"notification_type": "permission_prompt", "message": "Claude needs your permission to use Bash"})), 20).unwrap();
        assert_eq!(t.to, Status::NeedsYou);
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Claude needs your permission to use Bash"));
        // Unknown notification kinds change nothing.
        assert!(st.apply_hook("s1", Some(7), &hook("Notification", json!({"notification_type": "auth_success"})), 30).is_none());
        assert_eq!(st.get("s1").unwrap().status, Status::NeedsYou);
        st.apply_hook("s1", Some(7), &hook("ElicitationResult", json!({})), 40);
        assert_eq!(st.get("s1").unwrap().status, Status::Working);
        let t = st.apply_hook("s1", Some(7), &hook("Elicitation", json!({})), 50).unwrap();
        assert_eq!(t.to, Status::NeedsYou);
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("An MCP server is asking you something"));
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 60);
        // Claude idling at the prompt keeps it red; from working it turns red.
        assert!(st.apply_hook("s1", Some(7), &hook("Notification", json!({"notification_type": "idle_prompt"})), 70).is_none());
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "again"})), 80);
        let t = st.apply_hook("s1", Some(7), &hook("Notification", json!({"notification_type": "idle_prompt"})), 90).unwrap();
        assert_eq!(t.to, Status::YourTurn);
    }

    #[test]
    fn unknown_events_only_touch_bookkeeping() {
        let mut st = store_with_session();
        assert!(st.apply_hook("s1", Some(7), &hook("SomeFutureEvent", json!({})), 10).is_none());
        let s = st.get("s1").unwrap();
        assert_eq!((s.status, s.last_event), (Status::YourTurn, 10));
        assert_eq!(s.claude_session_id.as_deref(), Some("c-1"));
        assert_eq!(s.transcript_path.as_deref(), Some("/home/u/.claude/projects/x/c-1.jsonl"));
    }

    #[test]
    fn stop_failure_with_structured_or_missing_error() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "a"})), 10);
        st.apply_hook("s1", Some(7), &hook("StopFailure", json!({"error": {"type": "overloaded"}})), 20);
        assert_eq!(st.get("s1").unwrap().error.as_deref(), Some(r#"{"type":"overloaded"}"#));
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "a"})), 30);
        st.apply_hook("s1", Some(7), &hook("StopFailure", json!({})), 40);
        let s = st.get("s1").unwrap();
        assert_eq!((s.error.as_deref(), s.last_action.as_deref()), (Some("API error"), Some("Stopped on an error")));
    }

    #[test]
    fn process_exit_codes_and_resume() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "a"})), 10);
        let t = st.exited("s1", Some(2), 20).unwrap();
        assert_eq!((t.from, t.to, t.seen), (Status::Working, Status::Exited, true));
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Exited with code 2"));
        assert!(st.exited("s1", None, 30).is_none(), "already exited");
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Exited"));
        // Resuming in the same pane keeps the number and clears the exit.
        st.register("s1", None, "/home/u/proj", 40);
        let s = st.get("s1").unwrap();
        assert_eq!((s.status, s.index, s.exit_code, s.kitty_window), (Status::YourTurn, 1, None, Some(7)));
        assert_eq!(st.sessions.len(), 1);
    }

    #[test]
    fn interrupt_only_applies_to_working_sessions() {
        let mut st = store_with_session();
        assert!(st.interrupted("s1", 10).is_none(), "already your turn");
        assert!(st.interrupted("ghost", 10).is_none());
    }

    #[test]
    fn the_rails_keys_act_on_the_session_you_were_last_in() {
        use crate::proto::TabInfo;
        let mut st = store_with_session(); // s1 in pane 7
        st.register("s2", Some(8), "/p/b", 2);
        st.tabs = vec![TabInfo { id: 1, windows: vec![7, 8], rails: vec![20], ..Default::default() }, TabInfo { id: 2, windows: vec![9], rails: vec![21], ..Default::default() }];
        // Nothing focused yet, and the rail takes focus: its tab's first session.
        st.focus_changed(20, true);
        assert_eq!(st.near_session_window(), Some(7));
        // In a session, then into the rail: that session.
        st.focus_changed(8, true);
        assert_eq!(st.near_session_window(), Some(8));
        st.focus_changed(8, false);
        st.focus_changed(20, true);
        assert_eq!((st.focused_window, st.near_session_window()), (Some(20), Some(8)));
        // The rail of a pane's tab, and of the rail itself.
        assert_eq!(st.rail_of(8), Some(20));
        assert_eq!(st.rail_of(20), Some(20));
        assert_eq!(st.rail_of(9), Some(21));
        assert_eq!(st.rail_of(99), None);
        // The session that was last focused closes: back to the tab's first one.
        st.window_closed(8);
        assert_eq!(st.near_session_window(), Some(7));
    }

    #[test]
    fn moving_a_pane_to_a_workspace() {
        use crate::proto::TabInfo;
        let st = Store {
            tabs: vec![TabInfo { id: 1, windows: vec![7, 8], rails: vec![20], ..Default::default() }, TabInfo { id: 5, windows: vec![9], rails: vec![], ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(st.move_target(7, 2), Ok(Some(9)), "beside workspace 2's first pane");
        assert_eq!(st.move_target(7, 1), Err(()), "already there");
        assert_eq!(st.move_target(7, 0), Ok(None), "a tab of its own");
        assert_eq!(st.move_target(7, 3), Ok(None), "past the last: a new one");
        assert_eq!(st.tab_of(20).map(|(i, t)| (i, t.id)), Some((0, 1)));
        assert_eq!(st.tab_of(9).map(|(i, t)| (i, t.id)), Some((1, 5)));
        assert!(st.tab_of(99).is_none());
    }

    #[test]
    fn focus_tracks_the_focused_session() {
        let mut st = store_with_session();
        st.register("s2", Some(8), "/p/b", 2);
        assert_eq!(st.focused_sid(), None);
        st.focus_changed(8, true);
        assert_eq!(st.focused_sid(), Some("s2"));
        // Losing focus on another pane doesn't clear it.
        st.focus_changed(7, false);
        assert_eq!(st.focused_sid(), Some("s2"));
        st.focus_changed(8, false);
        assert_eq!(st.focused_sid(), None);
        // A non-session pane (a shell) can have focus too.
        st.focus_changed(99, true);
        assert_eq!((st.focused_window, st.focused_sid()), (Some(99), None));
        st.window_closed(99);
        st.focus_changed(8, true);
        st.window_closed(8);
        assert_eq!(st.focused_window, None);
    }

    #[test]
    fn a_forgotten_peek_expires() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "a"})), 10);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20);
        st.start_peek(1_000);
        assert!(!st.expire_peek(1_000 + PEEK_MAX_MS), "not yet");
        st.focus_changed(7, true);
        assert!(!st.get("s1").unwrap().seen, "peeking is not looking");
        assert!(st.expire_peek(1_001 + PEEK_MAX_MS));
        assert!(!st.peeking);
        assert!(!st.expire_peek(2_000_000), "only once");
        st.focus_changed(7, true);
        assert!(st.get("s1").unwrap().seen);
    }

    #[test]
    fn upgrade_keeps_the_island_order() {
        let mut st = Store::default();
        st.register("a", Some(1), "/p/a", 1);
        st.register("b", Some(2), "/p/b", 2);
        st.register("c", Some(3), "/p/c", 3);
        st.set_order(vec![3, 1, 2]);
        let handed_over = st.sessions.clone();
        let mut fresh = Store::default();
        fresh.adopt(handed_over);
        let order: Vec<(&str, u32)> = fresh.sessions.iter().map(|s| (s.sid.as_str(), s.index)).collect();
        assert_eq!(order, vec![("c", 1), ("a", 2), ("b", 3)]);
        // A new pane after the upgrade still goes last.
        fresh.register("d", Some(4), "/p/d", 0);
        assert_eq!(fresh.get("d").unwrap().index, 4);
        // Sessions survive a JSON round trip (the handoff file).
        let text = serde_json::to_string(&fresh.sessions).unwrap();
        let back: Vec<Session> = serde_json::from_str(&text).unwrap();
        assert_eq!(back, fresh.sessions);
    }

    #[test]
    fn old_handoff_files_still_load() {
        // Fields added later default when an older daemon wrote the handoff.
        let old = json!([{
            "sid": "x", "index": 1, "kitty_window": 5, "cwd": "/p", "project": "p", "branch": null,
            "status": "working", "since": 1, "seen": true, "error": null, "last_action": null,
            "last_prompt": null, "claude_session_id": null, "transcript_path": null, "exit_code": null,
            "created": 1
        }]);
        let s: Vec<Session> = serde_json::from_value(old).unwrap();
        assert_eq!((s[0].model.as_deref(), s[0].tab, s[0].reminded), (None, None, false));
    }

    #[test]
    fn counts_and_summary() {
        let mut st = Store::default();
        assert_eq!(st.summary(), "no sessions");
        assert!(st.next_waiting().is_none());
        st.register("a", Some(1), "/p/a", 1);
        st.register("b", Some(2), "/p/b", 2);
        st.register("c", Some(3), "/p/c", 3);
        st.apply_hook("a", Some(1), &hook("UserPromptSubmit", json!({"prompt": "x"})), 10);
        st.apply_hook("b", Some(2), &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {}})), 10);
        st.exited("c", Some(0), 10);
        assert_eq!(st.counts(), [1, 1, 0, 1, 0]);
        assert_eq!(st.summary(), "1 working · 1 needs you · 1 exited");
        // Exited and working sessions are never "waiting".
        st.ack_sid("b");
        assert_eq!(st.next_waiting().unwrap().sid, "b", "seen but still needs you");
    }

    #[test]
    fn revision_moves_only_on_real_changes() {
        let mut st = store_with_session();
        let r = st.rev;
        st.set_branch("s1", Some("main".into()));
        assert_eq!(st.rev, r + 1);
        st.set_branch("s1", Some("main".into()));
        assert_eq!(st.rev, r + 1, "same branch");
        assert!(!st.ack_sid("s1"), "already seen");
        assert!(!st.ack_window(42), "no such pane");
        assert_eq!(st.rev, r + 1);
        assert!(st.window_closed(42).is_none());
    }

    #[test]
    fn pane_titles_become_topics_and_closed_panes_leave_their_tab() {
        let mut st = store_with_session();
        let titles = |t: &str| std::collections::BTreeMap::from([("7".to_string(), t.to_string())]);
        assert!(st.set_titles(&titles("✳ Fix the login")));
        assert_eq!(st.get("s1").unwrap().title.as_deref(), Some("Fix the login"));
        assert!(!st.set_titles(&titles("✻ Fix the login")), "the spinner turning is no change");
        for nothing in ["✳ Claude Code", "proj", ""] {
            st.set_titles(&titles(nothing));
            assert_eq!(st.get("s1").unwrap().title, None, "{nothing:?} says nothing");
        }
        st.tabs = vec![crate::proto::TabInfo { id: 1, windows: vec![7, 8], rails: vec![9], ..Default::default() }];
        st.window_closed(8);
        assert_eq!(st.tabs[0].windows, vec![7], "a pane that isn't a session leaves too");
        st.window_closed(7);
        assert!(st.tabs[0].windows.is_empty());
    }

    fn sub(event: &str, extra: Value) -> Value {
        let mut v = hook(event, extra);
        v["agent_id"] = json!("agent-9");
        v
    }

    #[test]
    fn a_subagent_working_does_not_clear_a_pending_prompt() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
        st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Edit", "tool_input": {"file_path": "/a/b.rs"}})), 2);
        assert_eq!(st.get("s1").unwrap().status, Status::NeedsYou);
        // Another agent keeps working meanwhile: its tool calls say nothing about the prompt.
        for ev in ["PreToolUse", "PostToolUse", "PostToolUseFailure", "SubagentStart"] {
            let t = st.apply_hook("s1", Some(7), &sub(ev, json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}})), 3);
            assert!(t.is_none(), "{ev}");
        }
        let s = st.get("s1").unwrap();
        assert_eq!(s.status, Status::NeedsYou);
        assert_eq!(s.last_action.as_deref(), Some("Wants to: Editing b.rs"), "the card keeps describing the prompt");
        assert!(!s.seen);
        // The prompt being answered (the same tool finishing) is what clears it.
        let t = st.apply_hook("s1", Some(7), &sub("PostToolUse", json!({"tool_name": "Edit"})), 4).unwrap();
        assert_eq!(t.to, Status::Working);
        assert_eq!(st.get("s1").unwrap().pending_tool, None);
    }

    #[test]
    fn an_upgrade_hands_over_what_a_prompt_is_about() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
        st.apply_hook("s1", Some(7), &hook("PreToolUse", json!({"tool_name": "Agent", "tool_input": {"description": "look around"}})), 2);
        st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Edit", "tool_input": {"file_path": "/a/b.rs"}})), 3);
        // What `upgrade` does: the sessions, as `state` gives them, to the new daemon.
        let text = serde_json::to_string(&st.sessions).unwrap();
        let mut new = Store::default();
        new.adopt(serde_json::from_str(&text).unwrap());
        let s = new.get("s1").unwrap();
        assert_eq!(s.pending_tool.as_deref(), Some("Edit"));
        assert_eq!(s.agent_queue, ["look around"]);
        let t = new.apply_hook("s1", Some(7), &sub("PreToolUse", json!({"tool_name": "Read"})), 4);
        assert!(t.is_none(), "another agent's work still leaves the prompt alone");
        assert_eq!(new.get("s1").unwrap().status, Status::NeedsYou);
    }

    #[test]
    fn the_main_agents_next_step_still_clears_a_denied_prompt() {
        // Denying a prompt fires no hook of its own; Claude simply carries on.
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
        st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "rm x"}})), 2);
        let t = st.apply_hook("s1", Some(7), &hook("PreToolUse", json!({"tool_name": "Read", "tool_input": {"file_path": "/x"}})), 3).unwrap();
        assert_eq!(t.to, Status::Working);
    }

    #[test]
    fn a_subagent_does_not_hide_a_question_either() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
        st.apply_hook("s1", Some(7), &hook("Elicitation", json!({})), 2);
        assert!(st.apply_hook("s1", Some(7), &sub("PostToolUse", json!({"tool_name": "Grep"})), 3).is_none());
        assert_eq!(st.get("s1").unwrap().status, Status::NeedsYou);
        let t = st.apply_hook("s1", Some(7), &hook("ElicitationResult", json!({})), 4).unwrap();
        assert_eq!(t.to, Status::Working);
    }

    #[test]
    fn idle_does_not_overrule_an_open_question() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
        st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "ls"}})), 2);
        let idle = hook("Notification", json!({"notification_type": "idle_prompt"}));
        assert!(st.apply_hook("s1", Some(7), &idle, 60_000).is_none());
        assert_eq!(st.get("s1").unwrap().status, Status::NeedsYou);
        // Still the safety net when a Stop went missing.
        st.apply_hook("s1", Some(7), &hook("PostToolUse", json!({"tool_name": "Bash"})), 61_000);
        let t = st.apply_hook("s1", Some(7), &idle, 121_000).unwrap();
        assert_eq!(t.to, Status::YourTurn);
    }

    #[test]
    fn esc_at_a_prompt_ends_the_wait() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
        st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "ls"}})), 2);
        let t = st.interrupted("s1", 3).unwrap();
        assert_eq!((t.from, t.to, t.seen), (Status::NeedsYou, Status::YourTurn, true));
        assert_eq!(st.get("s1").unwrap().pending_tool, None);
        assert!(st.interrupted("s1", 4).is_none(), "already waiting for the next prompt");
    }

    #[test]
    fn an_ended_conversation_is_not_revived_by_late_hooks() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
        st.apply_hook("s1", Some(7), &hook("SessionEnd", json!({"reason": "other"})), 2);
        assert_eq!(st.get("s1").unwrap().status, Status::Exited);
        for ev in ["Stop", "PostToolUse", "PermissionRequest", "Notification"] {
            assert!(st.apply_hook("s1", Some(7), &hook(ev, json!({"notification_type": "idle_prompt"})), 3).is_none(), "{ev}");
        }
        assert_eq!(st.get("s1").unwrap().status, Status::Exited);
        // Starting it again does.
        st.register("s1", Some(7), "/home/u/proj", 10);
        let t = st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "again"})), 11).unwrap();
        assert_eq!(t.to, Status::Working);
    }

    #[test]
    fn resume_inside_claude_is_not_an_exit() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "old"})), 1);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 2);
        assert!(st.apply_hook("s1", Some(7), &hook("SessionEnd", json!({"reason": "resume"})), 3).is_none());
        assert_eq!(st.get("s1").unwrap().status, Status::YourTurn);
        st.apply_hook("s1", Some(7), &hook("SessionStart", json!({"source": "resume"})), 4);
        let s = st.get("s1").unwrap();
        assert_eq!((s.status, s.last_prompt.clone()), (Status::YourTurn, None), "the old conversation's prompt is gone");
    }

    #[test]
    fn a_question_notification_carries_the_question() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 1);
        let q = json!({"tool_name": "AskUserQuestion", "tool_input": {"question": "Which database should I use?"}});
        let t = st.apply_hook("s1", Some(7), &hook("PreToolUse", q), 2).unwrap();
        assert_eq!(t.to, Status::NeedsYou);
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Asking: Which database should I use?"));
        assert_eq!(describe_tool("AskUserQuestion", &json!({})), "Asking you a question");
    }

    #[test]
    fn being_in_the_deck_is_not_peeking_at_it() {
        let mut st = store_with_session();
        assert!(!st.user_in_deck());
        st.focus_changed(7, true);
        assert!(st.user_in_deck());
        st.peeking = true;
        assert!(!st.user_in_deck(), "hovering the panel is not being in the deck");
        st.peeking = false;
        st.focus_changed(7, false);
        assert!(!st.user_in_deck());
    }

    #[test]
    fn a_hook_without_a_session_id_is_dropped() {
        let mut st = Store::default();
        assert!(st.apply_hook("", Some(1), &hook("UserPromptSubmit", json!({"prompt": "x"})), 1).is_none());
        assert!(st.sessions.is_empty(), "no phantom session");
    }

    fn agent(event: &str, id: &str, extra: Value) -> Value {
        let mut v = hook(event, extra);
        v["agent_id"] = json!(id);
        v["agent_type"] = json!("general-purpose");
        v
    }

    #[test]
    fn a_turn_that_leaves_a_shell_running_is_not_your_turn() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "build it"})), 10);
        st.set_shells("s1", vec!["cargo build --release".into()]);
        let t = st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20).unwrap();
        assert_eq!((t.from, t.to, t.seen), (Status::Working, Status::Background, true), "no notification");
        let s = st.get("s1").unwrap();
        assert!(!s.status.wants_attention());
        assert_eq!(s.last_action.as_deref(), Some("Waiting on cargo build --release"));
        assert!(st.next_waiting().is_none());
        assert_eq!(st.summary(), "1 in background");

        // Claude idles at its prompt meanwhile; that is not waiting on you.
        assert!(st.apply_hook("s1", Some(7), &hook("Notification", json!({"notification_type": "idle_prompt"})), 60_000).is_none());
        assert_eq!(st.get("s1").unwrap().status, Status::Background);

        // Another one starts; the build is still going.
        let (moved, t) = st.settle("s1", vec!["cargo build --release".into(), "npm test".into()], false, 61_000);
        assert!(moved && t.is_none());
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Waiting on 2 background tasks"));
        assert_eq!(st.settle("s1", vec!["cargo build --release".into(), "npm test".into()], false, 63_000), (false, None));
    }

    #[test]
    fn finished_background_work_waits_for_claude_to_pick_up_then_falls_to_you() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        st.set_shells("s1", vec!["make".into()]);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20);

        let (moved, t) = st.settle("s1", vec![], false, 1000);
        assert!(moved && t.is_none(), "a moment for Claude to wake up");
        let s = st.get("s1").unwrap();
        assert_eq!((s.status, s.bg_done), (Status::Background, Some(1000)));
        assert_eq!(s.last_action.as_deref(), Some("Background work finished"));
        assert_eq!(st.settle("s1", vec![], false, 1000 + BG_GRACE_MS - 1), (false, None));

        let (moved, t) = st.settle("s1", vec![], false, 1000 + BG_GRACE_MS);
        let t = t.unwrap();
        assert!(moved);
        assert_eq!((t.from, t.to, t.seen), (Status::Background, Status::YourTurn, false), "now it is news");
        assert_eq!(st.get("s1").unwrap().bg_done, None);
    }

    #[test]
    fn claude_waking_up_on_its_results_is_working() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        st.set_shells("s1", vec!["make".into()]);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20);
        let (_, t) = st.settle("s1", vec![], true, 2000);
        assert_eq!(t.unwrap().to, Status::Working);
        let s = st.get("s1").unwrap();
        assert_eq!(s.last_action.as_deref(), Some("Picking up background results"));
        assert_eq!(s.last_event, 2000, "the interrupt watch gives it a moment");
        // Its answer ends the turn like any other.
        st.set_shells("s1", vec![]);
        assert_eq!(st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 9000).unwrap().to, Status::YourTurn);
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Finished"));
    }

    #[test]
    fn work_that_comes_back_cancels_the_grace() {
        let mut st = store_with_session();
        st.set_shells("s1", vec!["a".into()]);
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20);
        st.settle("s1", vec![], false, 1000);
        st.settle("s1", vec!["b".into()], false, 2000);
        assert_eq!(st.get("s1").unwrap().bg_done, None);
        assert_eq!(st.settle("s1", vec!["b".into()], false, 2000 + BG_GRACE_MS * 2).1, None);
    }

    #[test]
    fn your_prompt_or_claude_moving_ends_the_background_wait() {
        let mut st = store_with_session();
        st.set_shells("s1", vec!["make".into()]);
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20);
        assert_eq!(st.apply_hook("s1", Some(7), &hook("PreToolUse", json!({"tool_name": "Read", "tool_input": {}})), 30).unwrap().to, Status::Working);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 40);
        assert_eq!(st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "and?"})), 50).unwrap().to, Status::Working);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 60);
        let t = st.apply_hook("s1", Some(7), &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "rm x"}})), 70).unwrap();
        assert_eq!((t.from, t.to), (Status::Background, Status::NeedsYou), "a background agent may need you");
        // Leaving the pane stops it all: settle has nothing to do with other states.
        assert_eq!(st.settle("s1", vec![], false, 80), (false, None));
    }

    #[test]
    fn a_background_agent_keeps_the_session_purple_until_it_stops() {
        // Recorded order: PreToolUse Agent, SubagentStart, PostToolUse Agent, ..., Stop.
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "research"})), 10);
        st.apply_hook("s1", Some(7), &hook("PreToolUse", json!({"tool_name": "Agent", "tool_input": {"description": "Survey the API"}})), 11);
        st.apply_hook("s1", Some(7), &agent("SubagentStart", "a1", json!({})), 12);
        st.apply_hook("s1", Some(7), &hook("PostToolUse", json!({"tool_name": "Agent"})), 13);
        let t = st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20).unwrap();
        assert_eq!(t.to, Status::Background);
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Waiting on agent: Survey the API"));

        // Its tool calls are not the main conversation working again.
        assert!(st.apply_hook("s1", Some(7), &agent("PreToolUse", "a1", json!({"tool_name": "Grep", "tool_input": {"pattern": "x"}})), 30).is_none());
        assert_eq!(st.get("s1").unwrap().status, Status::Background);
        assert_eq!(st.get("s1").unwrap().bg_agents[0].last, 30);

        assert!(st.apply_hook("s1", Some(7), &agent("SubagentStop", "a1", json!({})), 40).is_none());
        let s = st.get("s1").unwrap();
        assert!(s.bg_agents.is_empty());
        assert_eq!((s.status, s.last_action.as_deref()), (Status::Background, Some("Background work finished")));
        // Claude answers (no tool needed): the wake-up turn's Stop.
        assert_eq!(st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 50).unwrap().to, Status::YourTurn);
    }

    #[test]
    fn a_foreground_agent_leaves_nothing_behind() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "x"})), 10);
        st.apply_hook("s1", Some(7), &hook("PreToolUse", json!({"tool_name": "Agent", "tool_input": {"description": "d"}})), 11);
        st.apply_hook("s1", Some(7), &agent("SubagentStart", "a1", json!({})), 12);
        st.apply_hook("s1", Some(7), &agent("PreToolUse", "a1", json!({"tool_name": "Read", "tool_input": {}})), 13);
        st.apply_hook("s1", Some(7), &agent("SubagentStop", "a1", json!({})), 14);
        st.apply_hook("s1", Some(7), &hook("PostToolUse", json!({"tool_name": "Agent"})), 15);
        assert_eq!(st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20).unwrap().to, Status::YourTurn);
    }

    #[test]
    fn an_agent_heard_from_after_the_turn_turns_red_to_purple() {
        // Its SubagentStart came before an Esc (which forgets agents); it lives on.
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "x"})), 10);
        st.apply_hook("s1", Some(7), &agent("SubagentStart", "a1", json!({})), 11);
        st.interrupted("s1", 12);
        assert!(st.get("s1").unwrap().bg_agents.is_empty());
        let t = st.apply_hook("s1", Some(7), &agent("PostToolUse", "a1", json!({"tool_name": "Read"})), 20).unwrap();
        assert_eq!((t.from, t.to), (Status::YourTurn, Status::Background));
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Waiting on agent: general-purpose"));
    }

    #[test]
    fn an_agent_known_to_be_finished_is_forgotten_at_once() {
        // Its SubagentStop never came, but its report was handed back.
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "x"})), 10);
        st.apply_hook("s1", Some(7), &agent("SubagentStart", "a1", json!({})), 11);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20);
        assert_eq!(st.get("s1").unwrap().status, Status::Background);
        st.forget_agents("s1", &["other".to_string()]);
        assert_eq!(st.get("s1").unwrap().bg_agents.len(), 1);
        st.forget_agents("s1", &["a1".to_string()]);
        assert!(st.settle("s1", vec![], false, 30).0);
        assert_eq!(st.settle("s1", vec![], false, 30 + BG_GRACE_MS).1.map(|t| t.to), Some(Status::YourTurn));
    }

    #[test]
    fn a_silent_agent_is_eventually_presumed_gone() {
        let mut st = store_with_session();
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "x"})), 10);
        st.apply_hook("s1", Some(7), &agent("SubagentStart", "a1", json!({})), 11);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20);
        assert_eq!(st.settle("s1", vec![], false, 11 + AGENT_QUIET_MS - 1), (false, None));
        let (moved, _) = st.settle("s1", vec![], false, 11 + AGENT_QUIET_MS);
        assert!(moved);
        assert!(st.get("s1").unwrap().bg_agents.is_empty());
        assert!(st.get("s1").unwrap().bg_done.is_some());
    }

    #[test]
    fn exiting_forgets_the_background_work() {
        let mut st = store_with_session();
        st.set_shells("s1", vec!["make".into()]);
        st.apply_hook("s1", Some(7), &hook("UserPromptSubmit", json!({"prompt": "x"})), 10);
        st.apply_hook("s1", Some(7), &agent("SubagentStart", "a1", json!({})), 11);
        st.apply_hook("s1", Some(7), &hook("Stop", json!({})), 20);
        st.exited("s1", Some(0), 30);
        let s = st.get("s1").unwrap();
        assert!(!s.has_background());
        assert_eq!(st.counts(), [0, 0, 0, 1, 0]);
    }

    #[test]
    fn older_sessions_without_background_fields_still_load() {
        let mut v = serde_json::to_value(&store_with_session().sessions[0]).unwrap();
        for k in ["claude_pid", "bg_shells", "bg_agents", "bg_done"] {
            v.as_object_mut().unwrap().remove(k);
        }
        let s: Session = serde_json::from_value(v).unwrap();
        assert!(!s.has_background());
        assert_eq!(serde_json::to_value(Status::Background).unwrap(), json!("background"));
    }

    fn task(kind: &str, id: &str, text: &str) -> Value {
        let key = if kind == "shell" { "command" } else { "description" };
        json!({"id": id, "type": kind, "status": "running", key: text})
    }

    #[test]
    fn claude_says_what_still_runs_when_a_turn_ends() {
        let mut st = store_with_session();
        st.apply_hook("s1", None, &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        st.apply_hook("s1", None, &agent("SubagentStart", "a1", json!({})), 11);
        // Its SubagentStop got lost, but nothing runs: your turn, at once.
        let t = st.apply_hook("s1", None, &hook("Stop", json!({"background_tasks": []})), 20).unwrap();
        assert_eq!((t.to, t.seen), (Status::YourTurn, false));
        assert!(st.get("s1").unwrap().bg_agents.is_empty());

        // A dev server left running: still running, whatever else is over.
        st.apply_hook("s1", None, &hook("UserPromptSubmit", json!({"prompt": "serve"})), 30);
        st.set_shells("s1", vec!["npm run dev".into(), "another pane's build".into()]);
        let t = st.apply_hook("s1", None, &hook("Stop", json!({"background_tasks": [task("shell", "b1", "npm run dev\n")]})), 40).unwrap();
        assert_eq!((t.to, t.seen), (Status::Background, true));
        assert_eq!(st.get("s1").unwrap().bg_shells, ["npm run dev"], "only its own");
        for i in 1..100 {
            let seen = vec!["npm run dev".into(), "another pane's build".into()];
            assert_eq!(st.settle("s1", seen, false, 40 + i * 60_000).1, None, "however long it runs");
        }
        // It ends; the other pane's shell doesn't hold this session up.
        let end = 10_000_000;
        assert_eq!(st.settle("s1", vec!["another pane's build".into()], false, end).1, None);
        assert_eq!(st.settle("s1", vec!["another pane's build".into()], false, end + BG_GRACE_MS).1.map(|t| t.to), Some(Status::YourTurn));
    }

    #[test]
    fn work_nobody_can_see_ends_when_claude_says_so() {
        let mut st = store_with_session();
        st.apply_hook("s1", None, &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        // A workflow has no process; nor does a shell under a service that isn't ours to see.
        let tasks = json!([task("workflow", "w1", "Nightly review"), task("shell", "b1", "make"), {"id": "x", "type": "shell", "status": "completed", "command": "ls"}]);
        st.apply_hook("s1", None, &hook("Stop", json!({"background_tasks": tasks})), 20);
        let s = st.get("s1").unwrap();
        assert_eq!((s.status, s.bg_tasks.len(), s.last_action.as_deref()), (Status::Background, 2, Some("Waiting on 2 background tasks")));
        assert_eq!(st.settle("s1", vec![], false, 90_000_000), (false, None), "no process proves nothing");
        // It ends: Claude wakes up, with a prompt that isn't yours.
        let t = st.apply_hook("s1", None, &hook("UserPromptSubmit", json!({"prompt": "<task-notification>\n<task-id>w1</task-id>"})), 30).unwrap();
        assert_eq!(t.to, Status::Working);
        let s = st.get("s1").unwrap();
        assert_eq!((s.last_prompt.as_deref(), s.last_action.as_deref()), (Some("go"), Some("Picking up background results")));
        assert_eq!(st.apply_hook("s1", None, &hook("Stop", json!({"background_tasks": []})), 40).unwrap().to, Status::YourTurn);
    }

    #[test]
    fn claudes_own_helpers_do_not_take_back_a_finished_turn() {
        let mut st = store_with_session();
        st.apply_hook("s1", None, &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        st.apply_hook("s1", None, &hook("Stop", json!({"background_tasks": []})), 20);
        for ev in ["SubagentStart", "PreToolUse", "PostToolUse", "SubagentStop"] {
            assert_eq!(st.apply_hook("s1", None, &agent(ev, "helper", json!({"tool_name": "Read"})), 30), None);
        }
        let s = st.get("s1").unwrap();
        assert_eq!((s.status, s.seen, s.last_action.as_deref()), (Status::YourTurn, false, Some("Finished")));
    }

    #[test]
    fn compacting_by_hand_ends_and_an_interrupt_from_afar_is_news() {
        let mut st = store_with_session();
        st.apply_hook("s1", None, &hook("PreCompact", json!({"trigger": "manual"})), 10);
        assert_eq!(st.get("s1").unwrap().status, Status::Working);
        assert_eq!(st.apply_hook("s1", None, &hook("PostCompact", json!({"trigger": "manual"})), 20).unwrap().to, Status::YourTurn);
        st.apply_hook("s1", None, &hook("UserPromptSubmit", json!({"prompt": "go"})), 30);
        assert_eq!(st.apply_hook("s1", None, &hook("PostCompact", json!({"trigger": "auto"})), 40), None, "the turn goes on");
        // Esc at the terminal: you are there. From the phone: this computer didn't see it.
        let t = st.apply_hook("s1", None, &hook("Interrupt", json!({"source": "user", "reason": "stop", "via": "terminal"})), 50).unwrap();
        assert_eq!((t.to, t.seen), (Status::YourTurn, true));
        st.apply_hook("s1", None, &hook("UserPromptSubmit", json!({"prompt": "go"})), 60);
        let t = st.apply_hook("s1", None, &hook("Interrupt", json!({"source": "user", "via": "remote"})), 70).unwrap();
        assert_eq!((t.to, t.seen), (Status::YourTurn, false));
    }

    #[test]
    fn an_approved_command_turns_green_when_it_starts() {
        let mut st = store_with_session();
        st.apply_hook("s1", None, &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "\ncargo build --release"}})), 10);
        assert_eq!(st.approved("s1", &["npm run dev".into()], 20), None, "some other shell");
        let t = st.approved("s1", &["npm run dev".into(), "cargo build --release".into()], 30).unwrap();
        assert_eq!((t.from, t.to), (Status::NeedsYou, Status::Working));
        assert_eq!(st.get("s1").unwrap().last_action.as_deref(), Some("Running cargo build --release"));
        // Asked about a command that already runs in the background: its running says nothing.
        st.set_shells("s1", vec!["make".into()]);
        st.apply_hook("s1", None, &hook("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "make"}})), 40);
        assert_eq!(st.approved("s1", &["make".into()], 50), None);
    }

    #[test]
    fn a_nap_of_the_computer_is_not_silence_of_the_agents() {
        let mut st = store_with_session();
        st.apply_hook("s1", None, &hook("UserPromptSubmit", json!({"prompt": "go"})), 10);
        st.apply_hook("s1", None, &agent("SubagentStart", "a1", json!({})), 20);
        st.apply_hook("s1", None, &hook("Stop", json!({"background_tasks": [task("subagent", "a1", "Survey")]})), 30);
        let slept = 8 * 3_600_000;
        st.slept(slept);
        assert_eq!(st.settle("s1", vec![], false, 40 + slept), (false, None));
        assert_eq!(st.get("s1").unwrap().bg_agents.len(), 1);
        // A long command of the agent's is not silence either.
        assert_eq!(st.settle("s1", vec!["make world".into()], false, 40 + slept + 2 * AGENT_QUIET_MS).1, None);
        assert_eq!(st.get("s1").unwrap().bg_agents.len(), 1);
    }
}

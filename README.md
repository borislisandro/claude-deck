<div align="center">

<img src="packaging/claude-deck.svg" width="128" alt="The Claude Deck icon: a fanned deck of cards with a pixel critter on the top card">

# claude-deck

**Run many Claude Code sessions in one terminal deck,<br>and see what each of them needs right on your KDE Plasma panel.**

[![CI](https://github.com/borislisandro/claude-deck/actions/workflows/ci.yml/badge.svg)](https://github.com/borislisandro/claude-deck/actions/workflows/ci.yml)
![KDE Plasma 6](https://img.shields.io/badge/KDE_Plasma-6-1d99f3?logo=kde&logoColor=white)
![Wayland and X11](https://img.shields.io/badge/Wayland_%7C_X11-both-5fbf7a)
![kitty](https://img.shields.io/badge/terminal-kitty-d97757)
![Rust](https://img.shields.io/badge/built_with-Rust-b7410e?logo=rust&logoColor=white)
[![MIT](https://img.shields.io/badge/license-MIT-8a7a7c)](LICENSE)

<img src="docs/island.svg" alt="The Claude Deck island on a Plasma panel: one session working, one waiting on a permission, one finished four minutes ago">

</div>

## Why

You start a few Claude Code sessions in different repos and switch to something else. One is
waiting on a permission prompt, one finished ten minutes ago, one is still working, and nothing
tells you which is which.

claude-deck puts all of them in **one kitty window** (tabs and splits) and adds **an island to your
Plasma panel** with a pixel critter per session, so you always know who needs you:

<p align="center"><img src="docs/moods.svg" alt="The four moods: a running critter for working, a thinking one with a thought bubble when Claude needs you, a sleeping one when it's your turn, and a grey one when Claude exited"></p>

It reads Claude Code's own hooks (and looks at a pane only for what an older Claude has no hook for),
never touches your `~/.claude/settings.json`, and has no network code of its own. Text from Claude is
shown as text: nothing in it is loaded from the web.

## What it's good for

**Keep working elsewhere until Claude actually needs you.** A critter turns yellow and one
notification says what it wants. Hover to peek, click to jump straight to that pane.

<p align="center"><img src="docs/away.svg" alt="Working in an editor while the island on the panel shows five sessions. Hovering the yellow one shows what it wants, and a notification offers to open it"></p>

**Run several agents in parallel**, across repos or side by side in one. Tab titles show which
session needs you, which is working and which is done.

<p align="center"><img src="docs/deck.svg" alt="The deck: a kitty window with the session rail down its left, listing each workspace as a box of session cards colored by state, with the usage limits at its top. The workspace you're in is split: on the left Claude waits for permission to deploy, on the right another session is still working"></p>

**Triage from the panel.** The popup lists every session by tab. Read Claude's latest message,
send a prompt, or drag a session into another tab without opening the deck.

<p align="center"><img src="docs/popup.svg" width="460" alt="The island's popup: sessions grouped by deck tab. Tab 1 holds two sessions, one needing you; tab 2's latest message is open with a box to prompt it"></p>

**Talk to it from anywhere.** It waits on your panel from login, ready. Press **Meta+Space**
over a video, a game or another app, say what you want, and pause. A card drops out of the island with the critter listening, transcribes
you locally, and starts a session on it in a tab of its own, in the project you named ("in claude
deck, fix the flaky test…"). Whatever you were watching pauses while you talk and keeps going after.

**And:** one "while you were away" summary after a game or fullscreen video · **Meta+Shift+C**
jumps to whoever waited longest · quit at night and restore every conversation tomorrow ·
[continue a session on your phone](#phone), or bring one from it here · optional pings to your
phone through KDE Connect.

## Does it run on my system?

**Linux with KDE Plasma 6**, on Wayland or X11. Fedora, Arch and its derivatives, openSUSE
Tumbleweed, KDE neon, Kubuntu 24.10+ and Debian 13 all qualify. Plasma 5 and other desktops
don't.

<details>
<summary><b>Distribution details and requirements</b></summary>

| Distribution | Status | Notes |
|---|---|---|
| **Fedora** 40+ KDE Plasma edition | ✅ Supported | Developed and used daily on Fedora 44 (Plasma 6.8, Wayland, kitty 0.47). |
| **Arch Linux**, EndeavourOS, Manjaro, CachyOS (KDE) | ✅ Supported | Rolling, always on current Plasma 6. |
| **openSUSE** Tumbleweed / Slowroll (KDE) | ✅ Supported | |
| **KDE neon** | ✅ Supported | Ubuntu base with current Plasma 6. Use rustup for Rust. |
| **Kubuntu** 24.10 or newer | ✅ Supported | Use rustup: the packaged Rust may be older than 1.89. |
| **Debian 13** "trixie" (KDE) | ✅ Supported | Ships Plasma 6.3. Use rustup: its packaged Rust (1.85) is too old. |
| Fedora Kinoite, Bazzite, Aurora and other atomic KDE spins | ⚠️ Should work | Everything installs in your home folder. Build inside a toolbox or distrobox, and get kitty by layering it or with kitty's own installer. |
| NixOS with Plasma 6 | ⚠️ Should work | Not tested. The installer writes to `~/.local` and needs `kitty`, `cargo`, `gdbus` and `kpackagetool6` on PATH. |
| Plasma 5: Kubuntu/Ubuntu 24.04 LTS and older, Debian 12, openSUSE Leap 15 | ❌ Not supported | The panel widget needs Plasma 6. |
| GNOME, Xfce, Cinnamon, Hyprland, Sway… | ❌ Not supported | Without Plasma there is no island, no global shortcuts and no raising through KWin. The deck itself runs, but the installer expects Plasma and this setup is untested. |
| macOS, Windows, WSL | ❌ Not supported | |

**You need:** KDE Plasma 6 · [kitty](https://sw.kovidgoyal.net/kitty/) · a recent
[Claude Code](https://docs.anthropic.com/en/docs/claude-code/overview) (`claude` on your PATH, in
`~/.local/bin` or in `~/.claude/local`) · Rust 1.89+ · `gdbus` (GLib) · `kpackagetool6` (comes with
Plasma). Optional: `pw-play` for sounds, `kdeconnect-cli` for phone pings.

</details>

## Install

```sh
git clone https://github.com/borislisandro/claude-deck
cd claude-deck
packaging/install.sh --add-to-panel   # builds into ~/.local/bin, installs the widget and shortcuts
packaging/install.sh --voice          # optional: offline speech to text for Meta+Space (~1 GB)
claude-deck doctor                    # checks that everything is in place
```

No root needed. From then on claude-deck starts in the background at every login: the critter
sleeps on your panel, a click opens the deck, and Meta+Space has its speech model loaded.
Reinstalling (`git pull && packaging/install.sh`) never closes your sessions.

<details>
<summary><b>Prerequisites for your distribution</b></summary>

```sh
sudo dnf install kitty rust cargo glib2                    # Fedora
sudo pacman -S --needed kitty rust glib2                   # Arch, EndeavourOS, Manjaro, CachyOS
sudo zypper install kitty rust cargo glib2-tools           # openSUSE Tumbleweed / Slowroll
sudo apt install kitty libglib2.0-bin kpackagetool6        # Debian 13, Kubuntu, KDE neon…
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # …plus a current Rust from rustup
```

Then install [Claude Code](https://docs.anthropic.com/en/docs/claude-code/overview) if you haven't,
and sign in once by running `claude`.

</details>

<details>
<summary><b>What the installer does, updating and uninstalling</b></summary>

- Builds the binary into `~/.local/bin` (make sure it's on your PATH; `doctor` warns you if not).
- Installs the panel widget, the icon and a launcher ("Claude Deck", with jump lists for *New
  Session*, *Restore* and *Quit*).
- Registers the global shortcuts **Meta+C**, **Meta+Shift+C** and **Meta+Space**. One you changed in
  System Settings stays as you set it.
- Starts claude-deck in the background, now and at every login (`~/.config/autostart`), without
  opening the deck. `--no-autostart` skips that; `claude-deck autostart on|off` changes it later.
- With `--add-to-panel`, places the island on your top panel (left of your first system monitor
  widget, if you have one) and binds **Meta+Alt+C** to its popup. Without it, add "Claude Deck"
  through *Add Widgets*.

**Updating:** `git pull && packaging/install.sh`. The installer runs `claude-deck upgrade`, which
hands the running deck over to the new binary and loads the new kitty side (keys, rail, header,
pane headers) into the deck's running kitty: nothing restarts, and whatever runs in your panes
keeps running. The panel is another matter: it shows the old widget until you log out and in (or run
`systemctl --user restart plasma-plasmashell`); the installer says so when the widget changed.

**Uninstalling:** remove the widget from your panel first (or Plasma shows a placeholder where it
was), then run `packaging/install.sh --uninstall` from a terminal outside the deck. It closes the
deck, every session in it included, so it asks first if the deck is open. Your saved workspaces
(`~/.local/state/claude-deck`), your settings (`~/.config/claude-deck`) and the speech model
(`~/.cache/huggingface`) are kept; delete them yourself if you like.

**Try it first:** `claude-deck stop`, then `claude-deck daemon --demo`, cycles fake sessions
through every state on your panel, with no kitty and no Claude involved. Ctrl+C stops it;
`claude-deck start` goes back to the real one. (`stop` closes an open deck.)

</details>

## How to use it

1. Click the sleeping critter on the panel, or press **Meta+C** (or run `claude-deck`): the deck
   opens on a project picker.
2. **F4** adds a session in a new tab (a *workspace*), **F5** beside this one, **F6** below. The
   rail down the left of every workspace lists them all: click one to go there.
3. Go do something else. Yellow means Claude needs you, a sleeping critter means it's done.
   Click it, or press **Meta+Shift+C** from anywhere.
4. Quit when you're done: the deck closes, and claude-deck goes back to waiting on the panel.
   Next time, the picker or **Ctrl+Shift+R** restores every conversation. The picker
   keeps the last 10 closed workspaces, so starting something else first doesn't lose the old layout.

### More

<details>
<summary><b>Reading the state: critters, tab titles, the exit menu</b></summary>

| State | Critter | Light | Means |
|---|---|---|---|
| **Working** (green) | runs, kicking up dust | breathes | Claude is thinking or running tools. Nothing to do. |
| **Needs you** (yellow) | hand on chin, thought bubble | pings: dims as a quick ripple leaves it | A permission prompt, a question (`AskUserQuestion`), a plan to approve, or an MCP server asking something. |
| **Your turn** (red) | asleep, Z's floating up | slow ripple until you've looked | The turn is over and Claude waits for your next prompt. Once you've looked, the light dims and stops rippling. |
| **In background** (purple) | awake, glancing around | breathes slowly | The turn is over, but Claude left a build, a server or an agent running and comes back by itself when it finishes. It isn't finished, so you hear nothing yet, for as long as that takes; the session opened up lists what's running. |
| **Exited** (grey) | grey, eyes shut | hollow ring | Claude quit or crashed. The pane stays open with a menu. |

The critter in the popup's header belongs to no session: it sums up the whole deck. It waves
with a `!` when anyone needs you, juggles (a ball per session) when everything is working,
types at a laptop when only some sessions are, and has a coffee when they all wait on you.
Sessions waiting on background work count as busy here.

A session that has waited unseen for over a minute shows its wait time beside the light (`4m`).
A turn that ended on an API error (rate limit, overload) gets a small red `!`.

The island always follows the deck's order: tabs left to right, and panes within a tab in reading
order. Move a tab and the island follows. It shows 5 critters at most and takes up to 20% of its
screen's width (both configurable), and never more than its panel has left once the other widgets
have their room, so it can't push the system tray off the panel's end. When it runs out of room it
gets leaner, one step at a time:
it drops the wait times and moves the critters closer together, then shows one critter per tab
(the tab's most urgent session, with a count badge), then one critter followed by a status light
per session (each light still hovers and clicks), and finally one count per state. A portrait
screen or a crowded panel therefore gets a leaner island than a wide one, without you changing
anything.

Inside the deck, the session rail down the left of every workspace (below) carries the same
information. Kitty's own tab bar is hidden while the rail is on. With `rail.enabled` off, the
deck's header bar along the top takes over: one pill per workspace, with your usage limits at
its right end.

**The rail.** Down the left of every workspace runs the session rail: every workspace and its
sessions, each with its state, what it's doing (or what the conversation is about), and how long
it has waited on you, plus your usage limits at the top. Nothing is said twice:

Each workspace is a box: its number and name along the top edge, its sessions' cards inside.
The box of the workspace you're in is drawn in the accent color, and the session you're in has
a heavy bar down its left edge. Each card has the session's critter (two lines tall), its state's
light, and its name in that state's color: **green** working, **yellow** it needs you (a
question or a permission), **red** done and not looked at yet, **purple** work running in the
background, **grey** nothing going on (seen, or exited). Nothing is said twice:

- A workspace whose sessions share a project is named after it, and each card says what that
  conversation is about (its title, as Claude names it).
- A workspace mixing projects is a *Session group N*, and each card names its project.
- **Double-click** a workspace's name to give it your own: type it and press Enter (Esc cancels,
  an empty name goes back to the automatic one). The header bar, the command palette and the
  island's popup call it that too, and it comes back with the workspace when you restore it.

Your usage limits sit at the top of the rail, worded as the panel's popup words them: how much of
each is **left**, and when it resets (↻). Green while half or more is left, yellow under half, red
under a fifth.

A zoomed workspace (F8) shows one pane, without its rail: that pane's header says
**⤢ zoomed · F8 shows all**, and the workspace's box says **⤢ F8** in the other workspaces' rails.

```
 ✻ CLAUDE DECK
 5-hour 19% left   ↻ 2h 10m
 Weekly 33% left   ↻ 3d 4h
 ─────────────────────────
 ╭ 1 Mt2-Fishbot ─────────╮    ← this workspace: one project
 ┃ ● Jigsaw guards        │    ← the session you're in, by its topic
 ┃   ⎇ main · Opus 5.5    │
 │ ◆ Release notes    2m  │
 │   Wants to: deploy     │
 ╰────────────────────────╯

 ╭ 2 claude-deck ─────────╮
 │ ○ Rail groups          │
 │   ⎇ main · Opus 5.5    │
 ╰────────────────────────╯

 ╭ Session group 3 ───────╮    ← two projects
 │ ● api                  │
 │   Login fix            │
 │ ○ docs                 │
 │   API docs             │
 ╰────────────────────────╯
```

- **Click** a session to go to it, or a workspace's top edge to go to its first session. One
  click does it, even while you're in a session. The wheel scrolls.
- **Drag** a session to move it. The workspace it is over opens into a map of its panes, in their
  own proportions and as they will be once the session has left its place, as in the popup. Point
  at a side of a pane: the half it would take lights up. Drop it there, or on the **new
  workspace** zone at the bottom for one of its own: its box opens at the end of the list, as it
  will be. The footer says where it will land, and Esc cancels.
- **It moves like the popup**, on the same curve and at the same speed: boxes unroll, the list
  glides, colors fade, the lit half slides from pane to pane, and the session's critter hangs
  under the pointer. The last two move by the pixel (with `"critters": false`, by the
  character); text can only move a line at a time. Plasma's animation speed counts here too.
- The **last line** reminds you of a limit reset you have to use before it runs out, and of the
  weekly limit resetting within a day (see *Usage limits*).
- **Ctrl+Shift+E** moves into the rail and back out. In it, **j/k** or the arrows move,
  **Enter** goes, **1–9** jump to a session, **n** starts one (picker), **r** renames the
  workspace, **x** closes the selected
  one (asking first if Claude is busy), **m** then a digit moves it to that workspace (0: one of
  its own), and **Esc** takes you back.
- Each session has the island's **pixel critter** beside it, doing what the session does: it
  trots while Claude works, thinks with a hand on its chin when it needs you, sleeps when it's
  your turn, looks around while background work runs. The one in the header sums up the deck
  (waving, juggling, typing, coffee). kitty plays them itself; `"critters": false` in the
  `rail` config shows state glyphs instead.
- **Resize it** by dragging its right edge with the mouse, with the resize keys
  (Ctrl+Alt+Shift+←/→) while it has focus, with **<** and **>** in it, or with
  `claude-deck rail-width 36` (or `+4`, `-4`, `reset`). Every workspace's rail takes the new
  width, and it's kept across restarts until `rail-width reset` goes back to `rail.width`.
  Resizing the deck's window doesn't count: the rail keeps its width in columns.
- **Ctrl+Shift+B** narrows every rail to a glyph and a number per session, and back. The deck
  keeps it that way across restarts, as it keeps a width you set.
- **F4, F5, F6** on the rail act on the session you were last in: F5 splits beside *it*, in its
  folder. The rail itself is never split, zoomed or closed by the session keys.
- A workspace without a session says what it holds: *picking a project…* or *shell*.
- A long list follows you to the workspace you go to; the wheel looks elsewhere.
- The deck keeps it in place, like a window manager would: a new workspace gets its rail, a
  rail that was closed or crashed comes back, one that drifted goes back to the left edge at its
  width, and a workspace left with only its rail closes. F8 (zoom) hides it until you zoom out.
- The focused pane's border takes its session's state color, and panes you're not in are
  slightly dimmed.
- **Layouts keep the rail.** Ctrl+Shift+L cycles the workspace's sessions through *columns*,
  *rows*, *grid* and *main* (the one you're in large on the left, the rest stacked beside it);
  Ctrl+Shift+= makes every pane the same size without changing how they're split.
- Each pane has a **header** (kitty 0.47 or newer) with its session, branch, model and state;
  drag a pane by it to move it, into another tab too.
- Turn it off with `"rail": {"enabled": false}` in the config (the deck is then plain kitty tabs
  and splits); `"width"` sets its columns.

When a session ends, its pane doesn't vanish:

```
────────────────────────────────────────
  Claude exited with code 1.

  [r] or Enter resume this conversation   [n] start a new one   [q] close the pane
```

Only `q` closes. Enter resumes, so a habitual keypress right after a crash can't throw the
session away.

</details>

<details>
<summary><b>The island and its popup</b></summary>

The island is a Plasma 6 widget (`com.borislisandro.claudedeck`). While the deck is closed it is one
sleeping critter, or nothing at all if you turn that off in its settings. On a vertical panel it is
a column, without the wait times.

| On the island | Does |
|---|---|
| **Hover a critter** | After a short pause, kitty switches to that session's tab without taking focus, and the deck window is highlighted (the same effect the task manager uses). A card shows project, branch, model, state, last action, last prompt and the end of Claude's latest message. |
| **Click a critter** | Focuses that pane and raises the deck. Clicking the session you're already in hides the deck. |
| **Middle-click** | New session (with the picker). |
| **Scroll** | Switch to the next or previous session. |
| **Click the chevron** | The popup. It sits at one end of the pill (right by default), so a click that just misses a critter never opens it. |
| **Right-click** | New session, show sessions, jump to next waiting, tile, spread into tabs, restore, quit. |
| **Meta+Alt+C** | Opens the popup (set by `install.sh --add-to-panel`; change it in the widget's settings). |

**The popup** slides out of the panel and lists your sessions grouped the way the deck has them.
Everything starts folded, and the popup is exactly as tall as what it shows:

- A tab with one session is a card: state, wait time, what it's doing, branch, model.
- A tab with several sessions is a header (state counts, the shared model, spread into tabs,
  close tab); click it to list its sessions, one line each.
- Click a session anywhere to open it in the deck; drag it onto another tab to tile it there.
- Its arrow opens it up: Claude's latest message in full, and a box to prompt that session from
  the popup. Enter sends, Shift+Enter is a new line, and while Claude works the message is queued.
  The box is off while Claude is asking you something, since typing would answer that.
- Close buttons ask inline ("Close?") when Claude is busy or has work running in the background, and
  the popup stays open, so you can close several in a row.
- **Tab** and **Enter** work too, **Esc** closes it, and what you typed for a session is still there
  when you open the popup again.
- When something you asked for can't be done, the popup says why.

**Attention:** while anything waits unseen, the widget reports *needs attention* to Plasma, so
the pill gets a colored border and a slow glow.

**Motion** follows Plasma's animation speed (System Settings → General Behavior). Set it to
instant and nothing in the widget or the rail moves (a rail reads it when it starts): the critters hold their pose and the lights sit still,
still colored by state. Nothing animates while it's off screen either, such as a closed popup.

**Raising the deck** goes through a short-lived KWin script, so it works from the panel, from a
notification and from a global shortcut, despite Wayland's focus-stealing prevention.

**Panel Colorizer:** if you use it to draw panel islands, turn off *Draw the island background*
in the widget settings (`install.sh --add-to-panel` does this for you, and adds a spacer so the
critters get an island of their own).

</details>

<details>
<summary><b>Voice prompts (Meta+Space)</b></summary>

Press **Meta+Space** anywhere and talk. It works whether the deck is open or not: claude-deck
runs in the background from login and keeps the Whisper model loaded, so what you said is text
the moment you stop talking (`voice.keep_loaded`, about half a gigabyte of memory for
`small.en`; off, each prompt loads the model while you talk).

1. A card drops out of the island: the critter waves hello, and a wave of bars spreads out from
   the middle as you speak, so you can see it hears you. Anything playing (YouTube, Spotify,
   anything with media controls) pauses.
2. Pause for a little over a second when you're done, or press **Meta+Space** again to send at
   once. The ✕ drops it, until the session is starting: then it only hides the card.
3. Whisper turns it into text on your machine (`small.en` takes about a second on a CPU), and a
   new session starts on it, in its own tab, with the voice model: Sonnet unless you pick
   another under **Voice model** in the widget's settings, or with `claude-deck voice model opus`.
   The deck stays where it is (the new tab opens behind the one you were on), so your video
   keeps playing; the island shows the new critter, and the card's arrow jumps to it. If the
   deck was closed, it starts minimized.

**Where it goes:** name a project and the session starts there: "in claude deck, …", "on my
website, …". Names come from the picker's list (your Claude projects and `project_roots`), and
Whisper is told them, so it spells them right. A short name like `api` or `docs` needs a
pointer ("in api", "the docs project"), so "update the docs" stays a plain request. If you name
two, the one you point at wins ("in api, copy the retry logic from claude deck"). Name
nothing and it starts in `voice.default_dir` (your home folder).

**Setting it up:** `packaging/install.sh --voice` or `claude-deck voice setup` makes a private
Python environment in `~/.local/share/claude-deck/voice` (with `uv` if you have it) holding
[faster-whisper](https://github.com/SYSTRAN/faster-whisper), and downloads the model into
`~/.cache/huggingface`. Recording uses `parec` (or `pw-record`). Your voice never leaves the
machine; only the transcribed prompt goes to Claude, like anything you type.

While the deck is closed the island stays on the panel as a sleeping critter (turn that off in
its settings): click it to open the deck, middle-click it to talk. A grey critter means
claude-deck isn't running in the background (`claude-deck start`, or turn on autostart); it
still starts on the first click or Meta+Space, only a little slower.

</details>

<details id="phone">
<summary><b>Phone and cloud sessions</b></summary>

Claude keeps three kinds of conversations, and each moves differently:

| You have | To continue it on the other side |
|---|---|
| **A session in the deck**, and want it on your phone | **F1**, *Continue … on your phone* (it sends `/remote-control`; `claude-deck send <sid> /remote-control` does the same). It then shows up in the Claude app under *Code*. It keeps running here, so leave the computer on and the deck open. `"remote_control": true` in the config does this for every session. |
| **A cloud session**, started in the app's *Code* tab or on claude.ai/code | In the picker (**F4**), *Bring a cloud session here*, then its project: Claude lists your cloud sessions and continues the one you choose. The folder must be a clone of the same repository (not a fork), with your changes committed or stashed, and the session's branch pushed. |
| **A normal chat** in the app or on claude.ai | There is no way to open one in Claude Code. Copy what matters into a new session. |

These are Claude Code's own features (Remote Control and `--teleport`): they need a claude.ai login,
and what your plan includes decides whether you have them.

</details>

<details>
<summary><b>Notifications: what you get and what you don't</b></summary>

The deck tries to tell you what you need to know once, and then leave you alone.

| When | What you get |
|---|---|
| A session **needs you** and you're not in the deck | A notification that stays until handled: *"api needs you"*, then what it wants (`Wants to: Running make deploy`, `Asking: Postgres or SQLite?`, `Plan ready for your review`) and the prompt it was working on. |
| A session **finishes** and you're not in the deck | *"api is done"* and the first line of what Claude said. It times out after 15 s and stays in Plasma's history. |
| A turn **ends on an error** | *"api stopped on an error"* with the error. |
| Claude **dies while busy or waiting on you**, and you weren't looking | *"api: Claude exited unexpectedly"*. Closing a pane or quitting the deck doesn't count. |
| A session has been **blocked on you** for `remind_after_min` | One reminder. Finished sessions get none: they lose nothing by waiting. |
| You leave the deck **without having looked** at a session that finished or asked while you were in it | Its notification, 10 seconds after you left. |
| The deck's **window crashed** (kitty died, or was killed) | *"The deck closed unexpectedly"*, and a click brings its conversations back. |
| You come back from a **fullscreen app** | One summary of what began waiting meanwhile. Not for what has been red since this morning, and not when the deck itself was the fullscreen window. |
| A **usage limit** you had nearly used resets | One notification (see *Usage limits*). |

**Sounds.** A session that needs you (a question, a plan to approve, a permission) plays a quick,
bright *"bi-di-dip?"* that climbs and is left hanging. A session that finishes plays a warm
*"ta-da-dum"* that comes down and settles. They're short and soft, and different enough to tell
apart without looking. They play even while you're in the deck, for a session in another tab,
but not while Plasma's *Do Not Disturb* is on. That holds the "done" notifications back too; a
"needs you" still shows, silently, because Plasma lets critical ones through (System Settings →
Notifications). Turn them off with `"sounds": false`, or use your own files (`sound_needs_you`, `sound_your_turn`).

What you *don't* get:

- **Anything for a session you have on screen.** Its pane is in the tab that's showing (beside
  the one you type in counts; under a zoomed one doesn't), the screen isn't locked, and the deck window is in front of
  you: it has the keyboard, or it's on this desktop, not minimized and not mostly covered (KWin
  tells). No notification, no sound, no reminder: you can see it already.
- **Notifications while you're in the deck** (its window has focus): the rail and the island
  already show it, and the pane is right there. If you leave without looking at it, you get it after
  all. Hovering the island doesn't count as being in the deck.
- **"Done" while something it started still runs.** A session with a shell or an agent running in the
  background is not finished: it stays purple, and tells you when Claude is really done.
- **Stacks.** A session has one notification slot, so a new state replaces the old one, and a
  summary replaces the previous summary. Two sessions with the same project name are told apart
  by branch (`api (feat/x)`).
- **Stale ones.** Looking at a session, answering its prompt, or its moving on withdraws its
  notification. A new daemon (after `upgrade`, or a crash) takes down what the old one left behind
  and shows the ones still owed.
- **Chime bursts.** The same sound closer than 2.5 s apart plays once; a question right after a
  finish still gets its own.

While a prompt is open, other work doesn't clear it: a background subagent finishing tool calls
leaves your "needs you" yellow until you've answered it.

</details>

<details>
<summary><b>Usage limits</b></summary>

Claude Code tells only its status line how full your 5-hour and weekly limits are and when they
reset (Pro, Max and Ultra plans). Deck sessions therefore run with `claude-deck statusline` as
their status line: it hands the numbers to the daemon, and shows what is left, `5h 77% left (2h 10m) · 7d 59% left (3d 2h)`,
under the prompt. The island's popup shows what is left of each, right under its title, with
when it resets. The island shows them too, without opening anything: the divider beside the
chevron turns into two thin bars, 5-hour then weekly, filled with what is left and colored like
the popup's meters (green, yellow under half, red under a fifth). Hover the chevron for the figures. When a window's reset time passes, the daemon tells you, with a notification, a
sound, and a phone ping if you enabled those. The daemon keeps its own clock, so it tells you even
after every session is closed. From then on the meter shows 100% left, with no reset time: the next
window starts with your next message.

**A free limit reset.** Now and then Claude gives you one to use before a date. While you have
one, the rail's last line says so: `↻ free limit reset · 14h 20m left`. Click it for the page where you use it
(claude.ai, Settings > Usage), or its ✕ to hide it for good. Claude doesn't report whether you
have used it: the line goes when the deck sees your weekly limit fill up early, when you hide it,
or when the reset runs out. The date comes from a note Claude Code keeps in its `.claude.json`,
which isn't a documented interface: if that changes, there is just no reminder.

You're also notified: when there is one, then with 12 hours, 3 hours, 1 hour, 15 minutes and 5
minutes left, with a button for the page and one to say you have used it. The deck never uses it
for you: that can't be undone, and only claude.ai can do it (Claude Code's own `/limit-reset` may
be for another kind of reset). `"notify_usage_reset": false` turns this off with the other usage
notifications.

The numbers come with Claude's answers in deck sessions. What you use on your phone, on claude.ai
or in another terminal shows up with the next answer here, not before.

- If `~/.claude/settings.json` has a status line of your own, it stays the one that is shown
  (the deck only listens in). A status line set in a *project's* settings is replaced in deck sessions.
- A status line makes Claude hide `esc to interrupt` from its footer; the deck recognises Claude's
  spinner line instead, so cancelled prompts are still caught.
- Nothing is announced for windows that were barely used, or that reset while the computer slept.

</details>

<details>
<summary><b>All key bindings</b></summary>

| Where | Key | Does |
|---|---|---|
| anywhere | **Meta+C** | open / show / hide the deck |
| anywhere | **Meta+Shift+C** | jump to the session waiting longest |
| anywhere | **Meta+Alt+C** | open the island's popup |
| anywhere | **Meta+Space** | talk to Claude: a new session on what you say (again: send now) |
| deck | **F4** | new session in a new tab next to this one (picker; Enter keeps this folder) |
| deck | Shift+F4 | new tab, same folder, no picker |
| deck | **F5** / Shift+F5 | new session side by side (same folder / pick one) |
| deck | **F6** / Shift+F6 | new session below (same folder / pick one) |
| deck | **F7** | close the pane (asks first; Enter confirms, Esc keeps it) |
| deck | Shift+F7 | move the pane out into its own tab |
| deck | **F8** | zoom the pane on/off |
| deck | **Ctrl+Shift+Space** | jump to the session waiting longest |
| deck | Ctrl+1 … Ctrl+9 | go to session N (the island's numbering) |
| deck | Alt+1 … Alt+9 | go to workspace N (the rail's numbering) |
| deck | Alt+Shift+1 … Alt+Shift+9 | move the pane you're in to workspace N |
| deck | **Alt+Up / Alt+Down**, Ctrl+PgUp / Ctrl+PgDn | previous / next workspace (up and down the rail) |
| deck | Ctrl+Shift+PgUp / PgDn | move the tab left / right (the island follows) |
| deck | **F1**, Ctrl+Shift+O | command palette: every session and workspace, and what you can do with them; type to narrow it |
| deck | **Ctrl+Shift+E** | into the session rail and back out (see *The rail*) |
| deck | Ctrl+Shift+B | narrow / widen the rails |
| deck | Alt+Left / Alt+Right, Alt+h/j/k/l | move between panes |
| deck | Alt+Shift+arrows | move the pane |
| deck | Ctrl+Alt+Shift+arrows | resize the pane |
| deck | Ctrl+Shift+L | next layout: columns, rows, grid, main (the rail stays) |
| deck | Ctrl+Shift+= | equalize: every pane the same size, splits kept |
| deck | Ctrl+Shift+G / Ctrl+Shift+U | tile every session in one tab / spread every tab back out |
| deck | Ctrl+Shift+R | restore the last workspace |

Ctrl+Shift+N, Ctrl+Shift+Enter, Ctrl+Shift+- and Ctrl+Shift+W do the same as F4, F5, F6 and F7.
Ctrl+Shift+Alt+Enter is Shift+F5. Add your own deck-only keys in
`~/.config/claude-deck/kitty.conf`.

</details>

<details>
<summary><b>Command line</b></summary>

```sh
claude-deck                    # open the deck; from a project folder, a session there
claude-deck ls                 # sessions and their states
claude-deck doctor             # check kitty, claude, the config, the daemon, the widget
claude-deck doctor --kitty     # also try layouts, rails and moving panes in a throwaway, minimized kitty
claude-deck new ~/code/api --placement vsplit  # tab | vsplit | hsplit | window; --pick for the picker
claude-deck new ~/code/api --cloud             # pick a cloud session and continue it here
claude-deck next-waiting --raise
claude-deck tail <sid> --lines 20              # the last lines of a session's pane
claude-deck reply <sid>                        # Claude's latest message in a session
claude-deck send <sid> run the tests           # type a prompt into a session and submit it
claude-deck send <sid> /remote-control         # continue that session on your phone
claude-deck place <sid> --next-to <kitty window> --side left   # no --next-to: its own tab
claude-deck panes              # every tab's panes and where they sit, as JSON
claude-deck layout grid        # lay out this workspace: columns | rows | grid | main | next | equalize
claude-deck move-to 2          # move the session you're in to workspace 2 (0: one of its own)
claude-deck goto-workspace 2   # go to workspace 2
claude-deck pop-out            # move this workspace out into a window of its own (another monitor)
claude-deck rail-compact       # narrow / widen the rails
claude-deck rail-width 36      # the rails' width in columns (or +4, -4, reset)
claude-deck palette            # the command palette (F1)
claude-deck watch              # the full state as JSON, a line per change
claude-deck restore [N]        # reopen a closed workspace, 0 = the last (skips what is already open)
claude-deck workspaces         # list the last 10 closed workspaces
claude-deck upgrade            # swap in a newly built binary; the deck and its sessions stay
claude-deck quit               # save the workspace and close the deck (it stays ready in the background)
claude-deck quit --ask         # the same, after asking in the deck (what the panel menu does)
claude-deck start              # run in the background without opening the deck (what login runs)
claude-deck stop               # close the deck and stop running in the background
claude-deck autostart [on|off] # start in the background at login, or not
claude-deck voice              # listen and start a session on what you say (Meta+Space)
claude-deck voice setup        # install offline speech to text and its model
claude-deck voice cancel       # stop listening
claude-deck voice model [NAME] # show or set the voice model: sonnet, opus, haiku, a model id, or deck
```

`claude-deck --help` lists everything else (activate, goto, peek, ack, tile, untile, close,
close-tab, interrupt, digest…). `watch` and `ls` make it easy to script around the
deck, for example to feed your own status bar. A command that can't do what you asked says why and
exits with 1.

</details>

<details>
<summary><b>Configuration</b></summary>

**The island:** right-click it, then *Configure Claude Deck…*

| Setting | Default |
|---|---|
| Hovering a session on the island shows its pane | on |
| Stay on the panel while the deck is closed (a sleeping critter) | on |
| After a fullscreen app closes, open the popup if sessions are waiting | on |
| Show how long a session has waited | on |
| Animate the critters | on |
| Claude-orange critters (off: the panel's text color) | on |
| Draw the island background (off: let Panel Colorizer style it) | on |
| Session list button | right end |
| Most critters shown | 5 |
| Widest island (share of the screen's width, 0 for no limit) | 20% |
| Colors for working / needs you / your turn / in background / exited | green / amber / red / purple / grey |
| Path to the `claude-deck` binary | `~/.local/bin/claude-deck` |

**The daemon:** `~/.config/claude-deck/config.json`. Every key is optional; the daemon reads it
again whenever it changes. `claude-deck doctor` tells you if the file doesn't parse; the deck then keeps
the settings it had (or, just started, uses the defaults) and says so in its log. These are the
defaults:

```json
{
  "notify": true,
  "remind_after_min": 5,
  "kdeconnect_after_min": 0,
  "sounds": true,
  "sound_needs_you": "deck:question",
  "sound_your_turn": "deck:done",
  "notify_usage_reset": true,
  "usage_reset_min_percent": 80,
  "sound_usage_reset": "/usr/share/sounds/freedesktop/stereo/service-login.oga",
  "color_tabs": true,
  "claude_args": [],
  "remote_control": false,
  "project_roots": [],
  "keep_running": true,
  "rail": { "enabled": true, "width": 28, "critters": true },
  "voice": {
    "model": "sonnet",
    "claude_args": [],
    "default_dir": "~",
    "open_deck": false,
    "stt_model": "small.en",
    "language": "en",
    "stt_device": "cpu",
    "keep_loaded": true,
    "silence_ms": 1300,
    "wait_s": 8,
    "max_s": 90,
    "pause_media": true,
    "sounds": true
  }
}
```

| Key | Does |
|---|---|
| `notify` | Desktop notifications when a session turns yellow or red while you're away from the deck. |
| `remind_after_min` | Remind once more when a session has been blocked on you this many minutes (0: never). Not sent while you're in the deck, and not for finished sessions. |
| `kdeconnect_after_min` | Ping your phone through KDE Connect after this many minutes unseen, finished or blocked (0: never). Not while you're in the deck. |
| `sounds`, `sound_needs_you`, `sound_your_turn` | A sound (through `pw-play`) when a session needs you and when it finishes, unless it's on screen (see *Notifications*). `"deck:question"` and `"deck:done"` are the deck's own; any other value is a sound file. |
| `notify_usage_reset`, `usage_reset_min_percent`, `sound_usage_reset` | Say so when your 5-hour or weekly usage limit resets, but only if that window was at least this full (percent) when it did. Uses `notify`, plays the sound when `sounds` is on, and pings your phone when `kdeconnect_after_min` is set. See *Usage limits*. |
| `color_tabs` | Tint the kitty tab of a session waiting on you. |
| `claude_args` | Extra arguments for every `claude` the deck starts, such as `["--model", "opus"]`. |
| `remote_control` | Start every session with Remote Control on, so each can be continued on your phone. See *Phone and cloud sessions*. |
| `project_roots` | Folders (`["~/code"]`) whose subfolders the picker lists, beside the projects you have used Claude in (none by default). |
| `keep_running` | Stay in the background when the deck closes, so the island and Meta+Space are ready (off: the daemon exits with the deck). |
| `rail.enabled`, `rail.width` | The session rail down the left of every workspace, and its width in columns (at least 8). Off, the deck is plain kitty tabs and splits. Takes effect at the deck's next change of state. A width you set by dragging the rail's edge or with `rail-width` wins over `rail.width` until `rail-width reset`. |
| `voice.model`, `voice.claude_args` | The model voice sessions use (`""`: the deck's default; also set from the widget's settings or `claude-deck voice model`) and extra `claude` arguments for them, such as `["--permission-mode", "acceptEdits"]`. |
| `voice.default_dir` | Where a voice session starts when you don't name a project (your home folder if it doesn't exist). |
| `voice.open_deck` | Bring the deck to the front when a voice session starts (off: it starts in the background). |
| `voice.stt_model`, `voice.language`, `voice.stt_device` | The Whisper model (`tiny.en` … `medium.en`, or `small`, `large-v3` for other languages), what you speak (`"auto"` to detect), and `cpu`, `cuda` or `auto`. Run `claude-deck voice setup` again after changing the model. |
| `voice.keep_loaded` | The daemon keeps the Whisper model loaded between prompts (about 0.5 GB for `small.en` on the CPU; with `cuda`, graphics memory). Off, each prompt loads it while you talk. |
| `voice.stt_command` | Your own speech to text instead: a command printing the transcript, `"{wav}"` for the recording, e.g. `["whisper-cli", "-m", "~/models/ggml-base.en.bin", "-nt", "-f", "{wav}"]`. |
| `voice.silence_ms`, `voice.wait_s`, `voice.max_s` | The pause that ends a prompt, how long it waits for you to start, the longest prompt. |
| `voice.pause_media`, `voice.sounds` | Pause what plays while listening; chime when it starts listening and when the session starts (`sound_listen`, `sound_done`: a sound file, or one of the deck's own: `"deck:listen"`, `"deck:question"`, `"deck:done"`). |

**Kitty, for the deck only:** `~/.config/claude-deck/kitty.conf` is read after the deck's own
settings, so it can override them.

</details>

<details>
<summary><b>Troubleshooting</b></summary>

Start with **`claude-deck doctor`**. It checks kitty, `claude`, your config file, the daemon, the
hook settings, `gdbus`, the widget and your PATH, and tells you what's missing.

| Symptom | Try |
|---|---|
| The island isn't on the panel | Add it via *Add Widgets → Claude Deck*, or run `packaging/install.sh --add-to-panel`. If "Stay on the panel while the deck is closed" is off in its settings, it only shows while the deck is open. |
| The critter on the panel is grey | claude-deck isn't running in the background: `claude-deck start` now, `claude-deck autostart on` for every login. |
| Meta+C does nothing | Run `packaging/install.sh` again (it registers the shortcuts), or set them in *System Settings → Shortcuts → Claude Deck*. |
| A session stays green after it finished | Was it started outside the deck? Only deck panes report hooks. Check `~/.local/state/claude-deck/daemon.log`. |
| Panel shows nothing but the deck runs | The widget can't find the binary: set its path in the widget's settings. |
| Notifications appear late | A session with a shell or an agent still running isn't done: its critter is purple until it is. Plasma also holds notifications in fullscreen; you'll get the "While you were away" summary when you leave it. `~/.local/state/claude-deck/daemon.log` says, to the millisecond, when each session changed state and why a notification was sent or not. |
| You edited the deck's kitty config and it was reset | It's generated; put your changes in `~/.config/claude-deck/kitty.conf`. |
| Something looks stuck | `claude-deck upgrade` restarts the daemon without closing anything. |
| The deck's window vanished | kitty crashed or was killed, and what ran in its panes went with it. Its notification, or Ctrl+Shift+R in the next deck, brings the conversations back. `~/.local/state/claude-deck/kitty.log` has kitty's last words. Run what must survive that in `tmux`. |

</details>

<details>
<summary><b>How it works</b></summary>

```mermaid
flowchart LR
    subgraph kitty["kitty deck (one OS window)"]
        RS["run-session<br/>(one per pane)"] --> CL["claude --settings (deck hooks)"]
        W["watcher.py<br/>focus · close · pane order<br/>keeps the rails"]
        TB["tab_bar.py<br/>header"]
        R["rail<br/>(one per tab)"]
        K["deck.py kitten<br/>peek · tile · place · close"]
    end
    CL -- "claude-deck hook<br/>(every hook event)" --> D
    RS -- "register · exited" --> D
    W -- "unix socket" --> D
    D[("claude-deck daemon<br/>state machine")] -- "kitty @ (remote control)" --> K
    D -- "state.json" --> TB
    D -- "KWin script · D-Bus" --> KW["KWin<br/>raise · highlight"]
    D -- "notifications" --> N["Plasma notifications<br/>· KDE Connect"]
    P["Plasma widget<br/>(the island)"] -- "claude-deck watch --once<br/>(long poll)" --> D
    R -- "watch (long poll) · activate · new" --> D
    P -- "activate · peek · place · close…" --> D
```

In short: every deck pane starts `claude` with an extra settings file that adds the deck's hooks
on top of yours. Each hook event goes to a small Rust daemon over a private unix socket, the
daemon's state machine decides what each session is doing, and kitty's tab bar and the Plasma
widget both draw from that state.

- **Every deck pane runs `claude-deck run-session`**, which starts
  `claude --settings <runtime>/settings.json`. Claude layers that file on top of your own
  settings, so every hook event also runs `claude-deck hook`. Your `~/.claude/settings.json`
  is never modified.
- **`claude-deck hook`** reads the event, keeps only what the deck shows (tool inputs can be
  megabytes), and hands it to the daemon over a `0600` unix socket in `$XDG_RUNTIME_DIR`. It
  prints nothing, because some hooks' output reaches Claude's context. It always exits 0 and gives
  up after 200 ms (under a second while an `upgrade` swaps the daemon, so a turn that ends just then
  isn't lost). It waits for the daemon to apply the event before exiting, so events arrive in
  the order Claude fired them.
- **The daemon** (`src/daemon.rs`) owns the session store and the deck's kitty process. It starts
  at login without a deck (`claude-deck start`), opens kitty when asked (a click, Meta+C, a voice
  prompt, a restore), and when the deck closes, forgets its sessions and goes back to waiting.
  It also keeps the Whisper helper (`stt.py`) loaded for voice prompts. Its state
  machine (`src/state.rs`) is pure, with no I/O and no clock, and is unit-tested against hook
  payloads:

  ```mermaid
  stateDiagram-v2
      direction LR
      [*] --> YourTurn: pane opens
      YourTurn --> Working: UserPromptSubmit
      Working --> NeedsYou: PermissionRequest · AskUserQuestion · ExitPlanMode · Elicitation
      NeedsYou --> Working: PostToolUse · PermissionDenied · ElicitationResult
      Working --> YourTurn: Stop · StopFailure · Esc (interrupt)
      Working --> Background: Stop, with work left running
      Background --> Working: Claude picks up (any hook, or its spinner)
      Background --> YourTurn: work done, Claude idle for 10 s
      YourTurn --> Exited: SessionEnd · process exit
      Working --> Exited: process exit
      Exited --> YourTurn: resume or new, from the pane's menu
  ```

  Whether you've *seen* a waiting state is tracked separately: it counts as seen if that pane had
  keyboard focus when the state arrived, or once you focus it, click it, or mark it seen.
  Hovering (peeking) doesn't count.
- **Background work is what Claude says is running.** Its `Stop` hook lists the shells, agents and
  other tasks a turn leaves behind (`background_tasks`). Anything left means purple instead of red.
  The daemon then follows the shells in the process tree of the `claude` process (each hook reports
  it; Claude Code runs each command in a `bash -c` wrapper of its own), also when that is Claude's
  background service, and the agents by their hooks, looking every 2 s. An older Claude doesn't list
  them: there the process tree and `SubagentStart` / `SubagentStop` alone decide. Once everything
  has finished, Claude wakes up by itself (a `UserPromptSubmit` hook says so). If it stays idle for
  10 s, the session turns red and you get the usual notification. A command that never ends (a dev server, a
  watcher) keeps the session purple, and its row says what is running.
- **Esc** has a hook (`Interrupt`) since Claude Code 2.1.335. An older one fires nothing when you
  interrupt it, so the deck notices on its own:
  from a `[Request interrupted by user]` record in the transcript, or from Claude's
  "esc to interrupt" footer disappearing for two looks in a row. The second signal also catches
  cancelling before Claude replied. The footer check only trusts the footer's absence once it has
  seen the footer at least once, so a Claude version that words it differently can't turn busy
  sessions red. Esc at a permission prompt or a question is caught from the transcript too.
- **Focus is checked, not just reported.** The watcher's focus reports are fire-and-forget, so a
  lost one could leave the daemon thinking you're still in the deck (and silencing
  notifications). While focus matters, the daemon asks kitty itself every few seconds and
  corrects a disagreement that persists.
- **The model** comes from the `SessionStart` hook, then from each reply in the transcript, so a
  `/model` switch shows up. Before the first reply it is read from Claude's startup banner.
- **The widget never polls.** It runs `claude-deck watch --once --since <rev>`, which blocks
  until something changes (or 25 s pass). While the daemon is off, that call waits for it to start.
  Critters and cards are updated in place, so animations and an open hover card survive updates.
- **Inside kitty,** `watcher.py` reports focus changes, closed panes and the on-screen pane order
  (with every tab's panes and rail); `tab_bar.py` draws the header from `state.json`; the `deck.py`
  kitten does what needs kitty's internals (peeking without stealing focus, tiling as an even grid
  of splits, placing a pane on one side of another, closing with a confirmation).
- **The rail is held in place from inside kitty.** Twice a second the watcher checks every tab
  against the deck's shape (one rail, the root's left child of the tab's splits, at its width) and
  fixes what isn't so, whatever opened or moved a tab: kitty's own keys, the island, a restore.
  Everything that lists, saves or moves panes looks past the rail, so a saved workspace never
  holds one. A rail that keeps dying is not relaunched in a loop.
- **A kitty upgrade turns off features, not the deck.** The kitten reports which kitty internals
  it found (`caps`), and `claude-deck doctor` says which features a newer kitty turned off; the
  watcher keeps the deck working without its rail if the layout internals moved. `claude-deck
  doctor --kitty` goes further: it starts a throwaway, minimized kitty with the deck's own config
  in a private runtime folder (nothing reaches your deck or its daemon), and runs every layout,
  rail and pane-moving operation against it. Moving a pane or a workspace out uses kitty's public
  remote control (`detach-window`, `detach-tab`); only what has no public command (split trees,
  focus without raising, the close dialog) reaches into kitty's internals.

**Files**

| Path | What |
|---|---|
| `$XDG_RUNTIME_DIR/claude-deck/` | `daemon.sock`, `daemon.lock`, `kitty.sock`, the hooks' `settings.json`, `state.json`, and `sessions.json`: the sessions as they are now, for a daemon that takes over (0700) |
| `~/.local/share/claude-deck/kitty/` | the deck's kitty config, watcher, tab bar and kitten, rewritten from the binary at every start |
| `~/.local/state/claude-deck/` | `workspace.json` (the saved workspace), `workspace-history.json` (the ones before), `usage.json`, `daemon.log` and `kitty.log` |
| `~/.config/claude-deck/` | your `config.json` and deck-only `kitty.conf` |

**Robustness**

- One daemon per user: a lock file makes a second one (say, Meta+C pressed twice) back off.
- The workspace and state files are written atomically. One that can't be read is put aside as
  `.bad`, never written over.
- **If the daemon dies, the deck doesn't.** kitty runs in a systemd scope of its own, and the next
  daemon (Meta+C starts one) takes the open deck over with every session's state: never a second
  deck over the first.
- **If kitty dies,** its panes die with it; nothing can prevent that. The workspace saved until then
  is kept and offered back.
- Restoring skips a session whose folder is gone, and says so; it stays in the history.
- `upgrade` swaps the daemon under a running deck and keeps the island's order; with the deck
  closed, the new daemon simply takes over the waiting. It finds the daemon and kitty by who
  listens on their sockets, so another deck (a test one, `doctor --kitty`'s) is never touched.
- kitty loads its watcher once and keeps it, and every pane holds its own copy of the watcher's
  functions. So `upgrade` reloads kitty's config, then has the kitten load the new watcher and
  turn each old function into a call to its new namesake: the panes, the timer and the close
  prompt all run the new code, with no restart. If that fails, the old watcher keeps running
  and the new one comes with the deck's next start.
- The daemon runs for days, so it reads its config again when the file changes, and saves no
  workspace while no deck is open (an empty one would replace the last).
- Restoring skips conversations that are already open, so a conversation never ends up in two
  panes.
- Helper processes are reaped, so the daemon doesn't collect zombies over a long day.
- A panic in one background task can't wedge the daemon: its locks tolerate poisoning, and each
  loop (reminders, focus, sync, interrupt detection...) is restarted if it dies.
- Hooks from a conversation that has ended, from a subagent while a prompt is open, or without a
  session id can't revive, clear or invent a session.

</details>

<details>
<summary><b>Develop and test</b></summary>

```sh
cargo test                                      # unit tests, plus tests/cli.rs (below)
cargo clippy --all-targets -- -D warnings
python3 -m unittest discover -s tests/python    # the Python inside kitty, and the binary end to end
python3 -m unittest plasmoid/tests/test_popup.py  # the popup and the island, offscreen (needs PySide6)
node --test plasmoid/tests/*.test.mjs           # the widget's logic
claude-deck stop; claude-deck daemon --demo     # fake sessions cycling through every state, no kitty
kpackagetool6 -t Plasma/Applet -u plasmoid/package && systemctl --user restart plasma-plasmashell
python3 docs/make-art.py                        # redraw the README's pictures from the sprites
```

- **`src/**` unit tests:** the state machine event by event (permissions, questions, plans,
  elicitations, compaction, `/clear`, errors, exits, resumes, interrupts, peeks), model names
  including Bedrock and Vertex ids, tool descriptions, the wire protocol (including the exact
  messages the kitty watcher sends), tab tints, restore, the interrupt detector, transcripts,
  git branches and worktrees, the picker, config parsing, the exit menu, the single-instance
  lock, and zombie-free helpers.
- **`tests/cli.rs`:** a real daemon in `--demo` mode, driven through the real CLI in a private
  runtime/config folder. Hooks go in through `claude-deck hook`, and the test checks they show up
  in order in `watch`, `ls` and the tab bar's state file. It also covers the long poll, error
  reporting, a second daemon backing off, `quit` cleaning up, and `doctor`.
- **`tests/python`:** `deck.py`, `watcher.py` and `tab_bar.py` against fake kitty objects.
- **`plasmoid/tests`:** grouping, urgency, the drop map's hit testing, the island's collapse,
  scrolling, parsing `watch` output.

The widget is a QML Plasma applet in `plasmoid/package/contents/ui`. Its pure logic lives in
`logic.js` so it can be tested with node. To try QML changes without touching your panel, run it
offscreen against a demo daemon:

```sh
export XDG_RUNTIME_DIR=$(mktemp -d)                      # a private runtime dir: a separate deck
claude-deck daemon --demo &
QT_QPA_PLATFORM=offscreen QT_FORCE_STDERR_LOGGING=1 plasmawindowed com.borislisandro.claudedeck
```

The pictures in this README are drawn by `docs/make-art.py` from the widget's own sprites, with
made-up sessions. It also writes `docs/social-preview.png`, the repository's preview image.

</details>

---

<div align="center">

MIT licensed · Not affiliated with Anthropic · Made for people who run more than one Claude at a time

</div>

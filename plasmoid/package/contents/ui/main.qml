/*
 * Claude Deck — the panel island.
 * Talks to the claude-deck daemon only through the claude-deck CLI: a
 * `watch --once` long-poll for state, one-shot commands for actions.
 */
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import org.kde.plasma.plasma5support as P5Support
import org.kde.kirigami as Kirigami
import org.kde.taskmanager as TaskManager
import "logic.js" as Logic

PlasmoidItem {
    id: root

    // ---- State from the daemon -------------------------------------------
    property var deck: ({ running: false, rev: 0, sessions: [], counts: {}, unseen: 0, summary: "" })
    /// The deck (its kitty window) is open.
    readonly property bool running: deck.running === true
    /// The daemon runs in the background even with the deck closed: a click opens the
    /// deck at once, and Meta+Space has its speech model loaded.
    readonly property bool resident: deck.resident === true
    readonly property var sessions: deck.sessions || []
    readonly property int unseen: deck.unseen || 0
    readonly property string focusedSid: deck.focused_sid || ""
    property real now: Date.now()
    /// What is left of the 5-hour and weekly limits (empty until a session reports them).
    /// Shown while the deck is closed too: the daemon keeps the last figures.
    readonly property var usageMeters: Logic.usageMeters(deck.usage, now)

    /// Stands in for a session in a delegate that is about to go away. Repeaters
    /// are driven by counts (so delegates survive updates); when the count drops, a
    /// delegate can see its index fall off the end for an instant.
    readonly property var noSession: ({ sid: "", index: 0, status: "exited", seen: true, since: 0, project: "", cwd: "" })
    readonly property var noGroup: ({ key: "", tab: null, tabIndex: 0, sessions: [], top: noSession,
        counts: { working: 0, needs_you: 0, your_turn: 0, exited: 0 }, model: "", projects: [], unseen: 0, name: "" })

    /// Sessions grouped by deck tab, in on-screen order (see Logic.groupSessions).
    readonly property var groups: Logic.groupSessions(sessions, deck.tabs)

    /// Something waits unseen, and not for so long that glowing about it is pointless.
    readonly property bool glowing: sessions.some(s => !s.seen && (s.status === "needs_you" || now - s.since < 600000))

    function urgency(s) {
        return Logic.urgency(s)
    }

    /// What is opened up in the popup: tab groups (by group key) and sessions (by
    /// sid). Everything starts folded; this outlives the popup closing.
    property var openKeys: ({})
    function isOpen(key) {
        return openKeys[key] === true
    }
    function toggleOpen(key) {
        const o = Object.assign({}, openKeys)
        if (o[key]) delete o[key]
        else o[key] = true
        openKeys = o
    }

    /// sid -> what you typed for that session and have not sent (SessionDetail). Changed in
    /// place: nothing on screen follows it but the box it is typed in.
    property var drafts: ({})

    /// What went wrong with the last thing you asked for, for a few seconds.
    property string problem: ""
    onProblemChanged: if (problem.length > 0) problemTimer.restart()
    Timer {
        id: problemTimer
        interval: 8000
        onTriggered: root.problem = ""
    }
    /// The binary cannot be run at all.
    property bool broken: false

    /// A key pressed on a card or a row of the popup: whether it means something there.
    signal cardChosen()
    signal cardToggled()
    function cardKey(event, open) {
        switch (event.key) {
        case Qt.Key_Return:
        case Qt.Key_Enter: cardChosen(); return true
        case Qt.Key_Space: cardToggled(); return true
        case Qt.Key_Right: if (!open) cardToggled(); return true
        case Qt.Key_Left: if (open) cardToggled(); return true
        }
        return false
    }

    /// Room the popup keeps for cards and rows that are unrolling or rolling up
    /// (see Reveal), so it resizes once per fold instead of on every frame.
    property real revealHold: 0
    /// How many of those are moving: the popup doesn't shrink meanwhile.
    property int revealsMoving: 0

    /// Popup height in grid units for its first opening, before its content exists
    /// to be measured.
    readonly property real popupUnits: Logic.popupUnits(groups, openKeys)

    /// sid -> the text of Claude's latest message ("" before it has said anything).
    /// Fetched when a session is opened up in the popup or hovered on the island,
    /// and again when it moves on.
    property var replies: ({})
    function fetchReply(sid) {
        run("reply " + shellQuote(sid), (code, out) => {
            if (code !== 0) return
            const text = out.replace(/\s+$/, "")
            if (replies[sid] === text) return
            const r = Object.assign({}, replies)
            r[sid] = text
            replies = r
        })
    }

    /// Type `text` into a session's prompt and submit it; `cb(exitCode, stdout, stderr)`.
    function send(sid, text, cb) {
        run("send " + shellQuote(sid) + " -- " + shellQuote(text), cb)
    }

    /// kitty tab id -> { layout, panes: [{ window, x, y, w, h }] } with x/y/w/h from 0
    /// to 1 inside the tab: the popup draws these as drop zones while dragging.
    property var paneTabs: ({})
    function fetchPanes() {
        run("panes", (code, out) => {
            if (code !== 0) return
            try {
                const m = {}
                for (const t of JSON.parse(out.trim())) m[t.tab] = t
                root.paneTabs = m
            } catch (e) {}
        })
    }

    /// Move a session's pane beside another pane ("left" / "right" / "top" / "bottom"),
    /// or, with no `nextTo`, into a tab of its own.
    function place(sid, nextTo, side) {
        const where = nextTo ? " --next-to " + nextTo + " --side " + side : ""
        run("place " + shellQuote(sid) + where, afterPeek(() => fetchPanes()))
    }

    /// Move the divider between panes `a` and `b` (kitty windows, `a` before it) so the
    /// side holding `a` gets `share` (0 to 1) of that split.
    function resizeSplit(a, b, share) {
        run("resize " + a + " " + b + " " + share.toFixed(4), () => fetchPanes())
    }

    /// Spread one deck tab's sessions into tabs of their own.
    function untileGroup(group) {
        if (group.tab !== null && group.tab !== undefined) run("untile --tab " + group.tab, () => fetchPanes())
    }

    // ---- The deck window, from the task manager ---------------------------
    property string deckUuid: ""
    property bool deckActive: false
    property bool wasFullscreen: false
    /// When the fullscreen app we are waiting out came up (ms): the digest tells only
    /// of what began waiting since.
    property real fullscreenSince: 0

    // ---- Peek bookkeeping ---------------------------------------------------
    property string peekedSid: ""
    /// A session is being dragged in the popup: no peeking at what the pointer crosses.
    property bool dragging: false

    readonly property string bin: Logic.binWord(Plasmoid.configuration.binaryPath)
    onBinChanged: broken = false

    /// The island stays on the panel as a sleeping critter while the deck is closed.
    readonly property bool showIdle: Plasmoid.configuration.showWhenClosed

    Plasmoid.status: !running ? (showIdle ? PlasmaCore.Types.PassiveStatus : PlasmaCore.Types.HiddenStatus)
        : unseen > 0 ? PlasmaCore.Types.NeedsAttentionStatus
        : PlasmaCore.Types.ActiveStatus
    Plasmoid.icon: "claudedeck"
    Plasmoid.title: "Claude Deck"
    toolTipMainText: "Claude Deck"
    toolTipSubText: broken ? Logic.problemOf(127, "") : running ? deck.summary
        : resident ? i18n("Ready. Click to open the deck, Meta+Space to talk to Claude")
        : i18n("Not running. Click to start the deck, Meta+Space to talk to Claude")
    toolTipItem: IslandToolTip { deckRoot: root }
    preferredRepresentation: compactRepresentation
    switchWidth: Kirigami.Units.gridUnit * 10
    switchHeight: Kirigami.Units.gridUnit * 10

    compactRepresentation: CompactRepresentation { deckRoot: root }
    fullRepresentation: FullRepresentation { deckRoot: root }

    Plasmoid.contextualActions: [
        PlasmaCore.Action {
            text: i18n("Talk to Claude (Meta+Space)")
            icon.name: "audio-input-microphone-symbolic"
            onTriggered: root.run("voice")
        },
        PlasmaCore.Action {
            text: root.running ? i18n("New Session…") : i18n("Open Claude Deck")
            icon.name: "list-add-symbolic"
            onTriggered: root.running ? root.run("new --pick") : root.run("toggle")
        },
        PlasmaCore.Action {
            text: i18n("Show Sessions")
            icon.name: "view-list-details-symbolic"
            enabled: root.running
            onTriggered: root.expanded = true
        },
        PlasmaCore.Action {
            text: i18n("Jump to Next Waiting")
            icon.name: "go-jump-symbolic"
            enabled: root.unseen > 0
            onTriggered: root.run("next-waiting --raise")
        },
        PlasmaCore.Action {
            text: i18n("Tile All Sessions")
            icon.name: "view-grid-symbolic"
            enabled: root.sessions.length > 1
            onTriggered: root.run("tile")
        },
        PlasmaCore.Action {
            text: i18n("Spread Sessions into Tabs")
            icon.name: "tab-detach-symbolic"
            enabled: root.groups.length < root.sessions.length
            onTriggered: root.run("untile")
        },
        PlasmaCore.Action {
            text: i18n("Restore Last Workspace")
            icon.name: "document-revert-symbolic"
            // Opens the deck first if it is closed.
            onTriggered: root.run("restore")
        },
        PlasmaCore.Action {
            // The daemon stays, ready for the next click or Meta+Space. Asks first, in
            // the deck, as its own close button does: every session there ends.
            text: i18n("Close the Deck…")
            icon.name: "application-exit-symbolic"
            enabled: root.running
            onTriggered: root.run("quit --ask")
        }
    ]

    // ---- Colors -------------------------------------------------------------
    function statusColor(status, seen) {
        switch (status) {
        case "working": return Plasmoid.configuration.colorWorking
        case "needs_you": return Plasmoid.configuration.colorNeedsYou
        case "your_turn": return seen ? Qt.darker(Plasmoid.configuration.colorYourTurn, 1.45) : Plasmoid.configuration.colorYourTurn
        case "background": return Plasmoid.configuration.colorBackground
        default: return Plasmoid.configuration.colorExited
        }
    }

    /// What the session's critter is doing.
    function moodFor(status) {
        switch (status) {
        case "working": return "running"
        case "needs_you": return "thinking"
        case "your_turn": return "resting"
        // Awake and looking around: the computer is on it, nothing waits on you.
        case "background": return "idle"
        default: return "exited"
        }
    }

    function statusLabel(status) {
        switch (status) {
        case "working": return i18n("Working")
        case "needs_you": return i18n("Needs you")
        case "your_turn": return i18n("Your turn")
        case "background": return i18n("In background")
        default: return i18n("Exited")
        }
    }

    function elapsed(since) {
        return Logic.elapsed(now - since)
    }

    // ---- Running the CLI ----------------------------------------------------

    function shellQuote(s) {
        return Logic.shellQuote(s)
    }

    /// Run `claude-deck <args>`; `cb(exitCode, stdout, stderr)` when it finishes. The popup
    /// says so when something you asked for fails.
    property int nonce: 0
    function run(args, cb) {
        nonce += 1
        // The executable engine keys sources by command line; the comment keeps each unique.
        const cmd = bin + " " + args + " # " + nonce
        const done = Logic.isQuiet(args) ? cb : (code, out, err) => {
            root.problem = Logic.problemOf(code, err)
            if (cb) cb(code, out, err)
        }
        execComponent.createObject(root, { cb: done || null }).connectSource(cmd)
    }

    // One short-lived DataSource per command. A DataSource's `data` map gains a property
    // for every source name it ever sees and never drops it, and each new property
    // rebuilds the map's metaobject: a long-lived DataSource fed unique command lines
    // grows without bound and ends up pinning plasmashell's GUI thread (panel freezes).
    Component {
        id: execComponent
        P5Support.DataSource {
            id: ds
            property var cb: null
            engine: "executable"
            connectedSources: []
            onNewData: (source, data) => {
                disconnectSource(source)
                const done = ds.cb
                ds.cb = null
                ds.destroy()
                if (done) done(data["exit code"], data.stdout || "", data.stderr || "")
            }
        }
    }

    function watch() {
        // The revision even while the deck is closed: a daemon waiting in the background
        // answers a watch from 0 at once, and the island would poll it in a tight loop.
        const since = deck.rev || 0
        run("watch --once --since " + since, (code, out) => {
            const next = Logic.parseWatch(out)
            root.broken = code === 126 || code === 127
            if (next) {
                const wasRunning = root.running
                // Only a real change is assigned: every assignment re-evaluates the
                // whole island and popup.
                if (Logic.stateChanged(root.deck, next)) root.deck = next
                if (!next.running && wasRunning) {
                    root.expanded = false
                    root.replies = ({})
                }
                watch()
            } else {
                retry.start()
            }
        })
    }

    Timer {
        id: retry
        interval: root.broken ? 15000 : 2000
        onTriggered: root.watch()
    }

    // Wait times tick by the second; with the deck closed only the usage gauges and
    // their reset times are left to move, and minutes are enough for those.
    Timer {
        interval: root.running || root.expanded ? 1000 : 30000
        running: root.running || root.usageMeters.length > 0
        repeat: true
        triggeredOnStart: true
        onTriggered: root.now = Date.now()
    }

    property int instance: 0
    Component.onDestruction: Logic.retire(instance)
    Component.onCompleted: {
        instance = Logic.enlist()
        watch()
        voiceWatch()
    }

    // ---- Voice prompts (claude-deck voice, Meta+Space) ----------------------
    /// The last state `voice watch` gave: its seq is where the next watch starts.
    property var voice: ({ phase: "idle", seq: 0 })
    readonly property bool listening: voiceOverlay.visible && voiceOverlay.listening

    /// Long-polls the voice process; between prompts, `voice watch` waits for the
    /// next one by itself, so this costs a process every 25 s.
    function voiceWatch() {
        run("voice watch --since " + (voice.seq || 0), (code, out) => {
            let next = null
            try { next = JSON.parse(out.trim()) } catch (e) {}
            if (code !== 0 || !next) {
                // An older claude-deck without voice prompts: don't spin.
                voiceRetry.start()
                return
            }
            if (next.phase === "idle") {
                voiceOverlay.lost()
            } else {
                root.voice = next
                if (Logic.isLead(root.instance)) voiceOverlay.show(next)
            }
            voiceWatch()
        })
    }

    Timer {
        id: voiceRetry
        interval: 10000
        onTriggered: root.voiceWatch()
    }

    VoiceOverlay {
        id: voiceOverlay
        deckRoot: root
    }

    // ---- Actions used by the representations -------------------------------
    /// Ends any peek for an action that replaces it (a click, a close, a drop), and
    /// returns the action's callback. If a peek was asked for, an unpeek follows the
    /// action: the `peek` command may still be on its way and land after the click,
    /// and the daemon would then think you're still peeking (so looking at panes
    /// wouldn't mark them seen) until the next click.
    function afterPeek(cb) {
        unpeekTimer.stop()
        const hadPeek = peekedSid.length > 0
        peekedSid = ""
        if (!hadPeek) return cb || null
        return (code, out) => {
            run("unpeek")
            if (cb) cb(code, out)
        }
    }

    function activate(sid) {
        if (sid === focusedSid && deckActive) {
            run("toggle", afterPeek())   // clicking the session you're in hides the deck
        } else {
            run("activate " + shellQuote(sid), afterPeek())
        }
    }

    /// Close one session's pane without raising the deck (the popup stays open).
    /// `asked`: the popup asked first, so kitty doesn't have to. (If Claude got busy since,
    /// nobody did.)
    function closeSession(sid, asked) {
        run("close " + shellQuote(sid) + (asked ? " --force" : ""), peekedSid === sid ? afterPeek() : null)
    }

    /// Close a whole deck tab and every session in it.
    function closeGroup(group) {
        const done = afterPeek()
        if (group.tab !== null && group.tab !== undefined) {
            run("close-tab " + group.tab, done)
        } else {
            for (const s of group.sessions) run("close " + shellQuote(s.sid) + " --force", done)
        }
    }

    function requestPeek(sid) {
        if (!Plasmoid.configuration.peekOnHover || deckActive || dragging) {
            return
        }
        unpeekTimer.stop()
        if (peekedSid === sid) {
            return
        }
        peekedSid = sid
        run("peek " + shellQuote(sid) + (deckUuid.length > 0 ? " --uuid " + shellQuote(deckUuid) : ""))
    }

    function requestUnpeek() {
        unpeekTimer.restart()
    }

    Timer {
        // Moving between icons shouldn't flash back to the original tab in between.
        id: unpeekTimer
        interval: 180
        onTriggered: {
            if (root.peekedSid.length > 0) {
                root.peekedSid = ""
                root.run("unpeek")
            }
        }
    }

    /// Scroll on the island: focus the next/previous session.
    function cycle(step) {
        const i = Logic.cycleIndex(sessions, focusedSid, step)
        if (i >= 0) run("activate " + shellQuote(sessions[i].sid))
    }

    // The drop map's panes: fresh when the popup opens, when a drag starts, and when a
    // session comes, goes or moves to another tab meanwhile.
    onExpandedChanged: if (root.expanded) fetchPanes()
    readonly property string arrangement: sessions.map(s => s.sid + ":" + s.tab + ":" + s.kitty_window).join(" ")
    onArrangementChanged: if (root.expanded) fetchPanes()

    /// Forget opened-up and fetched state of sessions that are gone.
    onSessionsChanged: {
        const live = {}
        for (const s of sessions) {
            live[s.sid] = true
            live[Logic.groupKey(s)] = true
        }
        const prune = m => {
            const out = {}
            let dropped = false
            for (const k in m) {
                if (live[k]) out[k] = m[k]
                else dropped = true
            }
            return dropped ? out : m
        }
        openKeys = prune(openKeys)
        replies = prune(replies)
        for (const sid in drafts) if (!live[sid]) delete drafts[sid]
    }

    // ---- Finding the deck window; noticing the end of a fullscreen game ----
    TaskManager.TasksModel {
        id: tasks
        groupMode: TaskManager.TasksModel.GroupDisabled
        filterByVirtualDesktop: false
        filterByScreen: false
        filterByActivity: false
        filterNotMinimized: false
        onCountChanged: scanTimer.restart()
        onDataChanged: scanTimer.restart()
        onActiveTaskChanged: scanTimer.restart()
    }
    TaskManager.VirtualDesktopInfo {
        id: desktops
        onCurrentDesktopChanged: scanTimer.restart()
    }

    Timer {
        id: scanTimer
        interval: 50
        onTriggered: root.scanTasks()
    }

    function scanTasks() {
        const T = TaskManager.AbstractTasksModel
        const uuids = [], seen = []
        for (let i = 0; i < tasks.count; i++) {
            const idx = tasks.makeModelIndex(i)
            const on = tasks.data(idx, T.VirtualDesktops) || []
            const t = {
                // More than one with a workspace popped out into its own window.
                deck: String(tasks.data(idx, T.AppId) || "").indexOf("claude-deck") >= 0,
                active: tasks.data(idx, T.IsActive) === true,
                fullscreen: tasks.data(idx, T.IsFullScreen) === true,
                minimized: tasks.data(idx, T.IsMinimized) === true,
                here: tasks.data(idx, T.IsOnAllVirtualDesktops) === true
                    || Array.from(on).some(d => String(d) === String(desktops.currentDesktop)),
                screen: String(tasks.data(idx, T.ScreenGeometry)),
            }
            seen.push(t)
            const ids = t.deck ? tasks.data(idx, T.WinIdList) || [] : []
            if (ids.length > 0) uuids.push(String(ids[0]))
        }
        deckUuid = uuids.join(",")
        deckActive = seen.some(t => t.deck && t.active)
        // The deck itself going fullscreen is not being away from it. Going to a window on
        // another screen is not being back from the one that is.
        const fs = !deckActive && (seen.some(t => t.active && t.fullscreen) || (wasFullscreen && Logic.inFullscreen(seen)))
        if (fs && !wasFullscreen) fullscreenSince = Date.now()
        if (wasFullscreen && !fs && running && unseen > 0 && Logic.isLead(instance)) {
            // Back from a game: Plasma held the notifications, so say it now, for what
            // began waiting meanwhile (not for what has been red since this morning).
            run("digest --since " + Math.floor(fullscreenSince))
            if (Plasmoid.configuration.expandOnReturn) root.expanded = true
        }
        wasFullscreen = fs
    }
}

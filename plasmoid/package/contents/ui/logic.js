.pragma library
// The widget's pure logic: no QML types, no Plasma, no clock. The QML files call
// these; plasmoid/tests/logic.test.mjs runs them under node.

/// Lower is more urgent: what the island and the groups show first.
function urgency(s) {
    if (s.status === "needs_you") return s.seen ? 1 : 0
    if (s.status === "your_turn") return s.seen ? 4 : 2
    if (s.status === "working") return 3
    // Busy without you: below working, above a your-turn you've already seen.
    if (s.status === "background") return 3.5
    return 5
}

/// Sessions grouped by deck tab, in on-screen order (the daemon sends them sorted).
/// Each group: { key, tab, tabIndex, sessions, top (most urgent), counts, model,
/// projects, unseen, name (the one you gave the workspace, from `tabs`, or "") }. A
/// session whose tab isn't known yet is a group of its own.
function groupSessions(sessions, tabs) {
    const out = []
    const byKey = {}
    for (const s of sessions || []) {
        const key = groupKey(s)
        let g = byKey[key]
        if (!g) {
            g = { key: key, tab: s.tab, tabIndex: s.tab_index || (out.length + 1), sessions: [] }
            byKey[key] = g
            out.push(g)
        }
        g.sessions.push(s)
    }
    for (const g of out) {
        g.top = g.sessions.slice().sort((a, b) => urgency(a) - urgency(b) || a.since - b.since)[0]
        g.counts = { working: 0, needs_you: 0, your_turn: 0, background: 0, exited: 0 }
        for (const s of g.sessions) g.counts[s.status] = (g.counts[s.status] || 0) + 1
        const models = [...new Set(g.sessions.map(s => s.model || ""))]
        // A model for the whole tab only makes sense when every session agrees.
        g.model = models.length === 1 ? models[0] : ""
        g.projects = [...new Set(g.sessions.map(s => s.project))]
        g.unseen = g.sessions.filter(s => !s.seen).length
        const tab = (tabs || []).find(t => t.id === g.tab)
        g.name = tab && tab.name ? tab.name : ""
    }
    return out
}

/// The key of the group (deck tab) a session is in.
function groupKey(s) {
    return (s.tab !== null && s.tab !== undefined) ? "t" + s.tab : "s" + s.sid
}

/// The last `n` non-empty lines of a text.
function lastLines(text, n) {
    const lines = String(text || "").split("\n").filter(l => l.trim().length > 0)
    return lines.slice(Math.max(0, lines.length - n)).join("\n")
}

/// "42s", "4m", "1h05" for a duration in milliseconds.
function elapsed(ms) {
    const s = Math.max(0, Math.floor(ms / 1000))
    if (s < 60) return s + "s"
    if (s < 3600) return Math.floor(s / 60) + "m"
    const m = Math.floor((s % 3600) / 60)
    return Math.floor(s / 3600) + "h" + (m < 10 ? "0" : "") + m
}

/// "2d 3h", "2h 10m", "35m", "<1m" for a duration in milliseconds (as the deck's
/// status line writes it).
function span(ms) {
    const s = Math.max(0, Math.floor(ms / 1000))
    const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60)
    if (d > 0) return d + "d " + h + "h"
    if (h > 0) return h + "h " + m + "m"
    if (m > 0) return m + "m"
    return "<1m"
}

/// The 5-hour and weekly limits, for the popup: [{ key, label, known, left (percent
/// left, whole), resetsIn (ms), level, reach }]. `reach` is how tall the limit's gauge
/// stands, as a share of the weekly one's: the 5-hour gauge is the short one, so the
/// two tell apart at a glance (short window, short bar). The level is "ok" from half left up,
/// "half" under 50% left, "low" under 20% and "out" once nothing is left. `usage` is the
/// daemon's { five_hour: { used, resets_at (s) }, seven_day: … }; a window whose reset
/// time has passed (or that the daemon says ended) is full again, and has no `resetsIn`:
/// the next one starts with your next message. Empty while no window is known at all.
function usageMeters(usage, nowMs) {
    const kinds = [["five_hour", "5-hour", 5 / 8], ["seven_day", "Weekly", 1]]
    const u = usage || {}
    if (!kinds.some(k => u[k[0]])) return []
    return kinds.map(([key, label, reach]) => {
        const w = u[key]
        if (!w || typeof w.used !== "number") return { key, label, known: false, left: 0, resetsIn: 0, level: "ok", reach }
        const resetsIn = Math.max(0, (w.resets_at || 0) * 1000 - nowMs)
        const left = resetsIn > 0 ? Math.max(0, Math.min(100, Math.round(100 - w.used))) : 100
        const level = left <= 0 ? "out" : left < 20 ? "low" : left < 50 ? "half" : "ok"
        return { key, label, known: true, left, resetsIn, level, reach }
    })
}

/// The usage meters as tooltip lines, naming each one's gauge on the island:
/// "5-hour (short bar): 77% left, resets in 2h 10m".
function usageLines(meters) {
    return (meters || []).map(m => m.label + " (" + (m.reach < 1 ? "short" : "tall") + " bar): "
        + (!m.known ? "not known yet" : (m.left <= 0 ? "used up" : m.left + "% left"))
            + (m.resetsIn > 0 ? ", resets in " + span(m.resetsIn) : ""))
}

/// Make a ListModel of { key } rows hold `keys`, in that order, touching only what differs.
function syncKeys(model, keys) {
    const want = [...new Set((keys || []).map(String))]
    for (let i = model.count - 1; i >= 0; i--) if (!want.includes(model.get(i).key)) model.remove(i, 1)
    want.forEach((key, i) => {
        if (i < model.count && model.get(i).key === key) return
        let at = i + 1
        while (at < model.count && model.get(at).key !== key) at++
        if (at < model.count) model.move(at, i, 1)
        else model.insert(i, { key: key })
    })
}

/// Claude's reply as Markdown that loads nothing: Qt fetches the pictures (and style
/// sheets) a text names, from wherever it says, and what Claude writes can come from a
/// page or a repository it read. An invisible word joiner takes the meaning out of "![" and
/// of HTML tags; both then show as they were written.
const JOINER = "\u2060"
function safeMarkdown(text) {
    return String(text || "").replace(/!(?=\[)/g, "!" + JOINER)
        .replace(/<(?!https?:\/\/)(?=[a-z\/!?])/gi, "<" + JOINER)
}
/// ... and what of it to put on the clipboard.
function copied(text) {
    return String(text || "").split(JOINER).join("")
}
/// Links worth opening from a reply.
function isWebLink(link) {
    return /^(https?:\/\/|mailto:)/i.test(String(link))
}

/// The claude-deck binary as a shell word: the one in the settings ("~/" is your home),
/// or where install.sh puts it.
function binWord(path) {
    const p = String(path || "").trim()
    if (p.length === 0) return "\"$HOME/.local/bin/claude-deck\""
    return p.startsWith("~/") ? "\"$HOME\"/" + shellQuote(p.slice(2)) : shellQuote(p)
}

/// Commands whose failure nobody asked about: they run by themselves, or say it elsewhere.
function isQuiet(args) {
    return ["watch", "voice", "reply", "panes", "peek", "unpeek", "digest", "send"].includes(String(args).split(" ")[0])
}
/// What a failed command said, in one line; "" for none.
function problemOf(code, err) {
    if (code === 0) return ""
    if (code === 126 || code === 127) return "claude-deck could not be run: check its path in the widget's settings"
    const lines = String(err || "").split("\n").map(l => l.trim()).filter(l => l.length > 0)
    return (lines[0] || "That did not work").replace(/^claude-deck:\s*/, "")
}

/// Whether a fullscreen app still has you: a fullscreen window on this desktop, unless the
/// window you went to is on the same screen (that one covers it). `tasks`: [{ deck, active,
/// fullscreen, minimized, here, screen }].
function inFullscreen(tasks) {
    const active = tasks.find(t => t.active)
    return tasks.some(t => t.fullscreen && !t.deck && !t.minimized && t.here
        && (!active || active === t || active.screen !== t.screen))
}

// One widget per panel, and everything above runs in each: what should happen once (the
// voice card, the digest) is left to the first of them. Shared by all: a library's state is.
let enlisted = []
let nextId = 0
function enlist() {
    nextId += 1
    enlisted.push(nextId)
    return nextId
}
function retire(id) {
    enlisted = enlisted.filter(x => x !== id)
}
function isLead(id) {
    return enlisted[0] === id
}

/// One shell word, whatever it contains.
function shellQuote(s) {
    return "'" + String(s).replace(/'/g, "'\\''") + "'"
}

/// How the island draws: the richest of these that fits its width budget.
///   sessions       a critter per session, with wait times
///   sessions-lean  a critter per session, closer together, no wait times
///   tabs           a critter per deck tab, with how many it holds
///   lights         the deck's critter, then a status light per session
///   counts         the deck's critter, then a count per state (always fits)
/// `o`: { sessions, groups, px, cap (most critters it shows), budget (px, 0 for
/// none: then by count alone), chrome (the pill's own width: padding and the
/// popup button), timeWidth (one wait time's room, 0 when they're off) }.
function islandMode(o) {
    const sessions = o.sessions || [], groups = o.groups || []
    const n = sessions.length, g = groups.length, px = o.px
    const cap = o.cap, budget = o.budget || 0
    if (n === 0) return "sessions"
    // No budget: by count alone, as before the budget existed.
    if (budget <= 0) return n <= cap ? "sessions" : (g <= cap ? "tabs" : "counts")
    const chrome = o.chrome || 0
    const full = islandGap(px, false), lean = islandGap(px, true)
    // Room for every wait time that could show, not just those showing yet: the
    // layout then doesn't change when a label appears a minute into the wait.
    const waiting = sessions.filter(s => !s.seen && (s.status === "needs_you" || s.status === "your_turn")).length
    const fits = w => chrome + w <= budget
    if (n <= cap && fits(n * (iconWidth(px) + full) + waiting * (o.timeWidth || 0))) return "sessions"
    if (n <= cap && fits(n * (iconWidth(px) + lean))) return "sessions-lean"
    if (g <= cap && fits(g * (iconWidth(px) + lean))) return "tabs"
    if (fits(lightsWidth(px, n, g) + lean)) return "lights"
    return "counts"
}

/// The room the island has in its panel: the panel's length less what each other
/// widget there takes, and the gaps between them. A panel never shrinks or scrolls
/// its widgets, so whatever goes past its end is cut off (the system tray, often):
/// the island steps down before that happens. `others`: one { fill, min, pref,
/// implicit, margins } per other visible widget, from its Layout hints. One that
/// fills (a flexible spacer, a window title) gives way down to its minimum; any
/// other keeps the width it asks for. `margins` (and `ownMargins`, the island's
/// own) are the Layout margins around a widget, as Panel Colorizer sets them to
/// space its islands out: the panel keeps that room free too.
function panelRoom(length, spacing, others, ownMargins) {
    let used = ownMargins || 0
    for (const w of others) {
        const min = Math.max(0, w.min || 0)
        const pref = w.pref > 0 ? w.pref : (w.implicit || 0)
        used += (w.fill ? min : Math.max(min, pref)) + (w.margins || 0)
    }
    return length - used - others.length * (spacing || 0)
}

/// The island's width budget (islandMode): the screen share's cap (px, 0 for
/// none) and the panel's room (px, or null off a panel), whichever is smaller.
/// A crowded panel still gets a positive budget, so the island collapses to its
/// counts rather than dropping the budget altogether.
function islandBudget(screenShare, room) {
    if (room === null || room === undefined || !isFinite(room)) return screenShare
    const r = Math.max(1, Math.floor(room))
    return screenShare > 0 ? Math.min(screenShare, r) : r
}

/// The island's geometry, shared by its QML and islandMode's estimates.
/// A status light's diameter.
function lightSize(px) {
    return Math.max(6, Math.round(px * 3.4))
}

/// A session critter with its light (SessionIcon without a wait time): the body
/// ends 12 sprite pixels in, the light sits 3 further, and 2 px to spare.
function iconWidth(px) {
    return 15 * px + lightSize(px) + 2
}

/// The gap between the island's items; the lean one once room runs short.
function islandGap(px, lean) {
    return (lean ? 2 : 3) * px
}

/// One light alone (SessionIcon in "lights"): its dot and a sprite pixel each side.
function lightSlot(px) {
    return lightSize(px) + 2 * px
}

/// The extra gap between one tab's lights and the next tab's.
function tabGap(px) {
    return 3 * px
}

/// The "lights" rung: the deck critter, then a light per session, by tab.
function lightsWidth(px, sessionCount, groupCount) {
    return 16 * px + islandGap(px, true) + sessionCount * lightSlot(px) + Math.max(0, groupCount - 1) * tabGap(px)
}

/// What the popup header's critter does. It belongs to no session, so it sums up
/// the whole deck in moods of its own (`counts` as the daemon sends them):
///   exited    the deck isn't running
///   idle      no live sessions
///   waving    someone needs you (it wins over everything else)
///   juggling  every session is working (or waits on its background work)
///   typing    some are working, the rest wait for your next prompt
///   coffee    every session waits for your next prompt
function deckMood(running, counts) {
    if (!running) return "exited"
    const c = counts || {}
    // Background work keeps a session busy without you, like working does.
    const working = (c.working || 0) + (c.background || 0), needsYou = c.needs_you || 0, yourTurn = c.your_turn || 0
    if (working + needsYou + yourTurn === 0) return "idle"
    if (needsYou > 0) return "waving"
    if (yourTurn === 0) return "juggling"
    if (working > 0) return "typing"
    return "coffee"
}

/// Popup height in grid units, estimated from what it will show (`open`: the
/// opened-up group keys and sids). Only the first opening uses it: after that the
/// popup measures its content.
function popupUnits(groups, open) {
    let u = 5.5
    for (const g of groups) {
        const single = g.sessions.length === 1
        u += single ? 4 : 2.6
        // Opened: the map of its panes, then a line per session.
        if (!single && open[g.key]) u += 6 + 2 * g.sessions.length
        for (const s of g.sessions) {
            if (open[s.sid] && (single || open[g.key])) u += 12
        }
    }
    return Math.min(44, Math.max(8, u))
}

/// Index of the session to focus when scrolling `step` (+1 / -1) on the island,
/// or -1 with no sessions. With nothing focused, scrolling down starts at the first
/// session and scrolling up at the last.
function cycleIndex(sessions, focusedSid, step) {
    const n = sessions.length
    if (n === 0) return -1
    const i = sessions.findIndex(s => s.sid === focusedSid)
    if (i < 0) return step > 0 ? 0 : n - 1
    return ((i + step) % n + n) % n
}

/// The state in `claude-deck watch --once` output (its last line), or null.
function parseWatch(out) {
    const lines = String(out || "").trim().split("\n")
    try {
        const v = JSON.parse(lines[lines.length - 1])
        return v && typeof v === "object" && "running" in v ? v : null
    } catch (e) {
        return null
    }
}

/// Whether a new state differs from the shown one. The long poll also answers
/// after 25 s with nothing new; redrawing then would only restart animations.
function stateChanged(prev, next) {
    return !prev || next.running !== prev.running || next.rev !== prev.rev
}

/// What dropping a dragged session at (nx, ny), from 0 to 1 inside a tab's map,
/// would do: { self: true } over its own pane, { window, side, pane } over another
/// (side: whichever edge of that pane is nearest), or null between panes.
function dropHit(panes, nx, ny, draggedWindow) {
    for (const pane of panes) {
        if (nx < pane.x || ny < pane.y || nx > pane.x + pane.w || ny > pane.y + pane.h) continue
        if (pane.window === draggedWindow) return { self: true }
        const u = (nx - pane.x) / pane.w
        const v = (ny - pane.y) / pane.h
        const d = { left: u, right: 1 - u, top: v, bottom: 1 - v }
        let side = "left"
        for (const k of ["right", "top", "bottom"]) if (d[k] < d[side]) side = k
        return { window: pane.window, side: side, pane: pane }
    }
    return null
}

/// A tab's panes for the drop map: kitty's layout when known, otherwise one column
/// per session that has a pane.
function panesFor(group, paneTabs) {
    if (!group) return []
    const t = group.tab !== null && group.tab !== undefined ? paneTabs[group.tab] : null
    if (t && t.panes.length > 0) return t.panes
    const ws = group.sessions.filter(s => !!s.kitty_window)
    return ws.map((s, i) => ({ window: s.kitty_window, x: i / ws.length, y: 0, w: 1 / ws.length, h: 1 }))
}

/// A tab's height over its width (how the deck draws it), or `fallback` when kitty
/// hasn't said.
function tabAspect(group, paneTabs, fallback) {
    const t = group && group.tab !== null && group.tab !== undefined ? paneTabs[group.tab] : null
    return t && t.aspect > 0 ? t.aspect : fallback
}

// ---- A tab's splits as a tree -------------------------------------------------
// A node is a window id (a pane) or { h, parts: [{ size, node }] }: its parts side
// by side (h) or stacked, each with its share of the room (the shares add up to 1).

/// kitty's splits tree ({ h, bias, one, two }, window ids at the leaves) as a node.
function fromKittyTree(t) {
    if (t === null || t === undefined) return null
    if (typeof t === "number") return t
    const one = fromKittyTree(t.one)
    const two = fromKittyTree(t.two)
    if (one === null) return two
    if (two === null) return one
    const bias = t.bias > 0 && t.bias < 1 ? t.bias : 0.5
    // a / b: a pane on each side of the divider, which names it to kitty when resized.
    return { h: !!t.h, parts: [{ size: bias, node: one }, { size: 1 - bias, node: two }],
             a: firstLeaf(one), b: firstLeaf(two) }
}

function firstLeaf(node) {
    if (node === null || node === undefined) return null
    return typeof node === "number" ? node : firstLeaf(node.parts[0].node)
}

/// A node rebuilt from pane rectangles (for layouts other than splits): the tab
/// cut into columns, or failing that rows, and each of those likewise. Null if the
/// panes can't be cut up that way.
function treeFromPanes(panes) {
    if (!panes || panes.length === 0) return null
    if (panes.length === 1) return panes[0].window
    for (const h of [true, false]) {
        const at = p => h ? p.x : p.y
        const len = p => h ? p.w : p.h
        const sorted = panes.slice().sort((a, b) => at(a) - at(b))
        const runs = []
        let cur = [], end = -Infinity
        for (const p of sorted) {
            // Panes sit a border apart, so a cut is wherever the next starts at or
            // past (nearly) the end of everything before it.
            if (cur.length > 0 && at(p) >= end - 0.01) {
                runs.push(cur)
                cur = []
                end = -Infinity
            }
            cur.push(p)
            end = Math.max(end, at(p) + len(p))
        }
        runs.push(cur)
        if (runs.length < 2) continue
        const parts = []
        for (const r of runs) {
            const node = treeFromPanes(r)
            if (node === null) return null
            const lo = Math.min(...r.map(at))
            parts.push({ size: Math.max(...r.map(p => at(p) + len(p))) - lo, node: node })
        }
        return { h: h, parts: shares(parts) }
    }
    return null
}

function shares(parts) {
    const total = parts.reduce((t, p) => t + p.size, 0)
    return parts.map(p => ({ size: total > 0 ? p.size / total : 1 / parts.length, node: p.node }))
}

/// The node with a pane taken out: as in kitty, what was split with it takes its room.
function withoutWindow(node, window) {
    if (node === null || node === undefined) return null
    if (typeof node === "number") return node === window ? null : node
    const parts = node.parts
        .map(p => ({ size: p.size, node: withoutWindow(p.node, window) }))
        .filter(p => p.node !== null)
    if (parts.length === 0) return null
    if (parts.length === 1) return parts[0].node
    return { h: node.h, parts: shares(parts) }
}

/// How many panes sit in a row across the node, side by side (h) or stacked.
function paneSpan(node, h) {
    if (typeof node === "number") return 1
    const spans = node.parts.map(p => paneSpan(p.node, h))
    return node.h === h ? spans.reduce((a, b) => a + b, 0) : Math.max(...spans)
}

/// The share of each pane in the room drawn on the map; one in the deck no wider
/// than a few columns still gets enough to be seen (and clicked, and dragged).
const MIN_SHARE = 0.12

/// The parts' shares as drawn: each at least MIN_SHARE per pane across it.
/// `exact`: as they are (a divider being dragged follows the pointer).
function drawnShares(node, exact) {
    if (exact || node.parts.length < 2) return node.parts.map(p => p.size)
    const n = node.parts.length
    const floors = node.parts.map(p => Math.min(0.9 / n, MIN_SHARE * paneSpan(p.node, node.h)))
    // Parts under their floor get it; the room they take comes out of the others,
    // in proportion. Repeated, as that can push another under its own.
    const lifted = node.parts.map(() => false)
    for (let round = 0; round < n; round++) {
        let fixed = 0, rest = 0
        node.parts.forEach((p, i) => { if (lifted[i]) fixed += floors[i]; else rest += p.size })
        let again = false
        node.parts.forEach((p, i) => {
            if (!lifted[i] && rest > 0 && p.size * (1 - fixed) / rest < floors[i]) {
                lifted[i] = true
                again = true
            }
        })
        if (!again) break
    }
    let fixed = 0, rest = 0
    node.parts.forEach((p, i) => { if (lifted[i]) fixed += floors[i]; else rest += p.size })
    return node.parts.map((p, i) => lifted[i] ? floors[i] : (rest > 0 ? p.size * (1 - fixed) / rest : (1 - fixed) / n))
}

/// The node with dragged shares in place: `over` maps "a:b" (a split's panes) to
/// the share of its first part.
function withShares(node, over) {
    if (node === null || node === undefined || typeof node === "number" || !over) return node
    const key = node.a + ":" + node.b
    const parts = node.parts.map(p => ({ size: p.size, node: withShares(p.node, over) }))
    const dragged = node.parts.length === 2 && over[key] !== undefined
    if (dragged) {
        parts[0].size = over[key]
        parts[1].size = 1 - over[key]
    }
    return { h: node.h, parts: parts, a: node.a, b: node.b, dragged: dragged }
}

/// A node laid out in the unit square: [{ window, x, y, w, h }]. `floor`: small
/// panes drawn bigger than they are (see drawnShares).
function layoutTree(node, x, y, w, h, out, floor) {
    out = out || []
    if (node === null || node === undefined) return out
    if (typeof node === "number") {
        out.push({ window: node, x: x, y: y, w: w, h: h })
        return out
    }
    const sizes = floor ? drawnShares(node, node.dragged) : node.parts.map(p => p.size)
    let at = node.h ? x : y
    node.parts.forEach((p, i) => {
        if (node.h) layoutTree(p.node, at, y, w * sizes[i], h, out, floor)
        else layoutTree(p.node, x, at, w, h * sizes[i], out, floor)
        at += (node.h ? w : h) * sizes[i]
    })
    return out
}

/// The dividers of a kitty tree as drawn (with layoutTree(..., true)): [{ a, b, h,
/// x, y, w, hh: the split's room, at: where the divider is (0 to 1 of the map) }].
function dividers(node, x, y, w, h, out) {
    out = out || []
    if (node === null || node === undefined || typeof node === "number") return out
    const sizes = drawnShares(node, node.dragged)
    if (node.parts.length === 2 && node.a !== undefined && node.a !== null && node.b !== null) {
        out.push({ a: node.a, b: node.b, h: node.h, x: x, y: y, w: w, hh: h,
                   at: node.h ? x + w * sizes[0] : y + h * sizes[0], share: node.parts[0].size })
    }
    let at = node.h ? x : y
    node.parts.forEach((p, i) => {
        if (node.h) dividers(p.node, at, y, w * sizes[i], h, out)
        else dividers(p.node, x, at, w, h * sizes[i], out)
        at += (node.h ? w : h) * sizes[i]
    })
    return out
}

/// A tab's kitty splits tree (as a node), if kitty sent one that matches its panes.
function kittyTree(group, paneTabs) {
    const t = group && group.tab !== null && group.tab !== undefined ? paneTabs[group.tab] : null
    if (!t || t.tree === undefined) return null
    const tree = fromKittyTree(t.tree)
    const panes = panesFor(group, paneTabs)
    return tree !== null && layoutTree(tree, 0, 0, 1, 1).length === panes.length ? tree : null
}

/// A tab's panes as the map draws them: small ones made big enough to see.
function drawnPanes(group, paneTabs) {
    const panes = panesFor(group, paneTabs)
    const tree = kittyTree(group, paneTabs) || treeFromPanes(panes)
    return tree === null ? panes : layoutTree(tree, 0, 0, 1, 1, [], true)
}

/// A tab's panes once `window` has moved out of it (`window` not in the tab: as
/// they are). From kitty's tree when it sent one, else rebuilt from the panes; if
/// neither works, the others stay put around the hole.
function panesWithout(group, paneTabs, window) {
    const panes = panesFor(group, paneTabs)
    if (!panes.some(p => p.window === window)) return panes
    // A tree that disagrees with the panes (stale) is no use.
    const tree = kittyTree(group, paneTabs) || treeFromPanes(panes)
    if (tree === null) return panes.filter(p => p.window !== window)
    return layoutTree(withoutWindow(tree, window), 0, 0, 1, 1, [], true)
}

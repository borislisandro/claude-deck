// The real popup (FullRepresentation) with a made-up deck behind it, for test_popup.py.
import QtQuick
import QtQuick.Window
import "../package/contents/ui" as Deck
import "../package/contents/ui/logic.js" as Logic

Window {
    id: win
    width: 640; height: 800; visible: true
    function i18n(s) { let o = s; for (let i = 1; i < arguments.length; i++) o = o.replace("%" + i, arguments[i]); return o }
    property var log: []
    function note(x) { log = log.concat([x]) }

    QtObject {
        id: fake
        property var sessions: []
        readonly property var groups: Logic.groupSessions(sessions, deck.tabs)
        property bool running: true
        property bool resident: true
        property bool expanded: true
        property bool dragging: false
        property var deck: ({ summary: "", counts: {} })
        property var usageMeters: []
        property var openKeys: ({})
        property var paneTabs: ({})
        property var nextPanes: null
        property var replies: ({})
        property real revealHold: 0
        property int revealsMoving: 0
        property real now: 100000
        readonly property real popupUnits: 30
        readonly property var noSession: ({ sid: "", index: 0, status: "exited", seen: true, since: 0, project: "", cwd: "" })
        readonly property var noGroup: ({ key: "", tab: null, tabIndex: 0, sessions: [], top: noSession, counts: {}, model: "", projects: [], unseen: 0, name: "" })
        function isOpen(k) { return openKeys[k] === true }
        function toggleOpen(k) { const o = Object.assign({}, openKeys); if (o[k]) delete o[k]; else o[k] = true; openKeys = o }
        function statusColor(s, seen) { return "red" }
        function moodFor(s) { return "idle" }
        function statusLabel(s) { return s }
        function elapsed(s) { return "1m" }
        function shellQuote(s) { return Logic.shellQuote(s) }
        function activate(sid) { win.note("activate " + sid) }
        function closeSession(sid, asked) { win.note("close " + sid + (asked ? " --force" : "")) }
        property var drafts: ({})
        property string problem: ""
        property bool broken: false
        signal cardChosen()
        signal cardToggled()
        function cardKey(event, open) {
            if (event.key === Qt.Key_Return) { cardChosen(); return true }
            if (event.key === Qt.Key_Space) { cardToggled(); return true }
            return false
        }
        function closeGroup(g) { win.note("closeGroup " + g.sessions.map(s => s.sid)) }
        function send(sid, text, cb) { win.note("send " + sid + " " + JSON.stringify(text)); cb(0, "", "") }
        function fetchReply(sid) {}
        function fetchPanes() { if (nextPanes) paneTabs = nextPanes }
        function requestPeek(s) {}
        function requestUnpeek() {}
        function place(sid, nextTo, side) { win.note("place " + sid + " " + nextTo + " " + side) }
        function resizeSplit(a, b, s) {}
        function untileGroup(g) {}
        function run(a, cb) { win.note("run " + a) }
    }
    property alias deckRoot: fake
    property var full: null
    Component.onCompleted: {
        const c = Qt.createComponent("../package/contents/ui/FullRepresentation.qml")
        if (c.status === Component.Error) console.error(c.errorString())
        full = c.createObject(win.contentItem, { deckRoot: fake, width: 640, height: 800 })
    }
}

/* The panel's island in a stand-in panel: two other widgets and the island between them, in
 * a column (`vertical`) or a row. For test_popup.py, which puts IslandUi (the widget's QML,
 * with a stand-in for Plasmoid) in the import path. */
import QtQuick
import QtQuick.Layouts
import QtQuick.Window
import "IslandUi" as Deck
import "IslandUi/logic.js" as Logic

Window {
    id: win
    property bool vertical: Qt.application.arguments.indexOf("vertical") >= 0
    property alias island: island
    width: vertical ? 44 : 900
    height: vertical ? 800 : 44
    visible: true
    function i18n(s) { let o = s; for (let i = 1; i < arguments.length; i++) o = o.replace("%" + i, arguments[i]); return o }
    function i18np(a, b, n) { return (n === 1 ? a : b).replace("%1", n) }

    QtObject {
        id: fake
        property var log: []
        property var sessions: ["working", "needs_you", "your_turn"].map((st, i) => (
            { sid: "s" + i, index: i + 1, tab: i, tab_index: i + 1, kitty_window: i, status: st, seen: false, since: 0, project: "p" + i, cwd: "/x" }))
        readonly property var groups: Logic.groupSessions(sessions)
        property bool running: true
        property bool showIdle: true
        property bool resident: true
        property bool listening: false
        property bool expanded: false
        property bool glowing: false
        property int unseen: 2
        property var usageMeters: []
        property var replies: ({})
        property var deck: ({ counts: { working: 1, needs_you: 1, your_turn: 1 }, summary: "" })
        property real now: 100000
        property string focusedSid: ""
        readonly property var noSession: ({ sid: "", index: 0, status: "exited", seen: true, since: 0, project: "", cwd: "" })
        function statusColor(s, seen) { return "red" }
        function moodFor(s) { return "idle" }
        function statusLabel(s) { return s }
        function elapsed(s) { return "1m" }
        function run(a) { log.push(a) }
        function requestPeek(s) {}
        function requestUnpeek() {}
        function fetchReply(s) {}
        function activate(s) { log.push("activate " + (s.sid || s)) }
    }
    property alias deckRoot: fake
    GridLayout {
        anchors.fill: parent
        columns: win.vertical ? 1 : -1
        rowSpacing: 4
        columnSpacing: 4
        Rectangle { Layout.fillWidth: win.vertical; Layout.fillHeight: !win.vertical; Layout.preferredHeight: 44; Layout.preferredWidth: 44; color: "gray" }
        Deck.CompactRepresentation { id: island; deckRoot: fake }
        Rectangle { Layout.fillWidth: true; Layout.fillHeight: true; color: "gray" }
    }
}

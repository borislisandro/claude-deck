/*
 * The island: a critter + light per session, as long as they fit. It may take
 * "maxScreenShare" percent of its screen's width, no more than its panel has left
 * once the other widgets have their room, and show "collapseAfter" critters at
 * most; short of that it steps down (Logic.islandMode): critters
 * closer together without wait times, one critter per deck tab (its most urgent
 * session, with a count), a light per session beside one critter, and last a
 * count per state. So a portrait screen, or a crowded panel, gets a leaner island
 * than a wide one, and the widgets after it (the system tray) stay in the panel.
 * While the deck is closed the pill stays, with one sleeping critter (it wakes and
 * waves while a voice prompt listens, and is grey if nothing runs in the
 * background), or takes zero width with "showWhenClosed" off.
 * Whenever the pill shows that one critter (closed, no sessions yet, or collapsed),
 * clicking it opens the deck. The popup opens from its own small button at one end
 * of the pill, so a click that just misses a critter never opens it by surprise.
 * On a vertical panel the same things stand in a column, without wait times.
 */
import QtQuick
import QtQuick.Layouts
import QtQuick.Window
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import org.kde.plasma.components as PlasmaComponents3
import org.kde.kirigami as Kirigami
import "logic.js" as Logic

Item {
    id: compact

    required property var deckRoot

    readonly property bool running: deckRoot.running
    /// The pill shows: the deck is open, or closed with "showWhenClosed" on.
    readonly property bool shown: running || deckRoot.showIdle
    readonly property var sessions: running ? deckRoot.sessions : []
    readonly property var groups: running ? deckRoot.groups : []
    readonly property bool vertical: Plasmoid.formFactor === PlasmaCore.Types.Vertical
    /// The panel's thickness. (A vertical one's height is its length.)
    readonly property real thickness: vertical ? width : height
    /// Critter pixel size: whole pixels, as large as the pill allows.
    readonly property int px: Math.max(2, Math.floor(thickness * 0.84 / 11))
    readonly property real glyph: px * 8
    readonly property real pad: Math.round(px * 4)
    /// How wide the island may get: a share of its screen's width (0: no cap), and
    /// never more than its panel has left over once the other widgets have theirs.
    /// Not for a vertical panel, where the length isn't what runs out.
    readonly property real budget: vertical ? 0
        : Logic.islandBudget(Screen.width * Plasmoid.configuration.maxScreenShare / 100, panelRoom)

    /// The panel's row of widgets (its GridLayout) and the island's own slot in it,
    /// found up the parent chain; null off a panel. Looked up again whenever the
    /// island moves (a new parent, or another panel's window).
    property Item panelLayout: null
    property Item panelSlot: null
    function findPanel() {
        let slot = compact, row = compact.parent
        while (row && !(row instanceof GridLayout)) {
            slot = row
            row = row.parent
        }
        panelLayout = row
        panelSlot = row ? slot : null
    }
    Component.onCompleted: Qt.callLater(findPanel)
    onParentChanged: Qt.callLater(findPanel)
    readonly property var panelWindow: Window.window
    onPanelWindowChanged: Qt.callLater(findPanel)
    /// What the panel leaves the island (Logic.panelRoom), or null off a panel. The
    /// panel's length is its layout's width, but no wider than its window, in case
    /// the layout sizes to its content once that overflows. The island's own width
    /// doesn't count, so its steps never feed back into this.
    /// Only the panel's widget containers count (it holds a Repeater and a drop
    /// marker too). A container always says it fills; whether its widget does is
    /// the widget's own Layout.fillWidth.
    readonly property var panelRoom: {
        if (!panelLayout || !panelSlot) return null
        const kids = panelLayout.children, others = []
        const margins = c => (c.Layout.leftMargin || 0) + (c.Layout.rightMargin || 0)
        for (let i = 0; i < kids.length; i++) {
            const c = kids[i]
            if (c === panelSlot || !c.visible || !c.applet) continue
            others.push({ fill: !!c.applet.Layout.fillWidth, min: c.Layout.minimumWidth,
                          pref: c.Layout.preferredWidth, implicit: c.implicitWidth, margins: margins(c) })
        }
        const length = panelWindow && panelWindow.width > 0
            ? Math.min(panelLayout.width, panelWindow.width) : panelLayout.width
        return Logic.panelRoom(length, panelLayout.columnSpacing, others, margins(panelSlot))
    }
    /// "sessions" | "sessions-lean" | "tabs" | "lights" | "counts"
    readonly property string mode: vertical ? (sessions.length > Plasmoid.configuration.collapseAfter ? "counts" : "sessions-lean")
        : Logic.islandMode({
        sessions: sessions,
        groups: groups,
        px: px,
        cap: Plasmoid.configuration.collapseAfter,
        budget: budget,
        // The pill's own width: its padding, the popup button, and the room around it.
        chrome: (menuOnLeft ? menuLeft : menuRight).implicitWidth + pad * 2 + Kirigami.Units.smallSpacing,
        timeWidth: Plasmoid.configuration.showElapsed ? waitInk.advanceWidth + 4 : 0
    })
    readonly property bool critters: mode === "sessions" || mode === "sessions-lean"
    /// One critter for the whole deck, beside the counts or the lights.
    readonly property bool collapsed: mode === "counts" || mode === "lights"
    readonly property bool menuOnLeft: Plasmoid.configuration.menuButtonSide === "left"
    readonly property color attention: deckRoot.unseen > 0
        ? (deckRoot.deck.counts && deckRoot.deck.counts.needs_you > 0 ? Plasmoid.configuration.colorNeedsYou : Plasmoid.configuration.colorYourTurn)
        : "transparent"

    // Not `visible: running` here: Plasma's CompactApplet sets this item's visible to
    // true when it adopts it, which breaks that binding for good, and the pill (centered,
    // unclipped) then spills out of the zero width as a lone idle critter. The children
    // carry it instead.
    // Follows the pill, which animates its own width: animating this too would chase
    // a moving target and lag behind it.
    readonly property real wantedWidth: shown ? pill.width + Kirigami.Units.smallSpacing : 0
    readonly property real wantedHeight: shown ? pill.height + Kirigami.Units.smallSpacing : 0
    Layout.minimumWidth: vertical ? -1 : wantedWidth
    Layout.preferredWidth: vertical ? -1 : wantedWidth
    Layout.maximumWidth: vertical ? Infinity : wantedWidth
    Layout.minimumHeight: vertical ? wantedHeight : -1
    Layout.preferredHeight: vertical ? wantedHeight : -1
    Layout.maximumHeight: vertical ? wantedHeight : Infinity
    Layout.fillWidth: vertical
    Layout.fillHeight: !vertical

    // A long wait time, in SessionIcon's time label font: the room one may need.
    TextMetrics {
        id: waitInk
        text: "1h05"
        font.family: Kirigami.Theme.defaultFont.family
        font.pixelSize: Math.max(9, Math.round(compact.px * 5))
        font.weight: Font.DemiBold
    }

    // Background clicks: middle starts a session, wheel switches. A left click here
    // does nothing: the popup has its own button, and critters own the space around them.
    MouseArea {
        anchors.fill: parent
        visible: compact.running
        acceptedButtons: Qt.LeftButton | Qt.MiddleButton
        onClicked: mouse => {
            if (mouse.button === Qt.MiddleButton) {
                compact.deckRoot.run("new --pick")
            }
        }
        property real wheelAcc: 0
        onWheel: wheel => {
            wheelAcc += wheel.angleDelta.y
            if (Math.abs(wheelAcc) >= 120) {
                compact.deckRoot.cycle(wheelAcc > 0 ? -1 : 1)
                wheelAcc = 0
            }
        }
    }

    Rectangle {
        id: pill
        visible: compact.shown
        anchors.centerIn: parent
        readonly property real across: Math.min(compact.thickness, Math.max(Math.round(compact.thickness * 0.74), compact.px * 11 + 4))
        height: compact.vertical ? content.implicitHeight + compact.pad * 2 : across
        width: compact.vertical ? across : content.implicitWidth + compact.pad * 2
        radius: across / 2
        // The critters re-lay out at once while the pill widens to fit them: kept
        // inside it, they never spill over the panel's other widgets meanwhile.
        clip: true
        color: Plasmoid.configuration.ownBackground
            ? Qt.rgba(Kirigami.Theme.backgroundColor.r, Kirigami.Theme.backgroundColor.g, Kirigami.Theme.backgroundColor.b, 0.35)
            : "transparent"
        border.width: compact.deckRoot.unseen > 0 ? 1 : 0
        border.color: compact.deckRoot.unseen > 0
            ? Qt.rgba(compact.attention.r, compact.attention.g, compact.attention.b, 0.75)
            : Qt.rgba(Kirigami.Theme.textColor.r, Kirigami.Theme.textColor.g, Kirigami.Theme.textColor.b, 0.10)
        Behavior on border.color { Tint {} }
        Behavior on color { Tint {} }
        Behavior on width { Glide {} }
        Behavior on height { enabled: compact.vertical; Glide {} }

        // A slow glow across the pill while anything waits unseen, on the lights' beat
        // (StatusDot): one swell every two. Off with Plasma's animations; the border
        // still says it.
        Rectangle {
            anchors.fill: parent
            radius: parent.radius
            color: compact.attention
            opacity: 0
            visible: glow.running
            SequentialAnimation on opacity {
                id: glow
                running: compact.deckRoot.glowing && Kirigami.Units.longDuration > 1
                loops: Animation.Infinite
                NumberAnimation { from: 0; to: 0.16; duration: 1200; easing.type: Easing.InOutSine }
                NumberAnimation { from: 0.16; to: 0; duration: 1200; easing.type: Easing.InOutSine }
            }
        }

        GridLayout {
            id: content
            anchors.centerIn: parent
            readonly property real spacing: Logic.islandGap(compact.px, compact.mode !== "sessions")
            columns: compact.vertical ? 1 : -1
            columnSpacing: spacing
            rowSpacing: spacing

            MenuButton {
                id: menuLeft
                visible: compact.menuOnLeft
                deckRoot: compact.deckRoot
                px: compact.px
                outerPad: compact.pad + Kirigami.Units.smallSpacing
                innerPad: content.spacing / 2
                onLeft: true
                vertical: compact.vertical
                Layout.alignment: Qt.AlignCenter
            }

            // One critter for the whole deck: closed (Claude naps), open with no
            // sessions yet (picker), or collapsed. A click opens the deck (or hides it
            // when it is in front, as Meta+C does); a middle click talks to Claude
            // while it is closed, and starts a session while it is open.
            Critter {
                id: lone
                visible: !compact.running || compact.sessions.length === 0 || compact.collapsed
                px: compact.px
                mood: !compact.running
                    ? (compact.deckRoot.listening ? "waving" : compact.deckRoot.resident ? "resting" : "exited")
                    : compact.sessions.length === 0 ? "idle"
                    : ((compact.deckRoot.deck.counts || {}).working > 0 ? "running" : "resting")
                body: Plasmoid.configuration.claudeColoredGlyph ? "#d97757" : Kirigami.Theme.textColor
                // Closed, it sleeps without stirring: nothing on the panel redraws.
                animated: Plasmoid.configuration.spinWhileWorking && (compact.running || compact.deckRoot.listening)
                opacity: compact.running || compact.deckRoot.listening || loneMouse.containsMouse ? 1 : 0.7
                Behavior on opacity { Glide { quick: true } }
                Layout.alignment: Qt.AlignCenter

                MouseArea {
                    id: loneMouse
                    anchors.fill: parent
                    // Out to the pill's end on its open side, halfway to its neighbour
                    // (the popup button's own area takes the other half).
                    readonly property real before: -(compact.menuOnLeft ? content.spacing / 2 : compact.pad)
                    readonly property real after: -(compact.menuOnLeft && !compact.collapsed ? compact.pad : content.spacing / 2)
                    anchors.leftMargin: compact.vertical ? -compact.width : before
                    anchors.rightMargin: compact.vertical ? -compact.width : after
                    anchors.topMargin: compact.vertical ? before : -compact.height
                    anchors.bottomMargin: compact.vertical ? after : -compact.height
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    acceptedButtons: Qt.LeftButton | Qt.MiddleButton
                    onClicked: mouse => compact.deckRoot.run(mouse.button === Qt.LeftButton ? "toggle"
                        : compact.running ? "new --pick" : "voice")
                }
            }

            // Driven by a count, not the array: a new state then updates each critter
            // in place instead of recreating it (which restarted its animation and
            // closed a hover card under the pointer on every hook event).
            Repeater {
                id: sessionIcons
                model: compact.critters ? compact.sessions.length : 0
                /// How many it showed before the count last changed: icons past that are new.
                property int settled: 0
                onCountChanged: Qt.callLater(() => settled = count)
                delegate: SessionIcon {
                    required property int index
                    fadeIn: index >= sessionIcons.settled
                    session: compact.sessions[index] || compact.deckRoot.noSession
                    deckRoot: compact.deckRoot
                    px: compact.px
                    allowTime: compact.mode === "sessions"
                    hitPadX: compact.vertical ? compact.width : content.spacing / 2
                    hitPadY: compact.vertical ? content.spacing / 2 : compact.height
                    Layout.alignment: Qt.AlignCenter
                }
            }

            // One critter per tab: the tab's most urgent session, and how many it holds.
            Repeater {
                id: tabIcons
                model: compact.mode === "tabs" ? compact.groups.length : 0
                property int settled: 0
                onCountChanged: Qt.callLater(() => settled = count)
                delegate: SessionIcon {
                    required property int index
                    fadeIn: index >= tabIcons.settled
                    readonly property var group: compact.groups[index] || null
                    session: group ? group.top : compact.deckRoot.noSession
                    groupSessions: group ? group.sessions : []
                    tabIndex: group ? group.tabIndex : 0
                    tabName: group ? group.name : ""
                    deckRoot: compact.deckRoot
                    px: compact.px
                    allowTime: false
                    hitPadX: compact.vertical ? compact.width : content.spacing / 2
                    hitPadY: compact.vertical ? content.spacing / 2 : compact.height
                    Layout.alignment: Qt.AlignCenter
                }
            }

            // Short of room: a light per session, each tab's lights set a little
            // apart. Each still hovers and clicks like a critter.
            Row {
                visible: compact.mode === "lights"
                spacing: Logic.tabGap(compact.px)
                Layout.alignment: Qt.AlignCenter
                Repeater {
                    model: compact.mode === "lights" ? compact.groups.length : 0
                    delegate: Row {
                        id: tabLights
                        required property int index
                        readonly property var group: compact.groups[index] || null
                        Repeater {
                            model: tabLights.group ? tabLights.group.sessions.length : 0
                            delegate: SessionIcon {
                                required property int index
                                lightOnly: true
                                session: (tabLights.group && tabLights.group.sessions[index]) || compact.deckRoot.noSession
                                deckRoot: compact.deckRoot
                                px: compact.px
                                hitPadY: compact.height
                            }
                        }
                    }
                }
            }

            // Collapsed: one count per state, most urgent first.
            Repeater {
                model: compact.mode === "counts" ? [
                    { key: "needs_you", seen: false },
                    { key: "your_turn", seen: false },
                    { key: "working", seen: true },
                    { key: "background", seen: true },
                    { key: "exited", seen: true }
                ] : []
                delegate: RowLayout {
                    required property var modelData
                    readonly property int n: (compact.deckRoot.deck.counts || {})[modelData.key] || 0
                    visible: n > 0
                    spacing: 2
                    StatusDot {
                        size: Math.round(compact.glyph * 0.5)
                        status: modelData.key
                        seen: modelData.key !== "your_turn" || compact.deckRoot.unseen === 0
                        color: compact.deckRoot.statusColor(modelData.key, seen)
                    }
                    PlasmaComponents3.Label {
                        text: n
                        font.weight: Font.DemiBold
                        font.pixelSize: Math.round(compact.glyph * 0.75)
                    }
                }
            }

            MenuButton {
                id: menuRight
                visible: !compact.menuOnLeft
                deckRoot: compact.deckRoot
                px: compact.px
                outerPad: compact.pad + Kirigami.Units.smallSpacing
                innerPad: content.spacing / 2
                onLeft: false
                vertical: compact.vertical
                Layout.alignment: Qt.AlignCenter
            }
        }
    }
}

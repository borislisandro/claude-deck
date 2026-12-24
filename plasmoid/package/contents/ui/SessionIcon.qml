/*
 * One session on the island: its critter (running / thinking / resting) with
 * the status light centered beside its body, plus the wait time once it's long.
 * Hover peeks at its pane and shows a card; click jumps to it.
 * With "lightOnly" it's just the light, for an island short of room.
 */
import QtQuick
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import org.kde.plasma.components as PlasmaComponents3
import org.kde.kirigami as Kirigami
import "logic.js" as Logic

PlasmaCore.ToolTipArea {
    id: item

    required property var session
    required property var deckRoot
    /// Critter pixel size, chosen by the island from the panel height.
    property int px: 2
    /// When this icon stands for a whole deck tab: every session in it.
    property var groupSessions: []
    /// Click room beyond the icon: half the gap to each neighbor, and the panel's height.
    property real hitPadX: 0
    property real hitPadY: 0
    property int tabIndex: 0
    property string tabName: ""
    /// Fades in on creation: set for a session new to the island, not for one that
    /// was there already (the island rebuilds every icon when the count changes).
    property bool fadeIn: false
    /// Only the status light: no critter, badge or wait time.
    property bool lightOnly: false
    /// Whether the wait time may show (the island turns it off when short of room).
    property bool allowTime: true
    readonly property int count: groupSessions.length

    readonly property string status: session.status
    readonly property bool seen: session.seen
    readonly property color tint: deckRoot.statusColor(status, seen)
    readonly property real waited: deckRoot.now - session.since
    readonly property bool showTime: Plasmoid.configuration.showElapsed && allowTime && !lightOnly
        && (status === "needs_you" || status === "your_turn") && !seen && waited >= 60000
    readonly property bool isFocused: deckRoot.focusedSid === session.sid

    /// The light sits clear of the critter: a gap of about three sprite pixels after its body.
    /// (Logic.iconWidth mirrors this, for the island's estimates.)
    readonly property real lightCenterX: lightOnly ? Logic.lightSlot(px) / 2
        : critter.x + critter.bodyRight + item.px * 3 + light.size / 2
    implicitWidth: lightOnly ? Logic.lightSlot(px)
        : lightCenterX + light.size / 2 + (showTime ? timeLabel.implicitWidth + 4 : 0) + 2
    implicitHeight: critter.height

    mainItem: HoverCard {
        session: item.session
        groupSessions: item.groupSessions
        tabIndex: item.tabIndex
        tabName: item.tabName
        deckRoot: item.deckRoot
    }
    location: Plasmoid.location
    interactive: false

    // A new session drops into place with a little bounce, fading in, while the pill
    // widens to make room for it. Whole pixels all the way, so the sprite stays crisp.
    property real drop: 0
    transform: Translate { y: Math.round(item.drop) }
    ParallelAnimation {
        id: appear
        Glide { target: item; property: "opacity"; from: 0; to: 1; quick: true }
        Glide { target: item; property: "drop"; to: 0; bouncy: true; factor: 1.2 }
    }
    Component.onCompleted: if (fadeIn && Kirigami.Units.longDuration > 1) {
        opacity = 0
        drop = -item.px * 4
        appear.start()
    }

    // A soft capsule behind it under the pointer, a little deeper while pressed, like
    // an item in a menu bar.
    Rectangle {
        id: halo
        anchors.centerIn: parent
        // Within half the gap to each neighbor, and inside the pill (which clips).
        width: parent.width + item.px * 2
        height: critter.height + 2
        radius: height / 2
        color: Kirigami.Theme.textColor
        opacity: press.pressed ? 0.16 : item.containsMouse ? 0.09 : 0
        visible: opacity > 0
        Behavior on opacity { Glide { quick: true } }
    }

    onContainsMouseChanged: {
        if (containsMouse) {
            deckRoot.fetchReply(session.sid)
            peekDelay.restart()
        } else {
            peekDelay.stop()
            deckRoot.requestUnpeek()
        }
    }

    Timer {
        id: peekDelay
        interval: 320
        onTriggered: item.deckRoot.requestPeek(item.session.sid)
    }

    Critter {
        id: critter
        visible: !item.lightOnly
        anchors.verticalCenter: parent.verticalCenter
        px: item.px
        mood: item.deckRoot.moodFor(item.status)
        accent: item.tint
        body: Plasmoid.configuration.claudeColoredGlyph ? "#d97757" : Kirigami.Theme.textColor
        animated: Plasmoid.configuration.spinWhileWorking
    }

    // The status light sits in the room to the critter's right, level with its body.
    StatusDot {
        id: light
        size: Logic.lightSize(item.px)
        x: item.lightCenterX - width / 2
        // Alone, level with the deck critter's body beside it.
        y: critter.y + (item.lightOnly ? critter.height / 2 : critter.bodyCenterY) - height / 2
        status: item.status
        seen: item.seen
        color: item.tint
        waited: item.waited
        Behavior on y { Glide {} }
    }

    // How many sessions this tab holds.
    Rectangle {
        id: badge
        visible: item.count > 1 && !item.lightOnly
        // Whole pixels, so the ring and the digits it holds don't blur apart.
        x: Math.round(critter.x + critter.px * 6.5 - width / 2)
        y: Math.round(critter.y + critter.height - height + 1)
        readonly property int baseSize: Math.max(9, Math.round(item.px * 4.5))
        readonly property int inkW: Math.ceil(countInk.tightBoundingRect.width)
        readonly property int inkH: Math.ceil(countInk.tightBoundingRect.height)
        // The same odd/even as the digits, so they get as many pixels on each side.
        height: baseSize + ((baseSize - inkH) & 1)
        width: Math.max(height + ((height - inkW) & 1), inkW + 6)
        radius: height / 2
        color: Kirigami.Theme.backgroundColor
        border.width: 1
        border.color: item.tint
        // Centered by the digits' own ink, not the font's line box: that leaves room
        // for accents and descenders, and puts digits off-center in a small circle.
        TextMetrics {
            id: countInk
            font: countLabel.font
            text: countLabel.text
        }
        Text {
            id: countLabel
            text: item.count
            font.family: Kirigami.Theme.defaultFont.family
            font.pixelSize: Math.max(7, badge.baseSize - 4)
            font.weight: Font.Bold
            color: Kirigami.Theme.textColor
            x: Math.round((badge.width - countInk.tightBoundingRect.width) / 2 - countInk.tightBoundingRect.x)
            y: Math.round((badge.height - countInk.tightBoundingRect.height) / 2 - countInk.tightBoundingRect.y - baselineOffset)
        }
    }

    // A small "!" when the turn ended on an API error.
    Rectangle {
        visible: !!item.session.error && !item.lightOnly
        x: critter.x
        y: critter.y
        width: 8; height: 8; radius: 4
        color: Plasmoid.configuration.colorYourTurn
        PlasmaComponents3.Label {
            anchors.centerIn: parent
            text: "!"
            font.pixelSize: 7
            font.bold: true
            color: "white"
        }
    }

    PlasmaComponents3.Label {
        id: timeLabel
        visible: item.showTime
        x: item.lightCenterX + light.size / 2 + 4
        anchors.verticalCenter: light.verticalCenter
        text: item.deckRoot.elapsed(item.session.since)
        color: item.tint
        font.pixelSize: Math.max(9, Math.round(item.px * 5))
        font.weight: Font.DemiBold
        font.features: { "tnum": 1 }
    }

    // The focused session gets a faint underline, like an active task. It grows out
    // from the middle as focus arrives and shrinks back as it leaves.
    Rectangle {
        id: underline
        readonly property bool on: item.isFocused && item.deckRoot.deckActive
        x: item.lightOnly ? Math.round(item.lightCenterX - light.size / 2) : critter.x + critter.px
        y: critter.y + critter.height + 1
        width: item.lightOnly ? light.size : critter.width - critter.px * 2
        height: 2
        radius: 1
        color: item.tint
        opacity: on ? 0.8 : 0
        transform: Scale {
            origin.x: underline.width / 2
            xScale: underline.on ? 1 : 0.3
            Behavior on xScale { Glide {} }
        }
        Behavior on opacity { Glide {} }
        Behavior on color { Tint {} }
    }

    MouseArea {
        id: press
        anchors.fill: parent
        anchors.leftMargin: -item.hitPadX
        anchors.rightMargin: -item.hitPadX
        anchors.topMargin: -item.hitPadY
        anchors.bottomMargin: -item.hitPadY
        acceptedButtons: Qt.LeftButton
        cursorShape: Qt.PointingHandCursor
        onClicked: item.deckRoot.activate(item.session.sid)
    }
}

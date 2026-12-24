/*
 * The island's popup button: a small pixel chevron at one end of the pill, set
 * apart from the critters by a thin divider. Its click area runs out to the end
 * of the pill, so it's easy to hit without aiming.
 * Once Claude has reported the usage limits, the divider becomes two thin gauges,
 * 5-hour then weekly (in reading order), standing on the same line: the 5-hour one
 * short, the weekly one as tall as a critter. Hovering the button gives the figures.
 */
import QtQuick
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import org.kde.kirigami as Kirigami
import "logic.js" as Logic

PlasmaCore.ToolTipArea {
    id: button

    required property var deckRoot
    property int px: 2
    /// Extra click room toward the pill's end, and toward the critters.
    property real outerPad: 0
    property real innerPad: 0
    /// Which end of the pill this button sits at (the divider faces the critters).
    property bool onLeft: false
    /// On a vertical panel: the pill's ends are its top and its bottom.
    property bool vertical: false

    readonly property bool hot: mouse.containsMouse
    readonly property bool open: deckRoot.expanded
    /// The popup opens away from the panel edge; the chevron points that way.
    readonly property bool pointsUp: Plasmoid.location === PlasmaCore.Types.BottomEdge
    readonly property color ink: deckRoot.unseen > 0
        ? (deckRoot.deck.counts && deckRoot.deck.counts.needs_you > 0 ? Plasmoid.configuration.colorNeedsYou : Plasmoid.configuration.colorYourTurn)
        : Kirigami.Theme.textColor

    readonly property var meters: deckRoot.usageMeters
    readonly property bool showUsage: meters.length === 2

    readonly property real gap: px * 2
    implicitWidth: chevron.width + gap + (showUsage ? gauges.width : divider.width)
    implicitHeight: px * 8

    mainText: button.open ? i18n("Close the session list") : deckRoot.running ? i18n("Show sessions") : i18n("More")
    subText: [deckRoot.running ? deckRoot.deck.summary : ""].concat(Logic.usageLines(meters))
        .filter(l => l.length > 0).join("\n")
    textFormat: Text.PlainText
    location: Plasmoid.location

    // Thin divider between the critters and the button, until usage is known.
    Rectangle {
        id: divider
        visible: !button.showUsage
        width: 1
        height: button.px * 6
        anchors.verticalCenter: parent.verticalCenter
        x: button.onLeft ? parent.width - width : 0
        color: Kirigami.Theme.textColor
        opacity: 0.18
    }

    // What is left of the 5-hour (short) and weekly (critter-tall) limits.
    Row {
        id: gauges
        visible: button.showUsage
        spacing: Math.max(2, button.px)
        anchors.verticalCenter: parent.verticalCenter
        x: button.onLeft ? parent.width - width : 0
        Repeater {
            model: button.showUsage ? 2 : 0
            delegate: Item {
                id: slot
                required property int index
                readonly property var info: button.meters[index] || { known: false, reach: 1 }
                width: Math.max(3, Math.round(button.px * 1.5))
                height: button.px * 8
                UsageGauge {
                    info: slot.info
                    anchors.bottom: parent.bottom
                    width: parent.width
                    height: Math.round(parent.height * (slot.info.reach || 1))
                }
            }
        }
    }

    // Hover halo.
    Rectangle {
        anchors.centerIn: chevron
        width: chevron.width + button.px * 4
        height: width
        radius: width / 2
        color: Kirigami.Theme.textColor
        opacity: button.hot ? 0.14 : (button.open ? 0.08 : 0)
        Behavior on opacity { NumberAnimation { duration: Kirigami.Units.shortDuration } }
    }

    // A 5x3 pixel chevron.
    Item {
        id: chevron
        width: button.px * 5
        height: button.px * 3
        anchors.verticalCenter: parent.verticalCenter
        x: button.onLeft ? 0 : parent.width - width
        // Down by default; flip for a bottom panel, and again while the popup is open.
        rotation: (button.pointsUp ? 180 : 0) + (button.open ? 180 : 0)
        Behavior on rotation { NumberAnimation { duration: Kirigami.Units.longDuration; easing.type: Easing.OutCubic } }
        opacity: button.hot || button.open ? 1 : 0.7
        Behavior on opacity { NumberAnimation { duration: Kirigami.Units.shortDuration } }

        Repeater {
            model: [[0, 0], [4, 0], [1, 1], [3, 1], [2, 2]]
            delegate: Rectangle {
                required property var modelData
                x: modelData[0] * button.px
                y: modelData[1] * button.px
                width: button.px
                height: button.px
                color: button.ink
                Behavior on color { ColorAnimation { duration: Kirigami.Units.longDuration; easing.type: Easing.InOutQuad } }
            }
        }
    }

    MouseArea {
        id: mouse
        anchors.fill: parent
        readonly property real before: -(button.onLeft ? button.outerPad : button.innerPad)
        readonly property real after: -(button.onLeft ? button.innerPad : button.outerPad)
        readonly property real across: -button.px * 10
        anchors.leftMargin: button.vertical ? across : before
        anchors.rightMargin: button.vertical ? across : after
        anchors.topMargin: button.vertical ? before : across
        anchors.bottomMargin: button.vertical ? after : across
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        // The popup closes itself when the press takes focus away, so decide on press.
        property bool wasExpanded: false
        onPressed: wasExpanded = button.deckRoot.expanded
        onClicked: button.deckRoot.expanded = !wasExpanded
    }
}

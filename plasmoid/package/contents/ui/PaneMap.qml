/*
 * A deck tab's panes, drawn where they sit in it. Three uses: the small picture
 * of the split in a tab's header (no labels), the map an opened tab shows above
 * its sessions (labelled; a click opens a pane, a drag picks it up to move it),
 * and the drop map while a session is dragged (one half of a pane lit: where the
 * dragged session will go). Given the tab's kitty tree (`tree`), its dividers can
 * be dragged to resize the panes in the deck.
 */
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.components as PlasmaComponents3
import org.kde.kirigami as Kirigami
import "logic.js" as Logic

Item {
    id: map

    required property var deckRoot
    /// [{ window, x, y, w, h }], each from 0 to 1 inside the tab.
    property var panes: []
    property real gap: labels ? 3 : 1.5
    /// Each pane's session written on it; off: just the shape of the split.
    property bool labels: true
    /// The popup's drag controller: panes then open on a click and move on a drag.
    property var dnd: null
    /// A drop being aimed ({ window, side }): that half of that pane lights up.
    property var hit: null
    /// The session being dragged (named in the lit half).
    property var dragged: null
    /// A pane to light up (a window id), e.g. while its line in the list is hovered.
    property int litWindow: -1
    /// The pane under the pointer (a window id), or -1.
    property int hoveredWindow: -1
    /// The tab's kitty splits tree (Logic.fromKittyTree): the panes are drawn from it,
    /// and its dividers can be dragged. Null: `panes` as given.
    property var tree: null
    /// Shares being dragged, until kitty reports the new layout: "a:b" -> share.
    property var dragShares: ({})
    readonly property var shownTree: tree ? Logic.withShares(tree, dragShares) : null
    readonly property var shownPanes: shownTree ? Logic.layoutTree(shownTree, 0, 0, 1, 1, [], true) : panes
    readonly property var splits: shownTree && dnd !== null ? Logic.dividers(shownTree, 0, 0, 1, 1) : []
    // kitty's new layout arrived: what it says replaces what was dragged.
    onTreeChanged: if (!resizing) dragShares = ({})
    property bool resizing: false

    function sessionFor(window) {
        return deckRoot.sessions.find(s => s.kitty_window === window) || null
    }
    function nameOf(s) {
        return s ? "#" + s.index + " " + s.project : i18n("pane")
    }

    // Keyed by pane: a tile being dragged stays under the pointer when kitty's answer
    // changes the others.
    Repeater {
        model: KeyedModel { keys: map.shownPanes.map(p => p.window) }
        delegate: Rectangle {
            id: tile
            required property string key
            readonly property var modelData: map.shownPanes.find(p => String(p.window) === key) || { window: -1, x: 0, y: 0, w: 0, h: 0 }
            readonly property var session: map.sessionFor(modelData.window)
            readonly property bool isHit: !!(map.hit && map.hit.window === modelData.window)
            readonly property bool lit: map.litWindow === modelData.window || tileHover.hovered
            readonly property color tint: session ? map.deckRoot.statusColor(session.status, session.seen) : Kirigami.Theme.disabledTextColor

            x: modelData.x * map.width + map.gap / 2
            y: modelData.y * map.height + map.gap / 2
            width: Math.max(2, modelData.w * map.width - map.gap)
            height: Math.max(2, modelData.h * map.height - map.gap)
            radius: map.labels ? Kirigami.Units.cornerRadius : 1
            color: !map.labels ? Qt.rgba(tint.r, tint.g, tint.b, 0.45)
                : lit ? Qt.rgba(Kirigami.Theme.highlightColor.r, Kirigami.Theme.highlightColor.g, Kirigami.Theme.highlightColor.b, 0.16)
                : Qt.rgba(Kirigami.Theme.textColor.r, Kirigami.Theme.textColor.g, Kirigami.Theme.textColor.b, 0.07)
            border.width: map.labels ? 1 : 0
            border.color: lit ? Kirigami.Theme.highlightColor : Qt.rgba(tint.r, tint.g, tint.b, 0.7)
            clip: map.labels
            // The pane being dragged out stays behind, faded, until the drop.
            opacity: map.dnd && map.dnd.session && tile.session && map.dnd.session.sid === tile.session.sid ? 0.4 : 1
            Behavior on color { Tint { quick: true } }
            Behavior on border.color { Tint { quick: true } }
            Behavior on opacity { Glide { quick: true } }

            HoverHandler {
                id: tileHover
                enabled: map.dnd !== null
                onHoveredChanged: {
                    if (hovered) map.hoveredWindow = tile.modelData.window
                    else if (map.hoveredWindow === tile.modelData.window) map.hoveredWindow = -1
                }
            }
            DragGrip {
                anchors.fill: parent
                enabled: map.dnd !== null && tile.session !== null
                visible: enabled
                dnd: map.dnd
                session: tile.session
                onTapped: map.deckRoot.activate(tile.session.sid)
                PlasmaComponents3.ToolTip.text: i18n("Click to open · drag beside another pane to move it")
                PlasmaComponents3.ToolTip.visible: tileHover.hovered && !pressed
                PlasmaComponents3.ToolTip.delay: Kirigami.Units.toolTipDelay
            }

            // Status stripe, like the cards.
            Rectangle {
                visible: map.labels
                width: 3
                radius: 1
                anchors.left: parent.left
                anchors.top: parent.top
                anchors.bottom: parent.bottom
                anchors.margins: 3
                color: tile.tint
            }

            // Who is in it, in the half it keeps when a drop is aimed at it.
            ColumnLayout {
                visible: map.labels
                readonly property string side: tile.isHit ? map.hit.side : ""
                x: (side === "left" ? tile.width / 2 : 0) + 9
                y: (side === "top" ? tile.height / 2 : 0) + 3
                width: (side === "left" || side === "right" ? tile.width / 2 : tile.width) - 14
                height: (side === "top" || side === "bottom" ? tile.height / 2 : tile.height) - 6
                spacing: 0
                PlasmaComponents3.Label {
                    Layout.fillWidth: true
                    text: map.nameOf(tile.session)
                    textFormat: Text.PlainText
                    font.pointSize: Kirigami.Theme.smallFont.pointSize
                    font.weight: Font.DemiBold
                    elide: Text.ElideRight
                }
                PlasmaComponents3.Label {
                    id: activity
                    // Only while there is room for it.
                    visible: !!tile.session && parent.height >= implicitHeight * 2.6
                    Layout.fillWidth: true
                    text: !tile.session ? ""
                        : tile.session.error ? "⚠ " + tile.session.error
                        : (tile.session.last_action || tile.session.last_prompt || map.deckRoot.statusLabel(tile.session.status))
                    textFormat: Text.PlainText
                    font: Kirigami.Theme.smallFont
                    opacity: 0.65
                    elide: Text.ElideRight
                }
                PlasmaComponents3.Label {
                    visible: !!tile.session && parent.height >= activity.implicitHeight * 3.8
                    text: tile.session ? map.deckRoot.statusLabel(tile.session.status) : ""
                    color: tile.tint
                    font.pointSize: Kirigami.Theme.smallFont.pointSize
                    font.weight: Font.DemiBold
                }
                Item { Layout.fillHeight: true }
            }

            // Where the dragged session will go: half of this pane.
            Rectangle {
                visible: tile.isHit
                readonly property string side: tile.isHit ? map.hit.side : ""
                x: side === "right" ? parent.width / 2 : 0
                y: side === "bottom" ? parent.height / 2 : 0
                width: side === "left" || side === "right" ? parent.width / 2 : parent.width
                height: side === "top" || side === "bottom" ? parent.height / 2 : parent.height
                radius: Kirigami.Units.cornerRadius
                color: Qt.rgba(Kirigami.Theme.highlightColor.r, Kirigami.Theme.highlightColor.g, Kirigami.Theme.highlightColor.b, 0.45)
                border.width: 2
                border.color: Kirigami.Theme.highlightColor
                // Slides to the half under the pointer: quick, so it keeps up with it.
                Behavior on x { Glide { quick: true } }
                Behavior on y { Glide { quick: true } }
                Behavior on width { Glide { quick: true } }
                Behavior on height { Glide { quick: true } }

                PlasmaComponents3.Label {
                    anchors.centerIn: parent
                    width: parent.width - 6
                    horizontalAlignment: Text.AlignHCenter
                    elide: Text.ElideRight
                    text: map.nameOf(map.dragged)
                    textFormat: Text.PlainText
                    font.bold: true
                    color: Kirigami.Theme.highlightedTextColor
                }
            }
        }
    }

    // The dividers: drag one to resize the panes on each side of it, in the deck too.
    // Keyed by count, not the array: the array is rebuilt on every step of a drag,
    // and a delegate rebuilt under the pointer would drop the drag after one step.
    Repeater {
        model: map.splits.length
        delegate: MouseArea {
            id: handle
            required property int index
            readonly property var modelData: map.splits[index] || { a: -1, b: -1, h: true, x: 0, y: 0, w: 0, hh: 0, at: 0, share: 0.5 }
            readonly property bool across: modelData.h  // side by side: a vertical divider
            readonly property real grip: Kirigami.Units.smallSpacing * 2 + 2
            readonly property string key: modelData.a + ":" + modelData.b

            z: 10
            x: across ? modelData.at * map.width - grip / 2 : modelData.x * map.width
            y: across ? modelData.y * map.height : modelData.at * map.height - grip / 2
            width: across ? grip : modelData.w * map.width
            height: across ? modelData.hh * map.height : grip
            hoverEnabled: true
            preventStealing: true
            cursorShape: across ? Qt.SplitHCursor : Qt.SplitVCursor

            function shareAt(mouse) {
                const p = mapToItem(map, mouse.x, mouse.y)
                const v = across ? (p.x / map.width - modelData.x) / modelData.w
                                 : (p.y / map.height - modelData.y) / modelData.hh
                return Math.min(0.95, Math.max(0.05, v))
            }
            function setShare(v) {
                const d = Object.assign({}, map.dragShares)
                d[key] = v
                map.dragShares = d
            }
            onPressed: mouse => { map.resizing = true; setShare(shareAt(mouse)) }
            onPositionChanged: mouse => { if (pressed) setShare(shareAt(mouse)) }
            onReleased: mouse => {
                const v = shareAt(mouse)
                setShare(v)
                map.resizing = false
                map.deckRoot.resizeSplit(modelData.a, modelData.b, v)
            }
            onCanceled: {
                map.resizing = false
                const d = Object.assign({}, map.dragShares)
                delete d[key]
                map.dragShares = d
            }

            Rectangle {
                anchors.centerIn: parent
                width: handle.across ? 2 : parent.width - 6
                height: handle.across ? parent.height - 6 : 2
                radius: 1
                color: Kirigami.Theme.highlightColor
                opacity: handle.pressed ? 1 : handle.containsMouse ? 0.7 : 0
                Behavior on opacity { Glide { quick: true } }
            }
            // The shares while dragging, as the deck will have them.
            Rectangle {
                visible: handle.pressed
                anchors.centerIn: parent
                width: shareLabel.implicitWidth + Kirigami.Units.smallSpacing * 2
                height: shareLabel.implicitHeight + 2
                radius: height / 2
                color: Kirigami.Theme.highlightColor
                PlasmaComponents3.Label {
                    id: shareLabel
                    anchors.centerIn: parent
                    readonly property real v: map.dragShares[handle.key] !== undefined ? map.dragShares[handle.key] : handle.modelData.share
                    text: Math.round(v * 100) + "% " + (handle.across ? "│" : "─") + " " + Math.round((1 - v) * 100) + "%"
                    font: Kirigami.Theme.smallFont
                    color: Kirigami.Theme.highlightedTextColor
                }
            }
        }
    }
}

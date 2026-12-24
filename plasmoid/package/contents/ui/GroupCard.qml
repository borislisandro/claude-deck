/*
 * A deck tab holding several sessions: one header for the tab (with a small
 * picture of how its panes are split) and, once opened (folded is the default),
 * a map of its panes as they sit in the deck, then one row per session. A click
 * on the header opens or folds it; a pane or a row opens the session it shows,
 * and dragging either moves that session beside another pane.
 */
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.components as PlasmaComponents3
import org.kde.kirigami as Kirigami
import "logic.js" as Logic

Rectangle {
    id: card

    required property var group
    required property var deckRoot
    /// The popup's drag controller, handed to each row.
    property var dnd: null

    readonly property var lead: group.top
    readonly property color tint: deckRoot.statusColor(lead.status, lead.seen)
    readonly property bool open: deckRoot.isOpen(group.key)
    readonly property bool anyBusy: group.counts.working + group.counts.needs_you > 0
    /// Each row names its project where the header doesn't.
    readonly property bool mixedProjects: group.projects.length > 1 || group.name !== ""
    /// The tab's panes where they sit in it, and its shape (height over width).
    readonly property var panes: Logic.drawnPanes(group, deckRoot.paneTabs)
    /// kitty's splits tree for the tab, when it sent one: its dividers can be dragged.
    readonly property var tree: Logic.kittyTree(group, deckRoot.paneTabs)
    readonly property real aspect: Logic.tabAspect(group, deckRoot.paneTabs, 0.45)
    /// The kitty window of the row under the pointer (its pane lights up on the map).
    property int rowHotWindow: -1

// By keyboard: Tab or the arrows reach it, Enter opens it, Space or Right unfolds it.
    readonly property bool navigable: true
    activeFocusOnTab: true
    Accessible.role: Accessible.Button
    Accessible.name: i18n("Tab %1: %2, %3 sessions", group.tabIndex, group.name || group.projects.join(", "), group.sessions.length)
    Accessible.onPressAction: deckRoot.toggleOpen(group.key)
    Keys.onPressed: event => {
        // Only its own: a key its prompt box has no use for comes by here too.
        if (activeFocus && deckRoot.cardKey(event, open)) event.accepted = true
    }
    Connections {
        target: card.deckRoot
        enabled: card.activeFocus
        function onCardChosen() { card.deckRoot.toggleOpen(card.group.key) }
        function onCardToggled() { card.deckRoot.toggleOpen(card.group.key) }
    }
    implicitHeight: col.implicitHeight + Kirigami.Units.largeSpacing * 2
    radius: Kirigami.Units.cornerRadius * 2
    // Lights up under the pointer like a session card while its header is hovered
    // (the rows, once open, light up on their own).
    color: headerHover.hovered
        ? Qt.rgba(Kirigami.Theme.highlightColor.r, Kirigami.Theme.highlightColor.g, Kirigami.Theme.highlightColor.b, 0.09)
        : group.unseen > 0 ? Qt.rgba(card.tint.r, card.tint.g, card.tint.b, 0.07)
        : Qt.rgba(Kirigami.Theme.textColor.r, Kirigami.Theme.textColor.g, Kirigami.Theme.textColor.b, 0.045)
    border.width: activeFocus ? 2 : 1
    border.color: activeFocus ? Kirigami.Theme.highlightColor : group.unseen > 0 ? Qt.rgba(card.tint.r, card.tint.g, card.tint.b, 0.5)
        : headerHover.hovered ? Qt.rgba(Kirigami.Theme.highlightColor.r, Kirigami.Theme.highlightColor.g, Kirigami.Theme.highlightColor.b, 0.3)
        : Qt.rgba(Kirigami.Theme.textColor.r, Kirigami.Theme.textColor.g, Kirigami.Theme.textColor.b, 0.07)
    Behavior on color { Tint { quick: true } }
    Behavior on border.color { Tint {} }

    // A click on the header (not its buttons, which sit above) opens or folds the tab.
    MouseArea {
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.top: parent.top
        height: col.y + headerRow.y + headerRow.height + Kirigami.Units.smallSpacing
        cursorShape: Qt.PointingHandCursor
        onClicked: card.deckRoot.toggleOpen(card.group.key)
        // Passive, so it stays hovered over the header's buttons too.
        HoverHandler { id: headerHover }
    }

    ColumnLayout {
        id: col
        anchors.fill: parent
        anchors.margins: Kirigami.Units.largeSpacing
        spacing: 2

        RowLayout {
            id: headerRow
            Layout.fillWidth: true
            spacing: Kirigami.Units.smallSpacing

            Critter {
                px: 2
                mood: card.deckRoot.moodFor(card.lead.status)
                accent: card.tint
            }
            PlasmaComponents3.Label {
                text: i18n("Tab %1", card.group.tabIndex)
                opacity: 0.55
                font.weight: Font.DemiBold
            }
            // How the tab is split, at a glance.
            PaneMap {
                deckRoot: card.deckRoot
                labels: false
                panes: card.panes
                Layout.preferredWidth: Math.round(Kirigami.Units.gridUnit * 1.3)
                Layout.preferredHeight: Math.round(Kirigami.Units.gridUnit * 0.85)
                Layout.alignment: Qt.AlignVCenter
                opacity: 0.85
            }
            PlasmaComponents3.Label {
                text: card.group.name || card.group.projects.join(", ")
                textFormat: Text.PlainText
                font.bold: true
                elide: Text.ElideRight
                Layout.fillWidth: true
            }
            // One chip per state present, most urgent first.
            Repeater {
                model: ["needs_you", "your_turn", "working", "background", "exited"]
                delegate: Chip {
                    required property string modelData
                    readonly property int n: card.group.counts[modelData] || 0
                    visible: n > 0
                    text: "● " + n
                    tint: card.deckRoot.statusColor(modelData, modelData !== "your_turn" || card.group.unseen === 0)
                    strength: 0.18
                }
            }
            Chip {
                text: card.group.model
                tint: "#d97757"
                strength: 0.16
            }
            PlasmaComponents3.ToolButton {
                icon.name: "tab-detach-symbolic"
                display: PlasmaComponents3.AbstractButton.IconOnly
                text: i18n("Spread these sessions into tabs of their own")
                onClicked: card.deckRoot.untileGroup(card.group)
                PlasmaComponents3.ToolTip.text: text
                PlasmaComponents3.ToolTip.visible: hovered
            }
            ConfirmButton {
                tip: i18n("Close this tab and its %1 sessions", card.group.sessions.length)
                needsConfirm: true
                confirmText: i18n("Close %1?", card.group.sessions.length)
                // Every session it asks about: one more in the tab, and it asks again.
                subject: [card.group.key].concat(card.group.sessions.map(s => s.sid).sort()).join(" ")
                onConfirmed: card.deckRoot.closeGroup(card.group)
            }
            FoldButton {
                open: card.open
                openText: i18n("Hide sessions")
                closedText: i18n("Show the %1 sessions", card.group.sessions.length)
                onClicked: card.deckRoot.toggleOpen(card.group.key)
            }
        }

        // Opened: the tab's map and its sessions unroll under the header.
        Reveal {
            Layout.fillWidth: true
            open: card.open
            deckRoot: card.deckRoot
            gap: col.spacing
            sourceComponent: ColumnLayout {
                id: rows
                spacing: col.spacing

                // The panes as the deck has them: click one to open it, drag it beside
                // another to move it.
                PaneMap {
                    id: paneMap
                    visible: card.panes.length > 1
                    deckRoot: card.deckRoot
                    dnd: card.dnd
                    panes: card.panes
                    tree: card.tree
                    litWindow: card.rowHotWindow
                    Layout.fillWidth: true
                    Layout.topMargin: Kirigami.Units.smallSpacing
                    Layout.preferredHeight: Math.round(Math.max(Kirigami.Units.gridUnit * 3.5,
                        Math.min(Kirigami.Units.gridUnit * 7, width * card.aspect)))
                }
                PlasmaComponents3.Label {
                    visible: paneMap.visible
                    Layout.fillWidth: true
                    Layout.bottomMargin: Kirigami.Units.smallSpacing
                    horizontalAlignment: Text.AlignHCenter
                    text: card.tree ? i18n("Drag a pane beside another to rearrange the tab, or a divider to resize")
                                  : i18n("Drag a pane (or a line below) to a side of another to rearrange the tab")
                    font: Kirigami.Theme.smallFont
                    opacity: 0.5
                    elide: Text.ElideRight
                }

                Repeater {
                    model: KeyedModel { keys: card.group.sessions.map(s => s.sid) }
                    delegate: SessionRow {
                        required property string key
                        session: card.group.sessions.find(s => s.sid === key) || card.deckRoot.noSession
                        deckRoot: card.deckRoot
                        dnd: card.dnd
                        showProject: card.mixedProjects
                        lit: !!session.kitty_window && paneMap.hoveredWindow === session.kitty_window
                        Layout.fillWidth: true
                        onHotChanged: {
                            if (hot) card.rowHotWindow = session.kitty_window || -1
                            else if (card.rowHotWindow === session.kitty_window) card.rowHotWindow = -1
                        }
                    }
                }
            }
        }
    }
}

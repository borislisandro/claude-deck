/*
 * A deck tab holding one session. Folded (the default): its state in two lines.
 * Open (the arrow): Claude's latest message, a prompt box and the actions.
 * A click anywhere else on the card opens the session; a drag moves it.
 */
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.components as PlasmaComponents3
import org.kde.kirigami as Kirigami

Rectangle {
    id: card

    required property var session
    required property var deckRoot
    /// The popup's drag controller.
    property var dnd: null
    /// The name you gave its workspace, if you did.
    property string tabName: ""

    readonly property color tint: deckRoot.statusColor(session.status, session.seen)
    readonly property bool hot: hover.hovered
    readonly property bool open: deckRoot.isOpen(session.sid)
    // Closing asks first while Claude is at work, or has work running in the background.
    readonly property bool busy: session.status === "working" || session.status === "needs_you" || session.status === "background"
    readonly property string activity: session.error ? "⚠ " + session.error
        : (session.last_action || (session.last_prompt ? "“" + session.last_prompt + "”" : ""))

// By keyboard: Tab or the arrows reach it, Enter opens it, Space or Right unfolds it.
    readonly property bool navigable: true
    activeFocusOnTab: true
    Accessible.role: Accessible.Button
    Accessible.name: i18n("%1, %2", session.project, deckRoot.statusLabel(session.status))
    Accessible.onPressAction: deckRoot.activate(session.sid)
    Keys.onPressed: event => {
        // Only its own: a key its prompt box has no use for comes by here too.
        if (activeFocus && deckRoot.cardKey(event, open)) event.accepted = true
    }
    Connections {
        target: card.deckRoot
        enabled: card.activeFocus
        function onCardChosen() { card.deckRoot.activate(card.session.sid) }
        function onCardToggled() { card.deckRoot.toggleOpen(card.session.sid) }
    }
    /// Being dragged elsewhere: it stays behind, faded, until the drop.
    readonly property bool lifted: !!(dnd && dnd.session && dnd.session.sid === session.sid)

    implicitHeight: col.implicitHeight + Kirigami.Units.largeSpacing * 2
    radius: Kirigami.Units.cornerRadius * 2
    // A quiet surface; a soft wash of the state color while it waits unseen, and of
    // the highlight under the pointer.
    color: hot ? Qt.rgba(Kirigami.Theme.highlightColor.r, Kirigami.Theme.highlightColor.g, Kirigami.Theme.highlightColor.b, 0.09)
        : !session.seen ? Qt.rgba(tint.r, tint.g, tint.b, 0.07)
        : Qt.rgba(Kirigami.Theme.textColor.r, Kirigami.Theme.textColor.g, Kirigami.Theme.textColor.b, 0.045)
    border.width: activeFocus ? 2 : 1
    border.color: activeFocus ? Kirigami.Theme.highlightColor : !session.seen ? Qt.rgba(tint.r, tint.g, tint.b, 0.5)
        : hot ? Qt.rgba(Kirigami.Theme.highlightColor.r, Kirigami.Theme.highlightColor.g, Kirigami.Theme.highlightColor.b, 0.3)
        : Qt.rgba(Kirigami.Theme.textColor.r, Kirigami.Theme.textColor.g, Kirigami.Theme.textColor.b, 0.07)
    Behavior on color { Tint { quick: true } }
    Behavior on border.color { Tint {} }

    // Gives a little under a press, like a button; fades back while it's dragged.
    scale: grip.pressed && !grip.dragging ? 0.985 : 1
    opacity: lifted ? 0.4 : 1
    Behavior on scale { Glide { quick: true } }
    Behavior on opacity { Glide { quick: true } }

    HoverHandler {
        id: hover
    }

    // Click opens; drag moves the session beside another pane.
    DragGrip {
        id: grip
        anchors.fill: parent
        dnd: card.dnd
        session: card.session
        onTapped: card.deckRoot.activate(card.session.sid)
    }

    ColumnLayout {
        id: col
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.top: parent.top
        anchors.margins: Kirigami.Units.largeSpacing
        anchors.rightMargin: Kirigami.Units.smallSpacing
        spacing: Kirigami.Units.smallSpacing

        RowLayout {
            Layout.fillWidth: true
            spacing: Kirigami.Units.smallSpacing

            Critter {
                px: 2
                mood: card.deckRoot.moodFor(card.session.status)
                accent: card.tint
            }
            StatusDot {
                size: 8
                status: card.session.status
                seen: card.session.seen
                color: card.tint
                waited: card.deckRoot.now - card.session.since
            }
            PlasmaComponents3.Label {
                text: card.tabName || (card.session.tab_index ? i18n("Tab %1", card.session.tab_index) : card.session.index)
                textFormat: Text.PlainText
                elide: Text.ElideRight
                Layout.maximumWidth: card.width / 3
                opacity: 0.5
                font.weight: Font.DemiBold
            }
            PlasmaComponents3.Label {
                text: card.session.project
                textFormat: Text.PlainText
                font.bold: true
                elide: Text.ElideRight
                Layout.fillWidth: true
            }
            PlasmaComponents3.Label {
                text: card.deckRoot.statusLabel(card.session.status)
                color: card.tint
                font.weight: Font.DemiBold
            }
            PlasmaComponents3.Label {
                text: card.deckRoot.elapsed(card.session.since)
                opacity: 0.6
                font.features: { "tnum": 1 }
            }
            ConfirmButton {
                tip: i18n("Close this session")
                needsConfirm: card.busy
                subject: card.session.sid
                opacity: card.hot || armed ? 1 : 0.35
                onConfirmed: card.deckRoot.closeSession(card.session.sid, card.busy)
            }
            FoldButton {
                open: card.open
                openText: i18n("Hide the latest message")
                closedText: i18n("Show the latest message and a prompt box")
                onClicked: card.deckRoot.toggleOpen(card.session.sid)
            }
        }

        // What it's doing, and where.
        RowLayout {
            Layout.fillWidth: true
            spacing: Kirigami.Units.smallSpacing
            visible: card.activity.length > 0 || !!card.session.branch || !!card.session.model

            PlasmaComponents3.Label {
                text: card.activity
                textFormat: Text.PlainText
                color: card.session.error ? card.tint : Kirigami.Theme.textColor
                opacity: card.session.error ? 1 : 0.75
                elide: Text.ElideRight
                Layout.fillWidth: true
            }
            Chip {
                text: card.session.branch ? "⎇ " + card.session.branch : ""
                Layout.maximumWidth: Kirigami.Units.gridUnit * 8
            }
            Chip {
                text: card.session.model || ""
                tint: "#d97757"
                strength: 0.16
            }
        }

        // Claude's latest message and a prompt box, unrolling under the header.
        Reveal {
            Layout.fillWidth: true
            open: card.open
            deckRoot: card.deckRoot
            gap: col.spacing
            sourceComponent: SessionDetail {
                session: card.session
                deckRoot: card.deckRoot
            }
        }
    }
}

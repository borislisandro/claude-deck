/*
 * What opening a card or a row in the popup reveals: it unrolls (its height grows
 * from nothing while it fades in, sliding down a touch) and rolls back up when
 * folded, instead of popping in and out. Its content is built when it starts to
 * open and let go once it has folded away.
 *
 * The popup is as tall as what it shows, and resizing a popup window on every
 * frame makes it judder. So a reveal that is opening tells the popup how much more
 * room it will need (`deckRoot.revealHold`), and every moving reveal is counted
 * (`deckRoot.revealsMoving`), while which the popup doesn't shrink. It takes its
 * new height once: as a reveal starts opening (it unrolls into room that is
 * already there), or after it has folded (it rolls up inside the popup).
 */
import QtQuick
import QtQuick.Layouts
import org.kde.kirigami as Kirigami

Item {
    id: reveal

    property bool open: false
    property Component sourceComponent
    /// The applet root, whose `revealHold` sums what moving reveals still need.
    property var deckRoot: null
    /// The spacing its layout puts above it: it grows in with it too, so opening
    /// doesn't nudge everything down by that first.
    property real gap: 0
    readonly property Item item: loader.item

    /// 0 folded, 1 open, eased in between.
    property real progress: open ? 1 : 0
    Behavior on progress { Glide {} }

    readonly property real fullHeight: loader.item ? loader.item.implicitHeight : 0
    readonly property bool moving: progress > 0 && progress < 1
    /// The room it takes in its layout right now, its share of the gap above included.
    readonly property real taken: visible ? height + gap * progress : 0

    /// While opening: the room it is still to take.
    readonly property real hold: moving && open ? Math.max(0, fullHeight + gap - taken) : 0
    property real heldSoFar: 0
    onHoldChanged: {
        if (deckRoot) deckRoot.revealHold += hold - heldSoFar
        heldSoFar = hold
    }
    property bool counted: false
    onMovingChanged: {
        if (!deckRoot || moving === counted) return
        deckRoot.revealsMoving += moving ? 1 : -1
        counted = moving
    }
    Component.onDestruction: {
        if (!deckRoot) return
        if (heldSoFar !== 0) deckRoot.revealHold -= heldSoFar
        if (counted) deckRoot.revealsMoving -= 1
    }

    implicitHeight: Math.round(fullHeight * progress)
    visible: progress > 0
    clip: true
    Layout.topMargin: -gap * (1 - progress)

    Loader {
        id: loader
        width: reveal.width
        active: reveal.open || reveal.progress > 0
        sourceComponent: reveal.sourceComponent
        // Readable before it has fully unrolled, gone well before it has rolled up.
        opacity: Math.min(1, reveal.progress * 1.6)
        y: Math.round((reveal.progress - 1) * Kirigami.Units.gridUnit * 0.6)
    }
}

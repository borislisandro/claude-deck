/*
 * The voice prompt (Meta+Space): a card that drops out of the island while
 * `claude-deck voice` listens, and says what happened to what you said.
 *
 *   listening  the critter waves hello, then takes notes while you talk; a wave
 *              of bars spreads out from the middle with your voice, and the orb
 *              behind the critter swells with it
 *   transcribing  the critter thinks; the bars roll gently
 *   starting / done  the critter trots off to work: what you said, and where the
 *              session went
 *   error      what went wrong (nothing heard, Whisper not set up), briefly
 *
 * It is an on-screen display, so it shows over a fullscreen video too, and takes
 * no focus: whatever you were doing keeps the keyboard. The shortcut again sends
 * at once; the close button drops it.
 */
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import org.kde.plasma.components as PlasmaComponents3
import org.kde.kirigami as Kirigami

PlasmaCore.Dialog {
    id: overlay

    property var deckRoot
    /// The latest state from `claude-deck voice watch`.
    property var voice: ({ phase: "idle" })
    readonly property string phase: voice.phase || "idle"
    readonly property bool heard: voice.heard === true
    readonly property bool listening: phase === "listening"
    readonly property bool working: phase === "transcribing" || phase === "starting"
    readonly property bool finished: phase === "done"
    readonly property bool failed: phase === "error"

    readonly property color claude: "#d97757"
    readonly property color glow: failed ? Kirigami.Theme.negativeTextColor
        : finished ? Kirigami.Theme.positiveTextColor : claude
    readonly property bool motion: Kirigami.Units.longDuration > 1
    readonly property string shortcut: "Meta+Space"

    /// The prompt whose card you hid while its session was starting.
    property var hidden: 0

    /// What the voice process said last: a new prompt opens the card.
    function show(next) {
        // Hidden stays hidden, unless it went wrong.
        if (next.started === hidden && next.phase !== "error") return
        const fresh = next.started !== voice.started
        if (fresh) {
            greeting = greetings[Math.floor(Math.random() * greetings.length)]
            levels = []
            queue = []
            lastLevelSeq = 0
            meter = 0
        }
        // Levels that arrived since the last answer, oldest first, to play back at
        // their own pace (answers come in bursts).
        const n = Math.min((next.level_seq || 0) - lastLevelSeq, (next.levels || []).length)
        if (n > 0) queue = queue.concat(next.levels.slice(next.levels.length - n))
        lastLevelSeq = next.level_seq || 0
        voice = next
        if (next.phase === "canceled") {
            visible = false
            return
        }
        if (next.phase === "done" || next.phase === "error") {
            hideTimer.interval = next.phase === "done" ? 3600 : 4200
            hideTimer.restart()
        } else {
            hideTimer.stop()
        }
        if (!visible) {
            visible = true
            enter.restart()
        }
    }

    /// The voice process is gone without saying how it ended.
    function lost() {
        if (visible && !finished && !failed) visible = false
    }

    readonly property var greetings: [
        i18n("Hi! What should I start?"),
        i18n("Hey, I'm listening."),
        i18n("What are we building?"),
        i18n("Go ahead, I'm all ears."),
        i18n("Hi there. What's next?")
    ]
    property string greeting: greetings[0]

    // ---- Levels, played back at 20 frames a second -------------------------
    property var queue: []
    property var levels: []
    property int lastLevelSeq: 0
    /// The newest level, eased: the orb's size.
    property real meter: 0
    readonly property int bars: 31
    /// Moves the idle shimmer and the "thinking" roll.
    property real wave: 0

    /// Bar `i`'s height, 0 to 1: the newest level in the middle, older ones spread
    /// out to both sides.
    function barLevel(i) {
        const mid = (bars - 1) / 2
        const d = Math.abs(i - mid)
        const fall = 1 - d / (mid + 1) * 0.55
        if (listening && heard) {
            const k = levels.length - 1 - Math.round(d)
            const l = k >= 0 ? levels[k] : 0
            return Math.max(0.06, Math.sqrt(l) * fall)
        }
        if (working) {
            // A gentle roll while Whisper and Claude get going.
            return 0.12 + 0.18 * (0.5 + 0.5 * Math.sin(wave * 1.3 - i * 0.45)) * fall
        }
        if (listening) {
            // Waiting for you: a slow breath, a little livelier with any sound.
            const l = levels.length > 0 ? levels[levels.length - 1] : 0
            return 0.07 + 0.06 * (0.5 + 0.5 * Math.sin(wave * 0.6 - d * 0.5)) + Math.sqrt(l) * 0.5 * fall
        }
        return 0.05
    }

    // ---- The window ---------------------------------------------------------
    // On-screen display: above fullscreen apps, and never takes the keyboard.
    type: PlasmaCore.Dialog.OnScreenDisplay
    flags: Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus
    location: Plasmoid.location
    visualParent: deckRoot ? deckRoot.compactRepresentationItem : null
    hideOnWindowDeactivate: false
    backgroundHints: PlasmaCore.Dialog.StandardBackground
    visible: false

    onVisibleChanged: if (!visible) hideTimer.stop()

    mainItem: Item {
        id: card
        implicitWidth: Kirigami.Units.gridUnit * 21
        implicitHeight: col.implicitHeight + Kirigami.Units.largeSpacing * 2
        width: implicitWidth
        height: implicitHeight

        Timer {
            interval: 50
            repeat: true
            running: overlay.visible
            onTriggered: {
                if (overlay.queue.length > 0) {
                    // Behind by more than a few frames: catch up two at a time.
                    const take = overlay.queue.length > 4 ? 2 : 1
                    const q = overlay.queue.slice()
                    const got = q.splice(0, take)
                    overlay.queue = q
                    let l = overlay.levels.concat(got)
                    if (l.length > overlay.bars) l = l.slice(l.length - overlay.bars)
                    overlay.levels = l
                    overlay.meter = got[got.length - 1]
                } else if (!overlay.listening) {
                    overlay.meter = overlay.meter * 0.8
                }
                if (overlay.motion) overlay.wave = (overlay.wave + 0.35) % (Math.PI * 200)
            }
        }

        Timer {
            id: hideTimer
            onTriggered: overlay.visible = false
        }

        // The entrance: settles in from slightly small, on the widget's curve.
        transformOrigin: Item.Top
        ParallelAnimation {
            id: enter
            NumberAnimation { target: card; property: "opacity"; from: overlay.motion ? 0 : 1; to: 1; duration: overlay.motion ? 260 : 0; easing.type: Easing.OutCubic }
            NumberAnimation { target: card; property: "scale"; from: overlay.motion ? 0.92 : 1; to: 1; duration: overlay.motion ? 420 : 0; easing.type: Easing.BezierSpline; easing.bezierCurve: [0.34, 1.32, 0.64, 1, 1, 1] }
        }

        ColumnLayout {
            id: col
            anchors.fill: parent
            anchors.margins: Kirigami.Units.largeSpacing
            spacing: Kirigami.Units.largeSpacing

            RowLayout {
                spacing: Kirigami.Units.largeSpacing
                Layout.fillWidth: true

                // The critter in a glowing orb that breathes with your voice.
                Item {
                    id: orb
                    readonly property real base: Kirigami.Units.gridUnit * 3.2
                    implicitWidth: base
                    implicitHeight: base
                    Layout.alignment: Qt.AlignVCenter

                    // A ripple leaving the orb while it waits for you to speak.
                    Rectangle {
                        anchors.centerIn: parent
                        width: orb.base
                        height: width
                        radius: width / 2
                        color: "transparent"
                        border.width: 2
                        border.color: overlay.glow
                        opacity: 0
                        visible: ripple.running
                        SequentialAnimation on scale {
                            id: ripple
                            running: overlay.visible && overlay.listening && !overlay.heard && overlay.motion
                            loops: Animation.Infinite
                            NumberAnimation { from: 0.85; to: 1.45; duration: 1400; easing.type: Easing.OutCubic }
                            PauseAnimation { duration: 200 }
                        }
                        SequentialAnimation on opacity {
                            running: ripple.running
                            loops: Animation.Infinite
                            NumberAnimation { from: 0.55; to: 0; duration: 1400; easing.type: Easing.OutCubic }
                            PauseAnimation { duration: 200 }
                        }
                    }
                    Rectangle {
                        anchors.centerIn: parent
                        width: orb.base * (0.86 + overlay.meter * 0.32)
                        height: width
                        radius: width / 2
                        color: Qt.rgba(overlay.glow.r, overlay.glow.g, overlay.glow.b, 0.10 + overlay.meter * 0.22)
                        border.width: 1
                        border.color: Qt.rgba(overlay.glow.r, overlay.glow.g, overlay.glow.b, 0.45)
                        Behavior on width { enabled: overlay.motion; NumberAnimation { duration: 90; easing.type: Easing.OutQuad } }
                        Behavior on color { Tint { quick: true } }
                    }
                    Critter {
                        anchors.centerIn: parent
                        px: Math.max(2, Math.round(orb.base / 22))
                        mood: overlay.listening ? (overlay.heard ? "typing" : "waving")
                            : overlay.working ? "thinking"
                            : overlay.finished ? "running"
                            : overlay.failed ? "resting" : "idle"
                        body: Plasmoid.configuration.claudeColoredGlyph ? overlay.claude : Kirigami.Theme.textColor
                        accent: overlay.glow
                        animated: true
                    }
                }

                ColumnLayout {
                    spacing: 2
                    Layout.fillWidth: true
                    Layout.alignment: Qt.AlignVCenter
                    PlasmaComponents3.Label {
                        text: overlay.listening ? (overlay.heard ? i18n("Listening…") : overlay.greeting)
                            : overlay.phase === "transcribing" ? i18n("Got it, one second…")
                            : overlay.phase === "starting" ? i18n("Starting a session…")
                            : overlay.finished ? i18n("On it!")
                            : overlay.failed ? (overlay.voice.message || i18n("Something went wrong"))
                            : ""
                        textFormat: Text.PlainText
                        font.weight: Font.DemiBold
                        font.pointSize: Kirigami.Theme.defaultFont.pointSize * 1.25
                        wrapMode: Text.Wrap
                        maximumLineCount: 2
                        elide: Text.ElideRight
                        Layout.fillWidth: true
                    }
                    PlasmaComponents3.Label {
                        text: overlay.listening ? i18n("Pause when you're done · %1 sends now", overlay.shortcut)
                            : overlay.phase === "transcribing" ? i18n("Turning your words into a prompt")
                            : (overlay.phase === "starting" || overlay.finished)
                                ? (overlay.voice.model ? i18n("New session in %1 · %2", overlay.voice.project, overlay.voice.model)
                                                       : i18n("New session in %1", overlay.voice.project))
                            : overlay.failed ? i18n("Press %1 to try again", overlay.shortcut)
                            : ""
                        textFormat: Text.PlainText
                        opacity: 0.7
                        wrapMode: Text.Wrap
                        Layout.fillWidth: true
                    }
                }

                PlasmaComponents3.ToolButton {
                    icon.name: overlay.finished ? "go-next-symbolic" : "dialog-close-symbolic"
                    display: PlasmaComponents3.AbstractButton.IconOnly
                    // Once the session is starting there is nothing left to cancel: it only closes
                    // the card.
                    text: overlay.finished ? i18n("Show the deck") : overlay.phase === "starting" ? i18n("Hide") : i18n("Cancel")
                    PlasmaComponents3.ToolTip.text: text
                    PlasmaComponents3.ToolTip.visible: hovered
                    Layout.alignment: Qt.AlignTop
                    onClicked: {
                        if (overlay.finished) {
                            // Straight to the new session: it opened in a tab of its own,
                            // behind whatever tab the deck was showing.
                            const sid = overlay.voice.sid || ""
                            overlay.deckRoot.run(sid.length > 0 ? "activate " + overlay.deckRoot.shellQuote(sid) : "toggle")
                        } else if (overlay.phase !== "starting" && (overlay.listening || overlay.working)) {
                            overlay.deckRoot.run("voice cancel")
                        } else if (overlay.phase === "starting") {
                            overlay.hidden = overlay.voice.started
                        }
                        overlay.visible = false
                    }
                }
            }

            // The voice wave: bars spreading out from the middle as you talk.
            Item {
                visible: !overlay.finished && !overlay.failed
                Layout.fillWidth: true
                implicitHeight: Kirigami.Units.gridUnit * 2.4

                Row {
                    id: barRow
                    anchors.centerIn: parent
                    spacing: Math.max(2, Math.round(Kirigami.Units.gridUnit * 0.18))
                    readonly property real barWidth: Math.max(3, Math.floor((parent.width - spacing * (overlay.bars - 1)) / overlay.bars))
                    Repeater {
                        model: overlay.bars
                        delegate: Rectangle {
                            required property int index
                            readonly property real mid: (overlay.bars - 1) / 2
                            width: barRow.barWidth
                            height: Math.max(width, overlay.barLevel(index) * Kirigami.Units.gridUnit * 2.4)
                            anchors.verticalCenter: parent.verticalCenter
                            radius: width / 2
                            color: overlay.glow
                            opacity: 1 - Math.abs(index - mid) / (mid + 1) * 0.6
                            Behavior on height { enabled: overlay.motion; NumberAnimation { duration: 80; easing.type: Easing.OutQuad } }
                        }
                    }
                }
            }

            // What you said, once Whisper has it.
            PlasmaComponents3.Label {
                visible: (overlay.voice.text || "").length > 0
                text: "“" + (overlay.voice.text || "") + "”"
                textFormat: Text.PlainText
                font.italic: true
                wrapMode: Text.Wrap
                maximumLineCount: 4
                elide: Text.ElideRight
                Layout.fillWidth: true
            }
        }
    }
}

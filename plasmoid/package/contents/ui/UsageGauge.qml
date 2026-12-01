/*
 * One usage limit on the island: a thin upright bar beside the popup button, filled
 * from the bottom with what is left, in the popup meters' colors (green from half
 * left, yellow under half, red under a fifth). Its track takes the same color, so
 * a limit that is used up still reads red with nothing in it. `horizontal` lays it
 * down, filled from the start (the island's tooltip).
 */
import QtQuick
import org.kde.kirigami as Kirigami

Rectangle {
    id: gauge

    /// One entry of Logic.usageMeters.
    required property var info
    property bool horizontal: false

    readonly property bool known: info.known === true
    readonly property bool darkTheme: Kirigami.ColorUtils.brightnessForColor(Kirigami.Theme.backgroundColor) === Kirigami.ColorUtils.Dark
    readonly property color yellow: darkTheme ? "#fdbc4b" : "#b58500"
    readonly property color tint: !known ? Kirigami.Theme.textColor
        : info.level === "out" || info.level === "low" ? Kirigami.Theme.negativeTextColor
        : info.level === "half" ? yellow
        : Kirigami.Theme.positiveTextColor

    radius: Math.min((horizontal ? height : width) / 2, 1)
    color: Qt.rgba(tint.r, tint.g, tint.b, known ? 0.25 : 0.15)
    Behavior on color { ColorAnimation { duration: Kirigami.Units.longDuration } }

    Rectangle {
        // Never a sliver too thin to see while anything at all is left.
        readonly property real share: !gauge.known || gauge.info.left <= 0 ? 0
            : Math.max(1, Math.round((gauge.horizontal ? parent.width : parent.height) * gauge.info.left / 100))
        anchors.bottom: parent.bottom
        anchors.left: parent.left
        width: gauge.horizontal ? share : parent.width
        height: gauge.horizontal ? parent.height : share
        radius: parent.radius
        color: gauge.tint
        Behavior on color { ColorAnimation { duration: Kirigami.Units.longDuration } }
        Behavior on width { NumberAnimation { duration: Kirigami.Units.longDuration; easing.type: Easing.OutCubic } }
        Behavior on height { NumberAnimation { duration: Kirigami.Units.longDuration; easing.type: Easing.OutCubic } }
    }
}

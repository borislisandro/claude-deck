/*
 * Color changes on the same curve as Glide: `Behavior on color { Tint {} }`.
 * State colors (a session turning from working to waiting) take the full length;
 * hover highlights use `quick`.
 */
import QtQuick
import org.kde.kirigami as Kirigami

ColorAnimation {
    property bool quick: false

    duration: Kirigami.Units.longDuration <= 1 ? 0
        : Math.round(Kirigami.Units.longDuration * (quick ? 0.75 : 1.5))
    easing.type: Easing.BezierSpline
    easing.bezierCurve: [0.22, 1, 0.36, 1, 1, 1]
}

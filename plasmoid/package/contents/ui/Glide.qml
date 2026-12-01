/*
 * The widget's one motion curve, for every number that moves: a quick start and a
 * long, soft settle, like a critically damped spring (the way Apple's interfaces
 * move). Use it as a Behavior's animation or on its own:
 *
 *     Behavior on width { Glide {} }
 *     Behavior on opacity { Glide { quick: true } }
 *     Behavior on scale { Glide { bouncy: true } }
 *
 * `quick` is for hover and press feedback, which should answer at once; `bouncy`
 * overshoots a hair before settling, for things that pop into place. Durations
 * follow Plasma's animation speed, and with animations turned off (Kirigami then
 * says 1 ms) it is over at once.
 */
import QtQuick
import org.kde.kirigami as Kirigami

NumberAnimation {
    /// Hover and press feedback: about half as long.
    property bool quick: false
    /// Overshoot slightly, then settle.
    property bool bouncy: false
    /// Scales the duration (1: the usual length).
    property real factor: 1

    duration: Kirigami.Units.longDuration <= 1 ? 0
        : Math.round(Kirigami.Units.longDuration * (quick ? 0.75 : 1.5) * factor)
    easing.type: Easing.BezierSpline
    // A spring with no bounce, or with a little (for pops).
    easing.bezierCurve: bouncy ? [0.34, 1.32, 0.64, 1, 1, 1] : [0.22, 1, 0.36, 1, 1, 1]
}

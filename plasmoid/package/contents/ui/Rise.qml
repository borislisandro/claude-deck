/*
 * The popup's entrance: its item starts a little off and slightly small, faded
 * out, and settles into place on the Glide curve. The cards use it, one after
 * another, when the popup opens. `play()` runs it. It takes Plasma's animation
 * speed, and with animations turned off it only makes sure the item is in place.
 */
import QtQuick
import org.kde.kirigami as Kirigami

Translate {
    id: rise

    /// The item to fade in (the one this transform is on).
    property Item target
    /// Waits this long (ms) before moving: set per item for a staggered entrance.
    property int delay: 0
    /// How far it starts from home, in px; negative starts above.
    property real distance: Kirigami.Units.gridUnit * 0.6

    function play() {
        anim.stop()
        if (!target) return
        if (Kirigami.Units.longDuration <= 1) {   // animations off (Kirigami then says 1 ms)
            rise.y = 0
            target.scale = 1
            target.opacity = 1
            return
        }
        // Set here, not in the animation, so not one frame shows it at home first.
        rise.y = rise.distance
        target.scale = 0.97
        target.opacity = 0
        anim.start()
    }

    property SequentialAnimation anim: SequentialAnimation {
        PauseAnimation { duration: rise.delay }
        ParallelAnimation {
            Glide {
                target: rise
                property: "y"
                to: 0
                factor: 1.3
            }
            Glide {
                target: rise.target
                property: "scale"
                to: 1
                factor: 1.3
            }
            // Readable before it has quite settled.
            Glide {
                target: rise.target
                property: "opacity"
                to: 1
                factor: 0.8
            }
        }
    }
}

/*
 * The island's tooltip: Plasma's own layout (the name, then what the sessions are
 * doing), and under it, once Claude has reported them, what is left of the usage
 * limits as two thin bars: the 5-hour one short, the weekly one full width, as on
 * the island itself. The figures are in the popup button's tooltip.
 */
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.components as PlasmaComponents3
import org.kde.kirigami as Kirigami

Item {
    id: tip

    required property var deckRoot
    readonly property var meters: deckRoot.usageMeters

    implicitWidth: col.implicitWidth + Kirigami.Units.largeSpacing * 2
    implicitHeight: col.implicitHeight + Kirigami.Units.largeSpacing * 2

    Kirigami.Theme.colorSet: Kirigami.Theme.Window
    Kirigami.Theme.inherit: false

    ColumnLayout {
        id: col
        anchors.centerIn: parent
        spacing: 0

        Kirigami.Heading {
            level: 3
            text: tip.deckRoot.toolTipMainText
            textFormat: Text.PlainText
        }

        PlasmaComponents3.Label {
            Layout.fillWidth: true
            Layout.maximumWidth: Kirigami.Units.gridUnit * 20
            wrapMode: Text.Wrap
            text: tip.deckRoot.toolTipSubText
            textFormat: Text.PlainText
            opacity: 0.75
            visible: text !== ""
        }

        Column {
            id: bars
            visible: tip.meters.length === 2
            Layout.fillWidth: true
            Layout.minimumWidth: Kirigami.Units.gridUnit * 6
            Layout.topMargin: Kirigami.Units.smallSpacing
            spacing: 3
            Repeater {
                model: bars.visible ? 2 : 0
                delegate: UsageGauge {
                    required property int index
                    info: tip.meters[index] || { known: false, reach: 1 }
                    horizontal: true
                    width: Math.round(bars.width * (info.reach || 1))
                    height: 3
                }
            }
        }
    }
}

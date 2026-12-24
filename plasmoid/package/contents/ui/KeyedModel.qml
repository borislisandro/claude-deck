/*
 * The model of a Repeater whose delegates belong to something (a session, a tab, a
 * pane) rather than to a place in the list. Give it the `keys` in order: what stays
 * keeps its delegate, wherever it moves, with what is typed in it, armed or being
 * dragged. (With a count for a model, number 2 is whatever is second by now.)
 */
import QtQuick
import "logic.js" as Logic

ListModel {
    id: model
    property var keys: []
    onKeysChanged: Logic.syncKeys(model, keys)
}

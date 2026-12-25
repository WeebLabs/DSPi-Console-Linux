import QtQuick 2.15
import QtQuick.Controls 2.15

// A popover in the style of the output limiter's: a dark rounded card with a
// soft layered shadow that fades and scales in. Esc or a click outside closes
// it. toggleUnder(item, x) opens it under `item`, kept inside the window, and
// closes it on the item's next click.
Popup {
    id: popup
    parent: Overlay.overlay
    padding: 12
    focus: true
    closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutside

    // The anchor's own click would reopen what its press just closed
    property real closedAt: 0
    onClosed: closedAt = Date.now()
    property Item anchor: null
    property real anchorX: 0

    function place() {
        if (!anchor || !parent) return
        var p = anchor.mapToItem(parent, anchorX, 0), h = implicitHeight
        x = Math.round(Math.max(6, Math.min(p.x, parent.width - width - 6)))
        var below = p.y + anchor.height + 6
        y = Math.round(below + h > parent.height - 6 ? Math.max(6, Math.min(below, parent.height - 6 - h)) : below)
    }
    function toggleUnder(item, atX) {
        if (opened || Date.now() - closedAt < 200) { close(); return }
        anchor = item
        anchorX = atX || 0
        place()
        open()
    }
    // Another page of the same popover may need more room
    onImplicitHeightChanged: if (visible) place()

    enter: Transition {
        ParallelAnimation {
            NumberAnimation { property: "opacity"; from: 0; to: 1; duration: 120; easing.type: Easing.OutCubic }
            NumberAnimation { property: "scale"; from: 0.97; to: 1; duration: 130; easing.type: Easing.OutCubic }
        }
    }
    exit: Transition { NumberAnimation { property: "opacity"; from: 1; to: 0; duration: 80 } }

    background: Item {
        Repeater {
            model: 6
            Rectangle {
                anchors.fill: parent
                anchors.margins: -(index + 1) * 2
                anchors.topMargin: -(index + 1) * 2 + 4
                radius: 12 + (index + 1) * 2
                color: "transparent"
                border.width: 2
                border.color: Qt.rgba(0, 0, 0, 0.10 - index * 0.015)
            }
        }
        Rectangle {
            anchors.fill: parent
            radius: 12
            color: MenuStyle.background
            border.color: MenuStyle.border
        }
    }
}

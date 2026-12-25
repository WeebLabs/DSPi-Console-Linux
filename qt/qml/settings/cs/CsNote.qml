import QtQuick 2.15
import "../../components"

// A line of explanation or warning inside a card, with an optional button
// (children) at its end.
Item {
    id: note
    property string text: ""
    property bool warning: false
    property int indent: 0
    default property alias button: slot.data
    width: parent ? parent.width : 400
    height: visible ? Math.max(label.height, slot.height) + 14 : 0
    visible: text !== ""
    Icon {
        id: mark
        visible: note.warning
        x: 14 + note.indent
        y: label.y + (Math.min(label.height, 16) - height) / 2
        name: "warning"
        size: 14
        color: "#ff9f0a"
    }
    Text {
        id: label
        textFormat: Text.PlainText
        x: note.warning ? mark.x + 20 : 14 + note.indent
        y: 7 + Math.max(0, (slot.height - height) / 2)
        width: parent.width - x - 14 - (slot.width > 0 ? slot.width + 12 : 0)
        wrapMode: Text.WordWrap
        text: note.text
        font.pixelSize: 11
        color: isMacOS ? (note.warning ? MacColors.orange : MacColors.secondaryLabel) : note.warning ? "#ff9f0a" : Qt.rgba(1, 1, 1, 0.5)
    }
    Item {
        id: slot
        anchors.right: parent.right
        anchors.rightMargin: 14
        anchors.verticalCenter: parent.verticalCenter
        width: childrenRect.width
        height: childrenRect.height
    }
}

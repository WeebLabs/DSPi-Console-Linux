import QtQuick 2.15
import "../components"

// The Wireless and Bluetooth status word in a tinted capsule (macOS: the
// pill's colour at 15 % behind .caption2 medium text). `tint` is the core's
// name: green, yellow, orange, red or secondary.
Rectangle {
    id: pill
    property string text: ""
    property string tint: "secondary"
    readonly property color c: tintColor(tint)
    function tintColor(t) {
        switch (t) {
        case "green": return isMacOS ? MacColors.green : "#32d74b"
        case "yellow": return isMacOS ? MacColors.yellow : "#ffd60a"
        case "orange": return isMacOS ? MacColors.orange : "#ff9f0a"
        case "red": return isMacOS ? MacColors.red : "#ff453a"
        default: return isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
        }
    }
    visible: text !== ""
    width: word.implicitWidth + 14
    height: 18
    radius: 9
    color: Qt.rgba(c.r, c.g, c.b, 0.15)
    Text {
        id: word
        textFormat: Text.PlainText
        anchors.centerIn: parent
        text: pill.text
        font.pixelSize: 11
        font.weight: Font.Medium
        color: pill.c
    }
}

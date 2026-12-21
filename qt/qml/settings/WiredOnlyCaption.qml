import QtQuick 2.15
import "../components"

// A card row saying the settings under it change over USB only (macOS
// WiredOnlyCaption: cable.connector and a .caption line). `text` replaces
// the line (the Wireless page's banner).
Item {
    id: cap
    property string text: "Connect over USB to change these settings."
    width: parent ? parent.width : 400
    height: Math.max(36, label.implicitHeight + 16)
    Icon {
        x: 14
        y: label.y + 1
        name: "cable"
        size: 14
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    }
    Text {
        id: label
        textFormat: Text.PlainText
        x: 36
        width: parent.width - 50
        anchors.verticalCenter: parent.verticalCenter
        wrapMode: Text.WordWrap
        text: cap.text
        font.pixelSize: 12
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)
    }
}

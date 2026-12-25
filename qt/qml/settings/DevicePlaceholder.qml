import QtQuick 2.15
import "../components"

// Fills a page that lives on the device while none is connected
Item {
    id: holder
    property string text: ""
    Column {
        anchors.centerIn: parent
        anchors.verticalCenterOffset: -20
        width: Math.min(320, parent.width - 48)
        spacing: 8
        Icon { anchors.horizontalCenter: parent.horizontalCenter; name: "cable"; size: 30; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.35) }
        Text {
            anchors.horizontalCenter: parent.horizontalCenter
            textFormat: Text.PlainText
            text: "No Device Connected"
            font.pixelSize: 13
            font.weight: Font.DemiBold
            color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.8)
        }
        Text {
            width: parent.width
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.WordWrap
            textFormat: Text.PlainText
            text: holder.text
            font.pixelSize: 12
            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
        }
    }
}

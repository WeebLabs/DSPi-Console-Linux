import QtQuick 2.15

// "Presets ⌄" link that opens a menu under itself
Item {
    id: link
    property string text: ""
    property var menu               // an ActionMenu, or a ChoiceMenu
    width: linkRow.width
    height: linkRow.height
    Row {
        id: linkRow
        spacing: 4
        Text {
            textFormat: Text.PlainText
            text: link.text
            font.pixelSize: 12
            color: isMacOS ? MacColors.label : linkMouse.containsMouse ? "white" : Qt.rgba(1, 1, 1, 0.75)
        }
        Icon { name: "chev-down"; size: 11; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.6); anchors.verticalCenter: parent.verticalCenter }
    }
    MouseArea {
        id: linkMouse
        anchors.fill: parent
        hoverEnabled: true
        enabled: link.enabled
        cursorShape: Qt.PointingHandCursor
        onClicked: link.menu.openAt(link, 0, link.height + 4)
    }
}

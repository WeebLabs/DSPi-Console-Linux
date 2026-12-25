import QtQuick 2.15
import QtQuick.Controls 2.15

// An outlined button for a status line or a caption: 24 px, 12 px text.
Rectangle {
    id: btn
    property string text: ""
    property string help: ""
    signal clicked()
    width: Math.max(56, label.implicitWidth + 22)
    height: 24
    radius: 7
    opacity: enabled ? 1 : 0.4
    color: isMacOS ? (mouse.pressed ? Qt.rgba(1, 1, 1, 0.36) : Qt.rgba(1, 1, 1, 0.25))
         : mouse.pressed ? Qt.rgba(1, 1, 1, 0.13) : mouse.containsMouse ? Qt.rgba(1, 1, 1, 0.07) : "transparent"
    border.color: isMacOS ? "transparent" : Qt.rgba(1, 1, 1, 0.18)
    Text {
        id: label
        textFormat: Text.PlainText
        anchors.centerIn: parent
        text: btn.text
        font.pixelSize: 12
        color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
    }
    MouseArea {
        id: mouse
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: btn.enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
        onClicked: btn.clicked()
    }
    ToolTip.visible: help !== "" && mouse.containsMouse
    ToolTip.delay: 600
    ToolTip.text: help
}

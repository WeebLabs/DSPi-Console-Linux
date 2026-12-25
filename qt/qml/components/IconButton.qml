import QtQuick 2.15
import QtQuick.Controls 2.15

// A small icon-only button: bare at rest, a soft rounded fill while hovered.
Rectangle {
    id: btn
    property string name: ""
    property int size: 14                // the icon
    property string help: ""
    property color iconColor: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)
    signal clicked()

    width: size + 10
    height: size + 8
    radius: 6
    color: isMacOS ? "transparent" : mouse.pressed ? Qt.rgba(1, 1, 1, 0.14) : mouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"

    Icon {
        anchors.centerIn: parent
        name: btn.name
        size: btn.size
        color: !isMacOS && mouse.containsMouse ? Qt.rgba(1, 1, 1, 0.9) : btn.iconColor
    }
    MouseArea {
        id: mouse
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: btn.clicked()
    }
    ToolTip.visible: help !== "" && mouse.containsMouse
    ToolTip.delay: 600
    ToolTip.text: help
}

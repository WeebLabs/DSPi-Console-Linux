import QtQuick 2.15
import QtQuick.Controls 2.15
import "../components"

// An AppButton that explains itself while it can't be used ("Available
// over USB only."): the hover sits outside the button, which a disabled
// button would switch off with itself.
Item {
    id: hb
    property string text: ""
    property bool primary: false
    property bool usable: true
    property string help: ""          // shown while not usable
    signal clicked()
    width: button.width
    height: 26
    AppButton {
        id: button
        height: parent.height
        text: hb.text
        primary: hb.primary
        enabled: hb.usable
        onClicked: hb.clicked()
    }
    MouseArea {
        id: hover
        anchors.fill: parent
        hoverEnabled: true
        acceptedButtons: Qt.NoButton
    }
    ToolTip.visible: !hb.usable && hb.help !== "" && hover.containsMouse
    ToolTip.delay: 400
    ToolTip.text: hb.help
}

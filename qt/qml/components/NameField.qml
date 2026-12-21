import QtQuick 2.15
import QtQuick.Controls 2.15

// A name typed into a Settings draft (macOS DraftNameField): an orange dot
// while the draft is unsaved, then a filled 190 px field with a placeholder
// and a clear button. Typing is filtered to what the device stores
// (printable ASCII, 31 characters); `edited` carries each change.
Row {
    id: nameField
    property string name: ""            // the draft or stored name
    property bool pending: false        // drafted, not saved yet
    property string placeholder: "Add a name"
    property string clearHelp: ""
    signal edited(string text)

    spacing: 10
    height: 24

    // "Not saved yet"
    Rectangle {
        width: 6; height: 6; radius: 3
        anchors.verticalCenter: parent.verticalCenter
        color: isMacOS ? MacColors.orange : "#ff9f0a"
        opacity: nameField.pending ? 1 : 0
        Behavior on opacity { NumberAnimation { duration: 120 } }
        MouseArea { id: dotHover; anchors.fill: parent; anchors.margins: -4; hoverEnabled: true; acceptedButtons: Qt.NoButton }
        ToolTip.visible: nameField.pending && dotHover.containsMouse
        ToolTip.delay: 500
        ToolTip.text: "Not saved yet"
    }

    Rectangle {
        id: box
        width: 190
        height: parent.height
        radius: 6
        color: input.activeFocus ? Qt.rgba(1, 1, 1, 0.09) : boxHover.containsMouse ? Qt.rgba(1, 1, 1, 0.07) : Qt.rgba(1, 1, 1, 0.05)
        border.width: 1
        border.color: input.activeFocus ? (isMacOS ? MacColors.keyboardFocusIndicator : Qt.rgba(0.04, 0.49, 1, 0.7)) : "transparent"
        Behavior on color { ColorAnimation { duration: 120 } }

        MouseArea {
            id: boxHover
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.IBeamCursor
            onPressed: { input.forceActiveFocus(); mouse.accepted = false }
        }

        TextInput {
            id: input
            x: 8
            width: parent.width - 8 - clear.width - 8
            anchors.verticalCenter: parent.verticalCenter
            text: nameField.name
            font.pixelSize: 13
            color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
            selectionColor: isMacOS ? MacColors.selectedControl : "#0a7cff"
            selectedTextColor: "white"
            selectByMouse: true
            clip: true
            maximumLength: 31
            onTextEdited: {
                var clean = bridge.sanitizeName(text)
                if (clean !== text) text = clean
                if (clean !== nameField.name) nameField.edited(clean)
            }
            Keys.onEscapePressed: focus = false
            // A rename from elsewhere, a revert or a device switch
            Connections {
                target: nameField
                function onNameChanged() { if (input.text !== nameField.name) input.text = nameField.name }
            }

            Text {
                textFormat: Text.PlainText
                visible: input.text === ""
                anchors.verticalCenter: parent.verticalCenter
                text: nameField.placeholder
                font: input.font
                color: isMacOS ? MacColors.placeholderText : Qt.rgba(1, 1, 1, 0.35)
            }
        }

        // Clear
        Item {
            id: clear
            width: 20
            height: parent.height
            anchors.right: parent.right
            anchors.rightMargin: 2
            visible: input.text !== ""
            Rectangle {
                anchors.centerIn: parent
                width: 14; height: 14; radius: 7
                color: clearMouse.pressed ? Qt.rgba(1, 1, 1, 0.45) : clearMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.35) : Qt.rgba(1, 1, 1, 0.25)
                Icon { anchors.centerIn: parent; name: "xmark"; size: 10; color: isMacOS ? MacColors.windowBackground : "#1e1e20" }
            }
            MouseArea {
                id: clearMouse
                anchors.fill: parent
                hoverEnabled: true
                onClicked: { input.text = ""; if (nameField.name !== "") nameField.edited("") }
            }
            ToolTip.visible: clearMouse.containsMouse && nameField.clearHelp !== ""
            ToolTip.delay: 500
            ToolTip.text: nameField.clearHelp
        }
    }
}

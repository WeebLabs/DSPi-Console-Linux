import QtQuick 2.15
import QtQuick.Controls 2.15

// A name that is stored on the device when the field is left (macOS
// CommitNameField): a filled 190 px field with a placeholder and a clear
// button. Typing is filtered to what the device stores (printable ASCII, 31
// characters); `committed` carries a changed name, trimmed. Esc puts the
// stored name back.
Rectangle {
    id: nameField
    property string name: ""            // the stored name
    property string placeholder: "Add a name"
    property string clearHelp: ""
    signal committed(string name)

    width: 190
    height: 24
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
        // What the edit started from, and the board it was typed for:
        // another one must not get it
        property string shown: ""
        property string serial: ""
        function begin() { shown = text; serial = bridge.selectedSerial }
        function store() {
            if (text !== shown && serial === bridge.selectedSerial) {
                var clean = text.trim()
                shown = text
                if (clean !== nameField.name) nameField.committed(clean)
            }
            text = nameField.name
            shown = text
        }
        onTextEdited: {
            var clean = bridge.sanitizeName(text)
            if (clean !== text) text = clean
        }
        onAccepted: store()
        onActiveFocusChanged: if (activeFocus) begin(); else store()
        Keys.onEscapePressed: { text = nameField.name; shown = text; focus = false }
        Component.onDestruction: if (activeFocus) store()
        // A rename from elsewhere, an undo or another device
        Connections {
            target: nameField
            function onNameChanged() { input.text = nameField.name; input.begin() }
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
            onClicked: { input.begin(); input.text = ""; input.store() }
        }
        ToolTip.visible: clearMouse.containsMouse && nameField.clearHelp !== ""
        ToolTip.delay: 500
        ToolTip.text: nameField.clearHelp
    }
}

import QtQuick 2.15
import QtQuick.Controls 2.15

// A filled one-line text field in NameField's style, for values that are
// committed when the edit ends (Return, or focus moving away) rather than
// per keystroke: `committed(text)` then. Esc puts the stored text back.
// `text` is the stored value; the field follows it while not being edited.
Rectangle {
    id: entry
    property string text: ""
    property string placeholder: ""
    property int maxLength: 63
    property var validator: null
    property int alignment: Text.AlignLeft
    signal committed(string text)

    implicitWidth: 190
    implicitHeight: 24
    radius: 6
    opacity: enabled ? 1 : 0.45
    color: input.activeFocus ? Qt.rgba(1, 1, 1, 0.09) : hover.containsMouse && enabled ? Qt.rgba(1, 1, 1, 0.07) : Qt.rgba(1, 1, 1, 0.05)
    border.width: 1
    border.color: input.activeFocus ? (isMacOS ? MacColors.keyboardFocusIndicator : Qt.rgba(0.04, 0.49, 1, 0.7)) : "transparent"
    Behavior on color { ColorAnimation { duration: 120 } }

    MouseArea {
        id: hover
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.IBeamCursor
        onPressed: { input.forceActiveFocus(); mouse.accepted = false }
    }

    TextInput {
        id: input
        x: 8
        width: parent.width - 16
        anchors.verticalCenter: parent.verticalCenter
        text: entry.text
        horizontalAlignment: entry.alignment
        font.pixelSize: 13
        color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
        selectionColor: isMacOS ? MacColors.selectedControl : "#0a7cff"
        selectedTextColor: "white"
        selectByMouse: true
        clip: true
        maximumLength: entry.maxLength
        validator: entry.validator
        readOnly: !entry.enabled
        property bool cancelled: false
        function commit() {
            if (!cancelled && text !== entry.text) entry.committed(text)
        }
        // Return, or focus leaving (TextFocusReleaser drops it on a click
        // elsewhere): a changed value is committed once; then the field
        // shows the stored value again (the owner may have turned it down)
        onAccepted: commit()
        onActiveFocusChanged: if (!activeFocus) { commit(); cancelled = false; text = entry.text }
        Keys.onEscapePressed: { cancelled = true; text = entry.text; focus = false }
        // A change from elsewhere
        Connections {
            target: entry
            function onTextChanged() { if (!input.activeFocus) input.text = entry.text }
        }

        Text {
            textFormat: Text.PlainText
            visible: input.text === "" && !input.activeFocus
            width: parent.width
            horizontalAlignment: entry.alignment
            anchors.verticalCenter: parent.verticalCenter
            text: entry.placeholder
            font: input.font
            elide: Text.ElideRight
            color: isMacOS ? MacColors.placeholderText : Qt.rgba(1, 1, 1, 0.35)
        }
    }
}

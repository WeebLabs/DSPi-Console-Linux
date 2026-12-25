import QtQuick 2.15
import QtQuick.Controls 2.15

// A filled one-line text field in NameField's style, for values that are
// committed when the edit ends (Return, or focus moving away) rather than
// per keystroke: `committed(text)` then. Esc puts the stored text back.
// With `commitPause` a short stop in typing commits too. `maxBytes` bounds
// what the device can store. `text` is the stored value; the field follows it while not being edited.
Rectangle {
    id: entry
    property string text: ""
    property string placeholder: ""
    property int maxLength: 63
    property int maxBytes: 0             // of UTF-8; 0 = no limit
    property int commitPause: 0          // ms; 0 = only when the edit ends
    property string tip: ""
    property var validator: null
    property int alignment: Text.AlignLeft
    property int fontSize: 13
    signal committed(string text)
    // Editing is over: committed, cancelled or left as it was
    signal editEnded()
    // Start typing, the whole text selected (an in-place rename)
    function beginEdit() { input.text = entry.text; input.forceActiveFocus(); input.selectAll() }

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
    ToolTip.text: tip
    ToolTip.visible: tip !== "" && hover.containsMouse && !input.activeFocus
    ToolTip.delay: 600
    Timer { id: pause; interval: entry.commitPause; onTriggered: input.commit() }

    TextInput {
        id: input
        x: entry.width < 100 ? 5 : 8
        width: parent.width - 2 * x
        anchors.verticalCenter: parent.verticalCenter
        text: entry.text
        horizontalAlignment: entry.alignment
        font.pixelSize: entry.fontSize
        color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
        selectionColor: isMacOS ? MacColors.selectedControl : "#0a7cff"
        selectedTextColor: "white"
        selectByMouse: true
        clip: true
        maximumLength: entry.maxLength
        validator: entry.validator
        readOnly: !entry.enabled
        property bool cancelled: false
        property string shown: ""        // the text the edit started from
        // Only what was typed is sent: text left as it was shown must not
        // write back a value that changed elsewhere meanwhile
        function commit() {
            if (cancelled || text === shown) return
            shown = text
            if (text !== entry.text) entry.committed(text)
        }
        function bytes(s) { return unescape(encodeURIComponent(s)).length }
        onTextEdited: {
            if (entry.maxBytes > 0 && bytes(text) > entry.maxBytes) {
                var cut = text
                while (bytes(cut) > entry.maxBytes) cut = cut.replace(/[\ud800-\udbff][\udc00-\udfff]$|[^]$/, "")
                text = cut
            }
            if (entry.commitPause > 0) pause.restart()
        }
        // Return, or focus leaving (TextFocusReleaser drops it on a click
        // elsewhere): a changed value is committed once; then the field
        // shows the stored value again (the owner may have turned it down)
        onAccepted: commit()
        onActiveFocusChanged: {
            if (activeFocus) { shown = text; return }
            pause.stop()
            commit()
            cancelled = false
            text = entry.text
            entry.editEnded()
        }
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

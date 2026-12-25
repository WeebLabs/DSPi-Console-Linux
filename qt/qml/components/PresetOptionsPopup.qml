import QtQuick 2.15

// What the active preset brings back besides its sound (macOS PresetOptionsView).
PopoverWindow {
    id: popup
    property string presetTitle: ""
    signal saveRequested()
    contentWidth: 320
    contentHeight: body.height + 28

    component Option: Item {
        id: option
        property string text: ""
        property string detail: ""
        property int bit: 0
        readonly property bool ticked: (deviceSaving.recall & bit) !== 0
        width: parent ? parent.width : 292
        height: Math.max(24, labels.height + 6)
        Rectangle {
            id: box
            y: 4
            width: 16; height: 16; radius: 4
            color: option.ticked ? (isMacOS ? MacColors.checkboxOn : "#0a7cff") : Qt.rgba(1, 1, 1, isMacOS ? 0.21 : mouse.containsMouse ? 0.14 : 0.06)
            border.color: option.ticked ? color : Qt.rgba(1, 1, 1, isMacOS ? 0.21 : 0.25)
            Icon { anchors.centerIn: parent; visible: option.ticked; name: "check"; size: 13; color: "white" }
        }
        Column {
            id: labels
            x: 25; y: 3
            width: parent.width - 25
            spacing: 1
            Text { textFormat: Text.PlainText; text: option.text; font.pixelSize: 13; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9) }
            Text {
                textFormat: Text.PlainText
                visible: option.detail !== ""
                width: parent.width
                wrapMode: Text.WordWrap
                text: option.detail
                font.pixelSize: 11
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
        }
        MouseArea {
            id: mouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: deviceSaving.setRecall(option.bit, !option.ticked)
        }
    }

    Column {
        id: body
        x: 14; y: 14
        width: parent.width - 28
        spacing: 12
        Column {
            width: parent.width
            spacing: 2
            Text { textFormat: Text.PlainText; text: "Preset Options"; font.pixelSize: 13; font.weight: Font.DemiBold; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9) }
            Text {
                textFormat: Text.PlainText
                width: parent.width
                wrapMode: Text.WordWrap
                text: "What \"" + popup.presetTitle + "\" brings back besides its sound. Whatever is off stays as it is when you load it."
                font.pixelSize: 11
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
        }
        Column {
            width: parent.width
            spacing: 2
            Option { text: "Input"; bit: 1 }
            Option { text: "Listening volume"; bit: 2 }
            Option { text: "Master volume"; bit: 4 }
            Option {
                text: "Wiring"
                bit: 8
                detail: ticked ? "Changes to pins, output types and inputs belong to this preset. Turning this off goes back to the device's wiring at once."
                               : "Pins, output types and inputs. The preset starts with a copy of what is in use now."
            }
        }
        Rectangle { visible: bridge.presetDirty; width: parent.width; height: 1; color: isMacOS ? MacColors.separator : MenuStyle.separator }
        Item {
            visible: bridge.presetDirty
            width: parent.width
            height: 24
            Text {
                textFormat: Text.PlainText
                anchors.verticalCenter: parent.verticalCenter
                text: "Stored when you save the preset."
                font.pixelSize: 11
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
            SmallButton { anchors.right: parent.right; text: "Save Preset"; onClicked: { popup.close(); popup.saveRequested() } }
        }
    }
}

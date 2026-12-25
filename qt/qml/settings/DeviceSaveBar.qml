import QtQuick 2.15
import QtQuick.Controls 2.15
import "../components"

// The foot of the Settings pages that are stored on the device (macOS
// DeviceSaveBar): what it is doing about the changes, a way back, and a way
// not to wait.
Rectangle {
    id: bar
    // False on pages whose edits have no undo step: the button would take
    // back an earlier edit made on another page
    property bool offersUndo: true
    // A page whose changes the active preset holds when it has its own wiring
    property bool wiringPage: false
    property string presetTitle: ""
    signal savePresetRequested()

    readonly property bool showsWiring: wiringPage && bridge.saving.presetWiring === true
    SaveStatus { id: status }

    height: rows.height
    clip: true
    Behavior on height { NumberAnimation { duration: 180; easing.type: Easing.OutCubic } }
    color: isMacOS ? "#242424" : "#242426"

    component Hairline: Rectangle { width: bar.width; height: 1; color: isMacOS ? MacColors.opacity(MacColors.label, 0.08) : Qt.rgba(1, 1, 1, 0.08) }
    component Padded: Column {
        width: bar.width
        default property alias content: slot.data
        Hairline {}
        Item { id: slot; x: 20; width: parent.width - 36; height: childrenRect.height + 16 }
    }

    Column {
        id: rows
        width: parent.width
        Padded {
            visible: bar.showsWiring
            StatusNote {
                y: 8
                width: parent.width
                icon: "cable"
                title: "\"" + bar.presetTitle + "\" uses its own wiring"
                detail: "Pin, output and input changes are saved with the preset."
                SmallButton { visible: bridge.presetDirty; text: "Save Preset"; onClicked: bar.savePresetRequested() }
            }
        }
        Padded {
            visible: status.temporary
            TemporaryChangesRow { y: 8; width: parent.width }
        }
        Hairline {}
        Item {
            x: 20
            width: parent.width - 36
            // The buttons come and go; the bar keeps its height
            height: Math.max(24, labels.height) + 16
            Icon {
                id: mark
                anchors.verticalCenter: labels.verticalCenter
                width: 16; height: 16
                name: status.supported ? status.icon : "warning"
                size: 14
                color: status.failed || !status.supported ? (isMacOS ? MacColors.orange : "#ff9f0a")
                     : isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
            }
            Column {
                id: labels
                x: 24
                width: Math.min(implicitWidth, parent.width - 24 - buttons.width - 12)
                anchors.verticalCenter: parent.verticalCenter
                spacing: 1
                Text {
                    id: title
                    textFormat: Text.PlainText
                    text: !status.supported ? "Update the firmware to have the device save its settings"
                        : bar.showsWiring && status.saved ? "Device settings saved" : status.title
                    font.pixelSize: 12
                    color: !status.supported ? (isMacOS ? MacColors.orange : "#ff9f0a")
                         : isMacOS ? (status.saved ? MacColors.secondaryLabel : MacColors.label) : Qt.rgba(1, 1, 1, status.saved ? 0.55 : 0.9)
                }
                Text {
                    textFormat: Text.PlainText
                    visible: status.failed
                    width: bar.width - 60 - buttons.width - 12
                    wrapMode: Text.WordWrap
                    text: status.detail
                    font.pixelSize: 11
                    color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                }
            }
            MouseArea { id: hover; anchors.fill: labels; hoverEnabled: true; acceptedButtons: Qt.NoButton }
            ToolTip.visible: hover.containsMouse && status.supported && !status.failed && !(bar.showsWiring && status.saved)
            ToolTip.delay: 600
            ToolTip.text: status.detail
            Row {
                id: buttons
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                spacing: 8
                Spinner { visible: deviceSaving.undoing; size: 14; anchors.verticalCenter: parent.verticalCenter }
                SmallButton {
                    visible: bar.offersUndo && deviceSaving.hasUndo
                    enabled: deviceSaving.canUndo
                    text: "Undo"
                    help: "Put back the last change to the " + deviceSaving.undoSubject
                    onClicked: deviceSaving.undo()
                }
                SmallButton {
                    visible: status.canSaveNow
                    text: status.saveText
                    help: status.saveHelp
                    onClicked: deviceSaving.saveNow()
                }
            }
        }
    }
}

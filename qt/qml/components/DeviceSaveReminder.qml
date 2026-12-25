import QtQuick 2.15
import QtQuick.Controls 2.15

// The main window's reminder (macOS DeviceSaveReminder): only for what would
// be lost with the power off and what went wrong. Click for the details.
Item {
    id: reminder
    property bool allowed: true
    SaveStatus { id: status }
    readonly property bool detailShown: popover.visible

    readonly property string text: status.failed ? "Not saved" : status.temporary ? "Temporary change"
                                 : status.waitsForSilence ? "Not saved yet" : ""
    readonly property string icon: status.failed ? "warning"
                                 : status.temporary ? (bridge.saving.temporaryByAutomation ? "bolt" : "dial") : "clock"
    readonly property bool active: allowed && bridge.connected && text !== ""
    // What it said keeps showing while it fades
    property string shownText: ""
    property string shownIcon: ""
    onTextChanged: if (text !== "") { shownText = text; shownIcon = icon }
    onIconChanged: if (text !== "") shownIcon = icon
    Component.onCompleted: { shownText = text; shownIcon = icon }

    width: line.width + 12
    height: 22
    visible: opacity > 0
    opacity: active ? 1 : 0
    Behavior on opacity { NumberAnimation { duration: 200; easing.type: Easing.InOutQuad } }

    Rectangle {
        anchors.fill: parent
        radius: 6
        color: isMacOS ? "transparent" : mouse.pressed ? Qt.rgba(1, 1, 1, 0.13) : mouse.containsMouse || popover.visible ? Qt.rgba(1, 1, 1, 0.07) : "transparent"
    }
    Row {
        id: line
        anchors.centerIn: parent
        spacing: 5
        readonly property color tint: status.failed ? (isMacOS ? MacColors.orange : "#ff9f0a") : isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)
        Icon { anchors.verticalCenter: parent.verticalCenter; name: reminder.shownIcon; size: 12; color: line.tint }
        Text { textFormat: Text.PlainText; anchors.verticalCenter: parent.verticalCenter; text: reminder.shownText; font.pixelSize: 11; color: line.tint }
    }
    MouseArea {
        id: mouse
        anchors.fill: parent
        enabled: reminder.active
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: popover.toggleBelow(reminder)
    }
    ToolTip.visible: mouse.containsMouse && !popover.visible
    ToolTip.delay: 600
    ToolTip.text: "Show details"

    PopoverWindow {
        id: popover
        contentWidth: 340
        contentHeight: body.height + 28
        // Nothing left to tell
        readonly property bool empty: !status.canSaveNow && !status.temporary
        onEmptyChanged: if (empty && visible) close()
        Column {
            id: body
            x: 14; y: 14
            width: parent.width - 28
            spacing: 12
            StatusNote {
                visible: status.canSaveNow
                width: parent.width
                icon: status.icon
                iconColor: status.failed ? (isMacOS ? MacColors.orange : "#ff9f0a") : isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
                title: status.title
                detail: status.detail
                SmallButton { text: status.saveText; help: status.saveHelp; onClicked: { deviceSaving.saveNow(); popover.close() } }
            }
            Rectangle {
                visible: status.canSaveNow && status.temporary
                width: parent.width
                height: 1
                color: isMacOS ? MacColors.separator : MenuStyle.separator
            }
            TemporaryChangesRow { visible: status.temporary; width: parent.width }
        }
    }
}

import QtQuick 2.15
import QtQuick.Controls 2.15

// The link control above the graph of a channel page: whether the channel is
// linked, and the way in to change it (macOS ChannelLinkControl).
Rectangle {
    id: btn
    property int channel: -1
    readonly property var status: { channelLinks.revision; return channelLinks.status(channel) }
    readonly property bool linked: !!status.linked

    width: row.width + 14
    height: 22
    radius: 5
    enabled: bridge.connected
    opacity: enabled ? 1 : 0.4
    color: isMacOS ? (mouse.containsMouse || panel.opened ? MacColors.opacity(MacColors.label, 0.1) : "transparent")
                   : mouse.pressed ? Qt.rgba(1, 1, 1, 0.13) : mouse.containsMouse || panel.opened ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
    onChannelChanged: panel.close()

    Row {
        id: row
        x: 7
        anchors.verticalCenter: parent.verticalCenter
        spacing: 5
        Icon {
            anchors.verticalCenter: parent.verticalCenter
            name: "link"
            size: 14
            color: isMacOS ? (!btn.linked ? MacColors.secondaryLabel : btn.status.mismatched ? MacColors.orange : MacColors.accent)
                           : !btn.linked ? Qt.rgba(1, 1, 1, 0.55) : btn.status.mismatched ? "#ff9f0a" : "#3a96ff"
        }
        Text {
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: btn.linked ? "Linked" : "Link"
            font.pixelSize: 12
            color: isMacOS ? (btn.linked || mouse.containsMouse || panel.opened ? MacColors.label : MacColors.secondaryLabel)
                           : btn.linked || mouse.containsMouse || panel.opened ? Qt.rgba(1, 1, 1, 0.9) : Qt.rgba(1, 1, 1, 0.6)
        }
        Icon {
            anchors.verticalCenter: parent.verticalCenter
            name: "chev-down"
            size: 10
            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
        }
    }
    MouseArea {
        id: mouse
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: panel.toggleUnder(btn)
    }
    ToolTip.visible: mouse.containsMouse && !panel.opened
    ToolTip.delay: 600
    ToolTip.text: btn.status.tip || ""

    function openPanel() { panel.toggleUnder(btn) }
    property alias panel: panel

    CardPopup {
        id: panel
        width: 260
        onAboutToShow: content.reset()
        contentItem: ChannelLinkPanel {
            id: content
            channel: btn.channel
            onDone: panel.close()
        }
    }
}

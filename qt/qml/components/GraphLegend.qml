import QtQuick 2.15
import QtQuick.Controls 2.15

// Channel pills that show or hide curves: the main window's visibility, or
// (follow false) a list of its own, changed through `toggled`.
Item {
    id: legendRoot
    // As many rows as the pills need
    implicitHeight: Math.max(36, flow.implicitHeight + 14)
    height: implicitHeight
    property int leftPadding: 0
    property bool follow: true
    property var shown: []
    signal toggled(int channel)

    property int rev: 0
    Connections { target: bridge; function onMagnitudesChanged() { legendRoot.rev++ } }
    function isVisible(ch) { rev; return follow ? bridge.channelVisible(ch) : shown.indexOf(ch) >= 0 }

    // The live inputs and enabled outputs; the list is replaced only when it
    // or a name changes
    property var channels: []
    function refresh() {
        var l = [], i
        for (i = 0; i < bridge.liveInputCount(); i++) l.push(bridge.inputAppId(i))
        for (i = 0; i < bridge.numOutputChannels; i++) if (bridge.outputEnabled(i)) l.push(i + 2)
        l = l.map(function (ch) { return { ch: ch, label: bridge.channelDescriptor(ch), color: String(bridge.channelColor(ch)) } })
        if (JSON.stringify(l) !== JSON.stringify(channels)) channels = l
    }
    Component.onCompleted: refresh()
    Connections { target: bridge; function onStateChanged() { if (legendRoot.visible) legendRoot.refresh() }
                  function onDefaultVisibilityReset() { if (legendRoot.visible) legendRoot.refresh() } }
    onVisibleChanged: if (visible) refresh()

    Flow {
        id: flow
        x: legendRoot.leftPadding
        width: parent.width - 2 * legendRoot.leftPadding
        anchors.verticalCenter: parent.verticalCenter
        spacing: 8
        Repeater {
            model: legendRoot.channels
            LegendPill {
                eqChannel: modelData.ch
                label: modelData.label
                pillColor: modelData.color
            }
        }
    }

    component LegendPill: Rectangle {
        property int eqChannel: 0
        property string label: ""
        property string pillColor: "#FFFFFF"
        property color parsedColor: pillColor

        width: pillRow.width + 16
        height: 22
        radius: 100
        color: {
            var isVis = legendRoot.isVisible(eqChannel)
            return isMacOS ? (isVis ? Qt.rgba(parsedColor.r, parsedColor.g, parsedColor.b, 0.15) : MacColors.opacity(MacColors.gray, 0.1)) : isVis ? Qt.rgba(parsedColor.r, parsedColor.g, parsedColor.b, pillMouse.containsMouse ? 0.28 : 0.15) : Qt.rgba(0.5, 0.5, 0.5, pillMouse.containsMouse ? 0.25 : 0.1)
        }
        border.color: {
            var isVis = legendRoot.isVisible(eqChannel)
            return isVis ? Qt.rgba(parsedColor.r, parsedColor.g, parsedColor.b, 0.5) : "transparent"
        }
        border.width: 1

        Row {
            id: pillRow
            anchors.centerIn: parent
            spacing: 6

            Rectangle {
                width: 6; height: 6; radius: 3
                color: {
                    var isVis = legendRoot.isVisible(eqChannel)
                    return isMacOS ? (isVis ? pillColor : MacColors.opacity(MacColors.gray, 0.5)) : isVis ? pillColor : Qt.rgba(0.5, 0.5, 0.5, 0.5)
                }
                anchors.verticalCenter: parent.verticalCenter
            }

            Text {
                textFormat: Text.PlainText
                text: label
                font.pixelSize: 10
                font.weight: Font.Bold
                color: isMacOS ? (legendRoot.isVisible(eqChannel) ? MacColors.label : MacColors.secondaryLabel) : legendRoot.isVisible(eqChannel) ? "white" : Qt.rgba(1, 1, 1, 0.5)
                anchors.verticalCenter: parent.verticalCenter
            }
        }

        MouseArea {
            id: pillMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: {
                if (legendRoot.follow) bridge.setChannelVisible(eqChannel, !bridge.channelVisible(eqChannel))
                else legendRoot.toggled(eqChannel)
            }
        }
    }
}

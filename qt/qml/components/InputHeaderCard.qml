import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15

// Header card of an input channel page, laid out as on the macOS Console:
// Preamp slider and value | Clear PEQ, separated by a divider.
Rectangle {
    id: card
    height: 60
    radius: 10
    // Same surface as the band list below it
    color: isMacOS ? MacColors.opacity(MacColors.controlBackground, 0.6) : nativeAltBaseColor
    border.color: isMacOS ? MacColors.opacity(MacColors.gray, 0.2) : Qt.rgba(1, 1, 1, 0.1)
    border.width: 1

    property int channelId: 0
    readonly property int inputIndex: inputOfApp(channelId)
    // Clearing reaches the channels linked with this one as well
    readonly property bool linked: { channelLinks.revision; return !!channelLinks.status(channelId).sharesEq }
    property real preampDB: bridge.inputPreampDB(inputIndex)

    // App id -> input index (0,1 then 11..16 -> 2..7)
    function inputOfApp(id) { return id < 2 ? id : id - 9 }

    function refresh() {
        if (!preampSlider.pressed) preampDB = bridge.inputPreampDB(inputOfApp(channelId))
    }
    // refresh() ends the bindings above, so a switch to another input re-reads
    onChannelIdChanged: refresh()

    Connections {
        target: bridge
        function onStateChanged() { card.refresh() }
        function onStatusChanged() { card.refresh() }
    }

    // Outlined button
    component CardButton: Rectangle {
        id: cb
        property string text: ""
        property string tip: ""
        signal clicked()
        implicitWidth: cbText.implicitWidth + 28
        implicitHeight: 32
        radius: 8
        color: isMacOS ? "transparent" : cbMouse.pressed ? Qt.rgba(1, 1, 1, 0.12) : cbMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.07) : "transparent"
        border.width: 1
        border.color: isMacOS ? MacColors.opacity(MacColors.gray, 0.3) : Qt.rgba(1, 1, 1, 0.18)
        Text {
            id: cbText
            textFormat: Text.PlainText
            anchors.centerIn: parent
            text: cb.text
            font.pixelSize: 14
            color: isMacOS ? MacColors.secondaryLabel : "#cccccc"   // Windows Console secondary text
        }
        MouseArea {
            id: cbMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: cb.clicked()
        }
        ToolTip.visible: cbMouse.containsMouse
        ToolTip.delay: 600
        ToolTip.text: cb.tip
    }

    component Divider: Rectangle {
        Layout.fillHeight: true
        Layout.preferredWidth: 1
        color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.08)
    }

    RowLayout {
        anchors.fill: parent
        spacing: 0

        // ── Preamp ──
        RowLayout {
            Layout.fillWidth: true
            Layout.leftMargin: 22
            Layout.rightMargin: 18
            Layout.alignment: Qt.AlignVCenter
            spacing: 16

            Text {
                text: "Preamp"
                font.pixelSize: 13
                font.weight: Font.DemiBold
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)
            }
            StyledSlider {
                id: preampSlider
                Layout.fillWidth: true
                from: -60; to: bridge.preampMaxDB     // +18 dB on RP2040, +24 on RP2350
                stepSize: 0.1
                value: preampDB
                // Value follows the drag; the device gets live updates. A
                // press that didn't move commits nothing, so a value set
                // outside the slider's range elsewhere stays as it is
                property bool dragged: false
                // Alt, held as the slider is grabbed: this input alone, not
                // those linked with it
                property bool alone: false
                onMoved: { dragged = true; preampDB = value; preampLive.push(value) }
                onPressedChanged: if (pressed) {
                    alone = channelLinks.soloHeld()
                } else {
                    preampLive.cancel()
                    if (dragged) bridge.setInputPreamp(inputIndex, value, false, alone)
                    dragged = false
                }
                Throttle { id: preampLive; onFire: bridge.setInputPreamp(inputIndex, value, true, preampSlider.alone) }
                // Right-click resets to 0 dB
                MouseArea {
                    anchors.fill: parent
                    acceptedButtons: Qt.RightButton
                    onClicked: bridge.setInputPreamp(inputIndex, 0)
                }
            }
            ValueField {
                fieldWidth: 58
                height: 24
                value: preampDB
                suffix: "dB"
                decimals: 1
                minValue: -60
                maxValue: bridge.preampMaxDB
                onValueEdited: bridge.setInputPreamp(inputIndex, newValue)
            }
        }

        Divider {}

        // ── Clear PEQ ──
        CardButton {
            Layout.alignment: Qt.AlignVCenter
            Layout.leftMargin: 14
            Layout.rightMargin: 14
            text: "Clear PEQ"
            tip: linked ? "Reset the PEQ bands of this input and of the channels linked with it"
                        : "Reset all PEQ bands on this input"
            onClicked: bridge.clearPeq(channelId)
        }
    }
}

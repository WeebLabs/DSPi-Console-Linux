import QtQuick 2.15
import QtQuick.Controls 2.15

Item {
    id: cardRoot

    property bool isStereo: false
    property int leftChannel: 0
    property int rightChannel: -1
    property string leftName: ""
    property string rightName: ""
    property string leftColor: "#FFFFFF"
    property string rightColor: "#FFFFFF"
    property color parsedLeftColor: leftColor
    property color parsedRightColor: rightColor
    property string leftDescriptor: ""
    property string rightDescriptor: ""
    // Output cards show each channel's delay (ms); -1 hides it
    property real leftDelay: -1
    property real rightDelay: -1
    // The layout gear shows at the header's right end: the readout under it moves aside
    property bool gearVisible: false
    readonly property real gearSlot: gearVisible ? 18 : 0

    property int bandCount: 10
    // The owner bumps this when the device state changes: the rows re-read
    property int revision: 0
    function ft(ch, b) { revision; return bridge.filterType(ch, b) }
    function ff(ch, b) { revision; return bridge.filterFreq(ch, b) }
    function fg(ch, b) { revision; return bridge.filterGain(ch, b) }
    function fq(ch, b) { revision; return bridge.filterQ(ch, b) }
    // Whole ms as before; a fractional delay shows its decimals (up to 4)
    function delayText(ms) { return String(Math.round(ms * 10000) / 10000) }
    height: 32 + 1 + (bandCount * 24)

    // A narrow card (2 or 3 per row in a small window) leaves out the units,
    // then the Q, then the gain, so that the values never run into the type
    TextMetrics { id: digit; font.pixelSize: 10; font.family: root.monoFont; text: "0" }
    readonly property real valueRoom: (isStereo ? (width - 36) / 2 : width - 36) - 24
    readonly property bool compact: valueRoom - 20 < 15 * digit.advanceWidth + 52   // "10000 Hz -12.5 dB 0.707 Q"
    readonly property bool showsQ: !compact || valueRoom - 8 >= 15 * digit.advanceWidth + 16
    readonly property bool showsGain: !compact || valueRoom - 8 >= 10 * digit.advanceWidth + 8

    component Num: Text {
        textFormat: Text.PlainText
        font.pixelSize: 10
        font.family: root.monoFont
        color: isMacOS ? MacColors.opacity(MacColors.label, 0.8) : Qt.rgba(1, 1, 1, 0.7)
    }
    component Unit: Text {
        textFormat: Text.PlainText
        font.pixelSize: 9
        color: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, 0.7) : Qt.rgba(1, 1, 1, 0.45)
    }
    // An active band's frequency, the gain of a type that has one, and the Q
    // of a peaking band; a dash for an off band
    component BandValues: Row {
        property int type: 0
        property real freq: 0
        property real gain: 0
        property real q: 0
        readonly property bool hasGain: cardRoot.showsGain && [1, 2, 3, 9, 10].indexOf(type) >= 0
        readonly property bool hasQ: cardRoot.showsQ && type === 1
        function trimmed(v, decimals) { return String(Number(v.toFixed(decimals))) }
        spacing: 2
        Num { visible: type <= 0; text: "—"; color: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, 0.2) : Qt.rgba(1, 1, 1, 0.2) }
        Num { id: num; visible: type > 0; text: freq.toFixed(0) }
        Unit { visible: type > 0 && !cardRoot.compact; text: "Hz"; anchors.baseline: num.baseline }
        Item { visible: hasGain; width: 4; height: 1 }
        Num { visible: hasGain; text: (gain > 0 ? "+" : "") + trimmed(gain, 2) }
        Unit { visible: hasGain && !cardRoot.compact; text: "dB"; anchors.baseline: num.baseline }
        Item { visible: hasQ; width: 4; height: 1 }
        Num { visible: hasQ; text: trimmed(q, 3) }
        Unit { visible: hasQ && !cardRoot.compact; text: "Q"; anchors.baseline: num.baseline }
    }

    // An off band shows a dash, as on macOS
    readonly property var typeShort: ["–", "PK", "LS", "HS", "HC", "LC", "NO", "AP", "AP1", "LS1", "HS1", "LT", "HC1", "LC1"]

    // Gradient border (left color → right color for stereo, single color for mono)
    Rectangle {
        id: borderRect
        anchors.fill: parent
        radius: 10
        color: "transparent"

        // Gradient fill that acts as the border
        Rectangle {
            anchors.fill: parent
            radius: 10
            gradient: Gradient {
                orientation: Gradient.Horizontal
                GradientStop { position: 0.0; color: Qt.rgba(parsedLeftColor.r, parsedLeftColor.g, parsedLeftColor.b, 0.3) }
                GradientStop { position: 0.4; color: Qt.rgba(parsedLeftColor.r, parsedLeftColor.g, parsedLeftColor.b, 0.3) }
                GradientStop { position: 0.6; color: isStereo ? Qt.rgba(parsedRightColor.r, parsedRightColor.g, parsedRightColor.b, 0.3) : Qt.rgba(parsedLeftColor.r, parsedLeftColor.g, parsedLeftColor.b, 0.3) }
                GradientStop { position: 1.0; color: isStereo ? Qt.rgba(parsedRightColor.r, parsedRightColor.g, parsedRightColor.b, 0.3) : Qt.rgba(parsedLeftColor.r, parsedLeftColor.g, parsedLeftColor.b, 0.3) }
            }
        }

        // Inner fill (opaque, covers everything except 1px gradient border)
        Rectangle {
            anchors.fill: parent
            anchors.margins: 1
            radius: 9
            color: isMacOS ? Qt.tint(MacColors.mainContentOpaque, MacColors.opacity(MacColors.controlBackground, 0.6)) : nativeAltBaseColor
        }
    }

    Column {
        anchors.fill: parent
        spacing: 0

        // Header
        Rectangle {
            width: parent.width
            height: 32
            color: Qt.rgba(1, 1, 1, 0.01)
            radius: 10

            Row {
                anchors.fill: parent
                anchors.margins: 8
                spacing: 8

                // Left channel header
                Row {
                    id: leftHead
                    spacing: 6
                    width: isStereo ? parent.width / 2 - 4 : parent.width
                    anchors.verticalCenter: parent.verticalCenter

                    Rectangle {
                        width: 6; height: 6; radius: 3
                        color: leftColor
                        anchors.verticalCenter: parent.verticalCenter
                    }
                    Text {
                        textFormat: Text.PlainText
                        text: leftName
                        // Leaves room for the descriptor and the delay readout
                        elide: Text.ElideRight
                        width: Math.max(16, Math.min(implicitWidth, leftHead.width - 12 - 3 * leftHead.spacing - leftTag.width
                                                     - (leftDelayText.visible ? leftDelayText.width : 0) - (isStereo ? 0 : cardRoot.gearSlot)))
                        font.pixelSize: 11
                        font.weight: Font.Bold
                        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.7)
                        anchors.verticalCenter: parent.verticalCenter
                    }
                    Text {
                        id: leftTag
                        textFormat: Text.PlainText
                        text: leftDescriptor
                        font.pixelSize: 8
                        font.weight: Font.Bold
                        color: Qt.rgba(parsedLeftColor.r, parsedLeftColor.g, parsedLeftColor.b, 0.8)
                        anchors.verticalCenter: parent.verticalCenter
                    }
                }

                // Divider (stereo only)
                Rectangle {
                    visible: isStereo
                    width: 1
                    height: parent.height
                    color: isMacOS ? MacColors.separator : Qt.rgba(0.5, 0.5, 0.5, 0.1)
                    anchors.verticalCenter: parent.verticalCenter
                }

                // Right channel header (stereo only)
                Row {
                    id: rightHead
                    visible: isStereo
                    spacing: 6
                    width: parent.width / 2 - 4
                    anchors.verticalCenter: parent.verticalCenter

                    Rectangle {
                        width: 6; height: 6; radius: 3
                        color: rightColor
                        anchors.verticalCenter: parent.verticalCenter
                    }
                    Text {
                        textFormat: Text.PlainText
                        text: rightName
                        // Leaves room for the descriptor and the delay readout
                        elide: Text.ElideRight
                        width: Math.max(16, Math.min(implicitWidth, rightHead.width - 12 - 3 * rightHead.spacing - rightTag.width
                                                     - (rightDelayText.visible ? rightDelayText.width : 0) - cardRoot.gearSlot))
                        font.pixelSize: 11
                        font.weight: Font.Bold
                        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.7)
                        anchors.verticalCenter: parent.verticalCenter
                    }
                    Text {
                        id: rightTag
                        textFormat: Text.PlainText
                        text: rightDescriptor
                        font.pixelSize: 8
                        font.weight: Font.Bold
                        color: Qt.rgba(parsedRightColor.r, parsedRightColor.g, parsedRightColor.b, 0.8)
                        anchors.verticalCenter: parent.verticalCenter
                    }
                }
            }
            // Delay readouts at the right of each half (output cards)
            Text {
                id: leftDelayText
                textFormat: Text.PlainText
                visible: cardRoot.leftDelay >= 0
                x: (isStereo ? parent.width / 2 : parent.width - cardRoot.gearSlot) - width - 10
                Behavior on x { NumberAnimation { duration: 150; easing.type: Easing.InOutQuad } }
                anchors.verticalCenter: parent.verticalCenter
                text: (cardRoot.compact ? "" : "Delay: ") + cardRoot.delayText(cardRoot.leftDelay) + "ms"
                font.pixelSize: 9
                font.family: root.monoFont
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
            Text {
                id: rightDelayText
                textFormat: Text.PlainText
                visible: isStereo && cardRoot.rightDelay >= 0
                x: parent.width - cardRoot.gearSlot - width - 10
                Behavior on x { NumberAnimation { duration: 150; easing.type: Easing.InOutQuad } }
                anchors.verticalCenter: parent.verticalCenter
                text: (cardRoot.compact ? "" : "Delay: ") + cardRoot.delayText(cardRoot.rightDelay) + "ms"
                font.pixelSize: 9
                font.family: root.monoFont
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
        }

        // Separator
        Rectangle { width: parent.width; height: 1; color: isMacOS ? Qt.tint(Qt.tint(Qt.tint(MacColors.mainContentOpaque, MacColors.opacity(MacColors.controlBackground, 0.6)), MacColors.separator), MacColors.opacity(MacColors.gray, isStereo ? 0.1 : 0.2)) : Qt.rgba(0.5, 0.5, 0.5, 0.1) }

        // Band rows
        Repeater {
            model: bandCount

            Rectangle {
                width: cardRoot.width
                height: 24
                color: index % 2 === 0 ? Qt.rgba(1, 1, 1, 0.03) : "transparent"

                Row {
                    anchors.fill: parent
                    anchors.leftMargin: 8
                    anchors.rightMargin: 8
                    spacing: 0

                    // Band number
                    Text {
                        textFormat: Text.PlainText
                        width: 20
                        text: (index + 1).toString()
                        font.pixelSize: 10
                        font.family: root.monoFont
                        color: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, 0.7) : Qt.rgba(1, 1, 1, 0.5)
                        horizontalAlignment: Text.AlignCenter
                        anchors.verticalCenter: parent.verticalCenter
                    }

                    // Left channel values
                    Item {
                        width: isStereo ? (parent.width - 20) / 2 : parent.width - 20
                        height: parent.height

                        Text {
                            textFormat: Text.PlainText
                            anchors.left: parent.left
                            anchors.verticalCenter: parent.verticalCenter
                            width: 24
                            text: typeShort[cardRoot.ft(leftChannel, index)] || "–"
                            font.pixelSize: 10
                            font.weight: Font.Bold
                            color: isMacOS ? (cardRoot.ft(leftChannel, index) > 0 ? parsedLeftColor : MacColors.opacity(MacColors.secondaryLabel, 0.4)) : cardRoot.ft(leftChannel, index) > 0 ? parsedLeftColor : Qt.rgba(1, 1, 1, 0.3)
                            horizontalAlignment: Text.AlignLeft
                        }

                        BandValues {
                            anchors.right: parent.right
                            anchors.rightMargin: cardRoot.compact ? 8 : isStereo ? 20 : 12
                            anchors.verticalCenter: parent.verticalCenter
                            type: cardRoot.ft(leftChannel, index)
                            freq: cardRoot.ff(leftChannel, index)
                            gain: cardRoot.fg(leftChannel, index)
                            q: cardRoot.fq(leftChannel, index)
                        }
                    }

                    // Right channel values (stereo)
                    Item {
                        visible: isStereo
                        width: (parent.width - 20) / 2
                        height: parent.height

                        Text {
                            textFormat: Text.PlainText
                            anchors.left: parent.left
                            anchors.verticalCenter: parent.verticalCenter
                            width: 24
                            text: rightChannel >= 0 ? (typeShort[cardRoot.ft(rightChannel, index)] || "–") : ""
                            font.pixelSize: 10
                            font.weight: Font.Bold
                            color: isMacOS ? (rightChannel >= 0 && cardRoot.ft(rightChannel, index) > 0 ? parsedRightColor : MacColors.opacity(MacColors.secondaryLabel, 0.4)) : rightChannel >= 0 && cardRoot.ft(rightChannel, index) > 0 ? parsedRightColor : Qt.rgba(1, 1, 1, 0.3)
                            horizontalAlignment: Text.AlignLeft
                        }

                        BandValues {
                            anchors.right: parent.right
                            anchors.rightMargin: cardRoot.compact ? 8 : 12
                            anchors.verticalCenter: parent.verticalCenter
                            type: rightChannel >= 0 ? cardRoot.ft(rightChannel, index) : 0
                            freq: cardRoot.ff(rightChannel, index)
                            gain: cardRoot.fg(rightChannel, index)
                            q: cardRoot.fq(rightChannel, index)
                        }
                    }
                }
            }
        }
    }
}

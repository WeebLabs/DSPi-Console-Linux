import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Window 2.15
import "components"

// Tone controls: Bass, Treble and Tilt, or the curves of the Quad 33 and Quad
// 34 preamplifiers. Laid out as on the macOS Console: the tone curve on the
// left, the mode's controls and the output selection on the right.
AppWindow {
    id: win
    fitHeight: header.height + rightColumn.height + 32
    title: "Tone Controls"
    visible: false
    width: 760
    height: 560 + titlebarHeight
    minimumWidth: 680
    minimumHeight: 380 + titlebarHeight

    readonly property int numOut: bridge.numOutputChannels
    readonly property int mode: tone.mode
    readonly property bool quad34: mode === 2
    readonly property real bassRange: quad34 ? 9 : 12
    readonly property real tiltRange: quad34 ? 3 : 12
    // A value as the mode plays it
    function within(v, range) { return Math.max(-range, Math.min(range, v)) }

    function outputNames() {
        bridge.namesRevision
        var n = []
        for (var o = 0; o < numOut; o++) n.push(bridge.channelName(o + 2))
        return n
    }

    // The device designs the filters for its own sample rate
    onVisibleChanged: if (visible) bridge.refreshRunningRate()
    Connections {
        target: bridge
        enabled: win.visible
        function onStateChanged() { rateSettle.restart() }
    }
    Timer { id: rateSettle; interval: 400; onTriggered: if (win.visible) bridge.refreshRunningRate() }

    // A mode with more controls than the window has room for: it grows
    onModeChanged: Qt.callLater(function () { if (visible && flick.contentHeight > flick.height) refitAnimated() })

    component SectionLabel: Text {
        font.pixelSize: 11
        font.weight: Font.Bold
        font.letterSpacing: 0.4
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }
    component Divider: Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.08) }

    ToolHeader {
        id: header
        width: parent.width
        icon: "dial"
        title: "Tone Controls"
        subtitle: "Bass, treble and tilt"
        checked: tone.enabled
        onToggled: tone.setEnabled(enable)
    }

    component Caption: Text {
        width: parent ? parent.width : 0
        wrapMode: Text.WordWrap
        textFormat: Text.PlainText
        font.pixelSize: 11
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }

    component KnobRow: ParamRow {
        property int knob: 0
        property real range: 12
        property real stored: 0
        unit: "dB"; from: -range; to: range; stepSize: 0.1; decimals: 1; wheelStep: 0.5; defaultValue: 0
        value: win.within(stored, range)
        onLiveChanged: tone.setKnob(knob, v, true)
        onCommitted: tone.setKnob(knob, v)
    }

    Flickable {
        id: flick
        anchors.top: header.bottom
        anchors.bottom: parent.bottom
        width: parent.width
        contentHeight: rightColumn.height + 32
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar {}

        Row {
            id: columns
            x: 16
            y: 16
            spacing: 20
            enabled: bridge.connected
            readonly property real colWidth: (win.width - 32 - 2 * 20 - 1) / 2
            // The curve keeps its size when a mode shows fewer controls
            readonly property real fullHeight: Math.max(rightColumn.height, flick.height - 32)

            // ── Left: tone curve ──
            Column {
                width: columns.colWidth
                spacing: 12

                SectionLabel { text: "TONE CURVE" }

                Rectangle {
                    width: parent.width
                    height: Math.max(200, columns.fullHeight - 26)
                    radius: 10
                    color: isMacOS ? MacColors.opacity(MacColors.controlBackground, 0.6) : Qt.rgba(0, 0, 0, 0.2)
                    border.color: isMacOS ? MacColors.opacity(MacColors.gray, 0.2) : Qt.rgba(1, 1, 1, 0.1)

                    Canvas {
                        id: graph
                        anchors.fill: parent
                        anchors.margins: 10
                        // Follows the sliders during a drag. A knob the mode
                        // doesn't use has no say in the curve.
                        readonly property var response: tone.curve(win.mode,
                            win.quad34 ? tone.bass : bassRow.displayValue,
                            win.quad34 ? 0 : trebleRow.displayValue,
                            win.mode === 1 ? 0 : tiltRow.displayValue, bridge.runningRate)
                        readonly property bool active: tone.enabled
                        onResponseChanged: requestPaint()
                        onActiveChanged: requestPaint()
                        onWidthChanged: requestPaint()
                        onHeightChanged: requestPaint()

                        onPaint: {
                            var ctx = getContext("2d")
                            ctx.reset()
                            var pts = response.points, n = pts.length
                            var left = 24, w = width - left, h = height - 14
                            // 0 dB sits near the top, since the curve only ever
                            // hangs from it; the scale stretches for a deep cut
                            var top = 3, bottom = -18
                            for (var i = 0; i < n; i++) bottom = Math.min(bottom, pts[i] - 3)
                            function yOf(db) { return (top - db) / (top - bottom) * h }

                            ctx.lineWidth = 1
                            ctx.strokeStyle = isMacOS ? MacColors.opacity(MacColors.gray, 0.15) : "rgba(255,255,255,0.07)"
                            ctx.fillStyle = isMacOS ? MacColors.opacity(MacColors.secondaryLabel, 0.6) : "rgba(255,255,255,0.4)"
                            ctx.font = "10px sans-serif"
                            ctx.textAlign = "center"
                            var marks = ["100", "1k", "10k"]
                            for (i = 0; i < 3; i++) {
                                var gx = left + (Math.log(5) / Math.LN10 + i) / 3 * w
                                ctx.beginPath(); ctx.moveTo(gx, 0); ctx.lineTo(gx, h); ctx.stroke()
                                ctx.fillText(marks[i], gx, h + 12)
                            }
                            ctx.textAlign = "right"
                            var step = bottom < -30 ? 10 : 5
                            for (var g = 0; g >= bottom; g -= step) {
                                var gy = yOf(g)
                                ctx.beginPath(); ctx.moveTo(left, gy); ctx.lineTo(left + w, gy); ctx.stroke()
                                ctx.fillText(g, left - 5, gy + 3)
                            }

                            if (!active) {
                                ctx.textAlign = "center"
                                ctx.fillStyle = isMacOS ? MacColors.opacity(MacColors.secondaryLabel, 0.5) : "rgba(255,255,255,0.35)"
                                ctx.font = "12px sans-serif"
                                ctx.fillText("Disabled", left + w / 2, h / 2)
                                return
                            }

                            ctx.strokeStyle = isMacOS ? MacColors.accent : "#0a7cff"
                            ctx.lineWidth = 2
                            ctx.lineJoin = "round"
                            ctx.beginPath()
                            for (i = 0; i < n; i++) {
                                var px = left + i / (n - 1) * w, py = yOf(pts[i])
                                if (i === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py)
                            }
                            ctx.stroke()
                        }
                    }

                    // How far the controls lower the overall level
                    Rectangle {
                        visible: tone.enabled
                        anchors.top: parent.top
                        anchors.right: parent.right
                        anchors.margins: 14
                        width: levelTag.implicitWidth + 14
                        height: 20
                        radius: 5
                        color: isMacOS ? MacColors.opacity(MacColors.accent, 0.8) : Qt.rgba(0.04, 0.49, 1, 0.85)
                        Text {
                            id: levelTag
                            textFormat: Text.PlainText
                            anchors.centerIn: parent
                            // No "-0.0"
                            text: "Level " + (Math.round(graph.response.level * 10) / 10 + 0).toFixed(1) + " dB"
                            font.pixelSize: 11
                            font.weight: Font.DemiBold
                            color: "white"
                        }
                    }
                }
            }

            Rectangle { width: 1; height: columns.fullHeight; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.08) }

            // ── Right: mode, controls and outputs ──
            Column {
                id: rightColumn
                width: columns.colWidth
                spacing: 12

                SectionLabel { text: "PARAMETERS" }
                Caption { text: "Turning a control up cuts everything else instead of boosting, so the sound gets quieter and cannot clip. Right-click a slider to reset it." }

                Column {
                    width: parent.width
                    spacing: 6
                    Text {
                        textFormat: Text.PlainText
                        text: "Mode"
                        font.pixelSize: 13
                        color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
                    }
                    SegmentedControl {
                        objectName: "toneMode"
                        width: parent.width
                        model: ["Standard", "Quad 33", "Quad 34"]
                        currentIndex: win.mode
                        onActivated: tone.setMode(index)
                    }
                    Caption {
                        text: ["Steep Bass and Treble shelves that leave the midrange alone, and a straight Tilt.",
                               "The broad Bass and Treble curves of the Quad 33 preamplifier.",
                               "The Bass switch and Tilt control of the Quad 34 preamplifier."][win.mode]
                    }
                }
                Divider {}

                // Only the knobs the mode uses; the device keeps the others' values
                KnobRow {
                    id: bassRow
                    objectName: "toneBass"
                    visible: !win.quad34
                    knob: 0; label: "Bass"; range: win.bassRange; stored: tone.bass
                    caption: win.mode === 1 ? "The level at 40 Hz. Larger settings reach further up into the midrange."
                                            : "The low end, below about 250 Hz."
                }
                // The Quad 34's Bass is a switch
                Column {
                    visible: win.quad34
                    width: parent.width
                    spacing: 6
                    Item {
                        width: parent.width
                        height: 18
                        Text {
                            textFormat: Text.PlainText
                            anchors.verticalCenter: parent.verticalCenter
                            text: "Bass"
                            font.pixelSize: 13
                            color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
                        }
                        Text {
                            objectName: "toneBassName"
                            textFormat: Text.PlainText
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            text: tone.bassName(tone.bass)
                            font.pixelSize: 12
                            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                        }
                    }
                    SegmentedControl {
                        objectName: "toneBassSwitch"
                        width: parent.width
                        model: ["300", "170", "100", "Off", "+3", "+6", "+9"]
                        // None is lit between two positions
                        currentIndex: {
                            var at = win.within(tone.bass, 9) / 3 + 3
                            return Math.abs(at - Math.round(at)) < 0.05 / 3 ? Math.round(at) : -1
                        }
                        onActivated: tone.setKnob(0, (index - 3) * 3)
                    }
                    Item {
                        width: parent.width
                        height: 14
                        Caption { width: implicitWidth; text: "Step, Hz" }
                        Caption { width: implicitWidth; anchors.right: parent.right; text: "Lift, dB" }
                    }
                    Caption { text: "Step takes about 5 dB off the bass, from around the marked frequency down. Lift raises the deepest bass, which makes everything else 12 to 14 dB quieter." }
                }
                Divider {}
                KnobRow {
                    id: trebleRow
                    objectName: "toneTreble"
                    visible: !win.quad34
                    knob: 1; label: "Treble"; stored: tone.treble
                    caption: win.mode === 1 ? "The level at 10 kHz. Larger settings reach further down into the midrange."
                                            : "The high end, above about 1.5 kHz."
                }
                Divider { visible: win.mode === 0 }
                KnobRow {
                    id: tiltRow
                    objectName: "toneTilt"
                    visible: win.mode !== 1
                    knob: 2; label: "Tilt"; range: win.tiltRange; stored: tone.tilt
                    caption: win.quad34 ? "Leans the range around 850 Hz. Up is brighter, down is warmer."
                                        : "Leans the whole range. Up is brighter, down is warmer."
                }
                Divider {}

                Item {
                    width: parent.width
                    height: 20
                    SectionLabel { text: "OUTPUTS"; anchors.verticalCenter: parent.verticalCenter }
                    Item {
                        id: outLink
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        width: outRow.width
                        height: outRow.height
                        Row {
                            id: outRow
                            spacing: 4
                            Text {
                                text: "Presets"
                                font.pixelSize: 12
                                color: isMacOS ? MacColors.label : outMouse.containsMouse ? "white" : Qt.rgba(1, 1, 1, 0.75)
                            }
                            Icon { name: "chev-down"; size: 11; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.6); anchors.verticalCenter: parent.verticalCenter }
                        }
                        MouseArea {
                            id: outMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: outMenu.openAt(outLink, 0, outLink.height + 4)
                        }
                    }
                }

                Caption { text: "Keep outputs that share a crossover (woofer + tweeter, mains + sub) together so the drivers stay level with each other." }

                ChannelChips {
                    width: parent.width
                    count: win.numOut
                    mask: tone.outputMask
                    names: win.outputNames()
                    onMaskEdited: tone.setOutputMask(mask)
                }
            }
        }
    }

    ActionMenu {
        id: outMenu
        parent: Overlay.overlay
        items: [
            { key: "all", text: "All Outputs" },
            { key: "first", text: "Outputs 1–2 Only (Headphones)" },
            { key: "none", text: "None" }
        ]
        onTriggered: tone.setOutputMask(key === "all" ? 0xFFFF : key === "first" ? 0x0003 : 0)
    }
}

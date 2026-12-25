import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15
import QtQuick.Window 2.15
import DSPi 1.0
import "components"

// System Statistics, after the macOS Console: device and system figures,
// audio output over/underrun counters, the output ring health, S/PDIF DMA
// starvation, live buffer fill levels (against the 512-frame ring) with a
// 15 s trace, and (when they apply) the S/PDIF
// input, LG Sound Sync, ADAT output and I2S slave clock. Polled only while
// the window is open: counters every 2 s, buffers every 60 ms.
AppWindow {
    id: win
    title: "System Statistics"
    visible: false
    width: 960
    // Tall enough for the ring health section under the output counters
    height: 730 + titlebarHeight
    minimumWidth: 900
    minimumHeight: 480 + titlebarHeight

    readonly property bool shown: visible && visibility !== Window.Minimized
    onShownChanged: stats.watching = shown

    readonly property string dash: "-"
    readonly property var info: stats.info
    readonly property var buf: stats.buffers
    readonly property bool live: bridge.connected && info.clockMHz !== undefined
    readonly property real columnWidth: (width - 2) / 3
    readonly property var outputTypes: bridge.hardware.outputTypes || []
    // The first slot keeps running with no pin while the main outputs are off
    readonly property bool outputsRun: (bridge.hardware.outputsRunning || [true])[0] === true

    // A clock for the "time since" rows, only while they show something
    property real now: Date.now()
    Timer {
        interval: 1000
        repeat: true
        running: win.shown && (win.info.lastEventMs || 0) > 0
        onTriggered: win.now = Date.now()
    }
    function span(ms) {
        if (ms <= 0) return dash
        var s = Math.floor(ms / 1000), h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), r = s % 60
        function two(n) { return (n < 10 ? "0" : "") + n }
        return h > 0 ? h + "h " + two(m) + "m " + two(r) + "s" : m + "m " + two(r) + "s"
    }
    function num(v) { return v === undefined || v === null ? dash : String(v) }
    // Microseconds below 10 ms, milliseconds above (macOS formatGapUs)
    function gap(us) { return us < 10000 ? us + " µs" : (us / 1000).toFixed(1) + " ms" }
    function latencyMs(us) { return us % 1000 === 0 ? (us / 1000) + " ms" : (us / 1000).toFixed(2) + " ms" }
    readonly property var ring: info.ringHealth
    // Fill colour (macOS BufferFillThresholds): around the live latency target
    // on the 512-frame ring, else the fixed bands of older firmware
    function fillColor(pct) {
        pct = Math.max(0, Math.min(100, pct))
        if (ring) {
            var frames = pct / 100 * 512
            if (frames < 1 || frames >= 512 - 64) return red
            if (frames < ring.targetFrames / 4 || frames > ring.targetFrames + 2 * ring.batchFrames) return yellow
            return green
        }
        var v = Math.floor(pct)
        return v === 0 || v === 100 ? red : v < 25 || v > 75 ? yellow : green
    }

    // Colours: macOS dark system colours
    readonly property color green: isMacOS ? MacColors.green : "#32d74b"
    readonly property color yellow: isMacOS ? MacColors.yellow : "#ffd60a"
    readonly property color orange: isMacOS ? MacColors.orange : "#ff9f0a"
    readonly property color red: isMacOS ? MacColors.red : "#ff453a"
    readonly property color grey: isMacOS ? MacColors.gray : "#8e8e93"
    // The core's names for them
    function tone(t) { return t === "green" ? green : t === "yellow" ? yellow : t === "orange" ? orange : t === "red" ? red : grey }

    component SectionLabel: Text {
        font.pixelSize: 11
        font.weight: Font.Bold
        font.letterSpacing: 0.4
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
        topPadding: 4
        bottomPadding: 2
    }
    component Divider: Rectangle { width: parent ? parent.width : 0; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.07) }

    // Title left, value right
    component InfoRow: Item {
        id: infoRow
        property string title: ""
        property string value: ""
        property string tip: ""
        property color valueColor: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
        width: parent ? parent.width : 0
        height: 22
        MouseArea { id: infoHover; anchors.fill: parent; enabled: infoRow.tip !== ""; hoverEnabled: true; acceptedButtons: Qt.NoButton }
        ToolTip.visible: infoRow.tip !== "" && infoHover.containsMouse
        ToolTip.delay: 600
        ToolTip.text: infoRow.tip
        // macOS: the starvation section's per-output and timer rows have secondary titles
        Text { textFormat: Text.PlainText; anchors.verticalCenter: parent.verticalCenter; text: parent.title; font.pixelSize: 11; font.weight: Font.Medium; color: isMacOS ? (/^(Out \d|Time )/.test(parent.title) ? MacColors.secondaryLabel : MacColors.label) : Qt.rgba(1, 1, 1, 0.75) }
        Text {
            textFormat: Text.PlainText
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            text: parent.value
            font.pixelSize: 12
            font.weight: Font.Bold
            color: isMacOS ? (/^Time /.test(parent.title) ? MacColors.secondaryLabel : parent.valueColor) : parent.valueColor
        }
    }
    // Title left, a state dot and its name right
    component StateRow: Item {
        property string title: ""
        property string text: ""
        property color dot: win.grey
        width: parent ? parent.width : 0
        height: 22
        Text { textFormat: Text.PlainText; anchors.verticalCenter: parent.verticalCenter; text: parent.title; font.pixelSize: 11; font.weight: Font.Medium; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.75) }
        Row {
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            spacing: 6
            Rectangle { width: 6; height: 6; radius: 3; color: parent.parent.dot; anchors.verticalCenter: parent.verticalCenter }
            Text { textFormat: Text.PlainText; text: parent.parent.text; font.pixelSize: 11; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6) }
        }
    }
    // A small outlined button beside a section label
    component SmallButton: Rectangle {
        id: small
        property string text: ""
        property string tip: ""
        signal clicked()
        Layout.preferredWidth: smallText.width + 16
        Layout.preferredHeight: 20
        radius: 6
        color: isMacOS ? (smallMouse.pressed ? MacColors.opacity(MacColors.control, 1.6) : MacColors.control) : smallMouse.pressed ? Qt.rgba(1, 1, 1, 0.14) : smallMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
        border.color: isMacOS ? "transparent" : Qt.rgba(1, 1, 1, 0.18)
        Text { textFormat: Text.PlainText; id: smallText; anchors.centerIn: parent; text: small.text; font.pixelSize: 10; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.85) }
        MouseArea { id: smallMouse; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: small.clicked() }
        ToolTip.visible: tip !== "" && smallMouse.containsMouse
        ToolTip.delay: 600
        ToolTip.text: tip
    }
    // Over / underrun counters: orange overruns, red underruns when non-zero
    component CounterRow: Item {
        property string title: ""
        property string subtitle: ""
        property var over
        property var under
        property bool hasUnder: true
        width: parent ? parent.width : 0
        height: Math.max(34, counterTitle.height + 8)
        Column {
            id: counterTitle
            anchors.verticalCenter: parent.verticalCenter
            Text { textFormat: Text.PlainText; text: parent.parent.title; font.pixelSize: 11; font.weight: Font.Medium; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.85) }
            Text { textFormat: Text.PlainText; text: parent.parent.subtitle; font.pixelSize: 10; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45) }
        }
        Row {
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            spacing: 14
            Column {
                Text {
                    textFormat: Text.PlainText
                    anchors.right: parent.right
                    text: win.num(parent.parent.parent.over)
                    font.pixelSize: 14
                    font.weight: Font.Bold
                    color: isMacOS ? ((parent.parent.parent.over || 0) > 0 ? win.orange : MacColors.label) : (parent.parent.parent.over || 0) > 0 ? win.orange : Qt.rgba(1, 1, 1, 0.9)
                }
                Text { textFormat: Text.PlainText; anchors.right: parent.right; text: "over"; font.pixelSize: 9; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45) }
            }
            Column {
                visible: parent.parent.hasUnder
                Text {
                    textFormat: Text.PlainText
                    anchors.right: parent.right
                    text: win.num(parent.parent.parent.under)
                    font.pixelSize: 14
                    font.weight: Font.Bold
                    color: isMacOS ? ((parent.parent.parent.under || 0) > 0 ? win.red : MacColors.label) : (parent.parent.parent.under || 0) > 0 ? win.red : Qt.rgba(1, 1, 1, 0.9)
                }
                Text { textFormat: Text.PlainText; anchors.right: parent.right; text: "under"; font.pixelSize: 9; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45) }
            }
        }
    }
    // A buffer's fill now (to frame resolution), its watermarks, and the last 15 s
    component BufferRow: Rectangle {
        id: br
        property string title: ""
        property color tint: "white"
        property bool hollow: false
        property int series: 0
        property var levels: ({})        // {fill, min, max}
        property bool stopped: false     // no fill level: one short line
        readonly property real fill: levels.fill !== undefined ? levels.fill : 0
        readonly property color fillColor: win.fillColor(fill)
        width: parent ? parent.width : 0
        height: stopped ? 20 : 48
        radius: 5
        color: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, 0.07) : Qt.rgba(1, 1, 1, 0.05)
        Row {
            x: 8
            y: 3
            spacing: 6
            height: 14
            Rectangle {
                width: 7; height: 7; radius: 3.5
                anchors.verticalCenter: parent.verticalCenter
                color: br.hollow ? "transparent" : br.tint
                border.width: 1.5
                border.color: br.tint
            }
            Text { textFormat: Text.PlainText; anchors.verticalCenter: parent.verticalCenter; text: br.title; font.pixelSize: 10; font.weight: Font.Medium; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.85) }
            Text {
                textFormat: Text.PlainText
                anchors.verticalCenter: parent.verticalCenter
                text: !br.stopped && br.levels.min !== undefined && br.levels.max >= br.levels.min ? br.levels.min + "–" + br.levels.max + "%" : ""
                font.pixelSize: 9
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45)
                MouseArea { id: wmHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton }
                ToolTip.visible: wmHover.containsMouse
                ToolTip.delay: 600
                ToolTip.text: "Lowest and highest fill since the watermarks were reset"
            }
        }
        Text {
            textFormat: Text.PlainText
            anchors.right: parent.right
            anchors.rightMargin: 8
            y: 2
            width: 60
            horizontalAlignment: Text.AlignRight
            text: br.stopped ? "Not in use" : Math.round(br.fill) + "%"
            font.pixelSize: br.stopped ? 10 : 11
            font.weight: br.stopped ? Font.Normal : Font.Bold
            color: br.stopped ? (isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45)) : br.fillColor
        }
        BufferTraceItem {
            visible: !br.stopped
            x: 4
            y: 17
            width: parent.width - 8
            height: parent.height - 19
            controller: stats
            series: br.series
            color: br.tint
            dashed: br.hollow
            bandMin: br.levels.min !== undefined ? br.levels.min : 100
            bandMax: br.levels.max !== undefined ? br.levels.max : 0
        }
        MouseArea { id: rowHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton; z: -1 }
        ToolTip.visible: rowHover.containsMouse
        ToolTip.delay: 800
        ToolTip.text: br.stopped ? br.title + " is not running, so it has no fill level" : br.title + " fill level over the last 15 seconds"
    }

    Flickable {
        anchors.fill: parent
        anchors.bottomMargin: footer.height
        contentHeight: columns.height + 32
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar {}

        Row {
            id: columns
            y: 16

            // ── Column 1: device, system, output counters ──
            Column {
                width: win.columnWidth
                leftPadding: 16
                rightPadding: 16
                spacing: 4
                readonly property real inner: width - 32

                SectionLabel { text: "DEVICE INFORMATION" }
                Column {
                    width: parent.inner
                    InfoRow { title: "Platform"; value: bridge.connected ? bridge.platformName : win.dash }
                    InfoRow { title: "Firmware"; value: bridge.connected ? bridge.firmwareVersion : win.dash }
                    InfoRow { title: "Serial"; value: bridge.selectedSerial || win.dash }
                    InfoRow { title: "Reconnects"; value: String(stats.reconnects) }
                }
                Item { width: 1; height: 8 }
                SectionLabel { text: "SYSTEM INFORMATION" }
                Column {
                    width: parent.inner
                    InfoRow { title: "Clock Frequency"; value: win.live ? win.info.clockMHz.toFixed(1) + " MHz" : win.dash }
                    InfoRow { title: "Core Voltage"; value: win.live && win.info.coreVolts !== undefined ? win.info.coreVolts.toFixed(2) + " V" : win.dash }
                    InfoRow { title: "Sample Rate"; value: win.live && win.info.sampleKHz !== undefined ? win.info.sampleKHz.toFixed(1) + " kHz" : win.dash }
                    InfoRow { title: "Temperature"; value: win.live && win.info.tempC !== undefined ? win.info.tempC.toFixed(1) + " °C" : win.dash }
                    InfoRow { title: "Core 0 Load"; value: bridge.connected ? bridge.cpu0 + " %" : win.dash; valueColor: bridge.cpu0 > 80 ? win.orange : Qt.rgba(1, 1, 1, 0.9) }
                    InfoRow { title: "Core 1 Load"; value: bridge.connected ? bridge.cpu1 + " %" : win.dash; valueColor: bridge.cpu1 > 80 ? win.orange : Qt.rgba(1, 1, 1, 0.9) }
                }
                Item { width: 1; height: 8 }
                SectionLabel { text: "AUDIO OUTPUT" }
                Column {
                    width: parent.inner
                    CounterRow { title: "USB Ring"; subtitle: "ISR → Main Loop"; over: win.info.usbRingOver; hasUnder: false }
                    CounterRow { title: "Buffer Pool"; subtitle: "USB → DMA"; over: win.info.spdifOver; under: win.info.spdifUnder }
                }

                // Output ring health (firmware with the latency setting)
                Column {
                    visible: !!win.ring
                    width: parent.inner
                    readonly property var h: win.ring || ({})
                    readonly property color plain: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
                    Item { width: 1; height: 8 }
                    SectionLabel { text: "OUTPUT RING HEALTH" }
                    Item { width: 1; height: 4 }
                    InfoRow {
                        title: "Fill Target"
                        value: parent.h.targetFrames !== undefined ? parent.h.targetFrames + " frames (" + win.latencyMs(parent.h.targetUs) + ")" : win.dash
                        tip: "How full the output rings are kept, set by Latency in Settings"
                    }
                    InfoRow {
                        title: "Underrun Episodes"
                        value: win.num(parent.h.underrunEpisodes)
                        valueColor: (parent.h.underrunEpisodes || 0) > 0 ? win.red : parent.plain
                        tip: "Times the outputs ran dry while a source owed audio. A host that pauses its stream does not count."
                    }
                    InfoRow {
                        title: "Refused Blocks"
                        value: win.num(parent.h.refusedBlocks)
                        valueColor: (parent.h.refusedBlocks || 0) > 0 ? win.orange : parent.plain
                        tip: "Audio blocks dropped because the rings had no room for them"
                    }
                    InfoRow {
                        title: "Lowest Fill"
                        value: parent.h.lowestFill !== undefined && parent.h.lowestFill !== null ? parent.h.lowestFill + " frames" : win.dash
                        tip: "The emptiest any output ring got just before new audio arrived, since the watermarks were reset. Near zero means the margin is thin."
                    }
                    InfoRow {
                        title: "Worst Input Gap"
                        value: parent.h.worstInputGapUs !== undefined ? win.gap(parent.h.worstInputGapUs) : win.dash
                        tip: "Longest wait between input deliveries since the watermarks were reset"
                    }
                    InfoRow {
                        title: "Worst USB Gap"
                        value: parent.h.worstUsbGapUs !== undefined ? win.gap(parent.h.worstUsbGapUs) : win.dash
                        tip: "Longest gap between USB audio packets since the watermarks were reset. Long gaps are the host pausing its stream."
                    }
                    InfoRow {
                        title: "Over-Budget Steps"
                        value: win.num(parent.h.overBudgetSteps)
                        valueColor: (parent.h.overBudgetSteps || 0) > 0 ? win.orange : parent.plain
                        tip: "Background tasks that ran past their time slice in the device's main loop"
                    }
                    InfoRow {
                        visible: (parent.h.pwmLateWrites || 0) > 0 || bridge.latency.anySlotPwm === true
                        title: "PWM Late Writes"
                        value: win.num(parent.h.pwmLateWrites)
                        valueColor: (parent.h.pwmLateWrites || 0) > 0 ? win.orange : parent.plain
                        tip: "Times audio reached a PWM output after it had already played that point, over all slots since boot. Reset Watermarks does not clear it."
                    }
                }
            }

            Rectangle { width: 1; height: columns.height; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.07) }

            // ── Column 2: starvation and buffer fill ──
            Column {
                width: win.columnWidth
                leftPadding: 16
                rightPadding: 16
                spacing: 4
                readonly property real inner: width - 32

                SectionLabel { text: "SPDIF DMA STARVATION" }
                Column {
                    width: parent.inner
                    Item {
                        width: parent.width
                        height: 26
                        Text { textFormat: Text.PlainText; anchors.verticalCenter: parent.verticalCenter; text: "Total"; font.pixelSize: 11; font.weight: Font.Medium; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.75) }
                        Row {
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 8
                            Rectangle {
                                visible: (win.info.starvationDelta || 0) > 0
                                width: deltaText.width + 10
                                height: 16
                                radius: 3
                                color: isMacOS ? MacColors.opacity(MacColors.red, 0.15) : Qt.rgba(1, 0.27, 0.23, 0.15)
                                anchors.verticalCenter: parent.verticalCenter
                                Text { textFormat: Text.PlainText; id: deltaText; anchors.centerIn: parent; text: "+" + win.info.starvationDelta; font.pixelSize: 10; font.weight: Font.Bold; color: win.red }
                            }
                            Text {
                                textFormat: Text.PlainText
                                text: win.num(win.info.starvationTotal)
                                font.pixelSize: 14
                                font.weight: Font.Bold
                                color: isMacOS ? ((win.info.starvationTotal || 0) > 0 ? win.red : MacColors.label) : (win.info.starvationTotal || 0) > 0 ? win.red : Qt.rgba(1, 1, 1, 0.9)
                            }
                        }
                    }
                    Repeater {
                        model: Math.max(win.buf.numSpdif || 0, 2)
                        InfoRow {
                            readonly property var per: win.info.starvationPer || []
                            title: "Out " + (index * 2 + 1) + "/" + (index * 2 + 2)
                            value: per.length > index ? String(per[index]) : win.dash
                            valueColor: isMacOS ? ((per[index] || 0) > 0 ? win.red : MacColors.label) : (per[index] || 0) > 0 ? win.red : Qt.rgba(1, 1, 1, 0.9)
                        }
                    }
                    InfoRow { title: "Time since last event"; value: (win.info.lastEventMs || 0) > 0 ? win.span(win.now - win.info.lastEventMs) : win.dash }
                    InfoRow {
                        title: "Time between last two"
                        value: (win.info.previousEventMs || 0) > 0 ? win.span(win.info.lastEventMs - win.info.previousEventMs) : win.dash
                    }
                }
                Item { width: 1; height: 8 }
                RowLayout {
                    width: parent.inner
                    SectionLabel { text: "BUFFER FILL LEVELS" }
                    Item { Layout.fillWidth: true }
                    SmallButton { text: "Reset Watermarks"; onClicked: stats.resetWatermarks() }
                }
                Row {
                    spacing: 14
                    Repeater {
                        model: [{ t: "Audio Streaming", on: win.buf.streaming === true }]
                        Row {
                            spacing: 5
                            Rectangle { width: 6; height: 6; radius: 3; color: modelData.on ? win.green : win.grey; anchors.verticalCenter: parent.verticalCenter }
                            Text { textFormat: Text.PlainText; text: modelData.t; font.pixelSize: 10; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55) }
                        }
                    }
                }
                Column {
                    width: parent.inner
                    spacing: 6
                    topPadding: 4
                    // Keyed on the count: the levels change every poll, the rows don't
                    Repeater {
                        model: win.buf.numSpdif || 0
                        BufferRow {
                            title: "Out " + (index * 2 + 1) + "/" + (index * 2 + 2) + " (" + (index === 0 && !win.outputsRun ? "no pin" : win.outputTypes[index] === 1 ? "I2S" : win.outputTypes[index] === 2 ? "PWM" : "S/PDIF") + ")"
                            tint: bridge.channelColor(2 + index * 2)
                            series: index
                            stopped: index > 0 && bridge.hardware.outputsRunning !== undefined && !bridge.hardware.outputsRunning[index]
                            levels: (win.buf.spdif || [])[index] || ({})
                        }
                    }
                }
            }

            Rectangle { width: 1; height: columns.height; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.07) }

            // ── Column 3: inputs and links, when they apply ──
            Column {
                width: win.columnWidth
                leftPadding: 16
                rightPadding: 16
                spacing: 4
                readonly property real inner: width - 32
                readonly property var rx: win.info.spdifRx
                readonly property var lg: win.info.lg
                readonly property var adat: win.info.adatOut
                readonly property var i2s: win.info.i2sSlave

                Text {
                    textFormat: Text.PlainText
                    visible: !parent.rx && !parent.lg && !parent.adat && !parent.i2s
                    width: parent.inner
                    wrapMode: Text.WordWrap
                    topPadding: 4
                    text: bridge.connected ? "No digital inputs or links to report." : "Connect a DSPi to see its statistics."
                    font.pixelSize: 11
                    color: Qt.rgba(1, 1, 1, 0.4)
                }

                // S/PDIF input
                Column {
                    visible: !!parent.rx
                    width: parent.inner
                    spacing: 0
                    readonly property var r: parent.rx || ({})
                    SectionLabel { text: "S/PDIF INPUT" }
                    StateRow {
                        title: "State"
                        text: ["Inactive", "Acquiring", "Locked", "Relocking"][parent.r.state] || "Inactive"
                        dot: [win.grey, win.yellow, win.green, win.orange][parent.r.state] || win.grey
                    }
                    InfoRow { title: "Active Source"; value: parent.r.source || win.dash }
                    InfoRow { title: "Sample Rate"; value: parent.r.locked ? parent.r.rateKHz.toFixed(1) + " kHz" : win.dash }
                    InfoRow { title: "Lock Count"; value: win.num(parent.r.lockCount) }
                    InfoRow { title: "Loss Count"; value: win.num(parent.r.lossCount) }
                    InfoRow { title: "Parity Errors"; value: parent.r.locked ? win.num(parent.r.parityErrors) : win.dash }
                    InfoRow { title: "FIFO Fill"; value: parent.r.locked ? parent.r.fifoPct + "%" : win.dash }
                    InfoRow { title: "RX Pin"; value: parent.r.pin !== undefined ? "GPIO " + parent.r.pin : win.dash }
                    Column {
                        visible: parent.r.locked === true && parent.r.category !== undefined
                        width: parent.width
                        Item { width: 1; height: 6 }
                        SectionLabel { text: "CHANNEL STATUS" }
                        InfoRow { title: "Format"; value: parent.parent.r.consumer ? "Consumer" : "Professional" }
                        InfoRow { title: "Audio"; value: parent.parent.r.pcm ? "PCM" : "Non-PCM" }
                        InfoRow { title: "Category"; value: parent.parent.r.category || win.dash }
                        InfoRow { title: "Word Length"; value: parent.parent.r.wordLength || win.dash }
                        InfoRow { title: "Copy"; value: parent.parent.r.copyPermitted ? "Permitted" : "Prohibited" }
                    }
                    // IEC 61937 bitstream (AC-3 / DTS), once one has been seen
                    Column {
                        readonly property var b: parent.r.bitstream
                        visible: !!b
                        width: parent.width
                        Item { width: 1; height: 6 }
                        SectionLabel { text: "BITSTREAM" }
                        InfoRow { title: "Format"; value: parent.b ? parent.b.badge : win.dash }
                        InfoRow { title: "Data Type"; value: parent.b && parent.b.dataType !== 0xFF ? String(parent.b.dataType) : win.dash }
                        InfoRow { title: "Burst Period"; value: parent.b && parent.b.burstPeriod > 0 ? parent.b.burstPeriod + " frames" : win.dash }
                        InfoRow { title: "Bursts"; value: parent.b ? win.num(parent.b.burstCount) : win.dash }
                        InfoRow { title: "Pc Error"; value: parent.b && parent.b.pcError ? "Yes" : "No" }
                        InfoRow { visible: !!parent.b && parent.b.decoding; title: "Decode Load"; value: parent.b ? parent.b.cpuPct + "%" : win.dash }
                        InfoRow { visible: !!parent.b && parent.b.decoding; title: "Late Blocks"; value: parent.b ? (parent.b.lateBlocks >= 255 ? "255+" : String(parent.b.lateBlocks)) : win.dash }
                    }
                    Column {
                        visible: (parent.r.state || 0) !== 0
                        width: parent.width
                        Item { width: 1; height: 6 }
                        SectionLabel { text: "DEBUG" }
                        InfoRow { title: "Library State"; value: ["No Signal", "Waiting Stable", "Stable"][parent.parent.r.libState] || win.dash }
                        InfoRow { title: "Stable Callbacks"; value: win.num(parent.parent.r.stableCallbacks) }
                        InfoRow { title: "Lost Callbacks"; value: win.num(parent.parent.r.lostCallbacks) }
                    }
                    Item { width: 1; height: 8 }
                }

                // LG Sound Sync
                Column {
                    visible: !!parent.lg
                    width: parent.inner
                    readonly property var l: parent.lg || ({})
                    SectionLabel { text: "LG SOUND SYNC" }
                    InfoRow { title: "Enabled"; value: parent.l.enabled ? "Yes" : "No" }
                    StateRow { title: "Present"; text: parent.l.present ? "Yes" : "No"; dot: parent.l.present ? win.green : win.grey }
                    InfoRow { title: "TV Volume"; value: parent.l.volume === undefined || parent.l.volume === 255 ? win.dash : parent.l.volume + " / 100" }
                    InfoRow { title: "TV Mute"; value: parent.l.muted ? "On" : "Off" }
                    Item { width: 1; height: 8 }
                }

                // ADAT bulk output
                Column {
                    visible: !!parent.adat
                    width: parent.inner
                    readonly property var a: parent.adat || ({})
                    SectionLabel { text: "ADAT BULK OUTPUT" }
                    StateRow {
                        title: "State"
                        text: !parent.a.enabled ? "Disabled" : parent.a.active ? "Streaming" : !parent.a.rateOk ? "Suspended (rate above 48 kHz)" : "Enabled"
                        dot: !parent.a.enabled ? win.grey : parent.a.active ? win.green : !parent.a.rateOk ? win.orange : win.yellow
                    }
                    InfoRow { title: "Streaming"; value: parent.a.active ? "Yes" : "No" }
                    InfoRow { title: "Rate Supported"; value: parent.a.rateOk ? "Yes" : "No" }
                    InfoRow { title: "Data Pin"; value: parent.a.pin !== undefined ? "GPIO " + parent.a.pin : win.dash }
                    InfoRow { title: "Resync Count"; value: win.num(parent.a.resyncCount) }
                    InfoRow { title: "Slip Count"; value: win.num(parent.a.slipCount) }
                    Item { width: 1; height: 8 }
                }

                // I2S input as clock slave
                Column {
                    visible: !!parent.i2s
                    width: parent.inner
                    readonly property var s: parent.i2s || ({})
                    SectionLabel { text: "I2S INPUT (SLAVE CLOCK)" }
                    StateRow {
                        title: "State"
                        text: ["Inactive", "Acquiring", "Relocking", "Locked"][parent.s.state] || "Inactive"
                        dot: [win.grey, win.yellow, win.orange, win.green][parent.s.state] || win.grey
                    }
                    InfoRow { title: "Detected Rate"; value: (parent.s.detectedKHz || 0) > 0 ? parent.s.detectedKHz.toFixed(1) + " kHz" : win.dash }
                    InfoRow { title: "Measured Rate"; value: (parent.s.measuredKHz || 0) > 0 ? parent.s.measuredKHz.toFixed(1) + " kHz" : win.dash }
                    InfoRow { title: "Lock Count"; value: win.num(parent.s.lockCount) }
                    InfoRow { title: "Loss Count"; value: win.num(parent.s.lossCount) }
                    Item { width: 1; height: 8 }
                }

                // The radio input that is the source: Bluetooth, AirPlay or VBAN
                Column {
                    id: radioSection
                    visible: !!win.info.radio
                    width: parent.inner
                    readonly property var s: win.info.radio || ({})
                    readonly property var rows: s.rows || []
                    RowLayout {
                        width: parent.width
                        SectionLabel { text: radioSection.s.title || "" }
                        Item { Layout.fillWidth: true }
                        SmallButton {
                            visible: radioSection.s.can_clear === true
                            text: "Clear Counters"
                            tip: "Set every VBAN counter back to zero"
                            onClicked: stats.clearVbanCounters()
                        }
                    }
                    // Keyed on the count: a new reading changes the texts, not the rows
                    Repeater {
                        model: radioSection.rows.length
                        Item {
                            readonly property var r: radioSection.rows[index] || ({})
                            width: parent ? parent.width : 0
                            height: 22
                            StateRow { visible: !!r.dot; title: r.title || ""; text: r.value || ""; dot: win.tone(r.dot) }
                            InfoRow {
                                visible: !r.dot
                                title: r.title || ""
                                value: r.value || ""
                                tip: r.tip || ""
                                valueColor: r.tint ? win.tone(r.tint) : (isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9))
                            }
                        }
                    }
                    Text {
                        textFormat: Text.PlainText
                        visible: text !== ""
                        text: radioSection.s.note || ""
                        width: parent.width
                        wrapMode: Text.WordWrap
                        font.pixelSize: 10
                        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45)
                    }
                }
            }
        }
    }

    // Footer: connection state
    Rectangle {
        id: footer
        anchors.bottom: parent.bottom
        width: parent.width
        height: 30
        color: isMacOS ? "transparent" : Qt.rgba(1, 1, 1, 0.03)
        Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.08) }
        Row {
            x: 16
            anchors.verticalCenter: parent.verticalCenter
            spacing: 7
            Rectangle { width: 6; height: 6; radius: 3; anchors.verticalCenter: parent.verticalCenter; color: bridge.connected ? win.green : win.red }
            Text { textFormat: Text.PlainText; text: bridge.connected ? "Connected" : "Disconnected"; font.pixelSize: 11; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55) }
        }
        Text {
            anchors.right: parent.right
            anchors.rightMargin: 16
            anchors.verticalCenter: parent.verticalCenter
            text: "Updated every 2 seconds"
            font.pixelSize: 11
            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.4)
        }
    }
}

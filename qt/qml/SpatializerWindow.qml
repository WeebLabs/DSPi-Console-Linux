import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Window 2.15
import "components"
import "stage.js" as Stage

// Stereo Spatializer (wire V36+, both platforms): Width (a Gerzon shuffler)
// or crosstalk cancellation on the stereo output pairs, after the matrix and
// before crossfeed. Laid out as the macOS SpatializerView: the stage and the
// output pairs on the left, the mode and its parameters on the right.
AppWindow {
    id: win
    fitHeight: header.height + flick.contentHeight
    title: "Stereo Spatializer"
    visible: false
    width: 820
    height: 600 + titlebarHeight
    minimumWidth: 780
    minimumHeight: 400 + titlebarHeight

    // Parameter ids (core SPATIAL_PARAM_*)
    readonly property int pEnabled: 0
    readonly property int pMode: 1
    readonly property int pPairs: 2
    readonly property int pWidth: 3
    readonly property int pBassWidth: 4
    readonly property int pShelf: 5
    readonly property int pSpan: 6
    readonly property int pAtten: 7
    readonly property int pMid: 8
    readonly property int pTrim: 9
    // Firmware defaults of the seven floats (width .. trim)
    readonly property var defaults: [125, 150, 700, 10, 3, 100, 0]

    readonly property bool supported: bridge.spatialSupported
    readonly property bool connected: bridge.connected
    readonly property var params: bridge.spatialParams
    function p(id) { return params.length > id ? Number(params[id]) : 0 }
    readonly property bool spatialOn: p(pEnabled) > 0
    readonly property bool isXTC: Math.round(p(pMode)) === 1
    readonly property int pairMask: Math.round(p(pPairs))
    readonly property int pairCount: Math.max(1, bridge.spatialPairCount)
    readonly property int allPairs: (1 << pairCount) - 1

    property int rev: 0
    Connections { target: bridge; function onStateChanged() { win.rev++ } }
    function outputName(o) { rev; return bridge.channelName(o + 2) }

    // Selected pairs that crossfeed also processes: headphone feeds
    readonly property int headphonePairs: bridge.crossfeedEnabled ? bridge.crossfeedOutputPairMask & pairMask & allPairs : 0
    // Draw headphones when every selected pair is a headphone pair
    readonly property bool onHeadphones: (pairMask & allPairs) !== 0 && headphonePairs === (pairMask & allPairs)

    onVisibleChanged: if (visible && supported) bridge.refreshSpatialConfig()

    // What the stage and the boost line follow: the slider during a drag
    readonly property real vWidth: widthRow.displayValue
    readonly property real vBass: bassRow.displayValue
    readonly property real vShelf: shelfRow.displayValue
    readonly property real vSpan: spanRow.displayValue
    readonly property real vAtten: attenRow.displayValue
    readonly property real vMid: midRow.displayValue
    readonly property real vTrim: trimRow.displayValue

    // Worst-case steady-state boost of the stage (spec §5), trim included
    readonly property real worstBoostDB: {
        var boost
        if (isXTC) {
            var g = Math.pow(10, -vAtten / 20)
            boost = 20 * Math.log(1 / (1 - Math.min(g, 0.75))) / Math.LN10
        } else {
            boost = 20 * Math.log(Math.max(1, Math.max(vWidth, vBass) / 100)) / Math.LN10
        }
        return boost + vTrim
    }

    function pairList(m) {
        var s = []
        for (var i = 0; i < pairCount; i++) if (m & (1 << i)) s.push(i + 1)
        return s.join(", ")
    }
    // Selected pairs whose outputs have a limiter not linked across the pair
    readonly property int unlinkedLimiterPairs: {
        rev
        var m = 0
        for (var i = 0; i < pairCount; i++) {
            if (!(pairMask & (1 << i))) continue
            var a = 2 * i, b = 2 * i + 1
            if (b >= bridge.numOutputChannels) continue
            var ga = bridge.limiterLinkGroup(a), gb = bridge.limiterLinkGroup(b)
            if ((bridge.limiterEnabled(a) || bridge.limiterEnabled(b)) && (ga === 0 || ga !== gb)) m |= 1 << i
        }
        return m
    }

    // ── Starting points: each sets every parameter of its mode ──
    readonly property var startingPoints: [
        { name: "Subtle", detail: "A touch wider, with Gerzon's bass lift", mode: 0, width: 115, bass: 135 },
        { name: "Wide", detail: "The default: wider image, fuller bass spread", mode: 0, width: 125, bass: 150 },
        { name: "Extra wide", detail: "Well past the speakers; check mono-heavy material", mode: 0, width: 170, bass: 190 },
        { name: "Narrow", detail: "Pulls a hard-panned mix toward the middle", mode: 0, width: 70, bass: 80 },
        { name: "Desktop pair", detail: "Speakers about ±10° from you, the RACE layout", mode: 1, span: 10, atten: 3, mid: 100 },
        { name: "Close pair", detail: "Laptop or soundbar drivers, about ±5°", mode: 1, span: 5, atten: 3, mid: 100 },
        { name: "Stereo triangle", detail: "A standard ±30° setup; the centre kept clean", mode: 1, span: 30, atten: 4, mid: 50 }
    ]
    function applyStartingPoint(i) {
        var s = startingPoints[i]
        var f = []
        for (var k = 0; k < 7; k++) f.push(p(pWidth + k))
        if (s.mode === 0) { f[0] = s.width; f[1] = s.bass; f[2] = defaults[2] }
        else { f[3] = s.span; f[4] = s.atten; f[5] = s.mid }
        bridge.applySpatialConfig(spatialOn, s.mode, pairMask, f)
    }

    readonly property color secondary: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    readonly property color primaryText: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
    readonly property color accent: isMacOS ? MacColors.accent : "#0a7cff"

    component Divider: Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.08) }
    component Note: Row {
        property alias text: noteText.text
        property bool warning: true
        width: parent.width
        spacing: 6
        Icon { name: parent.warning ? "warning" : "info"; size: 12; y: 1; color: parent.warning ? "#ff9f0a" : win.secondary }
        Text { id: noteText; width: parent.width - 18; wrapMode: Text.WordWrap; font.pixelSize: 11; color: parent.warning ? win.primaryText : win.secondary }
    }
    // A parameter: live while dragging, committed on release; the macOS
    // help text is its caption
    component SpatialRow: ParamRow {
        property int param: 0
        enabled: win.connected
        value: win.p(param)
        defaultValue: win.defaults[param - win.pWidth]
        onLiveChanged: bridge.setSpatialParam(param, v, true)
        onCommitted: bridge.setSpatialParam(param, v)
    }
    // A capsule on the stage: optional glowing dot and a reading
    component Chip: Rectangle {
        property color dot: "transparent"
        property bool hasDot: true
        property alias text: chipText.text
        width: chipRow.width + 14
        height: 18
        radius: 9
        color: Qt.rgba(0.118, 0.118, 0.125, 0.85)
        border.color: Qt.rgba(1, 1, 1, 0.08)
        Row {
            id: chipRow
            anchors.centerIn: parent
            spacing: 5
            Rectangle { visible: parent.parent.hasDot; width: 6; height: 6; radius: 3; color: parent.parent.dot; anchors.verticalCenter: parent.verticalCenter }
            Text { id: chipText; font.pixelSize: 10; font.weight: Font.DemiBold; color: Qt.rgba(1, 1, 1, 0.85) }
        }
    }

    ToolHeader {
        id: header
        width: parent.width
        icon: "spatial"
        title: "Stereo Spatializer"
        subtitle: "Widen the stereo image, or cancel speaker crosstalk"
        checked: win.spatialOn
        enabled: win.supported
        onToggled: bridge.setSpatialParam(win.pEnabled, enable ? 1 : 0)
    }

    Flickable {
        id: flick
        anchors.top: header.bottom
        anchors.bottom: parent.bottom
        width: parent.width
        contentHeight: win.supported ? columns.height + 32 : unsupported.height + 80
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar {}

        Column {
            id: unsupported
            visible: !win.supported
            x: 16
            y: 40
            width: win.width - 32
            spacing: 8
            Icon { name: "warning"; size: 26; color: win.secondary; anchors.horizontalCenter: parent.horizontalCenter }
            Text {
                textFormat: Text.PlainText
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
                text: win.connected ? "Requires firmware with wire format V36 or newer." : "No device connected"
                font.pixelSize: 13
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.75)
            }
            Text {
                visible: win.connected
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                text: "Update the DSPi firmware to use the Stereo Spatializer."
                font.pixelSize: 11
                color: win.secondary
            }
        }

        Row {
            id: columns
            visible: win.supported
            y: 16
            readonly property real colWidth: (win.width - 1) / 2
            height: Math.max(leftCol.height, rightCol.height)

            // ── Stage and output pairs ──
            Column {
                id: leftCol
                width: columns.colWidth
                leftPadding: 16
                rightPadding: 16
                spacing: 14
                readonly property real inner: width - 32

                Column {
                    width: leftCol.inner
                    spacing: 8
                    Item {
                        width: parent.width
                        height: 18
                        SectionLabel {
                            anchors.verticalCenter: parent.verticalCenter
                            text: win.isXTC ? "SPEAKERS AND LISTENER" : win.onHeadphones ? "HEADPHONE IMAGE" : "STEREO IMAGE"
                        }
                        Item {
                            id: startLink
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            width: startRow.width
                            height: startRow.height
                            enabled: win.connected
                            opacity: enabled ? 1 : 0.4
                            Row {
                                id: startRow
                                spacing: 4
                                Text { textFormat: Text.PlainText; text: "Starting Points"; font.pixelSize: 12; color: startMouse.containsMouse ? "white" : Qt.rgba(1, 1, 1, 0.75) }
                                Icon { name: "chev-down"; size: 11; color: Qt.rgba(1, 1, 1, 0.6); anchors.verticalCenter: parent.verticalCenter }
                            }
                            MouseArea {
                                id: startMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: startMenu.toggleAt(startLink)
                            }
                        }
                    }

                    // ── The stage ──
                    Rectangle {
                        id: stage
                        width: parent.width
                        height: 280
                        radius: 12
                        clip: true
                        gradient: Gradient {
                            GradientStop { position: 0; color: Qt.rgba(1, 1, 1, 0.05) }
                            GradientStop { position: 1; color: Qt.rgba(1, 1, 1, 0.015) }
                        }
                        border.color: Qt.rgba(1, 1, 1, 0.10)

                        Canvas {
                            id: stageCanvas
                            anchors.fill: parent
                            opacity: win.spatialOn ? 1 : 0.45
                            // Repaints only when something drawn changes
                            readonly property string key: [win.isXTC, win.onHeadphones, win.vWidth, win.vBass,
                                                           win.vSpan, win.vAtten, win.vMid, width, height].join(",")
                            onKeyChanged: requestPaint()
                            onPaint: {
                                var ctx = getContext("2d")
                                ctx.reset()
                                var g = Stage.geometry(width, height, 0.80)
                                Stage.grid(ctx, g, "#ffffff")
                                if (win.isXTC) drawXTC(ctx, g)
                                else drawWidth(ctx, g)
                            }
                            function drawWidth(ctx, g) {
                                var R = g.radius
                                // ±30° at 100 %, capped for the drawing at ±84°
                                var imageHalf = Math.min(84, 30 * win.vWidth / 100)
                                var bassHalf = Math.min(84, 30 * win.vBass / 100)
                                var imageR = R * 0.74, bassR = R * 0.50
                                Stage.field(ctx, g, bassHalf, R * 0.24, bassR, Stage.ink.bass, 2.5)
                                Stage.field(ctx, g, imageHalf, R * 0.30, imageR, Stage.ink.image, 3)
                                // The unprocessed image, for reference
                                Stage.tick(ctx, g, -30, imageR); Stage.tick(ctx, g, 30, imageR)
                                Stage.tick(ctx, g, -30, bassR); Stage.tick(ctx, g, 30, bassR)
                                ctx.fillStyle = Stage.ink.image
                                ctx.font = "bold 10px 'Noto Sans'"
                                ctx.textAlign = "center"
                                ctx.textBaseline = "middle"
                                var l = g.point(-imageHalf, imageR + 13), r = g.point(imageHalf, imageR + 13)
                                ctx.fillText("L", l.x, l.y)
                                ctx.fillText("R", r.x, r.y)
                                if (!win.onHeadphones) {
                                    Stage.speaker(ctx, g, -30, R * 0.95, Stage.ink.image, false, 3)
                                    Stage.speaker(ctx, g, 30, R * 0.95, Stage.ink.image, false, 3)
                                }
                                Stage.listener(ctx, g.hx, g.hy, Stage.ink.image, win.onHeadphones)
                            }
                            function drawXTC(ctx, g) {
                                var R = g.radius, speakerR = R * 0.95
                                // Cancellation depth, 0 (none) to 1 (deepest the firmware allows)
                                var reach = Math.min(Math.pow(10, -win.vAtten / 20), 0.75) / 0.75
                                // Drawn at 1.6x the true angle so a ±5° pair is still two speakers
                                var drawn = Math.min(50, win.vSpan * 1.6)
                                var virtualHalf = drawn + (74 - drawn) * reach
                                var spL = g.point(-drawn, speakerR), spR = g.point(drawn, speakerR)
                                var lEar = { x: g.hx - 14, y: g.hy + 1 }, rEar = { x: g.hx + 14, y: g.hy + 1 }

                                // Sweet spot: narrows as the cancellation deepens
                                var sw = 86 - 30 * reach
                                var sweet = ctx.createRadialGradient(g.hx, g.hy, 0, g.hx, g.hy, sw / 2)
                                sweet.addColorStop(0, Stage.rgba(Stage.ink.virtual, 0.16))
                                sweet.addColorStop(1, Stage.rgba(Stage.ink.virtual, 0.02))
                                ctx.fillStyle = sweet
                                Stage.ellipse(ctx, g.hx, g.hy, sw / 2, 26)
                                ctx.fill()
                                ctx.strokeStyle = Stage.rgba(Stage.ink.virtual, 0.45)
                                ctx.lineWidth = 1
                                Stage.dashedEllipse(ctx, g.hx, g.hy, sw / 2, 26, 3, 3)
                                ctx.fillStyle = Stage.rgba(Stage.ink.virtual, 0.9)
                                ctx.font = "bold 8px 'Noto Sans'"
                                ctx.textAlign = "center"
                                ctx.textBaseline = "middle"
                                ctx.fillText("SWEET SPOT", g.hx, g.hy + 34)

                                // The widened image and the ghost speakers it implies
                                Stage.field(ctx, g, virtualHalf, R * 0.36, R * 0.72, Stage.ink.virtual, 3)
                                if (win.vMid < 100) {
                                    // Centre left alone by Mid: a mark at the front of the image
                                    var c = g.point(0, R * 0.72)
                                    ctx.beginPath()
                                    ctx.moveTo(c.x, c.y - 5); ctx.lineTo(c.x + 5, c.y); ctx.lineTo(c.x, c.y + 5); ctx.lineTo(c.x - 5, c.y)
                                    ctx.closePath()
                                    ctx.fillStyle = Stage.ink.image
                                    ctx.fill()
                                    ctx.strokeStyle = "rgba(255,255,255,0.8)"
                                    ctx.lineWidth = 1
                                    ctx.stroke()
                                }
                                if (virtualHalf - drawn > 6) {
                                    for (var s = -1; s <= 1; s += 2) {
                                        ctx.strokeStyle = Stage.rgba(Stage.ink.virtual, 0.55)
                                        ctx.lineWidth = 1.2
                                        ctx.lineCap = "round"
                                        Stage.dashedArc(ctx, g.hx, g.hy, speakerR, Stage.rad(-90 + s * (drawn + 7)), Stage.rad(-90 + s * (virtualHalf - 7)), 2, 3)
                                        Stage.speaker(ctx, g, s * virtualHalf, speakerR, Stage.ink.virtual, true, 2)
                                    }
                                }

                                // Crosstalk to the far ears, struck out in proportion to the depth
                                var cross = [[spL, rEar], [spR, lEar]]
                                for (var i = 0; i < 2; i++) {
                                    var a = cross[i][0], b = cross[i][1]
                                    ctx.strokeStyle = Stage.rgba(Stage.ink.cancel, 0.30 + 0.45 * reach)
                                    ctx.lineWidth = 1.4
                                    ctx.lineCap = "round"
                                    Stage.dashedLine(ctx, a.x, a.y, b.x, b.y, 3, 3)
                                    var m = { x: a.x + (b.x - a.x) * 0.56, y: a.y + (b.y - a.y) * 0.56 }
                                    ctx.save()
                                    ctx.globalAlpha = 0.45 + 0.55 * reach
                                    ctx.shadowColor = Stage.rgba(Stage.ink.cancel, 0.7)
                                    ctx.shadowBlur = 8
                                    ctx.fillStyle = Stage.ink.cancel
                                    Stage.ellipse(ctx, m.x, m.y, 7, 7)
                                    ctx.fill()
                                    ctx.restore()
                                    ctx.strokeStyle = "white"
                                    ctx.lineWidth = 1.6
                                    ctx.beginPath()
                                    ctx.moveTo(m.x - 3, m.y - 3); ctx.lineTo(m.x + 3, m.y + 3)
                                    ctx.moveTo(m.x + 3, m.y - 3); ctx.lineTo(m.x - 3, m.y + 3)
                                    ctx.stroke()
                                }

                                // Direct paths to the near ears
                                var direct = [[spL, lEar], [spR, rEar]]
                                for (var j = 0; j < 2; j++) {
                                    var p0 = direct[j][0], p1 = direct[j][1]
                                    var grad = ctx.createLinearGradient(p0.x, p0.y, p1.x, p1.y)
                                    grad.addColorStop(0, Stage.ink.image)
                                    grad.addColorStop(1, Stage.rgba(Stage.ink.image, 0.35))
                                    ctx.strokeStyle = grad
                                    ctx.lineWidth = 2.4
                                    ctx.lineCap = "round"
                                    ctx.beginPath()
                                    ctx.moveTo(p0.x, p0.y)
                                    ctx.lineTo(p1.x, p1.y)
                                    ctx.stroke()
                                }

                                Stage.speaker(ctx, g, -drawn, speakerR, Stage.ink.image, false, 3)
                                Stage.speaker(ctx, g, drawn, speakerR, Stage.ink.image, false, 3)
                                Stage.listener(ctx, g.hx, g.hy, Stage.ink.image, false)
                            }
                        }

                        // Legend
                        Row {
                            x: 10; y: 10
                            spacing: 6
                            Chip { dot: Stage.ink.image; text: win.isXTC ? "Speakers ±" + win.vSpan.toFixed(1) + "°" : "Width " + Math.round(win.vWidth) + "%" }
                            Chip { dot: win.isXTC ? Stage.ink.cancel : Stage.ink.bass; text: win.isXTC ? "Cancel " + win.vAtten.toFixed(1) + " dB" : "Bass " + Math.round(win.vBass) + "%" }
                        }
                        Chip {
                            anchors.right: parent.right
                            anchors.rightMargin: 10
                            y: 10
                            hasDot: win.isXTC
                            dot: Stage.ink.virtual
                            text: win.isXTC ? "Mid " + Math.round(win.vMid) + "%" : "Shelf " + Math.round(win.vShelf) + " Hz"
                        }
                        Chip {
                            visible: !win.spatialOn
                            anchors.right: parent.right
                            anchors.bottom: parent.bottom
                            anchors.margins: 10
                            hasDot: false
                            text: "Bypassed"
                        }
                    }

                    Text {
                        textFormat: Text.PlainText
                        width: parent.width
                        wrapMode: Text.WordWrap
                        font.pixelSize: 11
                        color: win.secondary
                        // As tall as the longest caption, so switching keeps the height
                        height: Math.max(implicitHeight, captionMetrics.height)
                        text: win.isXTC ? "Each speaker also sends an inverted, delayed copy of the other side that cancels its leak to the far ear, so the image reaches beyond the speakers. Sit centred: the sweet spot is narrow."
                            : win.onHeadphones ? "Width scales the difference between the channels; the centre stays where it is. These pairs are also crossfed for headphones."
                            : "Width scales the difference between the channels; anything in the centre stays put, so the mono sum is unchanged."
                        Text {
                            id: captionMetrics
                            visible: false
                            width: parent.width
                            wrapMode: Text.WordWrap
                            font.pixelSize: 11
                            text: "Each speaker also sends an inverted, delayed copy of the other side that cancels its leak to the far ear, so the image reaches beyond the speakers. Sit centred: the sweet spot is narrow."
                        }
                    }
                }

                Divider { width: leftCol.inner }

                // ── Output pairs ──
                Column {
                    width: leftCol.inner
                    spacing: 10
                    Item {
                        width: parent.width
                        height: 18
                        SectionLabel { text: "OUTPUT PAIRS"; anchors.verticalCenter: parent.verticalCenter }
                        MenuLink {
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            text: "Presets"
                            menu: pairMenu
                            enabled: win.connected
                            opacity: enabled ? 1 : 0.4
                        }
                    }
                    Row {
                        id: pairRow
                        width: parent.width
                        spacing: 6
                        Repeater {
                            model: win.pairCount
                            Rectangle {
                                readonly property bool on: (win.pairMask & (1 << index)) !== 0
                                readonly property bool phones: bridge.crossfeedEnabled && (bridge.crossfeedOutputPairMask & (1 << index)) !== 0
                                width: (pairRow.width - 6 * (win.pairCount - 1)) / win.pairCount
                                height: 26
                                radius: 6
                                color: on ? win.accent : pairMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.12) : Qt.rgba(1, 1, 1, 0.07)
                                border.color: on ? "transparent" : Qt.rgba(1, 1, 1, 0.08)
                                Row {
                                    anchors.centerIn: parent
                                    spacing: 5
                                    Text {
                                        textFormat: Text.PlainText
                                        text: index + 1
                                        font.pixelSize: 12
                                        font.weight: Font.DemiBold
                                        color: parent.parent.on ? "white" : Qt.rgba(1, 1, 1, 0.6)
                                    }
                                    Icon {
                                        anchors.verticalCenter: parent.verticalCenter
                                        name: parent.parent.phones ? "headphones" : "hifispeaker2"
                                        size: 12
                                        opacity: 0.8
                                        color: parent.parent.on ? "white" : Qt.rgba(1, 1, 1, 0.6)
                                    }
                                }
                                MouseArea {
                                    id: pairMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    enabled: win.connected
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: bridge.setSpatialParam(win.pPairs, win.pairMask ^ (1 << index))
                                    ToolTip.visible: containsMouse
                                    ToolTip.delay: 500
                                    ToolTip.text: win.outputName(2 * index) + " / " + win.outputName(2 * index + 1) + (parent.phones ? " (crossfed: headphones)" : "")
                                }
                            }
                        }
                    }
                    Text {
                        width: parent.width
                        wrapMode: Text.WordWrap
                        font.pixelSize: 11
                        color: win.secondary
                        text: "Runs on the stereo pairs selected, after the matrix and before crossfeed."
                    }
                }
            }

            Rectangle { width: 1; height: columns.height; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.08) }

            // ── Mode and parameters ──
            Column {
                id: rightCol
                width: columns.colWidth
                leftPadding: 16
                rightPadding: 16
                spacing: 14
                readonly property real inner: width - 32

                Column {
                    width: rightCol.inner
                    spacing: 10
                    SectionLabel { text: "MODE" }
                    Row {
                        spacing: 10
                        Repeater {
                            model: [
                                { title: "Width", detail: win.onHeadphones ? "Headphones or speakers" : "Speakers or headphones" },
                                { title: "Crosstalk Cancellation", detail: "Speakers only" }
                            ]
                            Rectangle {
                                readonly property bool on: (win.isXTC ? 1 : 0) === index
                                width: (rightCol.inner - 10) / 2
                                height: 46
                                radius: 8
                                color: on ? win.accent : modeMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.09) : Qt.rgba(1, 1, 1, 0.05)
                                border.color: on ? "transparent" : Qt.rgba(1, 1, 1, 0.08)
                                opacity: win.connected ? 1 : 0.5
                                Canvas {
                                    id: modeIcon
                                    x: 10
                                    anchors.verticalCenter: parent.verticalCenter
                                    width: 34; height: 28
                                    readonly property bool lit: parent.on
                                    readonly property int kind: index
                                    onLitChanged: requestPaint()
                                    onPaint: {
                                        var ctx = getContext("2d")
                                        ctx.reset()
                                        var c = lit ? "#ffffff" : "#3a96ff"
                                        var w = width, h = height
                                        ctx.fillStyle = c
                                        ctx.strokeStyle = c
                                        if (kind === 0) {
                                            // Two speakers with arrows pushing outward
                                            Stage.roundRect(ctx, w * 0.30 - 4, h * 0.30, 8, 11, 1.5); ctx.fill()
                                            Stage.roundRect(ctx, w * 0.70 - 4, h * 0.30, 8, 11, 1.5); ctx.fill()
                                            ctx.lineWidth = 1.5
                                            ctx.lineCap = "round"
                                            ctx.lineJoin = "round"
                                            ctx.beginPath()
                                            ctx.moveTo(w * 0.16, h * 0.75); ctx.lineTo(w * 0.02, h * 0.75)
                                            ctx.moveTo(w * 0.08, h * 0.62); ctx.lineTo(w * 0.02, h * 0.75); ctx.lineTo(w * 0.08, h * 0.88)
                                            ctx.moveTo(w * 0.84, h * 0.75); ctx.lineTo(w * 0.98, h * 0.75)
                                            ctx.moveTo(w * 0.92, h * 0.62); ctx.lineTo(w * 0.98, h * 0.75); ctx.lineTo(w * 0.92, h * 0.88)
                                            ctx.stroke()
                                        } else {
                                            // Two speakers, a head, and a crossed-out crosstalk path
                                            var lx = w * 0.25, rx = w * 0.75, sy = h * 0.22
                                            Stage.roundRect(ctx, lx - 4, sy - 5, 8, 10, 1.5); ctx.fill()
                                            Stage.roundRect(ctx, rx - 4, sy - 5, 8, 10, 1.5); ctx.fill()
                                            ctx.lineWidth = 1.3
                                            Stage.ellipse(ctx, w * 0.5, h * 0.68 + 5, 5, 5); ctx.stroke()
                                            ctx.lineWidth = 1
                                            Stage.dashedLine(ctx, lx, sy + 6, w * 0.5 + 5, h * 0.72, 2, 2)
                                            var mx = (lx + w * 0.5 + 5) / 2, my = (sy + 6 + h * 0.72) / 2
                                            ctx.lineWidth = 1.5
                                            ctx.beginPath()
                                            ctx.moveTo(mx - 3, my - 3); ctx.lineTo(mx + 3, my + 3)
                                            ctx.moveTo(mx + 3, my - 3); ctx.lineTo(mx - 3, my + 3)
                                            ctx.stroke()
                                        }
                                    }
                                }
                                Column {
                                    anchors.left: modeIcon.right
                                    anchors.leftMargin: 10
                                    anchors.right: parent.right
                                    anchors.rightMargin: 8
                                    anchors.verticalCenter: parent.verticalCenter
                                    spacing: 1
                                    Text { textFormat: Text.PlainText; width: parent.width; height: 17; fontSizeMode: Text.HorizontalFit; minimumPixelSize: 10; text: modelData.title; font.pixelSize: 12; font.weight: Font.DemiBold; color: parent.parent.on ? "white" : win.primaryText }
                                    Text { textFormat: Text.PlainText; width: parent.width; elide: Text.ElideRight; text: modelData.detail; font.pixelSize: 10; color: parent.parent.on ? Qt.rgba(1, 1, 1, 0.85) : win.secondary }
                                }
                                MouseArea {
                                    id: modeMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    enabled: win.connected
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: if (!parent.on) bridge.setSpatialParam(win.pMode, index)
                                }
                            }
                        }
                    }
                }

                Divider { width: rightCol.inner }

                // Both modes' rows stay laid out, so switching keeps the height
                Item {
                    width: rightCol.inner
                    height: Math.max(widthControls.height, xtcControls.height)
                    Column {
                        id: widthControls
                        width: parent.width
                        spacing: 14
                        visible: !win.isXTC
                        SectionLabel { text: "WIDTH" }
                        SpatialRow {
                            id: widthRow
                            param: win.pWidth; label: "Width"; unit: "%"; from: 0; to: 200; stepSize: 1; decimals: 0
                            leftHint: "Mono"; rightHint: "Double"
                            caption: "Side gain above the shelf corner. 100 % leaves the image as it is; 0 % is mono."
                        }
                        Divider {}
                        SpatialRow {
                            id: bassRow
                            param: win.pBassWidth; label: "Bass Width"; unit: "%"; from: 0; to: 200; stepSize: 1; decimals: 0
                            caption: "Side gain below the shelf corner. Gerzon's shuffler widens the bass most, where the ears hear width least."
                        }
                        Divider {}
                        SpatialRow {
                            id: shelfRow
                            param: win.pShelf; label: "Shelf Corner"; unit: "Hz"; from: 100; to: 1500; stepSize: 10; decimals: 0
                            caption: "Where the side gain changes from Bass Width to Width. Gerzon's shuffler corner is near 700 Hz."
                        }
                    }
                    Column {
                        id: xtcControls
                        width: parent.width
                        spacing: 14
                        visible: win.isXTC
                        SectionLabel { text: "CROSSTALK CANCELLATION" }
                        SpatialRow {
                            id: spanRow
                            param: win.pSpan; label: "Speaker Angle"; unit: "°"; from: 5; to: 30; stepSize: 0.5; decimals: 1
                            leftHint: "Close"; rightHint: "Wide"
                            caption: "Each speaker's angle from straight ahead, seen from your seat. It sets the cancellation delay, so measure it: ±10° suits a desktop pair, a standard stereo triangle is ±30°."
                        }
                        Divider {}
                        SpatialRow {
                            id: attenRow
                            param: win.pAtten; label: "Attenuation"; unit: "dB"; from: 2.5; to: 20; stepSize: 0.5; decimals: 1
                            caption: "How much quieter each cancelling pass is. Less attenuation cancels deeper and widens more, but costs headroom (up to +12 dB at 2.5 dB)."
                        }
                        Divider {}
                        SpatialRow {
                            id: midRow
                            param: win.pMid; label: "Mid Amount"; unit: "%"; from: 0; to: 100; stepSize: 1; decimals: 0
                            caption: "100 % is the full canceller: each ear gets exactly its own channel. Lower values leave the centre untouched and cancel only the side signal, trading cancellation for less colouration of voices."
                        }
                    }
                }

                Divider { width: rightCol.inner }

                SpatialRow {
                    id: trimRow
                    width: rightCol.inner
                    param: win.pTrim; label: "Trim"; unit: "dB"; from: -12; to: 0; stepSize: 0.5; decimals: 1
                    caption: "Output level of the stage, in both modes. Lower it to keep headroom for the boost below."
                }

                // What the stage can add above the input level
                Row {
                    spacing: 6
                    Icon {
                        anchors.verticalCenter: parent.verticalCenter
                        name: win.worstBoostDB > 3 ? "warning" : "speaker"
                        size: 12
                        color: win.worstBoostDB > 3 ? "#ff9f0a" : win.secondary
                    }
                    Text {
                        textFormat: Text.PlainText
                        text: win.worstBoostDB > 0.05 ? "Can boost by up to " + (win.worstBoostDB >= 0 ? "+" : "") + win.worstBoostDB.toFixed(1) + " dB" : "No boost above the input level"
                        font.pixelSize: 11
                        font.weight: Font.Medium
                        color: win.primaryText
                        MouseArea { id: boostHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton }
                        ToolTip.visible: boostHover.containsMouse
                        ToolTip.delay: 500
                        ToolTip.text: win.isXTC
                            ? "The canceller is a resonant loop: some frequencies come out louder than they went in. Lower the trim or use the output limiter on these outputs."
                            : "Content that differs between the channels (anti-phase in the extreme) is raised by the larger width. Lower the trim or use the output limiter."
                    }
                }

                // ── Warnings ──
                Column {
                    width: rightCol.inner
                    spacing: 6
                    Note {
                        visible: win.spatialOn && (win.pairMask & win.allPairs) === 0
                        text: "No output pair is selected, so nothing is processed."
                    }
                    Note {
                        visible: win.isXTC && win.headphonePairs !== 0
                        text: "Crossfeed also runs on pair " + win.pairList(win.headphonePairs) + ". Crosstalk cancellation is for loudspeakers and crossfeed for headphones; on headphones use Width."
                    }
                    Note {
                        visible: !win.isXTC && win.headphonePairs !== 0 && win.spatialOn
                        warning: false
                        text: "Crossfeed also runs on pair " + win.pairList(win.headphonePairs) + ". They work together, but crossfeed narrows what Width widens."
                    }
                    Note {
                        visible: win.isXTC && win.unlinkedLimiterPairs !== 0
                        text: "The output limiter on pair " + win.pairList(win.unlinkedLimiterPairs) + " is not linked. Unlinked limiting breaks the cancellation; put both outputs in one link group."
                    }
                }
            }
        }
    }

    ChoiceMenu {
        id: startMenu
        parent: Overlay.overlay
        width: 340
        alignRight: true
        currentValue: {
            // The starting point the current settings match, if any
            for (var i = 0; i < win.startingPoints.length; i++) {
                var s = win.startingPoints[i]
                if ((s.mode === 1) !== win.isXTC) continue
                if (s.mode === 0 && win.p(win.pWidth) === s.width && win.p(win.pBassWidth) === s.bass && win.p(win.pShelf) === win.defaults[2]) return i
                if (s.mode === 1 && win.p(win.pSpan) === s.span && win.p(win.pAtten) === s.atten && win.p(win.pMid) === s.mid) return i
            }
            return -1
        }
        options: {
            var o = [{ header: "Width" }]
            for (var i = 0; i < 4; i++) o.push({ value: i, text: win.startingPoints[i].name, detail: win.startingPoints[i].detail })
            o.push({ header: "Crosstalk cancellation (speakers)" })
            for (var j = 4; j < 7; j++) o.push({ value: j, text: win.startingPoints[j].name, detail: win.startingPoints[j].detail })
            return o
        }
        onChosen: win.applyStartingPoint(value)
    }

    ActionMenu {
        id: pairMenu
        parent: Overlay.overlay
        items: [
            { key: "all", text: "All pairs" },
            { key: "first", text: "Pair 1 only" },
            { key: "none", text: "None" }
        ]
        onTriggered: bridge.setSpatialParam(win.pPairs, key === "all" ? win.allPairs : key === "first" ? 1 : 0)
    }
}

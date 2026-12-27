import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Window 2.15
import Qt.labs.settings 1.0
import "components"
import "upmix.js" as Upmix
import "stage.js" as Stage

// Stereo Upmixer (v2, RP2350): two profiles, each turning a pair of inputs
// into up to seven speakers routed straight to outputs. Laid out as the
// macOS UpmixerView: layouts and the room on the left (click a speaker to
// choose its outputs), the input and the two engines on the right.
AppWindow {
    id: win
    fitHeight: header.height + flick.contentHeight
    title: "Stereo Upmixer"
    visible: false
    width: 980
    height: 640 + titlebarHeight
    minimumWidth: 940
    minimumHeight: 420 + titlebarHeight

    Settings {
        id: prefs
        category: "stereoUpmixer"
        property int engineTab: 0
    }

    readonly property bool supported: bridge.upmixSupported
    readonly property bool connected: bridge.connected
    // The profile on screen. Which one runs is the device's decision.
    property int selected: 0
    readonly property var profiles: supported ? bridge.upmixProfiles : []
    readonly property var profile: profiles.length > selected ? profiles[selected] : null
    function param(id) { return profile ? Number(profile.params[id]) : 0 }
    function route(g) { return profile ? profile.routes[g] : { mask: 0, trimDb: 0, invert: false } }

    readonly property int centerMode: Math.round(param(Upmix.P_CENTER_MODE))
    readonly property int surroundMode: Math.round(param(Upmix.P_SURROUND_MODE))
    readonly property bool centreOff: centerMode === Upmix.CENTER_OFF
    readonly property bool centreAdaptive: centerMode === Upmix.CENTER_ADAPTIVE
    readonly property bool surroundOn: surroundMode !== Upmix.SURROUND_OFF
    readonly property int srcA: Math.round(param(Upmix.P_SOURCE_A))
    readonly property int srcB: Math.round(param(Upmix.P_SOURCE_B))
    readonly property int counts: Math.round(param(Upmix.P_COUNTS))
    readonly property int routedMask: Upmix.routedMask(profile)
    readonly property bool backRouted: (route(Upmix.GEN_BA).mask | route(Upmix.GEN_BB).mask) !== 0
    readonly property int outputCount: bridge.numOutputChannels
    readonly property int inputCount: Math.max(2, bridge.numInputChannels)
    // The input the device sees now (decoded S/PDIF counts 6)
    readonly property int activeInputs: Math.min(bridge.numInputChannels, Math.max(2, bridge.activeInputChannels))

    // Names and output enables are read through functions: re-read them
    // when the device state changes
    property int rev: 0
    Connections { target: bridge; function onStateChanged() { win.rev++ } }

    function inputName(i) { rev; return bridge.channelName(bridge.inputAppId(i)) }
    function outputName(o) { rev; return bridge.channelName(o + 2) }
    function outputOn(o) { rev; return bridge.outputEnabled(o) }

    // Live status, polled about 16 times a second while the window shows
    property var status: ({})
    Timer {
        interval: 60
        repeat: true
        running: win.visible && win.visibility !== Window.Minimized && win.supported && win.connected
        triggeredOnStart: true
        onTriggered: win.status = bridge.fetchUpmixStatus()
        onRunningChanged: if (!running) win.status = ({})
    }
    onVisibleChanged: if (visible && supported) bridge.refreshUpmixConfig()
    readonly property bool engineActive: status.active === true
    readonly property int runningProfile: engineActive && status.activeProfile !== undefined ? status.activeProfile : -1
    readonly property bool live: engineActive && runningProfile === selected

    function statusText() {
        if (!connected) return "No device connected"
        if (engineActive && runningProfile >= 0)
            return runningProfile === selected ? "Running" : "Profile " + (runningProfile + 1) + " is running"
        switch (status.parkedReason) {
        case 1: return "Idle: both profiles are off"
        case 2: return "Idle: no profile serves " + activeInputs + "-channel input"
        case 3: return "Idle: sample rate above 48 kHz"
        case 4: return "Idle: a source channel is not in the input"
        case 5: return "Fading out"
        case 6: return "Idle: no speaker is assigned"
        default: return "Idle"
        }
    }
    readonly property color statusColor: !connected ? Qt.rgba(1, 1, 1, 0.35) : live ? "#32d74b" : engineActive ? "#0a7cff" : "#ff9f0a"

    function setParam(id, v, sendOnly) { bridge.setUpmixProfileParam(selected, id, v, sendOnly === true) }
    function setRoute(g, mask, trim, invert) { bridge.setUpmixRoute(selected, g, mask, Upmix.snapTrim(trim), invert) }

    readonly property color secondary: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    readonly property color primaryText: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
    readonly property color accent: isMacOS ? MacColors.accent : "#0a7cff"

    component Divider: Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.08) }

    // A note under the controls: info (grey) or a warning (orange triangle)
    component Note: Row {
        property alias text: noteText.text
        property bool warning: true
        width: parent.width
        spacing: 6
        Icon {
            name: parent.warning ? "warning" : "info"
            size: 12
            y: 1
            color: parent.warning ? "#ff9f0a" : win.secondary
        }
        Text {
            id: noteText
            width: parent.width - 18
            wrapMode: Text.WordWrap
            font.pixelSize: 11
            color: parent.warning ? win.primaryText : win.secondary
        }
    }

    // Small-caps rule label inside a tab (STEERING, BAND LIMIT)
    component RuleLabel: Item {
        property string text: ""
        property string trailing: ""
        width: parent.width
        height: 14
        Text {
            id: ruleText
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: parent.text
            font.pixelSize: 10
            font.weight: Font.Bold
            font.letterSpacing: 0.4
            color: win.secondary
        }
        Text {
            id: ruleTrailing
            textFormat: Text.PlainText
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            text: parent.trailing
            font.pixelSize: 10
            color: win.secondary
        }
        Rectangle {
            anchors.left: ruleText.right
            anchors.leftMargin: 6
            anchors.right: ruleTrailing.left
            anchors.rightMargin: parent.trailing !== "" ? 6 : 0
            anchors.verticalCenter: parent.verticalCenter
            height: 1
            color: Qt.rgba(1, 1, 1, 0.08)
        }
    }

    // A parameter of the selected profile; its macOS help text is the tooltip
    component UpmixRow: ParamRow {
        property int param: 0
        property bool on: true
        enabled: win.connected && on
        opacity: on ? 1 : 0.5
        value: win.param(param)
        onLiveChanged: win.setParam(param, v, true)
        onCommitted: win.setParam(param, v)
    }

    // A text button with no bezel (Clear, Not used)
    component LinkButton: Text {
        id: link
        textFormat: Text.PlainText
        signal clicked()
        font.pixelSize: 12
        color: !enabled ? Qt.rgba(1, 1, 1, 0.3) : linkMouse.containsMouse ? "white" : Qt.rgba(1, 1, 1, 0.75)
        property string tip: ""
        MouseArea {
            id: linkMouse
            anchors.fill: parent
            anchors.margins: -3
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: link.clicked()
        }
        ToolTip.visible: linkMouse.containsMouse && tip !== ""
        ToolTip.delay: 500
        ToolTip.text: tip
    }

    ToolHeader {
        id: header
        width: parent.width
        icon: "hifispeaker2"
        title: "Stereo Upmixer"
        subtitle: "Turns a stereo pair into centre and surround speakers. Pick a layout, then click any speaker to choose its outputs."
        checked: Upmix.enabled(win.profile)
        enabled: win.supported
        switchTip: "Turn profile " + (win.selected + 1) + " on or off"
        onToggled: win.setParam(Upmix.P_ENABLED, enable ? 1 : 0)
        accessories: [
            Row {
                id: profileTabs
                visible: win.supported
                anchors.verticalCenter: parent.verticalCenter
                spacing: 6
                Repeater {
                    model: 2
                    Rectangle {
                        readonly property var pr: win.profiles.length > index ? win.profiles[index] : null
                        readonly property bool on: win.selected === index
                        readonly property bool running: win.engineActive && win.runningProfile === index
                        width: 104
                        height: 34
                        radius: 7
                        color: on ? Qt.rgba(0.04, 0.49, 1, 0.16) : tabMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : Qt.rgba(1, 1, 1, 0.05)
                        border.color: on ? Qt.rgba(0.04, 0.49, 1, 0.7) : Qt.rgba(1, 1, 1, 0.08)
                        Column {
                            x: 9
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 0
                            Row {
                                spacing: 5
                                Rectangle {
                                    width: 6; height: 6; radius: 3
                                    anchors.verticalCenter: parent.verticalCenter
                                    color: parent.parent.parent.running ? "#32d74b" : Upmix.enabled(parent.parent.parent.pr) ? win.accent : Qt.rgba(1, 1, 1, 0.3)
                                }
                                Text { textFormat: Text.PlainText; text: "Profile " + (index + 1); font.pixelSize: 12; font.weight: Font.DemiBold; color: win.primaryText }
                            }
                            Text {
                                textFormat: Text.PlainText
                                leftPadding: 11
                                readonly property var pr: parent.parent.pr
                                text: Upmix.enabled(pr) ? Upmix.countsText(Upmix.counts(pr)) + " input" : "Off"
                                font.pixelSize: 10
                                color: win.secondary
                            }
                        }
                        MouseArea {
                            id: tabMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: { routePopover.close(); win.selected = index }
                            ToolTip.visible: containsMouse
                            ToolTip.delay: 600
                            ToolTip.text: "Two complete setups share the engine, for example one for stereo input and one for a 5.1 stream. The lowest enabled profile that serves the active input runs."
                        }
                    }
                }
            }
        ]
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

        // ── Not available ──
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
                text: win.connected ? "Requires an RP2350 device with firmware wire format V35 or newer." : "No device connected"
                font.pixelSize: 13
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.75)
            }
            Text {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                text: "The upmixer runs at 48 kHz or below."
                font.pixelSize: 11
                color: win.secondary
            }
        }

        Row {
            id: columns
            visible: win.supported
            y: 16
            height: Math.max(leftCol.height, rightCol.height)

            // ── Layouts and the room ──
            Column {
                id: leftCol
                x: 0
                width: win.width - rightCol.width - 1
                leftPadding: 16
                rightPadding: 16
                spacing: 12
                readonly property real inner: width - 32

                Item {
                    width: leftCol.inner
                    height: 18
                    SectionLabel { text: "SPEAKER LAYOUT"; anchors.verticalCenter: parent.verticalCenter }
                    Row {
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 12
                        Text {
                            visible: layoutCards.current < 0 && win.routedMask !== 0
                            text: "Custom"
                            font.pixelSize: 11
                            font.weight: Font.Medium
                            color: win.secondary
                        }
                        LinkButton {
                            text: "Clear"
                            enabled: win.connected && win.routedMask !== 0
                            tip: "Unassign every speaker in this profile"
                            onClicked: {
                                for (var g = 0; g < Upmix.NUM_GEN; g++) {
                                    var r = win.route(g)
                                    if (r.mask !== 0 || r.trimDb !== 0 || r.invert) bridge.setUpmixRoute(win.selected, g, 0, 0, false)
                                }
                            }
                        }
                    }
                }

                Row {
                    id: layoutCards
                    readonly property int current: Upmix.currentTemplate(win.profile)
                    width: leftCol.inner
                    spacing: 6
                    Repeater {
                        model: Upmix.templates.length
                        Rectangle {
                            readonly property var t: Upmix.templates[index]
                            readonly property bool on: layoutCards.current === index
                            width: (layoutCards.width - 6 * (Upmix.templates.length - 1)) / Upmix.templates.length
                            height: 58
                            radius: 8
                            color: on ? win.accent : cardMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.09) : Qt.rgba(1, 1, 1, 0.05)
                            border.color: on ? "transparent" : Qt.rgba(1, 1, 1, 0.08)
                            opacity: win.connected ? 1 : 0.5
                            // A tiny room: a dot per generated channel, lit where the layout uses it
                            Canvas {
                                id: layoutIcon
                                anchors.horizontalCenter: parent.horizontalCenter
                                y: 7
                                width: 46
                                height: 30
                                readonly property var routed: Upmix.routedChannels(parent.t)
                                onPaint: {
                                    var ctx = getContext("2d")
                                    ctx.reset()
                                    var cx = width / 2, cy = height * 0.55, rx = width * 0.42, ry = height * 0.42
                                    ctx.fillStyle = "rgba(255,255,255,0.45)"
                                    ctx.beginPath(); ctx.ellipse(cx - 3, cy - 3, 6, 6); ctx.fill()
                                    for (var g = 0; g < Upmix.NUM_GEN; g++) {
                                        var a = Upmix.angles[g] * Math.PI / 180
                                        var px = cx + rx * Math.sin(a), py = cy - ry * Math.cos(a)
                                        var r = routed[g] ? 3.2 : 2.2
                                        ctx.beginPath(); ctx.ellipse(px - r, py - r, 2 * r, 2 * r)
                                        if (routed[g]) { ctx.fillStyle = Upmix.colors[g]; ctx.fill() }
                                        else { ctx.strokeStyle = "rgba(255,255,255,0.25)"; ctx.lineWidth = 0.8; ctx.stroke() }
                                    }
                                }
                            }
                            Text {
                                textFormat: Text.PlainText
                                anchors.horizontalCenter: parent.horizontalCenter
                                anchors.bottom: parent.bottom
                                anchors.bottomMargin: 6
                                width: parent.width - 6
                                horizontalAlignment: Text.AlignHCenter
                                elide: Text.ElideRight
                                text: parent.t.name
                                font.pixelSize: 11
                                font.weight: Font.DemiBold
                                color: parent.on ? "white" : win.primaryText
                            }
                            MouseArea {
                                id: cardMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: win.connected ? Qt.PointingHandCursor : Qt.ArrowCursor
                                onClicked: if (win.connected && win.profile) bridge.applyUpmixProfile(win.selected, parent.t.build(win.profile))
                                ToolTip.visible: containsMouse
                                ToolTip.delay: 500
                                ToolTip.text: parent.t.detail + " Routing assumes the output order L R C LFE Ls Rs Lb Rb."
                            }
                        }
                    }
                }

                // ── The room ──
                Rectangle {
                    id: room
                    width: leftCol.inner
                    height: 380
                    radius: 12
                    clip: true
                    gradient: Gradient {
                        GradientStop { position: 0; color: Qt.rgba(1, 1, 1, 0.05) }
                        GradientStop { position: 1; color: Qt.rgba(1, 1, 1, 0.015) }
                    }
                    border.color: Qt.rgba(1, 1, 1, 0.10)

                    // Geometry: the listener in the middle, speakers on an ellipse
                    readonly property real cx: width / 2
                    readonly property real cy: height * 0.46
                    readonly property real rx: Math.min(width * 0.38, 230)
                    readonly property real ry: height * 0.355
                    function pt(g, scale) {
                        var a = Upmix.angles[g] * Math.PI / 180
                        return Qt.point(cx + rx * scale * Math.sin(a), cy - ry * scale * Math.cos(a))
                    }

                    // Rings, spokes and the listener: repaint on resize only
                    Canvas {
                        anchors.fill: parent
                        onWidthChanged: requestPaint()
                        onHeightChanged: requestPaint()
                        onPaint: {
                            var ctx = getContext("2d")
                            ctx.reset()
                            var f = [0.38, 0.69, 1.0]
                            ctx.lineWidth = 1
                            for (var i = 0; i < 3; i++) {
                                ctx.strokeStyle = f[i] === 1 ? "rgba(255,255,255,0.09)" : "rgba(255,255,255,0.05)"
                                if (f[i] === 1) Stage.dashedEllipse(ctx, room.cx, room.cy, room.rx, room.ry, 3, 4)
                                else { ctx.beginPath(); ctx.ellipse(room.cx - room.rx * f[i], room.cy - room.ry * f[i], 2 * room.rx * f[i], 2 * room.ry * f[i]); ctx.stroke() }
                            }
                            ctx.strokeStyle = "rgba(255,255,255,0.04)"
                            ctx.beginPath()
                            for (var g = 0; g < Upmix.NUM_GEN; g++) {
                                var a = room.pt(g, 0.18), b = room.pt(g, 0.9)
                                ctx.moveTo(a.x, a.y); ctx.lineTo(b.x, b.y)
                            }
                            ctx.stroke()
                        }
                    }

                    // Beams from each assigned speaker to the listener, brighter
                    // with the live level; repaints only when a route, an engine
                    // or a (quantised) level changes
                    Canvas {
                        id: beams
                        anchors.fill: parent
                        readonly property string key: {
                            var k = []
                            for (var g = 0; g < Upmix.NUM_GEN; g++) {
                                var on = win.route(g).mask !== 0 && !Upmix.silent(g, win.profile)
                                k.push(on ? Math.round(speakers.level(g) * 25) : -1)
                            }
                            return k.join(",") + "|" + width + "x" + height
                        }
                        onKeyChanged: requestPaint()
                        onPaint: {
                            var ctx = getContext("2d")
                            ctx.reset()
                            var parts = key.split("|")[0].split(",")
                            for (var g = 0; g < Upmix.NUM_GEN; g++) {
                                var lv = Number(parts[g])
                                if (lv < 0) continue
                                var s = room.pt(g, 0.9), hx = room.cx, hy = room.cy
                                var dx = hx - s.x, dy = hy - s.y, len = Math.max(1, Math.sqrt(dx * dx + dy * dy))
                                var px = -dy / len, py = dx / len
                                var a = 0.16 + 0.42 * lv / 25
                                var grad = ctx.createLinearGradient(s.x, s.y, hx, hy)
                                grad.addColorStop(0, Stage.rgba(Upmix.colors[g], a))
                                grad.addColorStop(1, Stage.rgba(Upmix.colors[g], 0))
                                ctx.fillStyle = grad
                                ctx.beginPath()
                                ctx.moveTo(s.x + px * 13, s.y + py * 13)
                                ctx.lineTo(hx + px * 3, hy + py * 3)
                                ctx.lineTo(hx - px * 3, hy - py * 3)
                                ctx.lineTo(s.x - px * 13, s.y - py * 13)
                                ctx.closePath()
                                ctx.fill()
                                // The speaker's glow
                                var glow = ctx.createRadialGradient(s.x, s.y, 4, s.x, s.y, 22 + 14 * lv / 25)
                                glow.addColorStop(0, Stage.rgba(Upmix.colors[g], 0.30 + 0.45 * lv / 25))
                                glow.addColorStop(1, Stage.rgba(Upmix.colors[g], 0))
                                ctx.fillStyle = glow
                                ctx.beginPath()
                                ctx.ellipse(s.x - 36, s.y - 36, 72, 72)
                                ctx.fill()
                            }
                            Stage.listener(ctx, room.cx, room.cy, win.accent, false)
                        }
                    }

                    // The speakers
                    Item {
                        id: speakers
                        anchors.fill: parent
                        function level(g) {
                            if (!win.live || !win.status.genPeak) return 0
                            return Upmix.level(win.status.genPeak[g])
                        }
                        Repeater {
                            model: Upmix.NUM_GEN
                            Item {
                                id: spk
                                readonly property int g: index
                                readonly property var r: win.route(g)
                                readonly property bool routed: r.mask !== 0
                                readonly property bool silent: Upmix.silent(g, win.profile)
                                readonly property color tint: Upmix.colors[g]
                                readonly property real angle: Upmix.angles[g]
                                readonly property bool below: Math.cos(angle * Math.PI / 180) > -0.3
                                readonly property bool clip: win.live && ((win.status.genClip || 0) & (1 << g)) !== 0
                                readonly property point pos: room.pt(g, 1)
                                x: pos.x - 14
                                y: pos.y - 16
                                width: 28
                                height: 32
                                z: spkMouse.containsMouse ? 2 : 1

                                // Cabinet seen from above, facing the listener
                                Canvas {
                                    anchors.centerIn: parent
                                    width: 34; height: 34
                                    rotation: spk.angle
                                    readonly property string key: spk.routed + "/" + spk.silent
                                    onKeyChanged: requestPaint()
                                    onPaint: {
                                        var ctx = getContext("2d")
                                        ctx.reset()
                                        ctx.translate(5, 3)
                                        if (spk.routed) {
                                            ctx.globalAlpha = spk.silent ? 0.55 : 1
                                            var grad = ctx.createLinearGradient(0, 0, 24, 28)
                                            grad.addColorStop(0, "#757575")
                                            grad.addColorStop(1, "#333333")
                                            ctx.fillStyle = grad
                                            Stage.roundRect(ctx, 0, 0, 24, 28, 5)
                                            ctx.fill()
                                            ctx.strokeStyle = "rgba(255,255,255,0.18)"
                                            ctx.lineWidth = 0.8
                                            ctx.stroke()
                                            ctx.fillStyle = spk.silent ? "rgba(255,255,255,0.4)" : String(spk.tint)
                                            Stage.roundRect(ctx, 0, 23, 24, 5, 2)
                                            ctx.fill()
                                        } else {
                                            ctx.fillStyle = Stage.rgba(spk.tint, 0.06)
                                            Stage.roundRect(ctx, 0, 0, 24, 28, 5)
                                            ctx.fill()
                                            ctx.strokeStyle = Stage.rgba(spk.tint, 0.55)
                                            ctx.lineWidth = 1.1
                                            Stage.dashedRoundRect(ctx, 0, 0, 24, 28, 5, 3, 2.5)
                                        }
                                    }
                                }
                                Icon {
                                    visible: !spk.routed
                                    anchors.centerIn: parent
                                    name: "plus"
                                    size: 11
                                    color: Stage.rgba(spk.tint, 0.85)
                                }
                                Rectangle {
                                    visible: spk.clip
                                    x: 14 + 13 - 3.5; y: 16 - 14 - 3.5
                                    width: 7; height: 7; radius: 3.5
                                    color: "#ff453a"
                                }

                                // Name, polarity, trim and outputs
                                Rectangle {
                                    id: tag
                                    anchors.horizontalCenter: parent.horizontalCenter
                                    y: spk.below ? parent.height / 2 + 36 - height / 2 : parent.height / 2 - 36 - height / 2
                                    width: tagColumn.width + 14
                                    height: tagColumn.height + 6
                                    radius: 9
                                    color: Qt.rgba(0.118, 0.118, 0.125, 0.88)
                                    border.color: spk.routed ? Stage.rgba(spk.tint, 0.45) : Qt.rgba(1, 1, 1, 0.08)
                                    Column {
                                        id: tagColumn
                                        anchors.centerIn: parent
                                        spacing: 0
                                        Row {
                                            anchors.horizontalCenter: parent.horizontalCenter
                                            spacing: 4
                                            Text {
                                                textFormat: Text.PlainText
                                                text: Upmix.names[spk.g]
                                                font.pixelSize: 10
                                                font.weight: Font.Bold
                                                color: spk.routed ? spk.tint : win.secondary
                                            }
                                            Text {
                                                visible: spk.r.invert === true
                                                text: "Ø"
                                                font.pixelSize: 10
                                                font.weight: Font.Bold
                                                color: "#ff9f0a"
                                            }
                                            Text {
                                                textFormat: Text.PlainText
                                                visible: spk.routed && spk.r.trimDb !== 0
                                                text: (spk.r.trimDb > 0 ? "+" : "") + Number(spk.r.trimDb).toFixed(1)
                                                font.pixelSize: 9
                                                color: win.secondary
                                            }
                                        }
                                        Text {
                                            textFormat: Text.PlainText
                                            anchors.horizontalCenter: parent.horizontalCenter
                                            text: {
                                                if (spk.silent && spk.routed) return "Engine off"
                                                var outs = []
                                                for (var o = 0; o < win.outputCount; o++) if (spk.r.mask & (1 << o)) outs.push(o)
                                                if (outs.length === 0) return "Not used"
                                                if (outs.length > 2) return "Outputs " + outs.map(function (x) { return x + 1 }).join(",")
                                                return outs.map(function (x) { return (x + 1) + " " + win.outputName(x) }).join(" + ")
                                            }
                                            font.pixelSize: 9
                                            color: spk.routed && !spk.silent ? Qt.rgba(1, 1, 1, 0.75) : win.secondary
                                        }
                                    }
                                }

                                MouseArea {
                                    id: spkMouse
                                    anchors.fill: parent
                                    anchors.margins: -4
                                    hoverEnabled: true
                                    enabled: win.connected
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: routePopover.openFor(spk.g, spk)
                                    ToolTip.visible: containsMouse && !routePopover.visible
                                    ToolTip.delay: 600
                                    ToolTip.text: Upmix.names[spk.g] + ": " + Upmix.help(spk.g) + " Click to choose its outputs."
                                }
                            }
                        }
                    }

                    // Hint and source along the top
                    Row {
                        x: 10; y: 10
                        spacing: 5
                        Icon { name: "cursor-click"; size: 11; color: win.secondary; anchors.verticalCenter: parent.verticalCenter }
                        Text { textFormat: Text.PlainText; text: "Click a speaker to choose its outputs"; font.pixelSize: 11; color: win.secondary }
                    }
                    Rectangle {
                        anchors.right: parent.right
                        anchors.rightMargin: 10
                        y: 9
                        width: sourceRow.width + 16
                        height: 20
                        radius: 10
                        color: Qt.rgba(0.118, 0.118, 0.125, 0.85)
                        border.color: Qt.rgba(1, 1, 1, 0.08)
                        Row {
                            id: sourceRow
                            anchors.centerIn: parent
                            spacing: 4
                            Text { textFormat: Text.PlainText; text: "From"; font.pixelSize: 11; color: win.secondary }
                            Text {
                                textFormat: Text.PlainText
                                text: win.inputName(win.srcA) + " + " + win.inputName(win.srcB)
                                font.pixelSize: 11
                                font.weight: Font.DemiBold
                                color: win.primaryText
                            }
                        }
                    }

                    // Engine state along the bottom
                    Rectangle {
                        x: 10
                        anchors.bottom: parent.bottom
                        anchors.bottomMargin: 10
                        width: parent.width - 20
                        height: 26
                        radius: 8
                        color: Qt.rgba(0.118, 0.118, 0.125, 0.85)
                        border.color: Qt.rgba(1, 1, 1, 0.08)
                        Row {
                            x: 10
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 6
                            Rectangle { width: 7; height: 7; radius: 3.5; color: win.statusColor; anchors.verticalCenter: parent.verticalCenter }
                            Text {
                                textFormat: Text.PlainText
                                text: win.statusText()
                                font.pixelSize: 11
                                font.weight: Font.Medium
                                color: win.engineActive ? win.primaryText : win.secondary
                            }
                        }
                        Row {
                            anchors.right: parent.right
                            anchors.rightMargin: 10
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 14
                            visible: win.engineActive
                            Repeater {
                                model: [
                                    { label: "Correlation", show: true },
                                    { label: "Centre", show: true }
                                ]
                                Row {
                                    readonly property bool isCentre: index === 1
                                    visible: !isCentre || (win.live && !win.centreOff)
                                    readonly property real value: isCentre ? (win.status.centerGain || 0) : ((win.status.correlation || 0) + 1) / 2
                                    spacing: 5
                                    Text { textFormat: Text.PlainText; text: modelData.label; font.pixelSize: 10; color: win.secondary; anchors.verticalCenter: parent.verticalCenter }
                                    Rectangle {
                                        width: 54; height: 5; radius: 2.5
                                        anchors.verticalCenter: parent.verticalCenter
                                        color: Qt.rgba(1, 1, 1, 0.12)
                                        Rectangle {
                                            width: Math.max(0, Math.min(1, parent.parent.value)) * 54
                                            height: 5; radius: 2.5
                                            color: parent.parent.isCentre ? Upmix.colors[Upmix.GEN_C] : win.accent
                                        }
                                    }
                                    Text {
                                        textFormat: Text.PlainText
                                        width: 36
                                        horizontalAlignment: Text.AlignRight
                                        anchors.verticalCenter: parent.verticalCenter
                                        text: parent.isCentre ? Math.round((win.status.centerGain || 0) * 100) + "%"
                                                              : ((win.status.correlation || 0) >= 0 ? "+" : "") + Number(win.status.correlation || 0).toFixed(2)
                                        font.pixelSize: 10
                                        color: win.secondary
                                    }
                                }
                            }
                        }
                    }
                }
            }

            Rectangle { width: 1; height: columns.height; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.08) }

            // ── Input and engines ──
            Column {
                id: rightCol
                width: 380
                leftPadding: 16
                rightPadding: 16
                spacing: 14
                readonly property real inner: width - 32
                enabled: win.connected

                Column {
                    width: rightCol.inner
                    spacing: 10
                    SectionLabel { text: "INPUT" }
                    Row {
                        spacing: 10
                        Repeater {
                            model: [{ title: "Source A", id: Upmix.P_SOURCE_A }, { title: "Source B", id: Upmix.P_SOURCE_B }]
                            Column {
                                width: (rightCol.inner - 10) / 2
                                spacing: 3
                                Text { textFormat: Text.PlainText; text: modelData.title; font.pixelSize: 10; font.weight: Font.DemiBold; color: win.secondary }
                                StyledComboBox {
                                    width: parent.width
                                    height: 26
                                    font.pixelSize: 12
                                    model: {
                                        win.rev   // names follow renames
                                        var n = []
                                        for (var i = 0; i < win.inputCount; i++) n.push((i + 1) + ": " + win.inputName(i))
                                        return n
                                    }
                                    selected: modelData.id === Upmix.P_SOURCE_A ? win.srcA : win.srcB
                                    onActivated: win.setParam(modelData.id, index)
                                }
                            }
                        }
                    }
                    Row {
                        spacing: 6
                        Text {
                            width: 56
                            anchors.verticalCenter: parent.verticalCenter
                            text: "Runs on"
                            font.pixelSize: 12
                            font.weight: Font.Medium
                            color: win.primaryText
                        }
                        Repeater {
                            model: 4
                            Rectangle {
                                readonly property bool on: (win.counts & (1 << index)) !== 0
                                width: 34; height: 22; radius: 6
                                color: on ? win.accent : countMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.12) : Qt.rgba(1, 1, 1, 0.07)
                                border.color: on ? "transparent" : Qt.rgba(1, 1, 1, 0.08)
                                Text {
                                    textFormat: Text.PlainText
                                    anchors.centerIn: parent
                                    text: 2 * (index + 1)
                                    font.pixelSize: 12
                                    font.weight: Font.DemiBold
                                    color: parent.on ? "white" : Qt.rgba(1, 1, 1, 0.6)
                                }
                                MouseArea {
                                    id: countMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: win.setParam(Upmix.P_COUNTS, win.counts ^ (1 << index))
                                    ToolTip.visible: containsMouse
                                    ToolTip.delay: 500
                                    ToolTip.text: "Run this profile while the active input has " + 2 * (index + 1) + " channels. A stereo-to-surround profile should run on 2 only, so a real 5.1 stream keeps its own centre and surrounds."
                                }
                            }
                        }
                        Text { textFormat: Text.PlainText; anchors.verticalCenter: parent.verticalCenter; text: "ch input"; font.pixelSize: 11; color: win.secondary }
                    }
                }

                Divider { width: rightCol.inner }

                // ── Engines: Centre and Ambience tabs ──
                Column {
                    width: rightCol.inner
                    spacing: 12
                    Row {
                        spacing: 6
                        Repeater {
                            model: [
                                { title: "Centre", gen: Upmix.GEN_C },
                                { title: "Ambience", gen: Upmix.GEN_SA }
                            ]
                            Rectangle {
                                readonly property bool on: prefs.engineTab === index
                                width: (rightCol.inner - 6) / 2
                                height: 28
                                radius: 7
                                color: on ? Qt.rgba(0.04, 0.49, 1, 0.16) : engMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : Qt.rgba(1, 1, 1, 0.05)
                                border.color: on ? Qt.rgba(0.04, 0.49, 1, 0.7) : Qt.rgba(1, 1, 1, 0.08)
                                Row {
                                    x: 10
                                    anchors.verticalCenter: parent.verticalCenter
                                    spacing: 6
                                    Rectangle { width: 7; height: 7; radius: 3.5; color: Upmix.colors[modelData.gen]; anchors.verticalCenter: parent.verticalCenter }
                                    Text { textFormat: Text.PlainText; text: modelData.title; font.pixelSize: 12; font.weight: Font.DemiBold; color: win.primaryText }
                                }
                                Text {
                                    textFormat: Text.PlainText
                                    anchors.right: parent.right
                                    anchors.rightMargin: 10
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: index === 0 ? (win.centreOff ? "Off" : win.centreAdaptive ? "Logician" : "Sinner")
                                                      : (!win.surroundOn ? "Off" : win.surroundMode === Upmix.SURROUND_ADAPTIVE ? "Logician" : "Sinner")
                                    font.pixelSize: 10
                                    font.weight: Font.Medium
                                    color: win.secondary
                                }
                                MouseArea {
                                    id: engMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: prefs.engineTab = index
                                }
                            }
                        }
                    }

                    // Both tabs stay laid out, so switching keeps the height
                    Item {
                        width: rightCol.inner
                        height: Math.max(centreTab.height, ambienceTab.height)

                        Column {
                            id: centreTab
                            width: parent.width
                            spacing: 10
                            visible: prefs.engineTab === 0
                            SegmentedControl {
                                width: parent.width
                                model: ["Off", "Sinner", "Logician"]
                                currentIndex: [Upmix.CENTER_OFF, Upmix.CENTER_PASSIVE, Upmix.CENTER_ADAPTIVE].indexOf(win.centerMode)
                                onActivated: win.setParam(Upmix.P_CENTER_MODE, [Upmix.CENTER_OFF, Upmix.CENTER_PASSIVE, Upmix.CENTER_ADAPTIVE][index])
                            }
                            Text {
                                textFormat: Text.PlainText
                                width: parent.width
                                height: 30
                                wrapMode: Text.WordWrap
                                font.pixelSize: 11
                                color: win.secondary
                                text: win.centreOff ? "No centre channel; Front A and B are the sources unchanged."
                                    : !win.centreAdaptive ? "Fixed passive matrix, C = 0.71 (A + B), like a Hafler box or the Schiit Syn."
                                    : "Steers on correlation: extracts the centre only while A and B agree, so wide material stays wide."
                            }
                            UpmixRow {
                                label: "Strength"; unit: "%"; from: 0; to: 100; stepSize: 1; decimals: 0
                                param: Upmix.P_STRENGTH; on: !win.centreOff; defaultValue: 100
                                tip: "Centre extraction strength; scales both C and how much centre is removed from A and B. In Sinner mode this is the fixed centre gain."
                            }
                            UpmixRow {
                                label: "Centre Width"; unit: "%"; from: 0; to: 100; stepSize: 1; decimals: 0
                                param: Upmix.P_WIDTH; on: !win.centreOff; defaultValue: 25
                                tip: "How much extracted centre stays in Front A and B. 0 = full removal (a discrete centre); 100 = A and B untouched."
                            }
                            UpmixRow {
                                label: "Presence"; unit: "dB"; from: -12; to: 12; stepSize: 0.5; decimals: 1
                                param: Upmix.P_PRESENCE; on: !win.centreOff; defaultValue: 0
                                tip: "Voice presence bell at 3 kHz (Q 0.6) on C. Positive brings voices forward. Stored in 0.5 dB steps."
                            }
                            RuleLabel { text: "STEERING"; trailing: win.centreAdaptive ? "Logician" : "Logician only" }
                            Row {
                                width: parent.width
                                spacing: 14
                                Column {
                                    width: (parent.width - 14) / 2
                                    spacing: 10
                                    UpmixRow {
                                        label: "Threshold"; unit: "%"; from: 0; to: 95; stepSize: 1; decimals: 0
                                        param: Upmix.P_THRESHOLD; on: win.centreAdaptive; defaultValue: 30
                                        tip: "Correlation gate. Below it nothing is extracted; above it extraction scales up to full."
                                    }
                                    UpmixRow {
                                        label: "Attack"; unit: "ms"; from: 1; to: 500; stepSize: 1; decimals: 0
                                        param: Upmix.P_ATTACK; on: win.centreAdaptive; defaultValue: 10
                                        tip: "Centre gain rise time."
                                    }
                                }
                                Column {
                                    width: (parent.width - 14) / 2
                                    spacing: 10
                                    UpmixRow {
                                        label: "Detector HPF"; unit: "Hz"; from: 20; to: 1000; stepSize: 5; decimals: 0
                                        param: Upmix.P_DET_HPF; on: win.centreAdaptive; defaultValue: 200
                                        tip: "Bass below this is ignored by the steering detector (the audio is not filtered), so bass does not pump the centre."
                                    }
                                    UpmixRow {
                                        label: "Release"; unit: "ms"; from: 5; to: 2000; stepSize: 5; decimals: 0
                                        param: Upmix.P_RELEASE; on: win.centreAdaptive; defaultValue: 100
                                        tip: "Centre gain fall time."
                                    }
                                }
                            }
                        }

                        Column {
                            id: ambienceTab
                            width: parent.width
                            spacing: 10
                            visible: prefs.engineTab === 1
                            SegmentedControl {
                                width: parent.width
                                model: ["Off", "Sinner", "Logician"]
                                currentIndex: [Upmix.SURROUND_OFF, Upmix.SURROUND_PASSIVE, Upmix.SURROUND_ADAPTIVE].indexOf(win.surroundMode)
                                onActivated: win.setParam(Upmix.P_SURROUND_MODE, [Upmix.SURROUND_OFF, Upmix.SURROUND_PASSIVE, Upmix.SURROUND_ADAPTIVE][index])
                            }
                            Text {
                                textFormat: Text.PlainText
                                width: parent.width
                                height: 30
                                wrapMode: Text.WordWrap
                                font.pixelSize: 11
                                color: win.secondary
                                text: !win.surroundOn ? "No ambience; the side and back speakers are silent."
                                    : win.surroundMode === Upmix.SURROUND_PASSIVE ? "Fixed difference signal (A - B), delayed and band-limited: the classic passive surround."
                                    : "A Pro Logic II-style decoder steers the ambience between the sides as the mix moves."
                            }
                            UpmixRow {
                                label: "Delay"; unit: "ms"; from: 0; to: 20; stepSize: 0.5; decimals: 1
                                param: Upmix.P_SUR_DELAY; on: win.surroundOn; defaultValue: 12
                                tip: "Haas delay on the side pair, so the ambience never pulls the image backwards. Roughly 1 ms per foot of extra distance."
                            }
                            UpmixRow {
                                label: "Decorrelation"; unit: "%"; from: 0; to: 100; stepSize: 1; decimals: 0
                                param: Upmix.P_DECORR; on: win.surroundOn; defaultValue: 90
                                tip: "Allpass decorrelator amount: higher makes the ambience more diffuse. 0 disables it."
                            }
                            UpmixRow {
                                label: "Back Offset"; unit: "ms"; from: 0; to: 10; stepSize: 0.5; decimals: 1
                                param: Upmix.P_BACK_OFFSET; on: win.surroundOn && win.backRouted; defaultValue: 2
                                tip: "How much later the back pair arrives than the sides. Applies once a back speaker is assigned. The firmware caps the total back delay at about 21 ms; more distance comes from the back outputs' own delay."
                            }
                            RuleLabel { text: "BAND LIMIT" }
                            Row {
                                width: parent.width
                                spacing: 14
                                UpmixRow {
                                    width: (parent.width - 14) / 2
                                    label: "High-pass"; unit: "Hz"; from: 20; to: 2000; stepSize: 5; decimals: 0
                                    param: Upmix.P_SUR_HPF; on: win.surroundOn; defaultValue: 300
                                    tip: "Ambience high-pass, shared by sides and backs. Not an LFE crossover."
                                }
                                UpmixRow {
                                    width: (parent.width - 14) / 2
                                    label: "Low-pass"; unit: "Hz"; from: 1000; to: 20000; stepSize: 100; decimals: 0
                                    param: Upmix.P_SUR_LPF; on: win.surroundOn; defaultValue: 7000
                                    tip: "Ambience low-pass. 7 kHz is the classic surround voicing; raise it for full-band ambience."
                                }
                            }
                        }
                    }
                }

                // ── Warnings ──
                Column {
                    width: rightCol.inner
                    spacing: 6
                    readonly property var silentRouted: {
                        var s = []
                        for (var g = 0; g < Upmix.NUM_GEN; g++)
                            if (win.route(g).mask !== 0 && Upmix.silent(g, win.profile)) s.push(g)
                        return s
                    }
                    readonly property var disabledTargets: {
                        win.rev
                        var d = []
                        for (var o = 0; o < win.outputCount; o++)
                            if ((win.routedMask & (1 << o)) && !win.outputOn(o)) d.push(o + 1)
                        return d
                    }
                    readonly property int overlap: win.profiles.length === 2 && Upmix.enabled(win.profiles[0]) && Upmix.enabled(win.profiles[1])
                                                   ? Upmix.counts(win.profiles[0]) & Upmix.counts(win.profiles[1]) : 0
                    Note {
                        visible: win.srcA === win.srcB
                        text: "Both sources are the same channel, so everything reads as centre."
                    }
                    Note {
                        visible: Upmix.enabled(win.profile) && win.counts === 0
                        text: "No input channel count is selected, so this profile never runs."
                    }
                    Note {
                        visible: parent.overlap !== 0
                        text: "Both profiles serve " + Upmix.countsText(parent.overlap) + " input; profile 1 wins there."
                    }
                    // (no extra properties on these: Qt 5 drops an inline
                    // component's alias in an instance that adds one)
                    Note {
                        visible: parent.silentRouted.length > 0
                        text: {
                            var s = parent.silentRouted
                            return s.map(function (g) { return Upmix.names[g] }).join(", ") + (s.length > 1 ? " are" : " is")
                                 + " assigned but silent while " + (s.length === 1 && s[0] === Upmix.GEN_C ? "the centre" : "its") + " engine is off."
                        }
                    }
                    Note {
                        visible: parent.disabledTargets.length > 0
                        text: {
                            var d = parent.disabledTargets
                            return "Output " + d.join(", ") + (d.length > 1 ? " are" : " is") + " disabled in the Matrix Mixer, so the speaker stays silent there."
                        }
                    }
                }
            }
        }
    }

    // ── One speaker's outputs, trim and polarity ──
    PopoverWindow {
        id: routePopover
        property int gen: 0
        readonly property var r: win.route(gen)
        readonly property bool routed: r.mask !== 0
        readonly property bool silent: Upmix.silent(gen, win.profile)
        contentWidth: 330
        contentHeight: editor.height + 28
        function openFor(g, anchor) {
            if (visible && gen === g) { close(); return }
            gen = g
            openBelow(anchor)
        }

        Column {
            id: editor
            x: 14
            y: 14
            width: 302
            spacing: 12

            Item {
                width: parent.width
                height: 20
                Row {
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 8
                    Rectangle { width: 10; height: 10; radius: 5; color: Upmix.colors[routePopover.gen]; anchors.verticalCenter: parent.verticalCenter }
                    Text { textFormat: Text.PlainText; text: Upmix.names[routePopover.gen]; font.pixelSize: 13; font.weight: Font.DemiBold; color: win.primaryText }
                }
                LinkButton {
                    visible: routePopover.routed
                    anchors.right: parent.right
                    anchors.verticalCenter: parent.verticalCenter
                    text: "Not used"
                    onClicked: bridge.setUpmixRoute(win.selected, routePopover.gen, 0, 0, false)
                }
            }
            Text {
                textFormat: Text.PlainText
                width: parent.width
                wrapMode: Text.WordWrap
                text: Upmix.help(routePopover.gen)
                font.pixelSize: 11
                color: win.secondary
            }

            Column {
                width: parent.width
                spacing: 6
                SectionLabel { text: "PLAYS ON"; font.pixelSize: 10 }
                Flow {
                    width: parent.width
                    spacing: 6
                    Repeater {
                        model: win.outputCount
                        Rectangle {
                            readonly property bool on: (routePopover.r.mask & (1 << index)) !== 0
                            readonly property bool outOn: { win.rev; return win.outputOn(index) }
                            width: (302 - 12) / 3
                            height: 24
                            radius: 6
                            color: on ? Upmix.colors[routePopover.gen] : chipMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.12) : Qt.rgba(1, 1, 1, 0.07)
                            border.color: on ? "transparent" : Qt.rgba(1, 1, 1, 0.08)
                            Row {
                                x: 7
                                anchors.verticalCenter: parent.verticalCenter
                                spacing: 5
                                Text {
                                    textFormat: Text.PlainText
                                    width: 14
                                    text: index + 1
                                    font.pixelSize: 11
                                    font.weight: Font.Bold
                                    color: parent.parent.on ? "white" : Qt.rgba(1, 1, 1, parent.parent.outOn ? 0.75 : 0.4)
                                }
                                Text {
                                    textFormat: Text.PlainText
                                    width: (302 - 12) / 3 - 7 - 14 - 5 - 6
                                    elide: Text.ElideRight
                                    text: win.outputName(index)
                                    font.pixelSize: 11
                                    color: parent.parent.on ? "white" : Qt.rgba(1, 1, 1, parent.parent.outOn ? 0.75 : 0.4)
                                }
                            }
                            MouseArea {
                                id: chipMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: win.setRoute(routePopover.gen, routePopover.r.mask ^ (1 << index), routePopover.r.trimDb, routePopover.r.invert)
                                ToolTip.visible: containsMouse
                                ToolTip.delay: 500
                                ToolTip.text: parent.outOn ? win.outputName(index) : win.outputName(index) + " is disabled in the Matrix Mixer"
                            }
                        }
                    }
                }
            }

            Row {
                spacing: 16
                enabled: routePopover.routed
                opacity: routePopover.routed ? 1 : 0.5
                Row {
                    spacing: 6
                    anchors.verticalCenter: parent.verticalCenter
                    Text { textFormat: Text.PlainText; text: "Trim"; font.pixelSize: 12; font.weight: Font.Medium; color: win.primaryText; anchors.verticalCenter: parent.verticalCenter }
                    ValueField {
                        anchors.verticalCenter: parent.verticalCenter
                        fieldWidth: 56
                        height: 22
                        suffix: "dB"
                        decimals: 1
                        minValue: -40
                        maxValue: 6
                        wheelStep: 0.5
                        value: routePopover.r.trimDb
                        onValueEdited: win.setRoute(routePopover.gen, routePopover.r.mask, newValue, routePopover.r.invert)
                        HoverHandler { id: trimHover }
                        ToolTip.visible: trimHover.hovered
                        ToolTip.delay: 500
                        ToolTip.text: "0.5 dB steps, -40 to +6 dB"
                    }
                }
                // Check box
                Item {
                    width: invertRow.width
                    height: 22
                    anchors.verticalCenter: parent.verticalCenter
                    Row {
                        id: invertRow
                        spacing: 6
                        anchors.verticalCenter: parent.verticalCenter
                        Rectangle {
                            width: 15; height: 15; radius: 4
                            anchors.verticalCenter: parent.verticalCenter
                            color: routePopover.r.invert ? win.accent : Qt.rgba(1, 1, 1, invertMouse.containsMouse ? 0.14 : 0.08)
                            border.color: routePopover.r.invert ? "transparent" : Qt.rgba(1, 1, 1, 0.25)
                            Icon { visible: routePopover.r.invert === true; anchors.centerIn: parent; name: "check"; size: 12; color: "white" }
                        }
                        Text { textFormat: Text.PlainText; text: "Invert polarity"; font.pixelSize: 12; color: win.primaryText; anchors.verticalCenter: parent.verticalCenter }
                    }
                    MouseArea {
                        id: invertMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: win.setRoute(routePopover.gen, routePopover.r.mask, routePopover.r.trimDb, !routePopover.r.invert)
                    }
                }
            }

            Divider {}
            Text {
                textFormat: Text.PlainText
                width: parent.width
                wrapMode: Text.WordWrap
                font.pixelSize: 10
                color: win.secondary
                text: "On these outputs this speaker replaces " + win.inputName(win.srcA) + " and " + win.inputName(win.srcB)
                      + " from the matrix; the matrix's other feeds still mix in. Leave those crosspoints in place: the output falls back to them whenever the upmixer is idle."
                      + (routePopover.silent ? " Its engine is off, so it is silent for now." : "")
            }
        }
    }
}

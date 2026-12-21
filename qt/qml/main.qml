import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15
import QtQuick.Window 2.15
import Qt.labs.platform 1.1 as Platform
import Qt.labs.settings 1.0
import DSPi 1.0
import "components"

ApplicationWindow {
    id: root
    // Straight to the tray when Settings > Networking says so (background)
    visible: !launchHidden
    width: 950
    height: 813
    minimumWidth: 950
    minimumHeight: 600
    title: "DSPi Console"
    color: isMacOS ? "transparent" : "#303030"
    // Linux draws its own titlebar (with the menu button in it)
    flags: isMacOS ? Qt.Window : (Qt.Window | Qt.FramelessWindowHint)

    // Titlebar inset: macOS integrated titlebar needs offset, Linux uses standard decorations
    property int titlebarHeight: isMacOS ? 28 : 30
    // Sidebar width: drag its right edge (220-300 px), double-click to reset
    readonly property int sidebarMinWidth: 220
    readonly property int sidebarMaxWidth: 300
    readonly property int sidebarDefaultWidth: 270
    property int sidebarWidth: sidebarDefaultWidth
    onSidebarWidthChanged: if (!isMacOS) windowEffects.setBlurWidth(root, sidebarWidth)

    Settings {
        category: "sidebar"
        property alias width: root.sidebarWidth
    }

    // The open output page shows its XO tab: no PEQ editing on the graph
    property bool crossoverTabOpen: false

    // Dashboard cards per row: 0 = as many as fit (Auto), or 1-3
    property int dashboardCardsPerRow: 0
    Settings {
        category: "dashboard"
        property alias cardsPerRow: root.dashboardCardsPerRow
    }

    // Platform-aware monospace font
    readonly property string monoFont: isMacOS ? "Menlo" : "monospace"

    // Graph settings (shared between SettingsWindow and BodePlotItem)
    property bool graphShowGlow: false
    property real graphLineWidth: 1.5
    property bool graphShowFreqGrid: true
    property bool graphShowFreqLabels: true
    property bool graphShowDbGrid: true
    property bool graphShowDbLabels: true
    property real graphDbRange: 50.0
    property real graphDbCenter: 0.0
    property real graphMinFreq: 15.0
    property real graphMaxFreq: 20000.0
    property bool graphShowPhase: false
    property bool graphPhaseUnwrapped: false
    property bool graphFreqReadout: true
    property bool graphLevelReadout: true
    property real graphGridOpacity: 0.5      // grid line strength, 0-2 (macOS default 50%)
    property bool graphPopOutFollows: true    // the pop-out graph shows what the main window shows
    property real graphHeight: 250          // the response graph, resized by its handle (250-350)

    // Graph preferences persist between sessions
    Settings {
        category: "graph"
        property alias showGlow: root.graphShowGlow
        property alias lineWidth: root.graphLineWidth
        property alias showFreqGrid: root.graphShowFreqGrid
        property alias showFreqLabels: root.graphShowFreqLabels
        property alias showDbGrid: root.graphShowDbGrid
        property alias showDbLabels: root.graphShowDbLabels
        property alias dbRange: root.graphDbRange
        property alias dbCenter: root.graphDbCenter
        property alias minFreq: root.graphMinFreq
        property alias maxFreq: root.graphMaxFreq
        property alias showPhase: root.graphShowPhase
        property alias phaseUnwrapped: root.graphPhaseUnwrapped
        property alias freqReadout: root.graphFreqReadout
        property alias levelReadout: root.graphLevelReadout
        property alias height: root.graphHeight
        property alias gridOpacity: root.graphGridOpacity
        property alias popOutFollows: root.graphPopOutFollows
    }

    // ── Spectrum analyser ──
    // Where it shows (dashboard and channel pages separately) and how
    property bool rtaDashboardShowGraph: true
    property bool rtaDashboardShowBars: false
    property bool rtaChannelShowGraph: true
    property bool rtaChannelShowBars: false
    property bool rtaChannelPagesShowSpectrum: true
    property string rtaDashboardSource: ""        // "out:0,1" / "in:0"; "out:" = none
    property string rtaDashboardOtherSide: ""     // the other tap's last selection
    property int rtaBarColumns: 2
    property real rtaBarHeight: 96
    property real rtaGraphOpacity: 1.0
    property bool rtaShowPeakHold: true
    property bool rtaSmoothing: true
    property int rtaFloorDb: -90
    property int rtaCeilingDb: 6
    property int rtaFftOrder: 10
    property int rtaAvgMs: 300
    property int rtaPeakDecay: 12

    Settings {
        category: "spectrum"
        property alias dashboardShowGraph: root.rtaDashboardShowGraph
        property alias dashboardShowBars: root.rtaDashboardShowBars
        property alias channelShowGraph: root.rtaChannelShowGraph
        property alias channelShowBars: root.rtaChannelShowBars
        property alias channelPagesShowSpectrum: root.rtaChannelPagesShowSpectrum
        property alias dashboardSource: root.rtaDashboardSource
        property alias dashboardOtherSide: root.rtaDashboardOtherSide
        property alias barColumns: root.rtaBarColumns
        property alias barHeight: root.rtaBarHeight
        property alias graphOpacity: root.rtaGraphOpacity
        property alias showPeakHold: root.rtaShowPeakHold
        property alias smoothing: root.rtaSmoothing
        property alias floorDb: root.rtaFloorDb
        property alias ceilingDb: root.rtaCeilingDb
        property alias fftOrder: root.rtaFftOrder
        property alias avgMs: root.rtaAvgMs
        property alias peakDecay: root.rtaPeakDecay
    }
    // Engine options go to the device (never stored there)
    Binding { target: rta; property: "fftOrder"; value: root.rtaFftOrder }
    Binding { target: rta; property: "avgMs"; value: root.rtaAvgMs }
    Binding { target: rta; property: "peakDecay"; value: root.rtaPeakDecay }

    readonly property bool onDashboard: selection === "overview"
    readonly property bool rtaShowGraph: onDashboard ? rtaDashboardShowGraph : rtaChannelShowGraph
    readonly property bool rtaShowBars: onDashboard ? rtaDashboardShowBars : rtaChannelShowBars
    // A channel page's selection starts on its own channel each time it opens
    property string rtaPageSource: ""
    property string rtaPageOtherSide: ""

    // Channels that can be analysed now, as "in:0,1|out:0,2"; changes rarely
    property string rtaAvailable: ""
    function rtaRefreshAvailable() {
        var k = rta.availableChannels(0).join(",") + "|" + rta.availableChannels(1).join(",")
        if (k !== rtaAvailable) rtaAvailable = k
    }
    Connections {
        target: bridge
        function onStateChanged() { root.rtaRefreshAvailable() }
        function onStatusChanged() { root.rtaRefreshAvailable() }
    }
    Connections { target: rta; function onCapsChanged() { root.rtaRefreshAvailable() } }

    function rtaAvailableAt(tap) {
        var part = rtaAvailable.split("|")[tap] || ""
        return part === "" ? [] : part.split(",").map(Number)
    }
    function rtaDefaultSource() {
        var outs = rtaAvailableAt(1)
        return outs.length ? "out:" + outs[0] : "in:0"
    }
    // {tap, channels} of a source key, keeping only channels that exist now
    function rtaParse(src) {
        var tap = src.indexOf("in:") === 0 ? 0 : 1
        var body = src.slice(tap === 0 ? 3 : 4)
        var avail = rtaAvailableAt(tap)
        var chans = body === "" ? [] : body.split(",").map(Number).filter(function (c) { return avail.indexOf(c) >= 0 })
        return { tap: tap, channels: chans }
    }
    function rtaKey(tap, channels) {
        return (tap === 0 ? "in:" : "out:") + channels.slice().sort(function (a, b) { return a - b }).join(",")
    }
    readonly property var rtaSelection: {
        rtaAvailable
        return rtaParse(onDashboard ? (rtaDashboardSource !== "" ? rtaDashboardSource : rtaDefaultSource()) : rtaPageSource)
    }

    // While another console drives the analyser the views draw what the
    // device runs, and the page's own selection stays what is asked for, so
    // showing it never takes control (macOS `effectiveSelection`, `drawn`)
    readonly property var rtaFollowed: {
        var s = dspiLink.rtaSharing
        if (s.following !== true) return null
        var chans = []
        for (var c = 0; c < 16; c++) if ((s.mask >> c) & 1) chans.push(c)
        return { tap: s.tap, channels: chans }
    }
    readonly property var rtaDrawn: rtaFollowed !== null ? rtaFollowed : rtaSelection
    // A choice made in the chips takes the analyser back, even one that
    // leaves the page's own selection as it was (macOS `userChose`)
    function rtaUserChose() { if (rtaFollowed !== null) dspiLink.takeRtaControl() }

    function rtaSetSource(src) {
        if (onDashboard) rtaDashboardSource = src
        else {
            rtaPageSource = src
            // Clearing a page's spectrum keeps the next pages clear too
            rtaChannelPagesShowSpectrum = rtaParse(src).channels.length > 0
        }
    }
    function rtaToggle(ch) {
        var sel = rtaSelection, chans = sel.channels.slice(), i = chans.indexOf(ch)
        if (i >= 0) chans.splice(i, 1); else chans.push(ch)
        rtaSetSource(rtaKey(sel.tap, chans))
    }
    function rtaClear() { rtaSetSource(rtaKey(rtaSelection.tap, [])) }
    // Inputs and outputs are never mixed: the device listens at one tap
    function rtaSwitchSide(tap) {
        var sel = rtaSelection
        if (sel.tap === tap) return
        var here = rtaKey(sel.tap, sel.channels)
        var back = onDashboard ? rtaDashboardOtherSide : rtaPageOtherSide
        var next = back !== "" && rtaParse(back).tap === tap ? back
                 : rtaKey(tap, rtaAvailableAt(tap).slice(0, 1))
        if (onDashboard) rtaDashboardOtherSide = here; else rtaPageOtherSide = here
        rtaSetSource(next)
    }
    function rtaSetShowGraph(v) { if (onDashboard) rtaDashboardShowGraph = v; else rtaChannelShowGraph = v }
    function rtaSetShowBars(v) { if (onDashboard) rtaDashboardShowBars = v; else rtaChannelShowBars = v }

    onSelectionChanged: {
        if (onDashboard) return
        // (selectedChannel / selectedOutput are set after selection)
        var n = parseInt(selection.split(":")[1])
        var own = selection.indexOf("output:") === 0 ? "out:" + n : "in:" + rta.tapIndex(n)
        rtaPageSource = rtaChannelPagesShowSpectrum ? own : own.slice(0, own.indexOf(":") + 1)
        rtaPageOtherSide = ""
    }
    Component.onCompleted: { rtaRefreshAvailable(); startOnboarding(); Qt.callLater(offerUdevRule) }

    // Selection state: "overview", "channel:N", "output:N"
    property string selection: "overview"
    property int selectedChannel: -1
    property int selectedOutput: -1

    // Curve visibility on the dashboard, restored when a channel page closes
    property var dashboardVisibility: null

    function showOnlyCurves(ids) {
        if (dashboardVisibility === null) {
            var saved = []
            for (var i = 0; i < 17; i++) saved.push(bridge.channelVisible(i))
            dashboardVisibility = saved
        }
        for (var c = 0; c < 17; c++) bridge.setChannelVisible(c, ids.indexOf(c) >= 0)
    }

    function selectOverview() {
        selection = "overview"
        selectedChannel = -1
        selectedOutput = -1
        if (dashboardVisibility === "defaults") {
            bridge.applyDefaultVisibility()
            dashboardVisibility = null
        } else if (dashboardVisibility !== null) {
            for (var c = 0; c < 17; c++) bridge.setChannelVisible(c, dashboardVisibility[c])
            dashboardVisibility = null
        }
    }

    // Decoding started or stopped on the S/PDIF input (two inputs become six
    // or back): the dashboard shows the new defaults, and a channel page
    // returns to them rather than to its stale snapshot (macOS
    // resetDefaultVisibility / restoreOverviewVisibility)
    Connections {
        target: bridge
        function onDefaultVisibilityReset() {
            if (root.selection === "overview") bridge.applyDefaultVisibility()
            else root.dashboardVisibility = "defaults"
        }
    }

    function selectChannel(ch) {
        if (selection === "channel:" + ch) {
            selectOverview()
        } else {
            selection = "channel:" + ch
            selectedChannel = ch
            selectedOutput = -1
            // Only this channel's curve, and its linked partner's
            var partner = bridge.linkedPartner(ch)
            showOnlyCurves(partner >= 0 ? [ch, partner] : [ch])
        }
    }

    function selectOutput(idx) {
        if (selection === "output:" + idx) {
            selectOverview()
        } else {
            selection = "output:" + idx
            selectedOutput = idx
            selectedChannel = -1
            showOnlyCurves([idx + 2])
        }
    }

    readonly property bool textFocused: activeFocusItem !== null && activeFocusItem.selectedText !== undefined

    // App id of the open channel page, or -1 on the dashboard
    readonly property int openChannelId: selectedOutput >= 0 ? selectedOutput + 2 : selectedChannel

    // Copy / Paste Parameters for the open channel page (skipped while a
    // text field has focus, so ordinary text copy/paste still works)
    Shortcut {
        sequences: [StandardKey.Copy]
        enabled: root.openChannelId >= 0 && !root.textFocused
        onActivated: bridge.copyChannel(root.openChannelId)
    }
    Shortcut {
        sequences: [StandardKey.Paste]
        // A device backup or restore owns the device until it ends
        enabled: root.openChannelId >= 0 && !root.textFocused && !deviceBackup.running
        onActivated: bridge.pasteChannel(root.openChannelId)
    }

    // Leave the channel page when the device goes away
    Connections {
        target: bridge
        function onStatusChanged() { if (!bridge.connected && root.selection !== "overview") root.selectOverview() }
    }

    // Native menu bar: macOS only (Linux uses the titlebar menu and the
    // Shortcuts below, which would clash with a second set)
    Loader {
        active: isMacOS
        sourceComponent: Component {
            Platform.MenuBar {
            Platform.Menu {
                title: "File"
                Platform.MenuItem {
                    text: "Commit Parameters..."
                    shortcut: StandardKey.Save
                    onTriggered: {
                        var status = bridge.saveParams()
                        if (status !== 0) {
                            console.warn("Save params failed:", status)
                        }
                    }
                }
                Platform.MenuItem {
                    text: "Revert to Saved..."
                    onTriggered: {
                        var status = bridge.loadParams()
                        if (status !== 0) {
                            console.warn("Load params failed:", status)
                        }
                    }
                }
                Platform.MenuSeparator {}
                Platform.MenuItem {
                    text: "Factory Reset..."
                    onTriggered: {
                        var status = bridge.factoryReset()
                        if (status !== 0) {
                            console.warn("Factory reset failed:", status)
                        }
                    }
                }
            }
            Platform.Menu {
                title: "Tools"
                Platform.MenuItem {
                    text: "Matrix Mixer..."
                    shortcut: "Ctrl+Shift+M"
                    onTriggered: matrixWindow.visible = true
                }
                Platform.MenuItem {
                    text: "Loudness Compensation..."
                    shortcut: "Ctrl+Shift+L"
                    onTriggered: loudnessWindow.visible = true
                }
                Platform.MenuItem {
                    text: "Headphone Crossfeed..."
                    shortcut: "Ctrl+Shift+X"
                    onTriggered: crossfeedWindow.visible = true
                }
                Platform.MenuItem {
                    text: "Stats..."
                    shortcut: "Ctrl+Shift+T"
                    onTriggered: statsWindow.visible = true
                }
                Platform.MenuSeparator {}
                Platform.MenuItem {
                    text: "Settings..."
                    shortcut: "Ctrl+,"
                    onTriggered: settingsWindow.visible = true
                }
            }
        }
        }
    }

    // Main layout: Sidebar + Content
    Row {
        anchors.fill: parent

        // Sidebar
        Sidebar {
            id: sidebar
            width: root.sidebarWidth
            height: parent.height
        }

        // Content area
        Rectangle {
            width: parent.width - root.sidebarWidth
            height: parent.height
            color: isMacOS ? MacColors.mainContent : nativeWindowColor

            Column {
                anchors.fill: parent
                anchors.margins: 0
                anchors.topMargin: root.titlebarHeight
                // Graph's 8 px resize handle + 10 = 18 px, the same gap as between cards
                spacing: 10

                // Firmware compatibility banner
                Rectangle {
                    id: compatBanner
                    // A too-old board with a known version gets the version
                    // banner below instead, which offers the update
                    visible: bridge.compat >= 2 && firmware.match !== 2
                    width: parent.width - 32
                    x: 16
                    height: visible ? compatText.implicitHeight + 20 : 0
                    radius: 8
                    color: Qt.rgba(0.95, 0.6, 0.2, 0.15)
                    border.color: Qt.rgba(0.95, 0.6, 0.2, 0.5)

                    Text {
                        id: compatText
                        textFormat: Text.PlainText
                        anchors.fill: parent
                        anchors.margins: 10
                        wrapMode: Text.WordWrap
                        verticalAlignment: Text.AlignVCenter
                        font.pixelSize: 12
                        color: "white"
                        text: bridge.compatMessage
                    }
                }

                // Firmware version mismatch: the device runs another version
                // than this Console expects (hidden until the next launch)
                Rectangle {
                    id: versionBanner
                    property bool hiddenThisLaunch: false
                    visible: !hiddenThisLaunch && !compatBanner.visible && (firmware.match === 2 || firmware.match === 3)
                    width: parent.width - 32
                    x: 16
                    height: visible ? Math.max(versionText.implicitHeight + 16, 40) : 0
                    radius: 8
                    color: isMacOS ? MacColors.opacity(MacColors.orange, 0.12) : Qt.rgba(1, 0.62, 0.04, 0.12)
                    border.color: isMacOS ? "transparent" : Qt.rgba(1, 0.62, 0.04, 0.45)

                    Icon {
                        id: versionIcon
                        x: 12
                        anchors.verticalCenter: parent.verticalCenter
                        name: "warning"
                        size: 15
                        color: isMacOS ? MacColors.orange : "#ff9f0a"
                    }
                    Text {
                        id: versionText
                        textFormat: Text.PlainText
                        anchors.left: versionIcon.right
                        anchors.leftMargin: 9
                        anchors.right: versionButtons.left
                        anchors.rightMargin: 10
                        anchors.verticalCenter: parent.verticalCenter
                        wrapMode: Text.WordWrap
                        font.pixelSize: 12
                        color: isMacOS ? MacColors.label : "white"
                        text: firmware.match === 3
                              ? "This device runs firmware " + firmware.deviceVersion + ", which is newer than DSPi Console "
                                + firmware.expectedVersion + ". Some of its features may not be shown."
                              : "This device runs firmware " + firmware.deviceVersion + "; DSPi Console expects " + firmware.expectedVersion + "."
                    }
                    Row {
                        id: versionButtons
                        anchors.right: parent.right
                        anchors.rightMargin: 8
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 6
                        Repeater {
                            model: [firmware.match === 3 ? "Details…" : "Update…", "Hide"]
                            Rectangle {
                                width: label.implicitWidth + 20
                                height: 24
                                radius: 7
                                color: isMacOS ? (bannerMouse.pressed ? MacColors.opacity(MacColors.control, 1.6) : MacColors.control) : bannerMouse.pressed ? Qt.rgba(1, 1, 1, 0.13) : bannerMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
                                border.color: isMacOS ? "transparent" : Qt.rgba(1, 1, 1, 0.18)
                                Text { textFormat: Text.PlainText; id: label; anchors.centerIn: parent; text: modelData; font.pixelSize: 12; color: isMacOS ? MacColors.label : "white" }
                                MouseArea {
                                    id: bannerMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: index === 0 ? root.openToolWindow("firmware") : (versionBanner.hiddenThisLaunch = true)
                                }
                                ToolTip.text: index === 1 ? "Hide this warning until DSPi Console is next started" : ""
                                ToolTip.visible: index === 1 && bannerMouse.containsMouse
                                ToolTip.delay: 600
                            }
                        }
                    }
                }

                // Graph section
                FilterResponseView {
                    id: filterResponse
                    width: parent.width
                }

                // Dynamic content
                Loader {
                    id: contentLoader
                    width: parent.width
                    // The column already starts below the titlebar
                    height: parent.height - filterResponse.height - 10
                            - (compatBanner.visible ? compatBanner.height + 10 : 0)
                            - (versionBanner.visible ? versionBanner.height + 10 : 0)

                    sourceComponent: {
                        if (root.selection === "overview")
                            return dashboardComponent
                        else if (root.selection.startsWith("channel:") || root.selection.startsWith("output:"))
                            return channelEditorComponent
                        return dashboardComponent
                    }
                }
            }
        }
    }

    // Dynamic content components
    Component {
        id: dashboardComponent
        DashboardView {}
    }

    Component {
        id: channelEditorComponent
        Item {
            SpectrumBarStrip {
                id: pageStrip
                anchors.top: parent.top
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.leftMargin: 16
                anchors.rightMargin: 16
                app: root
                onOpenAnalyser: root.openToolWindow("spectrum")
            }
            // Below the bars when they show
            readonly property real pageTop: pageStrip.visible ? pageStrip.height + 16 : 0
            ChannelSettingsView {
                id: outputSettings
                visible: root.selectedOutput >= 0
                anchors.top: parent.top
                anchors.topMargin: parent.pageTop
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.leftMargin: 16
                anchors.rightMargin: 16
                outputIndex: root.selectedOutput >= 0 ? root.selectedOutput : 0
            }
            InputHeaderCard {
                id: inputHeader
                visible: root.selectedChannel >= 0
                anchors.top: parent.top
                anchors.topMargin: parent.pageTop
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.leftMargin: 16
                anchors.rightMargin: 16
                channelId: root.selectedChannel >= 0 ? root.selectedChannel : 0
            }
            FilterListView {
                anchors.top: root.selectedOutput >= 0 ? outputSettings.bottom
                           : root.selectedChannel >= 0 ? inputHeader.bottom : pageStrip.bottom
                anchors.topMargin: 16
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.bottom: parent.bottom
                anchors.bottomMargin: 16      // same as the side margins
                channelId: root.selectedOutput >= 0 ? root.selectedOutput + 2 : root.selectedChannel
                editor: filterResponse.peqEditor
            }
        }
    }

    // Sidebar resize handle on its right edge
    MouseArea {
        id: sidebarSplitter
        x: root.sidebarWidth - 3
        y: root.titlebarHeight
        width: 6
        height: parent.height - root.titlebarHeight
        z: 800
        hoverEnabled: true
        cursorShape: Qt.SplitHCursor
        onPositionChanged: {
            if (!pressed) return
            var x = mapToItem(root.contentItem, mouse.x, 0).x
            root.sidebarWidth = Math.round(Math.max(root.sidebarMinWidth, Math.min(root.sidebarMaxWidth, x)))
        }
        onDoubleClicked: root.sidebarWidth = root.sidebarDefaultWidth
    }

    // Linux: client-side titlebar, resize edges and window outline
    // ── Onboarding ──
    // The Getting Started wizard takes over the main window for a new user
    // (and from Help); What's New shows once after Console is updated.
    Settings {
        id: onboarding
        category: "onboarding"
        property bool setupDone: false
        property string whatsNewShown: ""
    }
    property bool setupRequested: false
    readonly property bool showWizard: setupRequested || !onboarding.setupDone
    Loader {
        id: wizardLoader
        anchors.fill: parent
        anchors.topMargin: root.titlebarHeight
        active: root.showWizard
        sourceComponent: GettingStartedView {
            onFinished: { onboarding.setupDone = true; root.setupRequested = false }
        }
    }
    function startOnboarding() {
        // Someone who used Console before this existed isn't sent through setup
        if (!onboarding.setupDone && hadSettingsAtLaunch) onboarding.setupDone = true
        if (onboarding.whatsNewShown === "") {
            // A new install starts caught up
            onboarding.whatsNewShown = Qt.application.version
        } else if (whatsNewWindow.unread(onboarding.whatsNewShown).length > 0) {
            openToolWindow("whatsNew")
        }
    }

    // While the setup wizard covers the window, the strip under the titlebar
    // is the wizard's colour too: otherwise the sidebar's translucent tint
    // shows through above it, at the titlebar's left end only
    Rectangle {
        visible: !isMacOS && root.showWizard
        z: 899
        width: parent.width
        height: root.titlebarHeight
        color: nativeWindowColor
    }

    WindowTitleBar {
        visible: !isMacOS
        z: 900
        width: parent.width
        height: root.titlebarHeight
        window: root
        sidebarWidth: sidebar.width
        showTitle: false
        onMenuRequested: appMenu.toggleAt(anchorItem)
    }

    // Transient notice at the top right of the content (macOS shows it beside
    // the connection status over the graph): a refused write for 5 s, other
    // outcomes for 8 s. Hover shows the detail; clicks pass to the titlebar.
    // The Wi-Fi link's standing problems outrank the short notices: being
    // shut out (with Take Control), an access problem, a lost link. They stay
    // until the user acts (macOS ConnectionStatusIndicator).
    Item {
        id: wifiLine
        z: 902
        readonly property var st: wifi.status
        readonly property bool ownWifi: st.link === "wifi"
        readonly property var conflict: st.conflict || null
        readonly property string text: conflict ? (st.access_message || "")
                                     : ownWifi && (st.access_message || "") !== "" ? st.access_message
                                     : ownWifi && st.liveness === "offline" ? (wifi.strings.wifi_lost || "") : ""
        readonly property bool active: text !== ""
        readonly property color tint: isMacOS ? MacColors.orange : "#ff9f0a"
        visible: opacity > 0
        opacity: active ? 1 : 0
        Behavior on opacity { NumberAnimation { duration: 200; easing.type: Easing.InOutQuad } }
        anchors.right: parent.right
        anchors.rightMargin: isMacOS ? 16 : 104
        y: Math.round((root.titlebarHeight - height) / 2)
        width: wifiRow.width
        height: Math.max(wifiRow.height, 1)
        Row {
            id: wifiRow
            spacing: 8
            Row {
                anchors.verticalCenter: parent.verticalCenter
                spacing: 5
                Icon {
                    anchors.verticalCenter: parent.verticalCenter
                    name: wifiLine.conflict ? "person-alert" : "warning"
                    size: 12
                    color: wifiLine.tint
                }
                Text {
                    textFormat: Text.PlainText
                    anchors.verticalCenter: parent.verticalCenter
                    readonly property real room: Math.max(80, root.width - root.sidebarWidth - (isMacOS ? 16 : 104) - 24
                                                           - (takeButton.visible ? takeButton.width + 8 : 0) - 17)
                    width: Math.min(implicitWidth, Math.min(wifiLine.conflict ? 400 : 300, room))
                    text: wifiLine.text
                    font.pixelSize: 11
                    color: wifiLine.tint
                    wrapMode: Text.WordWrap
                    maximumLineCount: 2
                    elide: Text.ElideRight
                }
            }
            // Take Control: only from here, after the unsaved prompts
            AppButton {
                id: takeButton
                visible: !!wifiLine.conflict
                anchors.verticalCenter: parent.verticalCenter
                height: 22
                text: "Take Control"
                onClicked: root.takeWifiControl((wifiLine.conflict && wifiLine.conflict.serial) || wifiLine.st.serial || bridge.selectedSerial)
                HoverHandler { id: takeHover }
                ToolTip.visible: takeHover.hovered
                ToolTip.delay: 400
                ToolTip.text: wifiLine.conflict ? (wifiLine.conflict.take_control_help || "") : ""
            }
        }
        MouseArea {
            anchors.fill: parent
            hoverEnabled: true
            acceptedButtons: Qt.NoButton
            z: -1
            id: wifiLineHover
        }
        ToolTip.visible: wifiLineHover.containsMouse && wifiLine.active && !takeHover.hovered
        ToolTip.delay: 400
        ToolTip.text: wifiLine.text
    }

    Item {
        id: notice
        z: 901
        property string shownText: ""
        property string shownDetail: ""
        readonly property bool active: bridge.noticeText !== "" && !wifiLine.active
        readonly property real maxWidth: Math.max(80, root.width - root.sidebarWidth - (isMacOS ? 16 : 104) - 24)
        // A link change is informational (secondary, swap arrows); the rest warn
        readonly property bool info: bridge.noticeIcon === "swap"
        readonly property color tint: info ? (isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)) : isMacOS ? MacColors.orange : "#ff9f0a"
        Connections {
            target: bridge
            function onNoticeChanged() {
                if (bridge.noticeText === "") return
                notice.shownText = bridge.noticeText
                notice.shownDetail = bridge.noticeDetail
            }
        }
        visible: opacity > 0
        opacity: active ? 1 : 0
        Behavior on opacity { NumberAnimation { duration: 200; easing.type: Easing.InOutQuad } }
        anchors.right: parent.right
        anchors.rightMargin: isMacOS ? 16 : 104
        y: Math.round((root.titlebarHeight - height) / 2)
        width: noticeRow.width
        height: noticeRow.height
        Row {
            id: noticeRow
            spacing: 5
            Icon {
                anchors.verticalCenter: parent.verticalCenter
                name: bridge.noticeIcon !== "" ? bridge.noticeIcon : "warning"
                size: 12
                color: notice.tint
            }
            Text {
                id: noticeLabel
                textFormat: Text.PlainText
                anchors.verticalCenter: parent.verticalCenter
                readonly property bool twoLines: bridge.noticeLines > 1
                width: Math.min(implicitWidth, twoLines ? 300 : notice.maxWidth - 17)
                text: notice.shownText
                font.pixelSize: 11
                color: notice.tint
                wrapMode: twoLines ? Text.WordWrap : Text.NoWrap
                maximumLineCount: twoLines ? 2 : 1
                elide: Text.ElideRight
            }
        }
        // Hover only, so the titlebar under it still drags
        MouseArea {
            id: noticeHover
            anchors.fill: parent
            hoverEnabled: true
            acceptedButtons: Qt.NoButton
        }
        ToolTip.visible: noticeHover.containsMouse && notice.active
        ToolTip.delay: 400
        ToolTip.text: notice.shownDetail !== "" ? notice.shownDetail : notice.shownText
    }

    WindowResizeEdges {
        window: root
        visible: !isMacOS && root.visibility !== Window.Maximized
        z: 950
    }

    Rectangle {
        visible: !isMacOS && root.visibility !== Window.Maximized
        anchors.fill: parent
        z: 1000
        color: "transparent"
        border.color: Qt.rgba(1, 1, 1, 0.12)
        border.width: 1
    }

    // Native-style window border highlight (macOS only)
    Rectangle {
        visible: isMacOS
        anchors.fill: parent
        z: 1000
        color: "transparent"
        border.color: Qt.rgba(1, 1, 1, 0.2)
        border.width: 1
        radius: 10
    }

    // Separate windows
    MatrixMixerWindow { id: matrixWindow }
    LoudnessWindow { id: loudnessWindow }
    CrossfeedWindow { id: crossfeedWindow }
    VolumeLevellerWindow { id: levellerWindow }
    PsychoacousticBassWindow { id: psybassWindow }
    SubharmonicSynthWindow { id: subharmWindow }
    TubeModellerWindow { id: tubeWindow }
    UpmixerWindow { id: upmixWindow }
    SpatializerWindow { id: spatialWindow }
    FirmwareUpdateWindow { id: firmwareWindow; onExportRequested: root.fileAction("exportConfig") }
    AutoEqBrowserWindow { id: autoeqWindow }
    AutoEqRebuildWindow { id: autoeqRebuildWindow }
    WhatsNewWindow { id: whatsNewWindow; onVisibleChanged: if (visible) onboarding.whatsNewShown = Qt.application.version }
    // Software Update prompts (in Settings instead while it has the focus)
    SoftwareUpdatePrompts { primary: true; app: root; isTarget: !(settingsWindow.visible && settingsWindow.active) }

    function openToolWindow(name) {
        if (name.indexOf("url:") === 0) { Qt.openUrlExternally(name.substring(4)); return }
        if (name === "gettingStarted") { setupRequested = true; return }
        var w = { matrix: matrixWindow, loudness: loudnessWindow, crossfeed: crossfeedWindow,
                  leveller: levellerWindow, psybass: psybassWindow, subharm: subharmWindow,
                  tube: tubeWindow, upmix: upmixWindow, spatial: spatialWindow, stats: statsWindow,
                  spectrum: spectrumWindow, graph: graphWindow, siggen: siggenWindow, monitor: monitorWindow,
                  settings: settingsWindow, firmware: firmwareWindow, whatsNew: whatsNewWindow,
                  autoeq: autoeqWindow, autoeqRebuild: autoeqRebuildWindow }[name]
        if (w) { w.visible = true; w.raise(); w.requestActivate() }
    }

    function openSettingsPage(id) {
        settingsWindow.navigate(id)
        openToolWindow("settings")
    }

    // App menu (titlebar menu button)
    AppMenu {
        id: appMenu
        parent: Overlay.overlay
        onCommitRequested: commitDialog.open()
        onRevertRequested: revertDialog.open()
        onFactoryResetRequested: factoryResetDialog.open()
        onOpenWindow: root.openToolWindow(name)
        onFileAction: root.fileAction(name)
        onAutoeqUpdateRequested: autoeqUpdate.open()
        // As on macOS, setup leaves only Settings and Help in the menu
        restricted: root.showWizard
    }

    // ── Configuration and filter files ──
    readonly property url documentsFolder: Platform.StandardPaths.writableLocation(Platform.StandardPaths.DocumentsLocation)
    property string pendingFileAction: ""

    function fileAction(name) {
        if (name === "exportBackup") { backupFlow.exportBackup(); return }
        if (name === "importBackup") { backupFlow.importBackup(); return }
        if (!bridge.connected) return
        pendingFileAction = name
        if (name === "exportConfig") {
            saveDialog.title = "Export Device Configuration"
            saveDialog.nameFilters = ["DSPi configuration (*.dspipreset)", "JSON (*.json)"]
            saveDialog.defaultSuffix = "dspipreset"
            saveDialog.currentFile = documentsFolder + "/DSPi Configuration.dspipreset"
            saveDialog.open()
        } else if (name === "exportFilters") {
            saveDialog.title = "Export Filters"
            saveDialog.nameFilters = ["Text (*.txt)"]
            saveDialog.defaultSuffix = "txt"
            saveDialog.currentFile = documentsFolder + "/DSPi Filters.txt"
            saveDialog.open()
        } else if (name === "importConfig") {
            openDialog.title = "Import Device Configuration"
            openDialog.nameFilters = ["DSPi configuration (*.dspipreset *.json)", "All files (*)"]
            openDialog.open()
        } else if (name === "importFilters") {
            openDialog.title = "Import Filters"
            openDialog.nameFilters = ["Filter files (*.txt)", "All files (*)"]
            openDialog.open()
        }
    }

    function showFileResult(title, lines, ok) {
        fileResult.title = title
        fileResult.icon = ok ? "check" : "warning"
        fileResult.iconTint = ok ? "#32d74b" : "#ff9f0a"
        fileResult.message = lines.join("\n\n")
        fileResult.open()
    }

    Platform.FileDialog {
        id: saveDialog
        fileMode: Platform.FileDialog.SaveFile
        folder: root.documentsFolder
        onAccepted: {
            var r = root.pendingFileAction === "exportConfig" ? configFiles.exportConfiguration(file)
                                                               : configFiles.exportFilters(file)
            if (!r.ok) root.showFileResult("Export Failed", [r.error], false)
            else if (root.pendingFileAction === "exportConfig") root.showFileResult("Configuration Exported", [r.message], true)
        }
    }

    Platform.FileDialog {
        id: openDialog
        fileMode: Platform.FileDialog.OpenFile
        folder: root.documentsFolder
        onAccepted: {
            if (root.pendingFileAction === "importConfig") {
                var info = configFiles.inspectConfiguration(file)
                if (!info.ok) { root.showFileResult("Import Failed", [info.error], false); return }
                var lines = []
                var from = "Saved from " + (info.platform || "a DSPi")
                         + (info.firmware ? ", firmware " + info.firmware : "") + (info.saved ? ", " + info.saved : "") + "."
                lines.push(from)
                if (info.crossPlatform)
                    lines.push("This file comes from a " + info.platform + "; channels this " + bridge.platformName + " doesn't have are left out.")
                lines.push("EQ, crossover, delays, gains, routing and the DSP features are always applied.")
                fileChoice.mode = "config"
                fileChoice.configFile = file
                fileChoice.title = "Import Device Configuration"
                fileChoice.message = lines.join("\n\n")
                fileChoice.checks = [
                    { key: "volumes", text: "Volume levels", detail: "Master and listening volume", checked: false },
                    { key: "hardware", text: "Hardware I/O", detail: "GPIO pins, clocks, ADAT, inputs, output limiters", checked: false }
                ]
                fileChoice.buttons = [{ key: "cancel", text: "Cancel" }, { key: "import", text: "Import", role: "primary" }]
                fileChoice.open()
            } else {
                var f = configFiles.inspectFilters(file)
                if (!f.ok) { root.showFileResult("Import Failed", [f.error], false); return }
                fileChoice.mode = "filters"
                fileChoice.title = "Import Filters"
                fileChoice.message = f.kind === "rew"
                    ? "Found " + f.filters + (f.filters === 1 ? " filter" : " filters")
                      + (f.preamp !== null && f.preamp !== undefined ? " and a " + (f.preamp > 0 ? "+" : "") + Number(f.preamp).toFixed(1) + " dB preamp" : "")
                      + ". Pick the channels to apply them to."
                    : "Pick the channels to load from the file."
                fileChoice.checks = f.channels.map(function (c) {
                    return { key: c.wire, text: c.label, checked: c.checked,
                             detail: c.bands + (c.bands === 1 ? " band" : " bands") }
                })
                fileChoice.buttons = [{ key: "cancel", text: "Cancel" }, { key: "import", text: "Import", role: "primary" }]
                fileChoice.open()
            }
        }
    }

    // ── Device backup and restore (File > Import / Export > Device Backup) ──
    DeviceBackupFlow { id: backupFlow; folder: root.documentsFolder }

    // ── A DSPi this user can't open (no udev rule, e.g. the bare AppImage) ──
    // Offered once a session by itself, and from the footer's "No Permission"
    // A hub asks for its pairing PIN (DSPi Link client)
    PairingDialog {}

    property bool udevOffered: false
    function showUdevHelp() { udevOffered = true; udevDialog.open() }
    readonly property bool deviceNoAccess: !bridge.connected && bridge.availableSerials.length === 0 && bridge.inaccessibleDevices > 0
    function offerUdevRule() { if (deviceNoAccess && !udevOffered && !showWizard) showUdevHelp() }
    onDeviceNoAccessChanged: offerUdevRule()
    onShowWizardChanged: offerUdevRule()
    AppDialog {
        id: udevDialog
        icon: "plug"
        iconTint: "#ff9f0a"
        title: "DSPi Needs Permission"
        message: "A DSPi is connected, but Linux only lets programs open it once a udev rule allows it. "
                 + "Install the rule now? You'll be asked for your password."
        buttons: [{ key: "cancel", text: "Not Now" }, { key: "install", text: "Install Rule", role: "primary" }]
        onChosen: if (key === "install") bridge.installUdevRule()
    }
    AppDialog {
        id: udevFailed
        icon: "warning"
        iconTint: "#ff9f0a"
        title: "Rule Not Installed"
        details: [{ text: "Install the dspi-console .deb or .rpm package, or copy" },
                  { text: "70-dspi.rules from the release to /etc/udev/rules.d/," },
                  { text: "then unplug the DSPi and plug it in again." }]
        buttons: [{ key: "ok", text: "OK", role: "primary" }]
    }
    Connections {
        target: bridge
        function onUdevRuleInstalled(ok, message) {
            if (ok) return              // the hot-plug poll connects within a second
            udevFailed.message = message
            udevFailed.open()
        }
    }

    AppDialog {
        id: fileChoice
        property string mode: ""
        property url configFile
        icon: "input"
        onChosen: {
            if (key !== "import") return
            var r = mode === "config"
                ? configFiles.importConfiguration(configFile, checkedKeys.indexOf("volumes") >= 0, checkedKeys.indexOf("hardware") >= 0)
                : configFiles.importFilters(checkedKeys)
            if (!r.ok) root.showFileResult("Import Failed", [r.error], false)
            else root.showFileResult(r.clean === false ? "Import Finished" : "Import Complete", r.lines, r.clean !== false)
        }
    }

    AppDialog {
        id: fileResult
        buttons: [{ key: "ok", text: "OK", role: "primary" }]
    }

    // ── Unsaved changes ──
    // Before anything that would lose them (preset switch, Copy to, closing
    // the window): Save stores them in the active preset, Discard carries on
    // without, Cancel stops. action(choice) runs with "none", "save" (already
    // saved; a failed save is reported and stops) or "discard".
    function withUnsaved(action, onSaveFailed) {
        if (!bridge.connected || !bridge.presetDirty) { action("none"); return }
        var lines = bridge.presetChanges()
        var shown = lines.slice(0, 15).map(function (l) { return { text: l } })
        if (lines.length > 15) {
            var more = lines.length - 15
            shown.push({ text: "…and " + more + " more change" + (more === 1 ? "" : "s") })
        }
        unsavedDialog.details = shown
        unsavedDialog.pending = action
        unsavedDialog.onSaveFailed = onSaveFailed || null
        unsavedDialog.open()
    }
    function saveActivePreset() {
        var slot = bridge.activePresetSlot
        if (bridge.presetName(slot) === "") bridge.setPresetName(slot, "Preset " + (slot + 1))
        return bridge.savePreset(slot)
    }
    // The sidebar's Save: straight to the active preset, reporting only a failure
    function quickSavePreset() {
        var status = saveActivePreset()
        if (status !== 0) showFileResult("Error", ["Failed to save preset (" + presetFailureText(status) + ")"], false)
    }
    function switchPreset(slot) {
        withUnsaved(function (choice) {
            var status = bridge.loadPreset(slot)
            if (status !== 0)
                showFileResult("Load Failed", [status === 3 ? "Preset data is corrupted." : "Failed to load preset (error " + status + ")."], false)
        })
    }
    // Switching devices: staged Settings edits belong to this device, and the
    // preset may have unsaved changes (as on macOS)
    // routeId: "local" or a hub id (DSPi Link); "" picks the board's default
    // route. The same board over another route keeps its state on the board,
    // so it switches without the prompts; picking the board in use again
    // while it is not connected is a retry (macOS switchToDevice).
    function switchDevice(serial, routeId) {
        routeId = routeId || ""
        var sameBoard = serial === bridge.selectedSerial
        var currentRoute = bridge.isRemote ? (dspiLink.selection.hub_id || "") : bridge.onWifi ? "wifi" : "local"
        if (sameBoard && routeId !== "" && routeId !== currentRoute) { openRoute(serial, routeId); return }
        if (sameBoard && bridge.connected) return
        if (sameBoard) { openRoute(serial, routeId); return }
        if (bridge.connected && settingsWindow.hasPendingChanges) {
            settingsDiscard.serial = serial
            settingsDiscard.routeId = routeId
            settingsDiscard.open()
            return
        }
        withUnsaved(function (choice) { root.openRoute(serial, routeId) })
    }
    // Take Control of a Wi-Fi device another Console holds: the board is
    // read again from the device afterwards, so the staged Settings edits and
    // an unsaved preset are asked about first (Windows bug 8). Never automatic.
    function takeWifiControl(serial) {
        if (serial === "") return
        var go = function () { wifi.takeControl(serial) }
        if (bridge.connected && settingsWindow.hasPendingChanges) {
            settingsDiscard.serial = serial
            settingsDiscard.routeId = "wifi"
            settingsDiscard.then = go
            settingsDiscard.open()
            return
        }
        withUnsaved(function (choice) { go() })
    }
    // Through DSPi Link when it is up (it also knows the boards on other
    // hubs), else straight to the USB board
    function openRoute(serial, routeId) {
        if (dspiLink.available && (routeId !== "" || dspiLink.devices.length > 0))
            dspiLink.selectRoute(serial, routeId)
        else
            bridge.selectDevice(serial)
    }
    // Text for a failed preset operation: the device lock gets the shared
    // wording, anything else its status code (macOS presetFailureText)
    function presetFailureText(status) {
        return status === 0xFE ? dspiLink.lockRefusal() : "error " + status
    }
    AppDialog {
        id: settingsDiscard
        property string serial: ""
        property string routeId: ""
        // What follows instead of opening the route (Take Control)
        property var then: null
        icon: "warning"
        iconTint: "#ff9f0a"
        title: "Unsaved Settings Changes"
        message: "Settings has pending changes for the current device that have not been saved. Switching devices will discard them."
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "switch", text: "Discard and Switch", role: "destructive" }]
        onChosen: {
            var go = then
            then = null
            if (key !== "switch") return
            settingsWindow.discardPending()
            var s = serial, r = routeId
            root.withUnsaved(function (choice) { if (go) go(); else root.openRoute(s, r) })
        }
    }
    AppDialog {
        id: unsavedDialog
        property var pending: null
        property var onSaveFailed: null
        icon: "warning"
        iconTint: "#ff9f0a"
        title: "Unsaved Changes"
        message: "The current preset has unsaved changes. Save before continuing?"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "discard", text: "Discard" }, { key: "save", text: "Save", role: "primary" }]
        onChosen: {
            var action = pending
            pending = null
            if (!action || key === "cancel") { root.quitting = false; updater.quitCancelled(); return }
            if (key === "save") {
                var status = root.saveActivePreset()
                if (status !== 0) {
                    if (onSaveFailed) onSaveFailed(status)
                    else root.showFileResult("Save Failed", ["Failed to save preset (" + root.presetFailureText(status) + ")."], false)
                    return
                }
            }
            action(key)
        }
    }

    // Closing the main window quits: ask about unsaved changes first. With
    // the tray icon on it hides to the tray instead and nothing is lost, so
    // no prompt (macOS windowShouldClose). quitApp() quits for real (the
    // tray's Quit, Ctrl+Q, a Software Update relaunch).
    property bool closeConfirmed: false
    property bool quitting: false
    function quitApp() {
        // A backup is walking the stored presets, or a restore is rewriting
        // them: quitting now would leave the board on the wrong preset or with
        // half of its slots written (Windows CanQuit)
        if (deviceBackup.busy) { updater.quitCancelled(); return }
        quitting = true
        // The unsaved-changes prompt needs the window on screen
        if (!root.visible && bridge.connected && bridge.presetDirty) backgroundMode.restore()
        root.close()
    }
    Connections { target: backgroundMode; function onQuitRequested() { root.quitApp() } }
    onClosing: {
        if (deviceBackup.busy) { close.accepted = false; if (quitting) { quitting = false; updater.quitCancelled() } return }
        if (!quitting && backgroundMode.showInTray && backgroundMode.trayAvailable) {
            close.accepted = false
            backgroundMode.minimise()
            return
        }
        // Closing the main window quits, tool windows and all (as on macOS)
        if (closeConfirmed || !bridge.connected || !bridge.presetDirty) { Qt.quit(); return }
        close.accepted = false
        withUnsaved(function (choice) { root.closeConfirmed = true; root.close() },
                    function (status) {
                        quitAnyway.message = "Failed to save preset (" + root.presetFailureText(status) + "). Quit anyway?"
                        quitAnyway.open()
                    })
    }
    AppDialog {
        id: quitAnyway
        icon: "warning"
        iconTint: "#ff9f0a"
        title: "Save Failed"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "quit", text: "Quit", role: "destructive" }]
        onChosen: if (key === "quit") { root.closeConfirmed = true; root.close() } else { root.quitting = false; updater.quitCancelled() }
    }

    // ── AutoEQ database ──
    AppDialog {
        id: autoeqUpdate
        icon: "headphones"
        title: "Update AutoEQ Database"
        message: { autoeq.entryCount; return "Current database: " + (autoeq.databaseDate || "Unknown") + "\nEntries: " + autoeq.entryCount + "\n\nChoose an update method:" }
        onAboutToShow: autoeq.load()
        buttons: [{ key: "rebuild", text: "Rebuild from GitHub", role: "primary" }, { key: "import", text: "Import File…" }]
                 .concat(autoeq.hasUserDatabase ? [{ key: "reset", text: "Reset to Built-in" }] : [])
                 .concat([{ key: "cancel", text: "Cancel" }])
        onChosen: {
            if (key === "rebuild") autoeqRebuildConfirm.open()
            else if (key === "import") autoeqImportDialog.open()
            else if (key === "reset") { var r = autoeq.resetToBuiltIn(); root.showFileResult(r.ok ? "AutoEQ Database" : "Reset Failed", [r.message], r.ok) }
        }
    }
    AppDialog {
        id: autoeqRebuildConfirm
        icon: "warning"
        iconTint: "#ff9f0a"
        title: "Rebuild AutoEQ Database"
        message: "You are about to rebuild the AutoEQ database by downloading all profiles from GitHub.\n\nThis requires an internet connection and may take several minutes.\n\nDo you wish to proceed?"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "rebuild", text: "Rebuild", role: "primary" }]
        onChosen: if (key === "rebuild") { autoeq.startRebuild(); root.openToolWindow("autoeqRebuild") }
    }
    Connections {
        target: autoeq
        function onRebuildFinished(ok, message) {
            autoeqRebuildWindow.close()
            root.showFileResult(ok ? "AutoEQ Database" : "Rebuild Failed", [message], ok)
        }
    }
    Platform.FileDialog {
        id: autoeqImportDialog
        title: "Import AutoEQ Database"
        fileMode: Platform.FileDialog.OpenFile
        folder: root.documentsFolder
        nameFilters: ["AutoEQ database (*.json)", "All files (*)"]
        onAccepted: { var r = autoeq.importFile(file); root.showFileResult(r.ok ? "AutoEQ Database" : "Import Failed", [r.message], r.ok) }
    }

    // ── Commit, Revert and Factory Reset (macOS wording) ──
    AppDialog {
        id: commitDialog
        icon: "save"
        title: "Save Preset"
        message: "Save current parameters to preset slot " + (bridge.activePresetSlot + 1) + "?"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "save", text: "Save", role: "primary" }]
        onChosen: {
            if (key !== "save") return
            var status = root.saveActivePreset()
            root.showFileResult(status === 0 ? "Success" : "Error",
                                [status === 0 ? "Preset saved successfully" : "Failed to save preset (" + root.presetFailureText(status) + ")"], status === 0)
        }
    }
    AppDialog {
        id: revertDialog
        icon: "revert"
        title: "Revert to Saved"
        message: "Revert to last saved parameters?\n\nCurrent unsaved changes will be lost."
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "revert", text: "Revert", role: "primary" }]
        onChosen: {
            if (key !== "revert") return
            var status = bridge.loadParams()
            if (status === 0) root.showFileResult("Success", ["Parameters reverted successfully"], true)
            else if (status === 2) root.showFileResult("No Saved Parameters", ["No saved parameters found.\n\nThe device is using factory defaults."], true)
            else root.showFileResult("Error", [status === 3 ? "Saved data is corrupted" : "Failed to load parameters"], false)
        }
    }
    AppDialog {
        id: factoryResetDialog
        icon: "warning"
        iconTint: "#ff6961"
        title: "Factory Reset"
        message: "Do you wish to clear all active parameters?\n\nThis will not overwrite your saved parameters unless you run Commit Parameters."
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "reset", text: "Reset", role: "destructive" }]
        onChosen: {
            if (key !== "reset") return
            var status = bridge.factoryReset()
            root.showFileResult(status === 0 ? "Success" : "Error",
                                [status === 0 ? "Factory reset complete" : "Failed to reset parameters"], status === 0)
        }
    }

    // Shortcuts (Linux has no native menu bar to carry them); like the
    // menu, off while the Getting Started wizard has the window. Those that
    // open a window work from any window, as menu shortcuts do on macOS (so
    // Ctrl+Shift+M also closes the Matrix from its own window); the rest act
    // on the main window and stay with it
    // While a device backup or restore runs every shortcut is turned away
    // (Windows DeviceFlowGate), and the app can't be quit
    Shortcut { sequences: [StandardKey.Quit]; context: Qt.ApplicationShortcut; enabled: !deviceBackup.busy; onActivated: root.quitApp() }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Alt+M"; enabled: backgroundMode.trayAvailable && !deviceBackup.running; onActivated: backgroundMode.minimise() }
    Shortcut { sequence: "Ctrl+S"; enabled: !root.showWizard && bridge.connected && !deviceBackup.running; onActivated: commitDialog.open() }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+M"; enabled: !root.showWizard && !deviceBackup.running; onActivated: matrixWindow.visible = !matrixWindow.visible }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+L"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("loudness") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+X"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("crossfeed") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+V"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("leveller") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+P"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("psybass") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+S"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("subharm") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+D"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("tube") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+U"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("upmix") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+R"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("spatial") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+T"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("stats") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+A"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("spectrum") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+G"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("siggen") }
    Shortcut { sequence: "Ctrl+I"; enabled: !root.showWizard && bridge.connected && !root.textFocused && !deviceBackup.running; onActivated: root.fileAction("importFilters") }
    Shortcut { sequence: "Ctrl+E"; enabled: !root.showWizard && bridge.connected && !root.textFocused && !deviceBackup.running; onActivated: root.fileAction("exportFilters") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+I"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("monitor") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+,"; enabled: !deviceBackup.running; onActivated: root.openToolWindow("settings") }
    Shortcut { context: Qt.ApplicationShortcut; sequence: "Ctrl+Shift+B"; enabled: !root.showWizard && !deviceBackup.running; onActivated: root.openToolWindow("autoeq") }
    StatsWindow { id: statsWindow }
    SpectrumAnalyserWindow { id: spectrumWindow; app: root }
    GraphWindow { id: graphWindow }
    SignalGeneratorWindow { id: siggenWindow }
    InterruptMonitorWindow { id: monitorWindow }
    SettingsWindow { id: settingsWindow }
}

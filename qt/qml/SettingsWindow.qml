import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Window 2.15
import Qt.labs.settings 1.0
import "components"
import "settings"

// Settings: a translucent sidebar of grouped pages, page content on the
// right, Back/Forward history, search, and at the foot of the device pages
// what the device is doing about the changes.
//
// To add a page: write settings/pages/<Name>Page.qml (a SettingsPage built
// from SettingsSection and the Settings*Row components) and add one entry
// to `groups` below (stored: its changes are stored on the device; wiring:
// a preset with its own wiring holds them; noUndo: they have no undo step).
AppWindow {
    id: settingsWindow
    title: "Settings"
    visible: false
    // macOS: the native Settings window's size (664 x 584 pt, measured)
    width: isMacOS ? 664 : 860
    height: isMacOS ? 584 : 600 + titlebarHeight
    minimumWidth: isMacOS ? 600 : 720
    minimumHeight: isMacOS ? 480 : 480 + titlebarHeight

    readonly property int sidebarWidth: isMacOS ? 180 : 232
    // macOS: the sidebar follows System Settings ▸ Appearance ▸ Sidebar icon
    // size, as the native List does: rows of 24 / 28 / 32 pt with 11 / 13 / 15 pt text
    readonly property int sidebarRowHeight: isMacOS ? [28, 24, 28, 32][macSidebarSizeMode] : 28
    readonly property int sidebarFontSize: isMacOS ? [13, 11, 13, 15][macSidebarSizeMode] : 13

    // Sidebar runs up under the shared titlebar and is blurred on KDE
    contentUnderTitlebar: true
    blurWidth: sidebarWidth
    // macOS: unified titlebar over the sidebar material, as the native Settings
    macUnifiedSidebar: isMacOS ? sidebarWidth : 0
    titleBar.titleText: currentPage ? currentPage.title : "Settings"
    titleBar.showNav: true
    titleBar.canGoBack: historyIndex > 0
    titleBar.canGoForward: historyIndex < history.length - 1
    Connections {
        target: settingsWindow.titleBar
        function onGoBack() { settingsWindow.goBack() }
        function onGoForward() { settingsWindow.goForward() }
    }

    // ── Page registry ──
    // id: stable key (history, deep links); icon: Icon name; tint: tile colour;
    // keywords: extra search terms; needsDevice: hidden while disconnected,
    // unless `offline` says what the page would hold (shown instead of it).
    readonly property var groups: [
        { title: "Application", pages: [
            { id: "about", title: "About", icon: isMacOS ? "gear" : "info", tint: isMacOS ? "#646971" : "#8e8e93",
              source: "settings/pages/AboutPage.qml", keywords: "version links github discord patreon ko-fi youtube" },
            { id: "softwareUpdate", title: "Software Update", icon: "arrow-down-circle", tint: "#5d6a7a",
              source: "settings/pages/SoftwareUpdatePage.qml", keywords: "update upgrade new version release beta check download install appimage" },
            { id: "advanced", title: "Advanced", icon: isMacOS ? "gears" : "wrench", tint: isMacOS ? "#727880" : "#636366",
              source: "settings/pages/AdvancedPage.qml", keywords: "channel names reset device serial firmware" },
            { id: "networking", title: "Networking", icon: "network", tint: "#4a7499",
              source: "settings/pages/NetworkingPage.qml", keywords: "link hub share sharing network pairing pin clients web browser remote port" }
        ]},
        { title: "Display", pages: [
            { id: "graphing", title: "Graphing", icon: isMacOS ? "ecg" : "chart", tint: isMacOS ? "#587a89" : "#30b0c7",
              source: "settings/pages/GraphingPage.qml", keywords: "graph glow line width grid opacity labels range center frequency pop out popout window follow phase readout" },
            { id: "spectrum", title: "Spectrum Analyser", icon: isMacOS ? "wave-search" : "spectrum", tint: isMacOS ? "#4c808a" : "#5e5ce6",
              source: "settings/pages/SpectrumPage.qml", keywords: "rta fft spectrum analyser analyzer bars peak hold smoothing floor ceiling transform averaging decay" }
        ]},
        { title: "System", pages: [
            { id: "overview", title: "Overview", icon: isMacOS ? "chip-fill" : "pins", tint: isMacOS ? "#627080" : "#636366", needsDevice: true, stored: true,
              offline: "Pin assignments live on the device. Connect a DSPi to see which GPIOs are in use.",
              source: "settings/pages/OverviewPage.qml", keywords: "gpio pins map assignments in use free" },
            { id: "inputs", title: "Inputs", icon: "input", tint: "#04856f", needsDevice: true, stored: true, wiring: true,
              source: "settings/pages/InputsPage.qml", keywords: "pins gpio spdif toslink receiver i2s adat clock slave master lock channels lg sound sync tv source names rename label bluetooth airplay vban voicemeeter auto switch" },
            { id: "outputs", title: "Outputs", icon: isMacOS ? "connector" : "output", tint: isMacOS ? "#0278c7" : "#34c759", needsDevice: true, stored: true, wiring: true,
              offline: "Output types and pins are stored on the device. Connect a DSPi to view and change them.",
              source: "settings/pages/OutputsPage.qml", keywords: "pins gpio spdif i2s pwm adat optical type reset count enable main" },
            { id: "i2s", title: "I2S Configuration", icon: isMacOS ? "waveform" : "clock", tint: "#ba3822", needsDevice: true, stored: true, wiring: true,
              offline: "I2S clocks and pins are stored on the device. Connect a DSPi to view and change them.",
              source: "settings/pages/I2SPage.qml", keywords: "pins gpio bck lrclk bit clock mck master clock multiplier sample rate split unified" },
            { id: "global", title: "Global Parameters", icon: isMacOS ? "drive" : "globe", tint: isMacOS ? "#807701" : "#ff9f0a", needsDevice: true, stored: true,
              offline: "Startup and volume settings are stored on the device. Connect a DSPi to view and change them.",
              source: "settings/pages/GlobalParametersPage.qml", keywords: "startup default preset power on volume dac mute pin gpio amplifier pop device name board latency buffer delay target saving save" }
        ]},
        { title: "Control", pages: [
            { id: "automations", title: "Automations", icon: "bolt", tint: "#9e528d", needsDevice: true, stored: true, needs: "automations",
              source: "settings/pages/AutomationsPage.qml", keywords: "automation macro sequence steps actions triggers conditions when if run delay control surfaces" },
            { id: "wireless", title: "Wireless", icon: "wifi", tint: "#7e62a8", needsDevice: true, stored: true, noUndo: true, needs: "wireless",
              source: "settings/pages/WirelessPage.qml", keywords: "wifi wi-fi wlan network ssid password join radio udp control token open mode port reset bluetooth ble country region" },
            { id: "surfaces", title: "Control Surfaces", icon: isMacOS ? "dial" : "cs-pot", tint: "#8354a0", needsDevice: true, stored: true,
              offline: "Control surfaces are stored on the device. Connect a DSPi to view and configure its wired controls.", needs: "cs",
              source: "settings/pages/ControlSurfacesPage.qml", keywords: "buttons switches knobs potentiometer fader encoder led ir remote receiver learn display oled lcd gpio bindings" },
            { id: "control", title: "Control Interfaces", icon: "chip", tint: "#8f60ad", needsDevice: true, stored: true, noUndo: true,
              source: "settings/pages/ControlInterfacesPage.qml", keywords: "uart serial i2c target microcontroller baud address" },
            { id: "aux", title: "Auxiliary Outputs", icon: "power", tint: "#7a5aac", needsDevice: true, stored: true, needs: "aux",
              source: "settings/pages/AuxOutputsPage.qml", keywords: "aux relay trigger amplifier lamp fan dimmer pwm gpio output" }
        ]}
    ]

    function findPage(id) {
        for (var g = 0; g < groups.length; g++)
            for (var p = 0; p < groups[g].pages.length; p++)
                if (groups[g].pages[p].id === id) return groups[g].pages[p]
        return null
    }
    // Control pages appear when the connected firmware has the feature
    function featureAvailable(need) {
        switch (need) {
        case "cs": return controlSurfaces.supported
        case "automations": return controlSurfaces.hasAutomations
        case "aux": return controlSurfaces.hasAux
        // A board with a radio, however it is reached (read-only off USB)
        case "wireless": return bridge.radioPresent
        default: return true
        }
    }
    // Follows the connection only: bridge.connected notifies on every status
    // poll (the meters), and the sidebar shouldn't re-run with it
    readonly property bool deviceConnected: bridge.connected
    function pageAvailable(page) {
        if (page && page.offline && !deviceConnected) return true
        return page && (!page.needsDevice || deviceConnected) && (!page.needs || featureAvailable(page.needs))
    }
    function matchesSearch(page) {
        var q = search.text.trim().toLowerCase()
        if (q === "") return true
        return (page.title + " " + (page.keywords || "")).toLowerCase().indexOf(q) >= 0
    }

    // ── Navigation with history ──
    property var history: []
    property int historyIndex: -1
    readonly property var currentPage: historyIndex >= 0 ? findPage(history[historyIndex]) : null

    function navigate(id, keepRemembered) {
        if (!findPage(id) || (currentPage && currentPage.id === id)) return
        var h = history.slice(0, historyIndex + 1)
        h.push(id)
        history = h
        historyIndex = h.length - 1
        if (!keepRemembered) remembered.lastPage = id
    }
    function goBack() { if (historyIndex > 0) { historyIndex--; remembered.lastPage = history[historyIndex] } }
    function goForward() { if (historyIndex < history.length - 1) { historyIndex++; remembered.lastPage = history[historyIndex] } }

    Settings {
        id: remembered
        category: "settingsWindow"
        property string lastPage: "about"
    }

    // Reopen on the last page used; leave a device page if the device goes
    onVisibleChanged: {
        if (visible && historyIndex < 0) {
            // Macros became Automations
            if (remembered.lastPage === "macros") remembered.lastPage = "automations"
            // A page not there now (no device yet) stays the one remembered
            if (pageAvailable(findPage(remembered.lastPage))) navigate(remembered.lastPage)
            else navigate("about", true)
        }
        if (visible) fitSidebar()
    }

    // Tall enough for every sidebar row shown, and no taller than the default
    // otherwise: grows when it opens, or when pages appear while it is open
    // (a device's Control pages arrive once its surfaces are read); never
    // shrinks a window the user made taller
    readonly property int sidebarFitHeight: Math.ceil(sidebarList.y + sidebarList.implicitHeight) + 12
    onSidebarFitHeightChanged: if (visible) fitSidebar()
    function fitSidebar() {
        if (isMacOS) return
        var limit = screen ? screen.desktopAvailableHeight - 40 : sidebarFitHeight
        var want = Math.min(sidebarFitHeight, limit)
        if (height < want) height = want
    }
    Connections {
        target: bridge
        function onStatusChanged() {
            if (settingsWindow.currentPage && !settingsWindow.pageAvailable(settingsWindow.currentPage))
                settingsWindow.navigate("about", true)
        }
    }
    Connections {
        target: controlSurfaces
        function onChanged() {
            // Leave a Control page the new device doesn't have (once it has been read)
            if (controlSurfaces.loaded && settingsWindow.currentPage
                && !settingsWindow.pageAvailable(settingsWindow.currentPage))
                settingsWindow.navigate("about", true)
        }
    }

    SettingsContext {
        id: ctx
        app: root
        window: settingsWindow
        onNavigateRequested: settingsWindow.navigate(pageId)
    }


    // ── Sidebar ──
    Rectangle {
        id: sidebar
        width: settingsWindow.sidebarWidth
        height: parent.height
        color: isMacOS ? "transparent" : windowEffects && windowEffects.blurAvailable ? Qt.rgba(0.13, 0.13, 0.14, 0.35) : "#262628"

        Rectangle { anchors.right: parent.right; width: 1; height: parent.height; color: isMacOS ? "black" : Qt.rgba(0, 0, 0, 0.6) }

        Column {
            id: sidebarList
            anchors.fill: parent
            anchors.topMargin: settingsWindow.titlebarHeight + 2
            anchors.leftMargin: isMacOS ? 9 : 10
            anchors.rightMargin: isMacOS ? 11 : 10
            spacing: 2

            // Search (macOS: none - the native sidebar has no search field)
            Rectangle {
                visible: !isMacOS
                width: parent.width
                height: isMacOS ? 22 : 28
                radius: isMacOS ? 6 : 7
                color: Qt.rgba(1, 1, 1, 0.08)
                border.color: search.activeFocus ? "#0a7cff" : "transparent"
                Icon {
                    id: searchIcon
                    x: isMacOS ? 7 : 9
                    anchors.verticalCenter: parent.verticalCenter
                    name: "search"
                    size: isMacOS ? 12 : 14
                    color: Qt.rgba(1, 1, 1, 0.45)
                }
                TextInput {
                    id: search
                    anchors.left: searchIcon.right
                    anchors.leftMargin: 7
                    anchors.right: clearSearch.left
                    anchors.verticalCenter: parent.verticalCenter
                    font.pixelSize: 13
                    color: "white"
                    selectByMouse: true
                    clip: true
                    Text {
                        visible: !search.text && !search.activeFocus
                        text: "Search"
                        font: search.font
                        color: Qt.rgba(1, 1, 1, 0.4)
                    }
                    // Enter opens the first match
                    onAccepted: {
                        for (var g = 0; g < settingsWindow.groups.length; g++)
                            for (var p = 0; p < settingsWindow.groups[g].pages.length; p++) {
                                var pg = settingsWindow.groups[g].pages[p]
                                if (settingsWindow.pageAvailable(pg) && settingsWindow.matchesSearch(pg)) {
                                    settingsWindow.navigate(pg.id)
                                    return
                                }
                            }
                    }
                    Keys.onEscapePressed: text = ""
                }
                IconButton {
                    id: clearSearch
                    visible: search.text !== ""
                    anchors.right: parent.right
                    anchors.rightMargin: 4
                    anchors.verticalCenter: parent.verticalCenter
                    name: "win-close"
                    size: 13
                    onClicked: { search.text = ""; search.forceActiveFocus() }
                }
            }
            Item { visible: !isMacOS; width: 1; height: isMacOS ? 0 : 8 }

            // Groups and pages
            Repeater {
                model: settingsWindow.groups
                Column {
                    id: group
                    readonly property var groupData: modelData
                    readonly property int shownCount: {
                        search.text; settingsWindow.deviceConnected; controlSurfaces.revision
                        var n = 0
                        for (var i = 0; i < groupData.pages.length; i++)
                            if (settingsWindow.pageAvailable(groupData.pages[i]) && settingsWindow.matchesSearch(groupData.pages[i])) n++
                        return n
                    }
                    visible: shownCount > 0
                    width: parent.width
                    spacing: isMacOS ? 0 : 2

                    // macOS: measured from the native sidebar, the same at every size
                    Text {
                        textFormat: Text.PlainText
                        text: group.groupData.title
                        leftPadding: isMacOS ? 4 : 8
                        topPadding: isMacOS ? (index === 0 ? 2 : 14) : 9
                        bottomPadding: 3
                        font.pixelSize: 11
                        font.weight: isMacOS ? Font.Bold : Font.DemiBold
                        // macOS: the system font's 13 pt line, whichever SF the app uses
                        lineHeightMode: isMacOS ? Text.FixedHeight : Text.ProportionalHeight
                        lineHeight: isMacOS ? 13 : 1.0
                        color: isMacOS ? Qt.rgba(1, 1, 1, 0.31) : Qt.rgba(1, 1, 1, 0.45)   // macOS: tertiary label, vibrancy-brightened (measured)
                    }
                    Repeater {
                        model: group.groupData.pages
                        SettingsSidebarItem {
                            width: group.width
                            visible: { search.text; settingsWindow.deviceConnected; controlSurfaces.revision; return settingsWindow.pageAvailable(modelData) && settingsWindow.matchesSearch(modelData) }
                            height: visible ? settingsWindow.sidebarRowHeight : 0
                            fontSize: settingsWindow.sidebarFontSize
                            title: modelData.title
                            icon: modelData.icon
                            tint: modelData.tint
                            selected: settingsWindow.currentPage !== null && settingsWindow.currentPage.id === modelData.id
                            onClicked: settingsWindow.navigate(modelData.id)
                        }
                    }
                }
            }

            Text {
                visible: {
                    search.text; settingsWindow.deviceConnected; controlSurfaces.revision
                    for (var g = 0; g < settingsWindow.groups.length; g++)
                        for (var p = 0; p < settingsWindow.groups[g].pages.length; p++)
                            if (settingsWindow.pageAvailable(settingsWindow.groups[g].pages[p])
                                && settingsWindow.matchesSearch(settingsWindow.groups[g].pages[p])) return false
                    return true
                }
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                topPadding: 20
                text: "No matching settings"
                font.pixelSize: 12
                color: Qt.rgba(1, 1, 1, 0.4)
            }
        }
    }

    // ── Page area ──
    // Painted opaque: with blur the window itself is transparent, and only
    // the sidebar strip should show the blurred backdrop.
    Rectangle {
        anchors.left: sidebar.right
        anchors.right: parent.right
        height: parent.height
        color: isMacOS ? "#282828" : "#1e1e20"
    }
    Item {
        id: content
        anchors.left: sidebar.right
        anchors.right: parent.right
        anchors.top: parent.top
        anchors.topMargin: settingsWindow.titlebarHeight
        anchors.bottom: saveBar.top

        Loader {
            id: pageLoader
            anchors.fill: parent
            source: settingsWindow.currentPage && !offlinePage.visible ? settingsWindow.currentPage.source : ""
            onLoaded: item.ctx = ctx
        }
        DevicePlaceholder {
            id: offlinePage
            anchors.fill: parent
            visible: !settingsWindow.deviceConnected && settingsWindow.currentPage !== null && !!settingsWindow.currentPage.offline
            text: visible ? settingsWindow.currentPage.offline : ""
        }
    }

    PresetActions { id: presetActions }
    // On the device pages only, while a device is there
    readonly property bool barShown: currentPage !== null && currentPage.stored === true && deviceConnected && !offlinePage.visible
    readonly property bool showsSaving: visible && barShown
    DeviceSaveBar {
        id: saveBar
        anchors.left: sidebar.right
        anchors.right: parent.right
        anchors.bottom: parent.bottom
        anchors.bottomMargin: settingsWindow.barShown ? 0 : -height
        visible: settingsWindow.barShown
        offersUndo: !(settingsWindow.currentPage && settingsWindow.currentPage.noUndo)
        wiringPage: !!settingsWindow.currentPage && settingsWindow.currentPage.wiring === true
        presetTitle: presetActions.title(bridge.activePresetSlot)
        onSavePresetRequested: presetActions.save()
    }

    // ── Titlebar (Linux draws its own) ──
    Rectangle {
        // Opaque strip behind the title over the page area
        visible: !isMacOS
        anchors.left: sidebar.right
        anchors.right: parent.right
        height: settingsWindow.titlebarHeight
        color: "#1e1e20"
        Rectangle { anchors.bottom: parent.bottom; width: parent.width; height: 1; color: Qt.rgba(1, 1, 1, 0.06) }
    }
    // ── macOS titlebar: back / forward and the page name over the page area,
    // the native toolbar's navigation group (DSPi_ConsoleApp.swift:499) ──
    component MacNavButton: Item {
        id: nav
        property alias icon: navIcon.name
        property bool active: true
        property string tip: ""
        signal clicked()
        width: 30; height: 24
        ToolTip.visible: navMouse.containsMouse && nav.active
        ToolTip.delay: 600
        ToolTip.text: tip
        anchors.verticalCenter: parent ? parent.verticalCenter : undefined
        Rectangle {
            anchors.fill: parent
            radius: 6
            color: navMouse.pressed && nav.active ? MacColors.opacity(MacColors.label, 0.18)
                 : navMouse.containsMouse && nav.active ? MacColors.opacity(MacColors.label, 0.1) : "transparent"
        }
        Icon {
            id: navIcon
            anchors.centerIn: parent
            size: 19
            color: nav.active ? MacColors.label : MacColors.tertiaryLabel
        }
        MouseArea {
            id: navMouse
            anchors.fill: parent
            hoverEnabled: true
            enabled: nav.active
            onClicked: nav.clicked()
        }
    }
    Loader {
        active: isMacOS
        anchors.left: sidebar.right
        anchors.leftMargin: 3
        height: settingsWindow.titlebarHeight + 2
        sourceComponent: Row {
            spacing: 0
            MacNavButton { icon: "chev-left"; tip: "Back"; active: settingsWindow.historyIndex > 0; onClicked: settingsWindow.goBack() }
            MacNavButton { icon: "chev-right"; tip: "Forward"; active: settingsWindow.historyIndex < settingsWindow.history.length - 1; onClicked: settingsWindow.goForward() }
            Text {
                textFormat: Text.PlainText
                anchors.verticalCenter: parent.verticalCenter
                leftPadding: 1.5
                text: settingsWindow.currentPage ? settingsWindow.currentPage.title : "Settings"
                font.pixelSize: 13
                font.weight: Font.Bold
                color: Qt.rgba(1, 1, 1, 0.9)    // the label colour as the titlebar's vibrancy brightens it (measured)
            }
        }
    }

    // Software Update answers a check made from Settings here
    SoftwareUpdatePrompts { isTarget: settingsWindow.visible && settingsWindow.active }

    Shortcut { sequence: "Alt+Left"; onActivated: settingsWindow.goBack() }
    Shortcut { sequence: "Alt+Right"; onActivated: settingsWindow.goForward() }
    Shortcut { enabled: !isMacOS; sequences: [StandardKey.Find]; onActivated: search.forceActiveFocus() }
    Shortcut { sequence: "Escape"; enabled: !search.activeFocus; onActivated: settingsWindow.close() }
}

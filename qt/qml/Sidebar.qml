import QtQuick 2.15
import QtQuick.Controls 2.15
import Qt.labs.settings 1.0
import "components"

// Sidebar, laid out as on the macOS Console: channel list, quick-access
// icons, preset / source / volume, CPU meters.
Rectangle {
    id: sidebarRoot
    color: isMacOS ? "transparent" : windowEffects && windowEffects.blurAvailable ? Qt.rgba(0.13, 0.13, 0.13, 0.40) : "#262628"

    Settings {
        id: volumeSettings
        category: "sidebar"
        property bool showMaster: false
    }

    // A source renamed from the picker's menu (macOS commitSourceRename)
    function commitSourceRename(source, name) {
        var trimmed = name.trim()
        if (trimmed === (bridge.sourceNames[source] || "")) return
        bridge.setSourceName(source, trimmed)
    }

    // Right edge separator
    Rectangle {
        width: 1
        height: parent.height
        anchors.right: parent.right
        color: "black"
        z: 1
    }

    component SectionHeader: Text {
        font.pixelSize: 12
        font.weight: Font.DemiBold
        color: isMacOS ? MacColors.tertiaryLabel : "#666666"   // as on Windows: headers at 12 px from the edge, names at 22 px
        leftPadding: 16
        topPadding: 10
        bottomPadding: 4
    }

    component QuickButton: Item {
        id: qb
        property string icon: ""
        property string tip: ""
        property bool lit: false
        property color litColor: "#3a96dd"
        signal clicked()
        signal rightClicked()
        width: 24
        height: 28
        Rectangle {
            anchors.fill: parent
            radius: 5
            color: isMacOS ? "transparent" : qbMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
        }
        Icon {
            anchors.centerIn: parent
            name: qb.icon
            size: 18
            color: isMacOS ? (qb.lit ? "white" : qbMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.7) : MacColors.opacity(MacColors.secondaryLabel, 0.6)) : qb.lit ? qb.litColor : (qbMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.85) : Qt.rgba(1, 1, 1, 0.5))
        }
        MouseArea {
            id: qbMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            acceptedButtons: Qt.LeftButton | Qt.RightButton
            onClicked: mouse.button === Qt.RightButton ? qb.rightClicked() : qb.clicked()
            ToolTip.visible: containsMouse && qb.tip !== ""
            ToolTip.delay: 600
            ToolTip.text: qb.tip
        }
    }

    component GlobalLabel: Text {
        font.pixelSize: 12
        font.weight: Font.Medium
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)
    }

    Column {
        anchors.fill: parent

        Item { width: parent.width; height: root.titlebarHeight + 4 }

        // ── Channel list ───────────────────────────────────────────
        Flickable {
            id: channelList
            width: parent.width
            height: parent.height - root.titlebarHeight - 4 - bottomPanel.height
            clip: true
            contentHeight: channelColumn.height + 8
            boundsBehavior: Flickable.StopAtBounds

            Column {
                id: channelColumn
                x: 8
                width: parent.width - 16
                spacing: 2

                SectionHeader { text: "INPUTS"; leftPadding: 4 }

                // Inputs carrying audio right now (at least the stereo pair)
                Repeater {
                    model: bridge.connected ? Math.min(bridge.numInputChannels, Math.max(2, bridge.activeInputChannels)) : 0

                    ChannelRow {
                        id: inputRow
                        readonly property int appId: bridge.inputAppId(index)
                        width: channelColumn.width
                        channelIndex: appId
                        channelName: bridge.channelName(appId)
                        channelColor: bridge.channelColor(appId)
                        descriptor: bridge.channelDescriptor(appId)
                        isSelected: root.selection === "channel:" + appId
                        // The channels linked with the open one are tinted with it
                        isLinkedHighlight: !isSelected && root.openChannelLinks.indexOf(appId) >= 0

                        onClicked: root.selectChannel(appId)

                        Connections {
                            target: bridge
                            function onStatusChanged() {
                                inputRow.meterLevel = bridge.peakLevel(inputRow.appId)
                                inputRow.isClipping = bridge.isClipping(inputRow.appId)
                            }
                            function onStateChanged() {
                                inputRow.channelName = bridge.channelName(inputRow.appId)
                            }
                        }
                    }
                }

                SectionHeader { text: "OUTPUTS"; leftPadding: 4; topPadding: 14 }

                // Enabled outputs only (outputs are enabled in the Matrix Mixer)
                Repeater {
                    model: bridge.connected ? bridge.numOutputChannels : 0

                    ChannelRow {
                        id: outputRow
                        width: channelColumn.width
                        visible: bridge.outputEnabled(index)
                        height: visible ? 30 : 0
                        channelIndex: index + 2
                        channelName: bridge.channelName(index + 2)
                        channelColor: bridge.channelColor(index + 2)
                        descriptor: bridge.channelDescriptor(index + 2)
                        isMuted: bridge.outputMuted(index)
                        isSelected: root.selection === "output:" + index
                        isLinkedHighlight: !isSelected && root.openChannelLinks.indexOf(index + 2) >= 0

                        onClicked: root.selectOutput(index)

                        Connections {
                            target: bridge
                            function onStatusChanged() {
                                outputRow.meterLevel = bridge.peakLevel(index + 2)
                                outputRow.isClipping = bridge.isClipping(index + 2)
                            }
                            function onStateChanged() {
                                outputRow.visible = bridge.outputEnabled(index)
                                outputRow.isMuted = bridge.outputMuted(index)
                                outputRow.channelName = bridge.channelName(index + 2)
                            }
                        }
                    }
                }
            }
        }

        // ── Bottom panel ───────────────────────────────────────────
        Column {
            id: bottomPanel
            width: parent.width

            // Quick-access buttons, spread evenly across the sidebar
            Row {
                id: quickRow
                x: 14
                width: parent.width - 28
                height: 40
                spacing: (width - children.length * 24) / Math.max(1, children.length - 1)

                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "sliders"; tip: "Matrix Mixer"
                    lit: matrixWindow.visible
                    onClicked: matrixWindow.visible = !matrixWindow.visible
                }
                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "headphones"; tip: "Headphone Crossfeed (right-click for settings)"
                    lit: bridge.crossfeedEnabled
                    onClicked: bridge.setCrossfeed(!bridge.crossfeedEnabled)
                    onRightClicked: root.openToolWindow("crossfeed")
                }
                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "loudness"; tip: "Loudness Compensation (right-click for settings)"
                    lit: bridge.loudnessEnabled
                    onClicked: bridge.setLoudness(!bridge.loudnessEnabled)
                    onRightClicked: root.openToolWindow("loudness")
                }
                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "dial"; tip: "Tone Controls (right-click for settings)"
                    lit: tone.enabled
                    onClicked: tone.setEnabled(!tone.enabled)
                    onRightClicked: root.openToolWindow("tone")
                }
                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "waveform"; tip: "Volume Leveller (right-click for settings)"
                    lit: bridge.levellerEnabled
                    onClicked: bridge.setLevellerEnabled(!bridge.levellerEnabled)
                    onRightClicked: root.openToolWindow("leveller")
                }
                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "bassclef"; tip: "Psychoacoustic Bass (right-click for settings)"
                    lit: bridge.psybassEnabled
                    onClicked: bridge.setPsybassEnabled(!bridge.psybassEnabled)
                    onRightClicked: root.openToolWindow("psybass")
                }
                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "info"; tip: "Stats for Nerds"
                    lit: statsWindow.visible
                    onClicked: statsWindow.visible = !statsWindow.visible
                }
                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "gear"; tip: "Settings"
                    lit: settingsWindow.visible
                    onClicked: settingsWindow.visible = !settingsWindow.visible
                }
                QuickButton {
                    anchors.verticalCenter: parent.verticalCenter
                    icon: "xmark"; tip: "Bypass Master EQ"
                    lit: bridge.bypass
                    litColor: "#ff9f0a"
                    onClicked: bridge.setBypass(!bridge.bypass)
                }
            }

            Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.1) }

            // Preset / Source / Volume
            Column {
                x: 16
                width: parent.width - 32
                topPadding: 12
                bottomPadding: 12
                spacing: 8

                // Preset picker; with unsaved changes a save icon at the right
                // writes them to the active preset, as on Windows. The picker
                // slides aside as the icon fades and slides in.
                Item {
                    id: presetRow
                    width: parent.width
                    height: presetPicker.height
                    readonly property bool showSave: bridge.connected && bridge.presetDirty
                    property real reveal: showSave ? 1 : 0
                    Behavior on reveal { NumberAnimation { duration: 200; easing.type: Easing.OutCubic } }

                    SidebarPicker {
                        id: presetPicker
                        width: parent.width - presetRow.reveal * (presetSave.width + 2)
                        label: "Preset"
                        labelExtra: optionsButton.width
                        enabled: bridge.connected
                        readonly property var slots: {
                            bridge.presetOccupied; bridge.activePresetSlot
                            var o = []
                            for (var i = 0; i < 10; i++) {
                                var name = bridge.presetName(i)
                                var occupied = bridge.isPresetOccupied(i)
                                // An empty slot loads factory defaults, as on macOS
                                o.push({ value: i, prefix: String(i + 1),
                                         text: occupied ? (name === "" ? "Preset " + (i + 1) : name) : "Empty" })
                            }
                            return o
                        }
                        options: slots
                        currentValue: bridge.activePresetSlot
                        valueText: bridge.connected && slots[bridge.activePresetSlot]
                                   ? slots[bridge.activePresetSlot].text : "—"
                        onChosen: if (value !== bridge.activePresetSlot) root.switchPreset(value)
                        onContextMenuRequested: presetMenu.openAt(presetPicker, x, y)
                    }

                    // What this preset brings back besides its sound
                    IconButton {
                        id: optionsButton
                        x: presetPicker.labelWidth + 3
                        anchors.verticalCenter: parent.verticalCenter
                        name: "more"
                        size: 12
                        enabled: bridge.connected
                        opacity: enabled ? 1 : 0.4
                        help: "Choose what this preset brings back besides its sound"
                        onClicked: presetOptions.toggleBelow(optionsButton)
                        PresetOptionsPopup {
                            id: presetOptions
                            presetTitle: presetActions.title(bridge.activePresetSlot)
                            onSaveRequested: presetActions.save()
                        }
                    }

                    Rectangle {
                        id: presetSave
                        visible: presetRow.reveal > 0
                        // Fades in once the picker has made room, sliding
                        // forward into place
                        opacity: Math.max(0, (presetRow.reveal - 0.5) * 2)
                        x: parent.width - width - (1 - presetRow.reveal) * 8
                        anchors.verticalCenter: parent.verticalCenter
                        width: 20
                        height: 20
                        radius: 5
                        color: saveMouse.pressed ? Qt.rgba(1, 1, 1, 0.14)
                             : saveMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
                        Icon {
                            anchors.centerIn: parent
                            name: "floppy"
                            size: 14
                            color: saveMouse.containsMouse ? "#3a96ff" : Qt.rgba(1, 1, 1, 0.55)
                        }
                        MouseArea {
                            id: saveMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: presetActions.save()
                        }
                        ToolTip.text: "Save changes to preset " + (bridge.activePresetSlot + 1)
                        ToolTip.visible: saveMouse.containsMouse
                        ToolTip.delay: 600
                    }
                }

                PresetMenu {
                    id: presetMenu
                    anchorItem: presetPicker
                    actions: presetActions
                    width: 0; height: 0
                    onOptionsRequested: presetOptions.openBelow(optionsButton)
                }

                SidebarPicker {
                    id: sourcePicker
                    width: parent.width
                    label: "Source"
                    enabled: bridge.connected
                    readonly property var sources: bridge.inputSources.map(function (src) { return { value: src.id, text: src.name } })
                    options: sources
                    currentValue: bridge.inputSource
                    valueText: {
                        if (!bridge.connected) return "—"
                        for (var i = 0; i < sources.length; i++) if (sources[i].value === bridge.inputSource) return sources[i].text
                        return bridge.inputSourceTitle(bridge.inputSource)
                    }
                    onChosen: bridge.setInputSource(value)
                    // Rename the live source (macOS sourceContextMenu); nothing
                    // on firmware without source names, or for a source the
                    // device keeps no name for (AirPlay, VBAN)
                    onContextMenuRequested: {
                        var src = bridge.inputSource
                        if (!bridge.sourceNamesSupported || src >= bridge.sourceNames.length) return
                        var items = [{ key: "rename", text: "Rename “" + bridge.inputSourceTitle(src) + "”…", icon: "pencil" }]
                        if ((bridge.sourceNames[src] || "") !== "")
                            items.push({ key: "builtIn", text: "Use Built-in Name", icon: "revert" })
                        sourceMenu.source = src
                        sourceMenu.items = items
                        sourceMenu.openAt(sourcePicker, x, y)
                    }
                }
                ActionMenu {
                    id: sourceMenu
                    property int source: 0
                    parent: Overlay.overlay
                    onTriggered: {
                        if (key === "rename") {
                            sourceRename.source = source
                            sourceRename.inputText = bridge.sourceNames[source] || ""
                            sourceRename.open()
                        } else if (key === "builtIn") {
                            sidebarRoot.commitSourceRename(source, "")
                        }
                    }
                }
                AppDialog {
                    id: sourceRename
                    property int source: 0
                    readonly property string builtIn: bridge.builtInSourceTitle(source)
                    icon: "pencil"
                    title: "Rename Source"
                    message: "Leave empty to use “" + builtIn + "”."
                    hasInput: true
                    placeholder: builtIn
                    // What the device stores: printable ASCII, 31 characters
                    onInputTextChanged: {
                        var clean = bridge.sanitizeName(inputText)
                        if (clean !== inputText) inputText = clean
                    }
                    buttons: [
                        { key: "cancel", text: "Cancel" },
                        { key: "rename", text: "Rename", role: "primary" }
                    ]
                    onChosen: if (key === "rename") sidebarRoot.commitSourceRename(source, inputText)
                }

                // Volume: the heading picks User or Master volume
                Item {
                    width: parent.width
                    height: 24

                    // Heading doubles as the User / Master selector
                    Item {
                        id: volumeHeading
                        anchors.left: parent.left
                        anchors.verticalCenter: parent.verticalCenter
                        width: headingRow.width
                        height: headingRow.height
                        Row {
                            id: headingRow
                            spacing: 4
                            GlobalLabel {
                                text: volumeSettings.showMaster ? "Master Volume" : "User Volume"
                                color: isMacOS ? MacColors.secondaryLabel : volHeadMouse.containsMouse || volumeMenu.visible ? "white" : Qt.rgba(1, 1, 1, 0.6)
                                anchors.verticalCenter: parent.verticalCenter
                            }
                            Icon {
                                name: "chev-down"
                                size: 12
                                color: isMacOS ? MacColors.secondaryLabel : volHeadMouse.containsMouse || volumeMenu.visible ? "white" : Qt.rgba(1, 1, 1, 0.5)
                                anchors.verticalCenter: parent.verticalCenter
                            }
                        }
                        MouseArea {
                            id: volHeadMouse
                            anchors.fill: parent
                            anchors.margins: -4
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: volumeMenu.toggleAt(volumeHeading)
                        }
                    }
                    ChoiceMenu {
                        id: volumeMenu
                        parent: Overlay.overlay
                        currentValue: volumeSettings.showMaster ? "master" : "user"
                        options: [
                            { value: "user", text: "User Volume", icon: "speaker" },
                            { value: "master", text: "Master Volume", icon: "gauge" }
                        ]
                        onChosen: volumeSettings.showMaster = (value === "master")
                    }
                    ValueField {
                        fieldWidth: 64
                        textColor: isMacOS ? MacColors.label : "#cccccc"
                        value: volumeSlider.pressed ? volumeSlider.dbAt(volumeSlider.value)
                             : volumeSettings.showMaster ? bridge.masterVolumeDB : bridge.userVolumeDB
                        suffix: "dB"
                        decimals: 1
                        minValue: volumeSettings.showMaster ? -128 : -60
                        maxValue: 0
                        infinityAt: volumeSettings.showMaster ? -128 : -1e9   // master mute sentinel
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        onValueEdited: {
                            if (volumeSettings.showMaster) bridge.setMasterVolume(newValue)
                            else bridge.setUserVolume(newValue)
                        }
                    }
                }

                // Volume slider (master volume is red); right-click resets to 0 dB
                Slider {
                    id: volumeSlider
                    width: parent.width
                    height: 20
                    topPadding: 0
                    bottomPadding: 0
                    // The slider runs over a 0..1 position with the macOS
                    // Console's tapers, so most of the travel covers useful
                    // levels: user volume a square-root taper over -60..0 dB;
                    // master volume the firmware's step regions (0.1 dB steps
                    // to -10, 0.5 dB to -40, 1 dB to -128 = mute)
                    from: 0
                    to: 1
                    enabled: bridge.connected
                    value: posAt(volumeSettings.showMaster ? bridge.masterVolumeDB : bridge.userVolumeDB)

                    readonly property real masterUnits: 248
                    readonly property real masterBreak1: 1 - 100 / masterUnits   // -10 dB
                    readonly property real masterBreak2: masterBreak1 - 60 / masterUnits   // -40 dB
                    function dbAt(pos) {
                        if (!volumeSettings.showMaster)
                            return pos <= 0 ? -60 : -60 + 60 * Math.sqrt(Math.min(1, pos))
                        var db
                        if (pos <= 0) return -128
                        if (pos >= 1) return 0
                        if (pos > masterBreak1) db = -(1 - pos) * masterUnits * 0.1
                        else if (pos > masterBreak2) db = -10 - (masterBreak1 - pos) * masterUnits * 0.5
                        else db = -40 - (masterBreak2 - pos) * masterUnits
                        // Snap to the step the firmware applies in each region
                        var step = db > -10 ? 0.1 : db > -40 ? 0.5 : 1
                        return Math.round(db / step) * step
                    }
                    function posAt(db) {
                        if (!volumeSettings.showMaster) {
                            if (db <= -60) return 0
                            var f = Math.min(1, (db + 60) / 60)
                            return f * f
                        }
                        if (db <= -128) return 0
                        if (db >= 0) return 1
                        if (db > -10) return 1 - (-db / 0.1) / masterUnits
                        if (db > -40) return masterBreak1 - ((-db - 10) / 0.5) / masterUnits
                        return masterBreak2 - (-db - 40) / masterUnits
                    }

                    // The value follows the drag; the device gets live updates
                    onMoved: volumeLive.push(dbAt(value))
                    onPressedChanged: {
                        if (pressed) return
                        volumeLive.cancel()
                        if (volumeSettings.showMaster) bridge.setMasterVolume(dbAt(value))
                        else bridge.setUserVolume(dbAt(value))
                    }
                    Throttle {
                        id: volumeLive
                        onFire: volumeSettings.showMaster ? bridge.setMasterVolume(value, true)
                                                          : bridge.setUserVolume(value, true)
                    }
                    function refresh() {
                        if (!pressed) value = posAt(volumeSettings.showMaster ? bridge.masterVolumeDB : bridge.userVolumeDB)
                    }
                    Connections { target: bridge; function onStateChanged() { volumeSlider.refresh() } }
                    Connections { target: volumeSettings; function onShowMasterChanged() { volumeSlider.refresh() } }
                    MouseArea {
                        anchors.fill: parent
                        acceptedButtons: Qt.RightButton
                        onClicked: volumeSettings.showMaster ? bridge.setMasterVolume(0) : bridge.setUserVolume(0)
                    }

                    background: Rectangle {
                        x: volumeSlider.leftPadding
                        y: (volumeSlider.height - height) / 2
                        width: volumeSlider.availableWidth
                        height: 4
                        radius: 2
                        color: isMacOS ? Qt.rgba(1, 1, 1, 0.1) : Qt.rgba(1, 1, 1, 0.12)
                        Rectangle {
                            width: volumeSlider.visualPosition * parent.width
                            height: parent.height
                            radius: 2
                            color: isMacOS ? (volumeSettings.showMaster ? MacColors.redSliderFill : MacColors.sliderFill) : volumeSettings.showMaster ? "#E04848" : "#3A79DE"
                        }
                    }
                    handle: Rectangle {
                        x: volumeSlider.leftPadding + volumeSlider.visualPosition * (volumeSlider.availableWidth - width)
                        y: (volumeSlider.height - height) / 2
                        width: 18
                        height: 18
                        radius: 9
                        color: isMacOS ? Qt.rgba(0.6, 0.6, 0.6, 1) : "#d8d8d8"
                        border.color: Qt.rgba(0, 0, 0, 0.3)
                    }
                }
            }

            Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.1) }

            CpuSection {
                width: parent.width
                cpu0: bridge.cpu0
                cpu1: bridge.cpu1
            }
        }
    }
}

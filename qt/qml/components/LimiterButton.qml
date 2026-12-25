import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15
import QtQuick.Window 2.15

// Output limiter gauge: click toggles the limiter, right-click opens its
// settings. Grey = off, accent = on, orange = reducing the level now.
Rectangle {
    id: btn
    width: 36
    height: 24
    radius: 6
    color: isMacOS ? "transparent" : hover.containsMouse || popup.visible ? Qt.rgba(1, 1, 1, 0.07) : "transparent"

    property int outputIndex: 0
    property bool enabled_: bridge.limiterEnabled(outputIndex)
    property real reduction: bridge.limiterReduction(outputIndex)
    property real threshold: bridge.limiterThreshold(outputIndex)
    property real release: bridge.limiterRelease(outputIndex)
    property int linkGroup: bridge.limiterLinkGroup(outputIndex)
    readonly property bool limiting: enabled_ && reduction >= 0.05
    readonly property bool connected: bridge.connected
    property int rev: 0                    // the other outputs' groups

    // The device's meter is read only while a gauge is on screen
    readonly property bool watching: visible && Window.window !== null && Window.window.visible && Window.window.visibility !== Window.Minimized
    property bool counted: false
    onWatchingChanged: count(watching)
    Component.onCompleted: count(watching)
    Component.onDestruction: count(false)
    function count(on) { if (on !== counted) { counted = on; bridge.watchLimiters(on) } }

    opacity: connected ? 1 : 0.5

    // Who shares the group (macOS linkSummary)
    readonly property string linkSummary: {
        rev; bridge.namesRevision
        if (linkGroup === 0) return "Not linked."
        var others = []
        for (var o = 0; o < bridge.numOutputChannels; o++)
            if (o !== outputIndex && bridge.limiterLinkGroup(o) === linkGroup) others.push(bridge.channelName(o + 2))
        if (others.length === 0) return "No other outputs in group " + linkGroup + "."
        var last = others.pop()
        return "Linked with " + (others.length ? others.join(", ") + " and " + last : last) + "."
    }

    Connections {
        target: bridge
        function onStateChanged() {
            btn.enabled_ = bridge.limiterEnabled(btn.outputIndex)
            btn.threshold = bridge.limiterThreshold(btn.outputIndex)
            btn.release = bridge.limiterRelease(btn.outputIndex)
            btn.linkGroup = bridge.limiterLinkGroup(btn.outputIndex)
            if (popup.visible) btn.rev++
        }
        function onStatusChanged() { btn.reduction = bridge.limiterReduction(btn.outputIndex) }
    }

    Icon {
        anchors.centerIn: parent
        name: "gauge"
        size: 18
        color: isMacOS ? (!btn.enabled_ ? MacColors.secondaryLabel : btn.limiting ? MacColors.orange : MacColors.accent) : !btn.enabled_ ? Qt.rgba(1, 1, 1, 0.4) : btn.limiting ? "#ff9f0a" : "#3a96dd"
    }

    MouseArea {
        id: hover
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: btn.connected ? Qt.PointingHandCursor : Qt.ArrowCursor
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        onClicked: {
            if (!btn.connected) return
            if (mouse.button === Qt.RightButton) btn.openSettings()
            else bridge.setLimiterEnabled(btn.outputIndex, !btn.enabled_)
        }
        ToolTip.visible: containsMouse && !popup.visible
        ToolTip.delay: 600
        ToolTip.text: btn.enabled_
            ? "Output limiter on, ceiling " + btn.threshold.toFixed(1) + " dBFS. Click to switch off, right-click for settings."
            : "Output limiter off. Click to switch on, right-click for settings."
    }

    // Opens under the button (or above it when there's no room), right-aligned
    function openSettings() {
        rev++
        var p = btn.mapToItem(popup.parent, 0, 0)
        popup.x = Math.max(6, Math.min(p.x + btn.width - popup.width, popup.parent.width - popup.width - 6))
        var h = popup.implicitHeight
        popup.y = p.y + btn.height + 6 + h > popup.parent.height - 6 ? Math.max(6, p.y - 6 - h) : p.y + btn.height + 6
        popup.open()
    }

    // A setting: its name and what stands beside it, a control underneath,
    // and what it does as a tooltip over the whole of it
    component Setting: Column {
        id: setting
        property string tip: ""
        property bool busy: false          // a drag in progress: no tooltip
        width: parent ? parent.width : 0
        spacing: 4
        HoverHandler { id: settingHover }
        ToolTip.visible: settingHover.hovered && !busy && tip !== ""
        ToolTip.delay: 700
        ToolTip.text: tip
    }
    // Right-click puts a setting back to its default
    component ResetArea: MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.RightButton
        enabled: btn.connected
    }

    component SectionLabel: Text {
        font.pixelSize: 11
        font.weight: Font.Bold
        font.letterSpacing: 0.4
        color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.5)
    }

    component OutlineButton: Rectangle {
        id: ob
        property string text: ""
        property bool chevron: false
        property string tip: ""
        signal clicked()
        opacity: enabled ? 1 : 0.4
        ToolTip.visible: obMouse.containsMouse && tip !== ""
        ToolTip.delay: 700
        ToolTip.text: tip
        implicitHeight: 26
        radius: 7
        color: obMouse.pressed ? Qt.rgba(1, 1, 1, 0.14) : obMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
        border.color: Qt.rgba(1, 1, 1, 0.18)
        Row {
            anchors.centerIn: parent
            spacing: 5
            Text { textFormat: Text.PlainText; text: ob.text; font.pixelSize: 12; color: isMacOS ? MacColors.label : "white"; anchors.verticalCenter: parent.verticalCenter }
            Icon { visible: ob.chevron; name: "chev-down"; size: 11; color: Qt.rgba(1, 1, 1, 0.6); anchors.verticalCenter: parent.verticalCenter }
        }
        MouseArea { id: obMouse; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: ob.clicked() }
    }

    Popup {
        id: popup
        parent: Overlay.overlay
        width: 270
        padding: 12
        focus: true
        closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutside

        enter: Transition {
            ParallelAnimation {
                NumberAnimation { property: "opacity"; from: 0; to: 1; duration: 120; easing.type: Easing.OutCubic }
                NumberAnimation { property: "scale"; from: 0.97; to: 1; duration: 130; easing.type: Easing.OutCubic }
            }
        }
        exit: Transition { NumberAnimation { property: "opacity"; from: 1; to: 0; duration: 80 } }

        background: Item {
            Repeater {
                model: 6
                Rectangle {
                    anchors.fill: parent
                    anchors.margins: -(index + 1) * 2
                    anchors.topMargin: -(index + 1) * 2 + 4
                    radius: 12 + (index + 1) * 2
                    color: "transparent"
                    border.width: 2
                    border.color: Qt.rgba(0, 0, 0, 0.10 - index * 0.015)
                }
            }
            Rectangle {
                anchors.fill: parent
                radius: 12
                color: MenuStyle.background
                border.color: MenuStyle.border
            }
        }

        contentItem: Column {
            spacing: 10

            // Header: icon, title + status, on/off
            RowLayout {
                width: parent.width
                spacing: 10
                Rectangle {
                    width: 28; height: 28; radius: 7
                    color: btn.limiting ? Qt.rgba(1, 0.62, 0.04, 0.18) : Qt.rgba(0.04, 0.49, 1, btn.enabled_ ? 0.18 : 0.08)
                    Icon {
                        anchors.centerIn: parent
                        name: "gauge"
                        size: 16
                        color: !btn.enabled_ ? Qt.rgba(1, 1, 1, 0.45) : btn.limiting ? "#ff9f0a" : "#3a96ff"
                    }
                }
                Column {
                    Layout.fillWidth: true
                    spacing: 2
                    Text {
                        text: "Output Limiter"
                        font.pixelSize: 13
                        font.weight: Font.DemiBold
                        color: isMacOS ? MacColors.label : "white"
                    }
                    // The output, and how much its level is reduced now
                    RowLayout {
                        width: parent.width
                        spacing: 5
                        Text {
                            Layout.fillWidth: !reducing.visible
                            Layout.maximumWidth: parent.width - (reducing.visible ? reducing.implicitWidth + 5 : 0)
                            textFormat: Text.PlainText
                            text: (bridge.namesRevision, bridge.channelName(btn.outputIndex + 2))
                            elide: Text.ElideRight
                            font.pixelSize: 11
                            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                        }
                        Text {
                            id: reducing
                            visible: btn.limiting
                            textFormat: Text.PlainText
                            text: "-" + btn.reduction.toFixed(1) + " dB"
                            font.pixelSize: 11
                            color: isMacOS ? MacColors.orange : "#ff9f0a"
                        }
                        Item { visible: reducing.visible; Layout.fillWidth: true }
                    }
                }
                ToggleSwitch {
                    checked: btn.enabled_
                    enabled: btn.connected
                    onToggled: bridge.setLimiterEnabled(btn.outputIndex, checked)
                    HoverHandler { id: switchHover }
                    ToolTip.visible: switchHover.hovered
                    ToolTip.delay: 700
                    ToolTip.text: "A test signal from the Signal Generator is limited like any other signal. Switch this output's limiter off for an unaltered full-scale measurement."
                }
            }

            Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : MenuStyle.separator }

            // Greyed out while the limiter is off, so an output without one
            // never looks as if a ceiling were in force
            Column {
                id: settingsColumn
                width: parent.width
                spacing: 10
                enabled: btn.enabled_
                opacity: enabled ? 1 : 0.4
                Behavior on opacity { NumberAnimation { duration: 150; easing.type: Easing.InOutQuad } }

                // Threshold
                Setting {
                    busy: thresholdSlider.pressed
                    tip: "The ceiling, in dBFS. No sample leaves this output above it. The limiter runs after every gain stage, so this is the absolute level leaving the device. The -1 dBFS default leaves room for the small overshoot a DAC can produce between samples."
                    RowLayout {
                        width: parent.width
                        SectionLabel { text: "THRESHOLD" }
                        Item { Layout.fillWidth: true }
                        Item {
                            implicitWidth: thresholdField.width
                            implicitHeight: thresholdField.height
                            ValueField {
                                id: thresholdField
                                enabled: btn.connected
                                fieldWidth: 56; height: 22; suffix: "dBFS"; decimals: 1; wheelStep: 0.5
                                minValue: -30; maxValue: 0
                                value: btn.threshold
                                onValueEdited: bridge.setLimiterThreshold(btn.outputIndex, newValue)
                            }
                            ResetArea { onClicked: bridge.setLimiterThreshold(btn.outputIndex, -1) }
                        }
                    }
                    StyledSlider {
                        id: thresholdSlider
                        ResetArea { onClicked: bridge.setLimiterThreshold(btn.outputIndex, -1) }
                        enabled: btn.connected
                        width: parent.width
                        from: -30; to: 0; stepSize: 0.5
                        value: btn.threshold
                        onMoved: { btn.threshold = value; thresholdLive.push(value) }
                        onPressedChanged: if (!pressed) { thresholdLive.cancel(); bridge.setLimiterThreshold(btn.outputIndex, value) }
                        Throttle { id: thresholdLive; onFire: bridge.setLimiterThreshold(btn.outputIndex, value, true) }
                    }
                }

                // Release
                Setting {
                    busy: releaseSlider.pressed
                    tip: "How fast the gain recovers after a peak: 8.7 dB per release time. Short releases keep the level up but can be heard pumping on dense material; long ones are smoother but hold the level down for longer after a peak. Attack is fixed at 16 samples and always completes before the peak arrives."
                    RowLayout {
                        width: parent.width
                        SectionLabel { text: "RELEASE" }
                        Item { Layout.fillWidth: true }
                        Item {
                            implicitWidth: releaseField.width
                            implicitHeight: releaseField.height
                            ValueField {
                                id: releaseField
                                enabled: btn.connected
                                fieldWidth: 56; height: 22; suffix: "ms"; decimals: 0; wheelStep: 10
                                minValue: 10; maxValue: 1000
                                value: btn.release
                                onValueEdited: bridge.setLimiterRelease(btn.outputIndex, newValue)
                            }
                            ResetArea { onClicked: bridge.setLimiterRelease(btn.outputIndex, 100) }
                        }
                    }
                    StyledSlider {
                        id: releaseSlider
                        ResetArea { onClicked: bridge.setLimiterRelease(btn.outputIndex, 100) }
                        enabled: btn.connected
                        width: parent.width
                        from: 10; to: 1000; stepSize: 10
                        value: btn.release
                        onMoved: { btn.release = value; releaseLive.push(value) }
                        onPressedChanged: if (!pressed) { releaseLive.cancel(); bridge.setLimiterRelease(btn.outputIndex, value) }
                        Throttle { id: releaseLive; onFire: bridge.setLimiterRelease(btn.outputIndex, value, true) }
                    }
                }

                // Link group: segmented Off | 1 | 2 | 3 | 4
                Setting {
                    tip: "Outputs in the same group act as one limiter: they share on/off, threshold and release, so changing one changes them all, and each applies the deepest gain reduction any of them needs. A stereo image cannot shift and a pair of woofers stays matched. An output joining a group takes on the group's settings; leaving keeps them."
                    SectionLabel { text: "LINK GROUP" }
                    Rectangle {
                        width: parent.width
                        height: 26
                        radius: 7
                        color: isMacOS ? Qt.rgba(1, 1, 1, 0.05) : Qt.rgba(1, 1, 1, 0.06)
                        border.color: isMacOS ? Qt.rgba(1, 1, 1, 0.13) : Qt.rgba(1, 1, 1, 0.08)
                        Row {
                            anchors.fill: parent
                            anchors.margins: 2
                            Repeater {
                                model: ["Off", "1", "2", "3", "4"]
                                Rectangle {
                                    readonly property bool isCurrent: btn.linkGroup === index
                                    width: parent.width / 5
                                    height: parent.height
                                    radius: 5
                                    color: isMacOS ? (isCurrent ? Qt.rgba(1, 1, 1, 0.29) : "transparent") : isCurrent ? MenuStyle.highlight
                                         : segMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
                                    Text {
                                        textFormat: Text.PlainText
                                        anchors.centerIn: parent
                                        text: modelData
                                        font.pixelSize: 12
                                        font.weight: parent.isCurrent ? Font.DemiBold : Font.Normal
                                        color: isMacOS ? MacColors.label : parent.isCurrent ? "white" : Qt.rgba(1, 1, 1, 0.75)
                                    }
                                    MouseArea {
                                        id: segMouse
                                        anchors.fill: parent
                                        hoverEnabled: true
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: if (btn.connected) bridge.setLimiterLinkGroup(btn.outputIndex, index)
                                    }
                                }
                            }
                        }
                    }
                    Text {
                        width: parent.width
                        textFormat: Text.PlainText
                        wrapMode: Text.WordWrap
                        text: btn.linkSummary
                        font.pixelSize: 11
                        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                    }
                }

                Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : MenuStyle.separator }

                // Actions
                RowLayout {
                    width: parent.width
                    spacing: 8
                    enabled: btn.connected
                    OutlineButton {
                        Layout.fillWidth: true
                        text: "Copy to All Outputs"
                        tip: "Give every output this output's threshold, release and on/off state. Link groups are left as they are."
                        onClicked: bridge.copyLimiterToAll(btn.outputIndex)
                    }
                    OutlineButton {
                        id: allButton
                        Layout.preferredWidth: 104
                        text: "All Outputs"
                        chevron: true
                        onClicked: allMenu.openAt(allButton, 0, allButton.height + 4)
                    }
                }
            }

            // This limiter was changed by a control or an automation: also
            // to answer while it is off
            Rectangle { visible: temporaryRow.visible; width: parent.width; height: 1; color: isMacOS ? MacColors.separator : MenuStyle.separator }
            TemporaryChangesRow {
                id: temporaryRow
                readonly property int bit: 1 << btn.outputIndex
                visible: bridge.saving.temporary === true && (bridge.saving.temporaryLimiters & bit) !== 0
                width: parent.width
                namesSubject: bridge.saving.temporaryLimiters !== bit || bridge.saving.temporaryOther !== 0
            }
        }
    }

    ActionMenu {
        id: allMenu
        parent: Overlay.overlay
        items: [
            { key: "link", text: "Link All Stereo Pairs", icon: "link" },
            { key: "unlink", text: "Unlink All Outputs" },
            { separator: true },
            { key: "off", text: "Switch Every Limiter Off", icon: "power", danger: true }
        ]
        onTriggered: {
            if (key === "link") bridge.linkAllLimiterPairs()
            else if (key === "unlink") bridge.unlinkAllLimiters()
            else if (key === "off") bridge.disableAllLimiters()
        }
    }
}

import QtQuick 2.15
import QtQuick.Controls 2.15
import "../components"

// Join a Wi-Fi Network (macOS WirelessJoinSheet): the network's name,
// password, security and country, sent to the device over USB. Closes once
// the device joined. Above the form, a scan of the networks the device can
// see fills the name in (Linux: macOS types the name). The password lives in
// the field only while the sheet is open; it is never logged or stored.
Popup {
    id: sheet
    property string initialSsid: ""
    property bool canForget: false
    // The join this sheet started, for its progress and outcome
    property bool joining: false
    signal forgetRequested()
    signal joinStarted(string ssid)

    readonly property var op: wifi.op
    readonly property bool opRunning: op.running === true
    readonly property bool scanning: opRunning && op.op === "scan"
    readonly property var networks: (op.networks || []).filter(function (n) { return (n.ssid || "") !== "" })
    readonly property var securityChoices: (wifi.strings.security_choices || [])
    readonly property color secondary: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    readonly property color primaryText: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
    readonly property color orange: isMacOS ? MacColors.orange : "#ff9f0a"

    parent: Overlay.overlay
    anchors.centerIn: parent
    width: 380
    padding: 18
    modal: true
    focus: true
    closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutside

    // ── Validation (macOS WirelessJoinSheet.isValid) ──
    function utf8Length(s) { return unescape(encodeURIComponent(s)).length }
    readonly property int security: securityCombo.currentIndex >= 0 && securityChoices.length > 0
                                     ? securityChoices[securityCombo.currentIndex].value : 0
    readonly property bool passwordAllowed: security !== 1
    readonly property bool ssidValid: { var n = utf8Length(ssidField.text); return n >= 1 && n <= 32 }
    readonly property bool countryValid: countryField.text === "" || /^[A-Za-z]{2}$/.test(countryField.text)
    readonly property bool passwordValid: {
        var p = passwordField.text
        if (!passwordAllowed) return true
        if (p === "") return security === 0
        return (p.length >= 8 && p.length <= 63) || /^[0-9A-Fa-f]{64}$/.test(p)
    }
    readonly property bool valid: ssidValid && countryValid && passwordValid

    function stageText(stage, ssid) {
        switch (stage) {
        case "setting_country": return "Setting the country..."
        case "sending_network": return "Sending the network..."
        case "saving": return "Saving to the device..."
        default: return "Connecting to " + (ssid || "the network") + "..."
        }
    }

    onAboutToShow: {
        ssidField.text = initialSsid
        passwordField.text = ""
        reveal.checked = false
        countryField.text = ""
        securityCombo.currentIndex = 0
        joining = false
    }
    onOpened: ssidField.field.forceActiveFocus()
    // The password goes with the sheet
    onClosed: { passwordField.text = ""; joining = false }

    function join() {
        if (!valid || opRunning) return
        joining = wifi.join(ssidField.text, passwordAllowed ? passwordField.text : "", security, countryField.text)
        if (joining) joinStarted(ssidField.text)
    }
    Connections {
        target: wifi
        function onOpFinished(name, result) {
            if (name === "join" && sheet.joining && result.ok === true) sheet.close()
        }
    }

    Overlay.modal: Rectangle { color: Qt.rgba(0, 0, 0, 0.45) }
    enter: Transition {
        ParallelAnimation {
            NumberAnimation { property: "opacity"; from: 0; to: 1; duration: 120; easing.type: Easing.OutCubic }
            NumberAnimation { property: "scale"; from: 0.96; to: 1; duration: 140; easing.type: Easing.OutCubic }
        }
    }
    exit: Transition { NumberAnimation { property: "opacity"; from: 1; to: 0; duration: 90 } }
    background: Item {
        Repeater {
            model: 8
            Rectangle {
                anchors.fill: parent
                anchors.margins: -(index + 1) * 2
                anchors.topMargin: -(index + 1) * 2 + 6
                radius: 12 + (index + 1) * 2
                color: "transparent"
                border.width: 2
                border.color: Qt.rgba(0, 0, 0, 0.12 - index * 0.013)
            }
        }
        Rectangle {
            anchors.fill: parent
            radius: 12
            color: MenuStyle.background
            border.color: MenuStyle.border
        }
    }

    // A one-line entry that reports every keystroke (the form validates as
    // it is typed); the app's filled field style
    component Field: Rectangle {
        id: fieldBox
        property alias text: inp.text
        property alias field: inp
        property string placeholder: ""
        property int maxLength: 64
        property bool secret: false
        width: parent ? parent.width : 200
        height: 26
        radius: 6
        opacity: enabled ? 1 : 0.45
        color: inp.activeFocus ? Qt.rgba(1, 1, 1, 0.09) : fieldHover.containsMouse && enabled ? Qt.rgba(1, 1, 1, 0.07) : Qt.rgba(1, 1, 1, 0.05)
        border.width: 1
        border.color: inp.activeFocus ? (isMacOS ? MacColors.keyboardFocusIndicator : Qt.rgba(0.04, 0.49, 1, 0.7)) : "transparent"
        MouseArea {
            id: fieldHover
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.IBeamCursor
            onPressed: { inp.forceActiveFocus(); mouse.accepted = false }
        }
        TextInput {
            id: inp
            x: 8
            width: parent.width - 16
            anchors.verticalCenter: parent.verticalCenter
            font.pixelSize: 13
            color: sheet.primaryText
            selectionColor: isMacOS ? MacColors.selectedControl : "#0a7cff"
            selectedTextColor: "white"
            selectByMouse: true
            clip: true
            maximumLength: fieldBox.maxLength
            readOnly: !fieldBox.enabled
            echoMode: fieldBox.secret ? TextInput.Password : TextInput.Normal
            onAccepted: sheet.join()
            Keys.onEscapePressed: sheet.close()
            Text {
                textFormat: Text.PlainText
                visible: inp.text === ""
                width: parent.width
                anchors.verticalCenter: parent.verticalCenter
                text: fieldBox.placeholder
                font: inp.font
                elide: Text.ElideRight
                color: isMacOS ? MacColors.placeholderText : Qt.rgba(1, 1, 1, 0.35)
            }
        }
    }

    component FormLabel: Text {
        width: 86
        anchors.verticalCenter: parent ? parent.verticalCenter : undefined
        font.pixelSize: 13
        color: sheet.secondary
        horizontalAlignment: Text.AlignRight
    }

    contentItem: Column {
        spacing: 12

        // ── Title ──
        Row {
            spacing: 10
            Rectangle {
                width: 28; height: 28; radius: 7
                color: "#7e62a8"
                Icon { anchors.centerIn: parent; name: "wifi"; size: 16; color: "white" }
            }
            Text {
                textFormat: Text.PlainText
                anchors.verticalCenter: parent.verticalCenter
                text: wifi.strings.join_title || "Join a Wi-Fi Network"
                font.pixelSize: 15
                font.weight: Font.DemiBold
                color: sheet.primaryText
            }
        }

        // ── Nearby networks (a scan the device runs) ──
        Rectangle {
            width: parent.width
            height: scanColumn.height + 12
            radius: 8
            color: Qt.rgba(1, 1, 1, 0.045)
            border.color: Qt.rgba(1, 1, 1, 0.07)
            Column {
                id: scanColumn
                x: 6; y: 6
                width: parent.width - 12
                Item {
                    width: parent.width
                    height: 26
                    Text {
                        x: 6
                        anchors.verticalCenter: parent.verticalCenter
                        text: "NETWORKS"
                        font.pixelSize: 11
                        font.weight: Font.Bold
                        font.letterSpacing: 0.4
                        color: sheet.secondary
                    }
                    Row {
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 6
                        Spinner {
                            visible: sheet.scanning
                            anchors.verticalCenter: parent.verticalCenter
                            size: 14
                        }
                        Rectangle {
                            id: scanButton
                            readonly property bool usable: !sheet.opRunning
                            width: scanLabel.implicitWidth + 18
                            height: 22
                            radius: 6
                            opacity: usable ? 1 : 0.4
                            color: scanMouse.pressed ? Qt.rgba(1, 1, 1, 0.13) : scanMouse.containsMouse && usable ? Qt.rgba(1, 1, 1, 0.07) : "transparent"
                            border.color: Qt.rgba(1, 1, 1, 0.18)
                            Text {
                                id: scanLabel
                                textFormat: Text.PlainText
                                anchors.centerIn: parent
                                text: sheet.networks.length > 0 ? "Scan Again" : "Scan"
                                font.pixelSize: 12
                                color: sheet.primaryText
                            }
                            MouseArea {
                                id: scanMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: scanButton.usable ? Qt.PointingHandCursor : Qt.ArrowCursor
                                onClicked: {
                                    if (!scanButton.usable) return
                                    // A typed name not in the list is probed for (a hidden network)
                                    var typed = ssidField.text
                                    var listed = sheet.networks.some(function (n) { return n.ssid === typed })
                                    wifi.scan(typed !== "" && !listed ? typed : "")
                                }
                            }
                            ToolTip.visible: scanMouse.containsMouse
                            ToolTip.delay: 500
                            ToolTip.text: "Lists the networks the device can see. For a network that hides its name, type the name first."
                        }
                    }
                }
                ListView {
                    id: netList
                    width: parent.width
                    height: Math.min(contentHeight, 5 * 28)
                    clip: true
                    interactive: contentHeight > height
                    model: sheet.networks
                    boundsBehavior: Flickable.StopAtBounds
                    delegate: Rectangle {
                        width: netList.width
                        height: 28
                        radius: 6
                        readonly property bool chosen: modelData.ssid === ssidField.text
                        color: chosen ? (isMacOS ? MacColors.accent : "#0a7cff") : netMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.07) : "transparent"
                        Text {
                            textFormat: Text.PlainText
                            x: 6
                            width: parent.width - signalText.width - lockIcon.width - 28
                            anchors.verticalCenter: parent.verticalCenter
                            text: modelData.ssid
                            elide: Text.ElideRight
                            font.pixelSize: 13
                            color: parent.chosen ? "white" : sheet.primaryText
                        }
                        Icon {
                            id: lockIcon
                            visible: modelData.secured === true
                            anchors.right: signalText.left
                            anchors.rightMargin: 8
                            anchors.verticalCenter: parent.verticalCenter
                            name: "lock"
                            size: 12
                            color: parent.chosen ? "white" : sheet.secondary
                        }
                        Text {
                            id: signalText
                            textFormat: Text.PlainText
                            anchors.right: parent.right
                            anchors.rightMargin: 6
                            anchors.verticalCenter: parent.verticalCenter
                            text: (modelData.signal || "") + " (" + modelData.rssi + " dBm)"
                            font.pixelSize: 11
                            color: parent.chosen ? Qt.rgba(1, 1, 1, 0.85) : sheet.secondary
                        }
                        MouseArea {
                            id: netMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: {
                                ssidField.text = modelData.ssid
                                securityCombo.currentIndex = 0
                                if (modelData.secured === true) passwordField.field.forceActiveFocus()
                            }
                        }
                        ToolTip.visible: netMouse.containsMouse
                        ToolTip.delay: 600
                        ToolTip.text: "Channel " + modelData.channel + (modelData.secured ? ", secured" : ", open")
                    }
                }
                Text {
                    textFormat: Text.PlainText
                    visible: sheet.networks.length === 0
                    x: 6
                    width: parent.width - 12
                    height: 24
                    verticalAlignment: Text.AlignVCenter
                    text: sheet.scanning ? "Looking for networks..." : "Scan to list nearby networks, or type a name below."
                    font.pixelSize: 12
                    color: sheet.secondary
                    elide: Text.ElideRight
                }
            }
        }

        // ── Form ──
        Column {
            width: parent.width
            spacing: 8
            Row {
                width: parent.width
                spacing: 10
                FormLabel { text: "Network name" }
                Field { id: ssidField; width: parent.width - 96; placeholder: "ExampleNet"; maxLength: 32 }
            }
            Row {
                width: parent.width
                spacing: 10
                FormLabel { text: "Password" }
                Field {
                    id: passwordField
                    width: parent.width - 96
                    enabled: sheet.passwordAllowed
                    secret: !reveal.checked
                    maxLength: 64
                }
            }
            // Show password (a tick box, as AppDialog's checks)
            Item {
                width: parent.width
                height: 20
                Row {
                    x: 96
                    spacing: 7
                    opacity: sheet.passwordAllowed ? 1 : 0.45
                    Rectangle {
                        id: reveal
                        property bool checked: false
                        width: 15; height: 15; radius: 4
                        anchors.verticalCenter: parent.verticalCenter
                        color: checked ? (isMacOS ? MacColors.accent : "#0a7cff") : Qt.rgba(1, 1, 1, 0.06)
                        border.color: checked ? "transparent" : Qt.rgba(1, 1, 1, 0.25)
                        Icon { anchors.centerIn: parent; visible: reveal.checked; name: "check"; size: 11; color: "white" }
                    }
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        text: "Show password"
                        font.pixelSize: 12
                        color: sheet.primaryText
                    }
                }
                MouseArea {
                    x: 90; width: 140; height: parent.height
                    enabled: sheet.passwordAllowed
                    cursorShape: Qt.PointingHandCursor
                    onClicked: reveal.checked = !reveal.checked
                }
            }
            Row {
                width: parent.width
                spacing: 10
                FormLabel { text: "Security" }
                StyledComboBox {
                    id: securityCombo
                    width: 150
                    model: sheet.securityChoices.map(function (c) { return c.label })
                }
            }
            Row {
                width: parent.width
                spacing: 10
                FormLabel { text: "Country" }
                Field {
                    id: countryField
                    width: 90
                    placeholder: "Automatic"
                    maxLength: 2
                    ToolTip.visible: countryHover.containsMouse
                    ToolTip.delay: 500
                    ToolTip.text: wifi.strings.country_help || ""
                    MouseArea { id: countryHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton }
                }
            }
        }

        // ── Progress or outcome ──
        Row {
            visible: sheet.joining && sheet.opRunning && sheet.op.op === "join"
            spacing: 6
            Spinner { anchors.verticalCenter: parent.verticalCenter; size: 13 }
            Text {
                textFormat: Text.PlainText
                anchors.verticalCenter: parent.verticalCenter
                text: sheet.stageText(sheet.op.stage, ssidField.text)
                font.pixelSize: 12
                color: sheet.secondary
            }
        }
        Row {
            id: failRow
            readonly property var result: sheet.op.result || ({})
            readonly property var error: result.error || ({})
            visible: sheet.joining && !sheet.opRunning && sheet.op.op === "join" && result.ok === false
            width: parent.width
            spacing: 5
            Icon { y: 1; name: "warning"; size: 12; color: isMacOS ? MacColors.red : "#ff453a" }
            Text {
                textFormat: Text.PlainText
                width: parent.width - 17
                wrapMode: Text.WordWrap
                text: failRow.error.line || failRow.error.message || ""
                font.pixelSize: 12
                color: isMacOS ? MacColors.red : "#ff6961"
                ToolTip.visible: failHover.containsMouse && (failRow.error.tooltip || "") !== ""
                ToolTip.text: failRow.error.tooltip || ""
                MouseArea { id: failHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton }
            }
        }

        // ── Buttons ──
        Item {
            width: parent.width
            height: 28
            AppButton {
                visible: sheet.canForget
                anchors.left: parent.left
                text: wifi.strings.forget_network_action || "Forget Network"
                enabled: !sheet.opRunning
                onClicked: { sheet.forgetRequested(); sheet.close() }
            }
            Row {
                anchors.right: parent.right
                spacing: 8
                AppButton { text: "Cancel"; onClicked: sheet.close() }
                AppButton {
                    text: wifi.strings.join_action || "Join"
                    primary: true
                    enabled: sheet.valid && !sheet.opRunning
                    onClicked: sheet.join()
                }
            }
        }
    }
}

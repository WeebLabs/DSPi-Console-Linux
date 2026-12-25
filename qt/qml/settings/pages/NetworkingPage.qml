import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// Settings > Networking, as on macOS (NetworkingSettingsTab): share this
// computer's DSPi on the local network (DSPi Link hub), name it, choose who
// may connect, pair and manage clients; then other hubs whose devices show
// in the device menu. Everything goes through the `dspiLink` controller.
SettingsPage {
    id: page
    title: "Networking"

    readonly property var st: dspiLink.status
    readonly property var hubList: dspiLink.hubs
    readonly property bool running: st.running === true
    readonly property bool pinMode: st.auth_mode === "pin"
    readonly property string pin: st.pin || ""
    readonly property color tint: "#4a7499"     // the sidebar's Networking tile (macOS)
    readonly property color orange: isMacOS ? MacColors.orange : "#ff9f0a"
    readonly property color secondary: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    readonly property color primaryText: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)

    // An orange warning as a row of its own (macOS Label with
    // exclamationmark.triangle.fill, .callout, orange)
    component WarningLine: Item {
        property string text: ""
        width: parent ? parent.width : 400
        height: visible ? Math.max(36, warnText.implicitHeight + 16) : 0
        Rectangle {
            x: 14
            width: parent.width - 14
            height: 1
            color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07)
        }
        Icon {
            id: warnIcon
            x: 14
            y: warnText.y + 1
            name: "warning"
            size: 13
            color: page.orange
        }
        Text {
            id: warnText
            textFormat: Text.PlainText
            x: 33
            width: parent.width - 47
            anchors.verticalCenter: parent.verticalCenter
            wrapMode: Text.WordWrap
            text: parent.text
            font.pixelSize: 12
            color: page.orange
        }
    }

    // A borderless minus-circle (macOS: Button(role: .destructive) with
    // Image("minus.circle"), .borderless)
    component MinusButton: Rectangle {
        property string help: ""
        signal clicked()
        width: 22; height: 22; radius: 6
        color: minusMouse.pressed ? Qt.rgba(1, 1, 1, 0.12) : minusMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.07) : "transparent"
        Icon {
            anchors.centerIn: parent
            name: "minus-circle"
            size: 16
            color: isMacOS ? MacColors.red : "#ff453a"
        }
        MouseArea {
            id: minusMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: parent.clicked()
        }
        ToolTip.visible: minusMouse.containsMouse && help !== ""
        ToolTip.delay: 500
        ToolTip.text: help
    }

    // The pairing code's countdown: a one-second tick only while a code is
    // on screen; the end time is taken when the status changes
    property real pinDeadline: 0
    property real now: Date.now()
    onStChanged: pinDeadline = st.pin_expires_ms ? Date.now() + st.pin_expires_ms : 0
    Timer {
        running: page.visible && page.pin !== ""
        interval: 1000
        repeat: true
        triggeredOnStart: true
        onTriggered: page.now = Date.now()
    }
    function countdown() {
        var s = Math.max(0, Math.round((pinDeadline - now) / 1000))
        return Math.floor(s / 60) + ":" + (s % 60 < 10 ? "0" : "") + (s % 60)
    }

    // "5 minutes" for a client's last connection
    function ago(iso) {
        var t = Date.parse(iso)
        if (isNaN(t)) return ""
        var s = Math.max(0, (Date.now() - t) / 1000)
        if (s < 60) return "moments"
        if (s < 3600) { var m = Math.floor(s / 60); return m + (m === 1 ? " minute" : " minutes") }
        if (s < 86400) { var h = Math.floor(s / 3600); return h + (h === 1 ? " hour" : " hours") }
        var d = Math.floor(s / 86400)
        return d + (d === 1 ? " day" : " days")
    }

    readonly property string statusLine: {
        var n = st.sessions || 0
        var clients = n === 0 ? "No clients connected" : n + " client" + (n === 1 ? "" : "s") + " connected"
        return st.address ? st.address + " · " + clients : clients
    }

    // ── Header ──
    SettingsSection {
        Item {
            width: parent.width
            height: headerRow.height + 24 + (errorLine.visible ? errorLine.height + 8 : 0)

            Rectangle {
                id: tile
                x: 14
                y: 12 + (headerRow.height - height) / 2
                // macOS: 40 pt; a size down here to sit with the 13 px rows
                width: 34; height: 34; radius: 8
                color: page.tint
                Icon { anchors.centerIn: parent; name: "network"; size: 19; color: "white" }
            }
            Column {
                id: headerRow
                x: tile.x + tile.width + 12
                y: 12
                width: parent.width - x - sharingSwitch.width - 28
                spacing: 3
                Text {
                    width: parent.width
                    wrapMode: Text.WordWrap
                    text: "Share Devices on This Network"
                    font.pixelSize: 13
                    font.weight: Font.DemiBold
                    color: page.primaryText
                }
                Row {
                    visible: page.running
                    spacing: 5
                    Rectangle {
                        anchors.verticalCenter: parent.verticalCenter
                        width: 7; height: 7; radius: 3.5
                        color: isMacOS ? MacColors.green : "#32d74b"
                    }
                    Text {
                        textFormat: Text.PlainText
                        text: page.statusLine
                        font.pixelSize: 12
                        color: page.secondary
                    }
                }
                Text {
                    visible: !page.running
                    width: parent.width
                    wrapMode: Text.WordWrap
                    text: "Lets phones, browsers and other Consoles control the DSPi devices plugged into this computer."
                    font.pixelSize: 12
                    color: page.secondary
                }
            }
            ToggleSwitch {
                id: sharingSwitch
                mini: true
                anchors.right: parent.right
                anchors.rightMargin: 14
                y: 12 + (headerRow.height - height) / 2
                checked: page.st.enabled === true
                // Follows what the core holds: sharing may fail to start
                onToggled: { var on = checked; checked = Qt.binding(function () { return page.st.enabled === true }); dspiLink.setSharing(on) }
            }
            Row {
                id: errorLine
                visible: (page.st.last_error || "") !== ""
                x: 14
                y: headerRow.y + headerRow.height + 10
                width: parent.width - 28
                spacing: 5
                Icon { y: 1; name: "warning"; size: 12; color: page.orange }
                Text {
                    textFormat: Text.PlainText
                    width: parent.width - 17
                    wrapMode: Text.WordWrap
                    text: page.st.last_error || ""
                    font.pixelSize: 12
                    color: page.orange
                }
            }
        }
    }

    // ── This hub ──
    SettingsSection {
        title: "This Hub"
        footnote: "Other Consoles see this computer as a hub with this name. Sharing works on your local network only. "
                + "To reach it from elsewhere, use a VPN such as Tailscale. Don't forward the port on your router."
                + (page.running ? "\nTurn sharing off to change the port." : "")

        SettingsRow {
            title: "Name"
            TextEntry {
                width: 260
                text: page.st.hub_name || ""
                placeholder: "Hub name"
                alignment: Text.AlignRight
                maxLength: 63
                // Empty puts the current name back (macOS commitHubName)
                onCommitted: if (text.trim() !== "") dspiLink.setHubName(text)
            }
        }
        SettingsChoiceRow {
            title: "Access"
            options: [{ text: "Open", value: "none" }, { text: "Require Pairing", value: "pin" }]
            value: page.st.auth_mode || "none"
            onChosen: dspiLink.setAuthMode(value === "pin" ? 1 : 0)
        }
        SettingsRow {
            title: "Port"
            TextEntry {
                width: 80
                enabled: !page.running
                text: String(page.st.port || 11915)
                alignment: Text.AlignRight
                maxLength: 5
                validator: IntValidator { bottom: 0; top: 65535 }
                // Out of range puts the current port back (macOS commitPort)
                onCommitted: { var p = parseInt(text); if (p >= 1024 && p <= 65535) dspiLink.setPort(p) }
            }
        }
        // Linux only: avahi may be missing (Bonjour always runs on macOS)
        WarningLine {
            readonly property var adv: page.st.advertising
            visible: page.running && !!adv && (adv.error || "") !== ""
            text: adv && adv.error ? "Not advertised: " + adv.error + ". Other devices can still add this hub by its address." : ""
        }
    }

    // ── Paired clients (Require Pairing) ──
    SettingsSection {
        visible: page.pinMode
        title: "Paired Clients"
        footnote: "Viewer can only watch. Control can adjust devices. Admin can also change these hub settings."
                + (page.running ? "" : "\nTurn sharing on to pair a new client.")

        // The code to type on the new client
        Item {
            visible: page.pin !== ""
            width: parent.width
            height: visible ? codeColumn.height + 20 : 0
            Column {
                id: codeColumn
                y: 10
                width: parent.width
                spacing: 5
                Text {
                    anchors.horizontalCenter: parent.horizontalCenter
                    text: "Enter this code on the new client"
                    font.pixelSize: 12
                    color: page.secondary
                }
                TextEdit {
                    anchors.horizontalCenter: parent.horizontalCenter
                    readOnly: true
                    selectByMouse: true
                    text: page.pin
                    font.pixelSize: 28
                    font.weight: Font.DemiBold
                    font.family: "monospace"
                    font.letterSpacing: 6
                    color: page.primaryText
                    selectionColor: isMacOS ? MacColors.selectedControl : "#0a7cff"
                }
                Text {
                    textFormat: Text.PlainText
                    anchors.horizontalCenter: parent.horizontalCenter
                    text: "Expires in " + page.countdown()
                    font.pixelSize: 11
                    color: page.secondary
                }
                AppButton {
                    anchors.horizontalCenter: parent.horizontalCenter
                    text: "Cancel"
                    onClicked: dspiLink.cancelPairing()
                }
            }
        }

        SettingsRow {
            visible: dspiLink.clients.length === 0
            title: "No paired clients yet."
            titleColor: page.secondary
        }

        Repeater {
            model: dspiLink.clients
            SettingsRow {
                id: clientRow
                icon: "person"
                iconAlways: true
                title: modelData.name
                detail: modelData.last_seen ? "Last seen " + page.ago(modelData.last_seen) + " ago" : "Never connected"
                Row {
                    spacing: 8
                    StyledComboBox {
                        width: 100
                        anchors.verticalCenter: parent.verticalCenter
                        model: ["Viewer", "Control", "Admin"]
                        currentIndex: modelData.role === "admin" ? 2 : modelData.role === "control" ? 1 : 0
                        onActivated: dspiLink.setClientRole(modelData.cid, index)
                    }
                    MinusButton {
                        anchors.verticalCenter: parent.verticalCenter
                        help: "Remove this client"
                        onClicked: dspiLink.revokeClient(modelData.cid)
                    }
                }
            }
        }

        Item {
            visible: page.pin === ""
            width: parent.width
            height: 44
            Rectangle {
                x: 14
                width: parent.width - 14
                height: 1
                color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07)
            }
            AppButton {
                anchors.right: parent.right
                anchors.rightMargin: 14
                anchors.verticalCenter: parent.verticalCenter
                // A code issued while the server is stopped could never be redeemed
                enabled: page.running
                text: "Pair a New Client"
                onClicked: dspiLink.beginPairing()
            }
        }
    }

    // ── Other hubs (this Console as a client) ──
    SettingsSection {
        title: "Other Hubs"
        footnote: "Devices from these hubs appear in the device menu, labelled with their hub."

        SettingsSwitchRow {
            title: "Find hubs automatically"
            checked: page.hubList.look_for_hubs === true
            onToggled: dspiLink.setLookForHubs(checked)
        }
        WarningLine {
            visible: page.hubList.look_for_hubs === true && (page.hubList.error || "") !== ""
            text: page.hubList.error || ""
        }

        Repeater {
            // This computer's own hub is left out: the header shows it
            model: (page.hubList.hubs || []).filter(function (h) { return !h.is_self })
            SettingsRow {
                id: hubRow
                icon: modelData.kind === "bridge" ? "bridge" : modelData.kind === "console" ? "desktop" : "network"
                iconAlways: true
                title: modelData.name
                detail: {
                    var n = modelData.device_count || 0
                    return (modelData.address || modelData.host || "") + ", " + n + " device" + (n === 1 ? "" : "s")
                }
                warning: modelData.error || ""
                Row {
                    spacing: 8
                    // Open or Private, as the hub says it admits clients
                    Rectangle {
                        readonly property bool open: modelData.auth === "none"
                        readonly property color c: open ? (isMacOS ? MacColors.green : "#32d74b") : (isMacOS ? MacColors.accent : "#3a96ff")
                        anchors.verticalCenter: parent.verticalCenter
                        width: badgeRow.width + 14
                        height: 18
                        radius: 9
                        color: Qt.rgba(c.r, c.g, c.b, 0.15)
                        Row {
                            id: badgeRow
                            anchors.centerIn: parent
                            spacing: 3
                            Icon { anchors.verticalCenter: parent.verticalCenter; name: parent.parent.open ? "lock-open" : "lock"; size: 11; color: parent.parent.c }
                            Text {
                                textFormat: Text.PlainText
                                anchors.verticalCenter: parent.verticalCenter
                                text: parent.parent.open ? "Open" : "Private"
                                font.pixelSize: 11
                                font.weight: Font.Medium
                                color: parent.parent.c
                            }
                        }
                    }
                    // The column stays reserved on browsed hubs so the badges line up
                    MinusButton {
                        anchors.verticalCenter: parent.verticalCenter
                        opacity: modelData.manual ? 1 : 0
                        enabled: modelData.manual === true
                        help: "Remove this hub"
                        onClicked: dspiLink.removeHubAddress(modelData.address)
                    }
                }
            }
        }

        SettingsRow {
            visible: (page.hubList.hubs || []).filter(function (h) { return !h.is_self }).length === 0
            title: page.hubList.look_for_hubs === true ? "Looking for hubs…" : "No hubs added."
            titleColor: page.secondary
        }

        Item {
            width: parent.width
            height: 44
            Rectangle {
                x: 14
                width: parent.width - 14
                height: 1
                color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07)
            }
            AppButton {
                anchors.right: parent.right
                anchors.rightMargin: 14
                anchors.verticalCenter: parent.verticalCenter
                text: "Add by Address…"
                onClicked: { addDialog.inputText = ""; addDialog.open() }
            }
        }
    }

    // ── Running in the background ──
    // macOS: Show in the menu bar / Start in the menu bar only / Open at
    // login / Keep this Mac awake while sharing. Without a system tray
    // (GNOME without an AppIndicator extension) nothing can hide the
    // window, so the tray options are off.
    SettingsSection {
        title: "Running in the Background"
        SettingsSwitchRow {
            title: "Show in the system tray"
            detail: backgroundMode.trayAvailable ? "Closing the window keeps Console running in the system tray."
                                             : "This desktop has no system tray, so Console can't run in the background from it."
            enabled: backgroundMode.trayAvailable
            checked: backgroundMode.showInTray && backgroundMode.trayAvailable
            onToggled: backgroundMode.showInTray = checked
        }
        SettingsSwitchRow {
            title: "Start in the system tray only"
            enabled: backgroundMode.trayAvailable && backgroundMode.showInTray
            checked: backgroundMode.startHidden
            onToggled: backgroundMode.startHidden = checked
        }
        SettingsSwitchRow {
            title: "Open at login"
            checked: backgroundMode.startsAtLogin
            onToggled: backgroundMode.setStartsAtLogin(checked)
        }
        WarningLine {
            visible: backgroundMode.loginError !== ""
            text: backgroundMode.loginError
        }
        SettingsSwitchRow {
            title: "Keep this computer awake while sharing"
            checked: page.st.keep_awake === true
            onToggled: dspiLink.setKeepAwake(checked)
        }
    }

    AppDialog {
        id: addDialog
        width: 340
        title: "Add a Hub by Address"
        icon: "network"
        iconTint: page.tint
        hasInput: true
        maxLength: 255
        placeholder: "192.168.1.20 or studio.local"
        inputCaption: "Hostname or IP address. Add :port if the hub doesn't use 11915."
        primaryEnabled: dspiLink.isValidHubAddress(inputText)
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "add", text: "Add", role: "primary" }]
        onChosen: if (key === "add") dspiLink.addHubAddress(inputText)
    }
}

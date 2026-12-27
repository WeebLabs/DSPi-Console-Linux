import QtQuick 2.15
import QtQuick.Controls 2.15

// Sidebar footer: load of the busier core on the left, connection status on the right.
Item {
    id: cpuRoot
    height: 36

    property int cpu0: 0
    property int cpu1: 0
    readonly property int load: Math.max(cpu0, cpu1)
    readonly property bool connected: bridge.connected
    // A DSPi is plugged in but this user may not open it (no udev rule)
    readonly property bool noAccess: !connected && bridge.availableSerials.length === 0 && bridge.inaccessibleDevices > 0

    // Space left of the status for label, bar (28-44 px) and value; the bar gives
    // up width first, then the name drops its "DSPi" prefix.
    readonly property real fixedLeft: 16 + cpuLabel.width + 8 + 6 + cpuValue.width + 12 + 16
    readonly property string serialTail: bridge.selectedSerial.slice(-8)
    // The board's own name once read (macOS deviceTitle), else "DSPi (serial tail)"
    // (a board reached only through a hub: the hub's name for it, "… via Hub")
    readonly property string boardName: linkEntry && linkEntry.remote && (linkEntry.routes || []).length <= 1
                                        ? linkEntry.display_name : bridge.knownDeviceNames[bridge.selectedSerial] || ""
    readonly property string fullName: boardName !== "" ? boardName
                                     : linkEntry ? deviceTitle(linkEntry)
                                     : bridge.selectedSerial.length >= 8 ? "DSPi (" + serialTail + ")" : "DSPi"

    // ── DSPi Link: every board, local and on other hubs, with its routes ──
    readonly property bool linked: dspiLink.available
    readonly property var linkDevices: linked ? dspiLink.devices : []
    readonly property var linkSelection: linked ? dspiLink.selection : ({})
    // The picker's entry for the board in use (undefined when none)
    readonly property var linkEntry: {
        for (var i = 0; i < linkDevices.length; i++) if (linkDevices[i].selected) return linkDevices[i]
        return undefined
    }
    readonly property bool multiRoute: {
        for (var i = 0; i < linkDevices.length; i++) if ((linkDevices[i].routes || []).length > 1) return true
        return false
    }
    // Nothing selected and only remote boards listed (a cancelled pairing,
    // say): the face asks for a pick (macOS DevicePickerButton placeholder)
    readonly property bool placeholder: linked && !linkEntry && linkDevices.length > 0 && linkDevices[0].remote === true
    // Boards the picker offers
    readonly property int deviceCount: linked ? linkDevices.length : bridge.availableSerials.length
    // A pick to offer: several boards, a board with a second route, or a
    // board shown that is not connected (picking it again retries)
    readonly property bool pickable: deviceCount > 1 || multiRoute || placeholder
                                     || (deviceCount > 0 && !connected && linked)
    // A remote board the session is still reaching, or has lost
    readonly property bool remoteWaiting: bridge.isRemote && !connected
    // Wi-Fi or Bluetooth (macOS ConnectionStatusIndicator): the link's
    // liveness and access problems are this computer's own link to the device
    readonly property var wifiStatus: wifi.status
    readonly property bool ownWifi: wifiStatus.link === "wifi" || wifiStatus.link === "ble"
    readonly property bool wifiLost: ownWifi && ((wifiStatus.access_problem || "") !== "" || wifiStatus.liveness === "offline")
    readonly property bool wifiSlow: ownWifi && wifiStatus.liveness === "degraded"
    readonly property bool glyphShown: connected || ownWifi ? bridge.deviceLink !== "usb" : false
    // Reaching a board over the air (a pick, or its other link)
    readonly property bool wifiWaiting: !connected && ((wifiStatus.connecting || "") !== "" || wifiStatus.moving === true)
    readonly property string wifiHost: (wifiStatus.wifi_host || "").split(":")[0]

    // macOS deviceTitle: a board's own name once read, unless it is reached
    // only through a hub (the hub's inventory name, "… via Hub", then)
    function deviceTitle(d) {
        var multi = (d.routes || []).length > 1
        var known = bridge.knownDeviceNames[d.serial] || ""
        if ((!d.remote || multi) && known !== "") return known
        return multi ? d.name : d.display_name
    }
    TextMetrics { id: fullNameMetrics; font.pixelSize: 11; text: cpuRoot.fullName }

    Text {
        id: cpuLabel
        anchors.left: parent.left
        anchors.leftMargin: 16
        anchors.verticalCenter: parent.verticalCenter
        text: "CPU"
        font.pixelSize: 11
        font.weight: Font.Bold
        font.letterSpacing: 0.4
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }

    Rectangle {
        id: track
        anchors.left: cpuLabel.right
        anchors.leftMargin: 8
        anchors.verticalCenter: parent.verticalCenter
        width: Math.max(28, Math.min(44, cpuRoot.width - cpuRoot.fixedLeft - status.width))
        height: 4
        radius: 2
        color: isMacOS ? MacColors.opacity(MacColors.gray, 0.3) : Qt.rgba(1, 1, 1, 0.12)

        Rectangle {
            visible: cpuRoot.connected
            width: parent.width * Math.min(1, Math.max(0, cpuRoot.load / 100))
            height: parent.height
            radius: 2
            color: isMacOS ? (cpuRoot.load > 90 ? MacColors.red : MacColors.blue) : cpuRoot.load > 90 ? "#ff453a" : "#0a7cff"
        }
    }

    Text {
        id: cpuValue
        textFormat: Text.PlainText
        anchors.left: track.right
        anchors.leftMargin: 6
        anchors.verticalCenter: parent.verticalCenter
        width: 28
        text: cpuRoot.connected ? cpuRoot.load + "%" : "—"
        font.pixelSize: 11
        color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.65)

        ToolTip.visible: cpuHover.containsMouse && cpuRoot.connected
        ToolTip.text: "Core 0: " + cpuRoot.cpu0 + "%   Core 1: " + cpuRoot.cpu1 + "%"
        MouseArea { id: cpuHover; anchors.fill: parent; anchors.margins: -4; hoverEnabled: true }
    }

    Row {
        id: status
        anchors.right: parent.right
        anchors.rightMargin: 16
        anchors.verticalCenter: parent.verticalCenter
        spacing: 6

        // Status dot with a faint halo when connected
        Item {
            width: 12; height: 12
            anchors.verticalCenter: parent.verticalCenter
            readonly property color dotColor: cpuRoot.wifiLost ? (isMacOS ? MacColors.red : "#ff453a")
                                            : cpuRoot.wifiSlow ? (isMacOS ? MacColors.orange : "#ff9f0a")
                                            : isMacOS ? (cpuRoot.connected ? MacColors.green : MacColors.red) : cpuRoot.connected ? "#32d74b" : "#ff453a"
            Rectangle {
                anchors.centerIn: parent
                width: 12; height: 12; radius: 6
                color: parent.dotColor
                opacity: 0.18
                visible: cpuRoot.connected
            }
            Rectangle {
                anchors.centerIn: parent
                width: 6; height: 6; radius: 3
                color: parent.dotColor
                Behavior on color { ColorAnimation { duration: 200 } }
            }
        }

        Text {
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            // The board's name, else the short name of the Windows Console:
            // "DSPi (last 8 of the serial)"; a long name is cut to fit
            readonly property real room: cpuRoot.width - cpuRoot.fixedLeft - 28 - 18 - (cpuRoot.glyphShown ? 18 : 0)
            width: Math.min(implicitWidth, Math.max(40, room))
            elide: Text.ElideRight
            text: {
                if (cpuRoot.placeholder) return "Select Device"
                if (cpuRoot.remoteWaiting)
                    return (cpuRoot.linkSelection.error || "") !== "" ? "Offline" : "Connecting…"
                if (cpuRoot.wifiWaiting || bridge.connecting) return "Connecting…"
                if (!cpuRoot.connected)
                    return cpuRoot.deviceCount > 0 ? "Disconnected"
                         : cpuRoot.noAccess ? "No Permission" : "No Devices"
                if (cpuRoot.boardName !== "") return cpuRoot.boardName
                return fullNameMetrics.advanceWidth <= room || cpuRoot.serialTail === "" ? cpuRoot.fullName : cpuRoot.serialTail
            }
            font.pixelSize: 11
            color: isMacOS ? (!cpuRoot.connected && cpuRoot.deviceCount === 0 ? MacColors.red : MacColors.label) : cpuRoot.connected ? Qt.rgba(1, 1, 1, 0.65)
                 : cpuRoot.deviceCount === 0 ? "#ff453a" : Qt.rgba(1, 1, 1, 0.45)
        }

        // The board is reached over Wi-Fi or Bluetooth, from here or from its
        // hub (macOS linkGlyph): slashed when this computer's link is lost,
        // with a mark when Wi-Fi is slow
        Icon {
            visible: cpuRoot.glyphShown
            anchors.verticalCenter: parent.verticalCenter
            name: bridge.deviceLink === "ble" ? (cpuRoot.wifiLost ? "bluetooth-slash" : "bluetooth")
                  : cpuRoot.wifiLost ? "wifi-slash" : cpuRoot.wifiSlow ? "wifi-exclamation" : "wifi"
            size: 12
            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
        }

        ToolTip.visible: statusHover.containsMouse && !deviceMenu.visible
        ToolTip.delay: 500
        ToolTip.text: cpuRoot.ownWifi
                      ? ((wifiStatus.access_message || "") !== "" ? wifiStatus.access_message
                         : (wifiStatus.liveness_message || "") !== "" ? wifiStatus.liveness_message
                         : (cpuRoot.boardName !== "" ? cpuRoot.boardName + "\n" : "")
                           + (bridge.onBluetooth ? "Connected over Bluetooth" : "Connected over Wi-Fi") + " · Serial " + bridge.selectedSerial)
                        + (bridge.onBluetooth ? "\nReached over Bluetooth. Meters update 4 times a second."
                           : cpuRoot.wifiHost !== "" ? "\nReached over Wi-Fi (" + cpuRoot.wifiHost + ")" : "\nReached over Wi-Fi")
                        + (cpuRoot.pickable ? "\nClick to switch device. Right-click to reconnect." : "\nRight-click to reconnect.")
                      : cpuRoot.wifiWaiting || bridge.connecting && !bridge.isRemote ? "Connecting…"
                      : cpuRoot.remoteWaiting
                      ? ((cpuRoot.linkSelection.error || "") !== "" ? cpuRoot.linkSelection.error
                         : "Connecting to " + (bridge.remoteHubName || "the hub") + "…")
                        + "\nRight-click to reconnect."
                      : cpuRoot.connected
                      ? (cpuRoot.boardName !== "" ? cpuRoot.boardName + "\n" : "") + "Connected · Serial " + bridge.selectedSerial
                        // A board with several routes: say which one is in use (macOS "Reached …")
                        + (cpuRoot.linkEntry && (cpuRoot.linkEntry.routes || []).length > 1 ? "\nReached " + bridge.routeLabel
                           : bridge.isRemote ? "\nReached " + bridge.routeLabel : "")
                        + (cpuRoot.glyphShown ? "\n" + (bridge.remoteHubName || "The hub") + " reaches this device over "
                                                + (bridge.deviceLink === "ble" ? "Bluetooth" : "Wi-Fi") : "")
                        + (cpuRoot.pickable ? "\nClick to switch device. Right-click to reconnect." : "\nRight-click to reconnect.")
                      : cpuRoot.noAccess ? "A DSPi is connected, but this app isn't allowed to open it.\nClick to install its udev rule."
                      : (bridge.connectionError || wifiStatus.error || "Not connected. Right-click the device name to retry.")
    }

    // Several DSPis: click to choose one. Right-click rescans and reconnects.
    MouseArea {
        id: statusHover
        anchors.fill: status
        anchors.margins: -4
        hoverEnabled: true
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        cursorShape: cpuRoot.pickable || cpuRoot.noAccess ? Qt.PointingHandCursor : Qt.ArrowCursor
        onClicked: {
            // Right-click reconnects: the hub session for a remote board
            if (mouse.button === Qt.RightButton) {
                if (bridge.isRemote) dspiLink.reconnect()
                else if (cpuRoot.ownWifi) wifi.reconnect()
                else bridge.rescan()
                return
            }
            if (cpuRoot.noAccess) { root.showUdevHelp(); return }
            if (cpuRoot.pickable) deviceMenu.toggleAt(status)
        }
    }
    ChoiceMenu {
        id: deviceMenu
        parent: Overlay.overlay
        alignRight: true
        heading: "Devices"
        // A value is "serial\nroute id"
        currentValue: cpuRoot.linked ? (cpuRoot.linkEntry ? cpuRoot.linkEntry.serial + "\n" + (cpuRoot.linkEntry.selected_route || "") : "")
                                     : bridge.selectedSerial
        options: {
            bridge.knownDeviceNames     // re-evaluate when a name is read
            if (!cpuRoot.linked)
                return bridge.availableSerials.map(function (s) { return { value: s, text: bridge.deviceTitle(s) } })
            var out = []
            if (cpuRoot.placeholder) out.push({ value: "-", text: "Select Device", enabled: false })
            var list = cpuRoot.linkDevices
            for (var i = 0; i < list.length; i++) {
                var d = list[i], routes = d.routes || []
                if (routes.length > 1) {
                    // The board's row opens a submenu of its routes ("via USB
                    // (Direct)", "via Studio (Hub)"), the one in use checked
                    // (macOS 65a54a4 DevicePickerButton)
                    out.push({ value: "board:" + d.serial, text: cpuRoot.deviceTitle(d),
                               submenu: routes.map(function (r) {
                                   return { value: d.serial + "\n" + r.route_id, text: r.label, detail: r.reason || undefined }
                               }) })
                } else {
                    out.push({ value: d.serial + "\n" + d.route_id, text: cpuRoot.deviceTitle(d),
                               detail: d.reason || undefined })
                }
            }
            return out
        }
        onChosen: {
            if (!cpuRoot.linked) { if (value !== bridge.selectedSerial) root.switchDevice(value); return }
            var parts = String(value).split("\n")
            // Every pick goes through, the current one too: picking it again retries
            root.switchDevice(parts[0], parts[1] || "")
        }
    }
}

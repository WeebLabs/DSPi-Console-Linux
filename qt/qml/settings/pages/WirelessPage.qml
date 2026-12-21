import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// Settings > Wireless, as on macOS (WirelessSettingsView): the Wi-Fi network
// the device joins, Wi-Fi control (this computer's access token, open mode,
// the port), and Reset Wireless Settings. Every change goes over USB; over
// Wi-Fi the page is read-only (a change could cut off the link it travels
// on). Shown only for a board with a radio (RADIO.PRESENCE).
SettingsPage {
    id: page
    title: "Wireless"

    readonly property var copy: wifi.strings
    readonly property var reply: wifi.snapshot
    readonly property var snap: reply.ok === true ? reply.snapshot : null
    readonly property var op: wifi.op
    readonly property bool working: op.running === true
    readonly property var result: op.result || ({})
    // Over Wi-Fi nothing changes here (macOS readOnlyReason)
    readonly property bool readOnly: bridge.onWifi || bridge.isRemote
    readonly property bool locked: readOnly || working
    // Over Wi-Fi the link itself proves control is on with this computer's token
    readonly property string wifiHost: (wifi.status.wifi_host || "").split(":")[0]
    readonly property bool reachedOverWiFi: !snap && bridge.onWifi && wifiHost !== ""
    readonly property bool radioAbsent: reply.ok === false && reply.error && reply.error.code === "radio_absent"
    // The network a join was started for, and which section the last
    // failure belongs under (macOS lastAction)
    property string joinSsid: ""
    property string resetDone: ""

    readonly property color secondary: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    readonly property color orange: isMacOS ? MacColors.orange : "#ff9f0a"
    readonly property color red: isMacOS ? MacColors.red : "#ff6961"
    function tint(t) { return pillProbe.tintColor(t) }
    RadioPill { id: pillProbe; visible: false }

    Component.onCompleted: { wifi.clearOp(); wifi.refreshSnapshot() }
    // Another board, or the link moved: read it again
    Connections {
        target: bridge
        function onLinkSelectionChanged() { wifi.refreshSnapshot() }
    }
    Connections {
        target: wifi
        function onSnapshotChanged() { if (wifi.snapshot.ok === undefined) wifi.refreshSnapshot() }
        function onOpFinished(name, result) {
            if (name === "reset_wireless" && result.ok === true) page.resetDone = page.copy.reset_done || "Wireless settings reset"
            // Provisioning a device another computer set up asks first
            if (name === "provision" && result.ok === false && result.error && result.error.code === "needs_confirmation")
                replaceDialog.open()
        }
    }

    // The failure line under `area` (macOS failureLine)
    function failure(area) {
        if (working || result.ok !== false || !result.error) return null
        if (op.op === "scan" || op.op === "set_bt_config" || op.op === "forget_pairings") return null
        if (result.error.code === "needs_confirmation") return null
        return result.error.area === area ? result.error : null
    }

    // A red line with a warning sign, its tooltip the detail (macOS errorRow)
    component ErrorLine: Item {
        property var error: null
        visible: error !== null
        width: parent ? parent.width : 400
        height: visible ? Math.max(32, errText.implicitHeight + 14) : 0
        Rectangle { x: 14; width: parent.width - 14; height: 1; color: Qt.rgba(1, 1, 1, 0.07) }
        Icon { x: 14; y: errText.y + 1; name: "warning"; size: 12; color: page.red }
        Text {
            id: errText
            textFormat: Text.PlainText
            x: 32
            width: parent.width - 46
            anchors.verticalCenter: parent.verticalCenter
            wrapMode: Text.WordWrap
            text: parent.error ? (parent.error.line || parent.error.message || "") : ""
            font.pixelSize: 12
            color: page.red
            ToolTip.visible: errHover.containsMouse && parent.error && (parent.error.tooltip || "") !== ""
            ToolTip.text: parent.error ? (parent.error.tooltip || "") : ""
            MouseArea { id: errHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton }
        }
    }
    // A switch that always shows the device's value: a flip asks for a
    // change, and the switch follows what the device then holds (a refused
    // or cancelled change springs back)
    component RadioSwitch: ToggleSwitch {
        property bool value: false
        signal flipped(bool on)
        mini: true
        checked: value
        onToggled: { var want = checked; checked = Qt.binding(function () { return value }); flipped(want) }
    }
    component SwitchRow: SettingsRow {
        id: switchRow
        property alias value: rowSwitch.value
        signal flipped(bool on)
        trailingAtTop: isMacOS && detail !== ""
        detailTracking: isMacOS ? -0.12 : 0
        RadioSwitch { id: rowSwitch; onFlipped: switchRow.flipped(on) }
    }
    // A done line (macOS statusLine)
    component DoneLine: Item {
        property string text: ""
        visible: text !== ""
        width: parent ? parent.width : 400
        height: visible ? 32 : 0
        Rectangle { x: 14; width: parent.width - 14; height: 1; color: Qt.rgba(1, 1, 1, 0.07) }
        SettingsStatusLine { x: 14; width: parent.width - 28; anchors.verticalCenter: parent.verticalCenter; text: parent.text }
    }

    // ── Read-only banner (over Wi-Fi) ──
    SettingsSection {
        visible: page.readOnly
        WiredOnlyCaption { text: page.copy.over_wifi_banner || "" }
    }

    // ── The radio did not start ──
    SettingsSection {
        visible: page.radioAbsent
        title: page.copy.network_section || "Wi-Fi Network"
        icon: "wifi"
        SettingsRow { title: page.copy.radio_absent || ""; titleColor: page.secondary }
    }

    // ── Wi-Fi Network ──
    SettingsSection {
        visible: !page.radioAbsent
        title: page.copy.network_section || "Wi-Fi Network"
        icon: "wifi"

        SettingsRow {
            id: networkRow
            title: "Network"
            icon: "wifi"
            iconAlways: true
            detail: {
                if (page.working && page.op.op === "join")
                    return joinSheet.stageText(page.op.stage, page.joinSsid || (page.snap ? page.snap.ssid : ""))
                if (page.reachedOverWiFi) return page.copy.connected_over_wifi || "Connected over Wi-Fi"
                if (page.snap) return page.snap.network_status || ""
                return page.copy.not_set || "Not set"
            }
            detailColor: page.snap && !(page.working && page.op.op === "join") ? page.tint(page.snap.network_tint) : page.secondary
            Row {
                spacing: 10
                Text {
                    textFormat: Text.PlainText
                    visible: !!page.snap && !!page.snap.ssid
                    anchors.verticalCenter: parent.verticalCenter
                    width: Math.min(implicitWidth, 160)
                    elide: Text.ElideMiddle
                    text: page.snap && page.snap.ssid ? page.snap.ssid : ""
                    font.pixelSize: 13
                    color: page.secondary
                }
                Spinner {
                    visible: page.working && page.op.op === "join"
                    anchors.verticalCenter: parent.verticalCenter
                    size: 14
                }
                HelpButton {
                    anchors.verticalCenter: parent.verticalCenter
                    text: (!page.snap || !page.snap.ssid) && !page.reachedOverWiFi ? "Choose..." : "Change..."
                    usable: !page.locked
                    help: page.readOnly ? (page.copy.wired_only_help || "") : ""
                    onClicked: joinSheet.open()
                }
            }
        }
        SettingsRow {
            readonly property string address: page.snap && page.snap.ip ? page.snap.ip : page.wifiHost
            visible: address !== ""
            title: "Address"
            icon: "network"
            iconAlways: true
            TextEdit {
                readOnly: true
                selectByMouse: true
                text: parent.parent.address
                font.pixelSize: 13
                color: page.secondary
                selectionColor: isMacOS ? MacColors.selectedControl : "#0a7cff"
            }
        }
        SwitchRow {
            title: page.copy.join_switch_title || "Join This Network"
            detail: page.copy.join_switch_detail || ""
            icon: "power"
            iconAlways: true
            value: page.snap ? page.snap.wifi_enabled === true : page.reachedOverWiFi
            enabled: !page.locked && !!page.snap
            onFlipped: wifi.setJoinEnabled(on)
        }
        ErrorLine { error: page.failure("network") }
    }

    // ── Wi-Fi Control ──
    SettingsSection {
        id: controlSection
        visible: !page.radioAbsent
        title: page.copy.control_section || "Wi-Fi Control"
        icon: "radiowaves"
        readonly property bool enabledInFlash: page.snap ? page.snap.control_enabled === true : page.reachedOverWiFi

        SettingsRow {
            title: page.copy.control_title || "Enable Wi-Fi Control"
            detail: page.copy.control_detail || ""
            warning: page.snap && page.snap.control_warning ? page.snap.control_warning : ""
            // The whole row greys, as the Join row does (macOS
            // headerRow(...).disabled(locked || snap == nil))
            enabled: !page.locked && !!page.snap
            Row {
                spacing: 10
                RadioPill {
                    anchors.verticalCenter: parent.verticalCenter
                    // Over Wi-Fi the link itself is the proof (macOS reachedOverWiFi)
                    text: page.snap ? page.snap.pill : page.reachedOverWiFi ? "Active" : ""
                    tint: page.snap ? page.snap.pill_tint : "green"
                }
                RadioSwitch {
                    anchors.verticalCenter: parent.verticalCenter
                    value: controlSection.enabledInFlash
                    onFlipped: {
                        if (on) wifi.provision(0, false)
                        else wifi.disableControl()
                    }
                }
            }
        }
        SwitchRow {
            visible: controlSection.enabledInFlash && !!page.snap
            title: page.copy.open_mode_title || ""
            detail: page.copy.open_mode_caption || ""
            detailColor: page.snap && page.snap.open_mode ? page.orange : page.secondary
            icon: "people"
            iconAlways: true
            value: !!page.snap && page.snap.open_mode === true
            enabled: !page.locked
            // On asks first; off does not (macOS)
            onFlipped: {
                if (on) openModeDialog.open()
                else wifi.setOpenMode(false)
            }
        }
        SettingsRow {
            visible: controlSection.enabledInFlash
            title: page.copy.token_title || "Access Token"
            icon: "lock"
            iconAlways: true
            detail: page.snap ? page.snap.token_text : "Set on this computer"
            detailColor: page.snap ? page.tint(page.snap.token_tint) : page.secondary
            HelpButton {
                text: page.snap ? page.snap.token_button : "Regenerate"
                usable: !page.locked && !!page.snap
                help: page.readOnly ? (page.copy.wired_only_help || "") : ""
                onClicked: {
                    if (page.snap.token_state === "not_set") wifi.provision(0, false)
                    else replaceDialog.open()
                }
            }
        }
        SettingsRow {
            visible: controlSection.enabledInFlash && !!page.snap
            title: page.copy.port_title || "Port"
            detail: page.copy.port_detail || ""
            icon: "plug"
            iconAlways: true
            Text {
                textFormat: Text.PlainText
                text: page.snap ? page.snap.port_text : ""
                font.pixelSize: 13
                color: page.secondary
            }
        }
        ErrorLine { error: page.failure("control") }
        DoneLine {
            text: !page.working && page.result.ok === true
                  && ["provision", "disable_control", "set_open_mode"].indexOf(page.op.op) >= 0
                  ? (page.copy.saved || "Saved to the device") : ""
        }
    }

    // ── Reset ──
    SettingsSection {
        visible: !page.radioAbsent
        footnote: page.copy.footer || ""
        SettingsRow {
            title: page.copy.reset_title || ""
            detail: page.copy.reset_detail || ""
            icon: "revert"
            iconAlways: true
            Row {
                spacing: 8
                Spinner {
                    visible: page.working && page.op.op === "reset_wireless"
                    anchors.verticalCenter: parent.verticalCenter
                    size: 14
                }
                HelpButton {
                    anchors.verticalCenter: parent.verticalCenter
                    text: page.copy.reset_button || "Reset..."
                    usable: !page.locked && !!page.snap
                    help: page.readOnly ? (page.copy.wired_only_help || "") : ""
                    onClicked: { page.resetDone = ""; resetDialog.open() }
                }
            }
        }
        ErrorLine { error: page.failure("reset") }
        DoneLine { text: page.working ? "" : page.resetDone }
    }

    WiFiJoinSheet {
        id: joinSheet
        initialSsid: page.snap && page.snap.ssid ? page.snap.ssid : page.joinSsid
        canForget: !!page.snap && !!page.snap.ssid
        onJoinStarted: page.joinSsid = ssid
        onForgetRequested: wifi.forgetNetwork()
    }

    AppDialog {
        id: replaceDialog
        title: page.copy.regenerate_title || ""
        message: page.copy.regenerate_message || ""
        icon: "lock"
        iconTint: page.orange
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "replace", text: page.copy.regenerate_action || "Replace", role: "destructive" }]
        onChosen: if (key === "replace") wifi.provision(0, true)
    }
    AppDialog {
        id: openModeDialog
        title: page.copy.open_mode_alert_title || ""
        message: page.copy.open_mode_alert_message || ""
        icon: "people"
        iconTint: page.orange
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "allow", text: page.copy.open_mode_alert_action || "Allow", role: "destructive" }]
        onChosen: if (key === "allow") wifi.setOpenMode(true)
    }
    AppDialog {
        id: resetDialog
        title: page.copy.reset_alert_title || ""
        message: page.copy.reset_alert_message || ""
        icon: "warning"
        iconTint: isMacOS ? MacColors.red : "#ff453a"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "reset", text: page.copy.reset_alert_action || "Reset", role: "destructive" }]
        onChosen: if (key === "reset") wifi.resetWireless()
    }
}

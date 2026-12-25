import QtQuick 2.15
import QtQuick.Controls 2.15
import "../components"

// Settings > Inputs: the Bluetooth input (macOS BluetoothInputSection). Its
// switches are edited as a draft (kept by `wifi`, so a device switch asks
// about it) and written with Apply; Revert drops the draft. The
// live status follows the device's Bluetooth notifications. Changes go over
// USB only.
SettingsSection {
    id: section
    readonly property var copy: wifi.strings.bluetooth || ({})
    readonly property var reply: wifi.inputs
    readonly property var stored: reply.ok === true ? reply.config : null
    readonly property var live: reply.ok === true && reply.live ? reply.live : ({})
    readonly property var op: wifi.op
    readonly property bool busy: op.running === true
    readonly property var result: op.result || ({})
    readonly property bool readOnly: bridge.onWireless || bridge.isRemote
    readonly property bool locked: readOnly || busy
    readonly property bool isInputSource: bridge.hardware.inputSource === 7
    readonly property bool sinkHeld: isInputSource && !!stored && stored.sink === true
    readonly property int storedBits: stored ? stored.raw : 0
    readonly property int draftBits: wifi.bluetoothEdits >= 0 ? wifi.bluetoothEdits : storedBits
    readonly property bool dirty: !!stored && draftBits !== storedBits
    function bit(b) { return (draftBits & b) !== 0 }
    function edit(b, on) {
        var bits = on ? (draftBits | b) : (draftBits & ~b)
        wifi.bluetoothEdits = bits === storedBits ? -1 : bits
        applyStatus = ""
    }
    // Firmware without RADIO.WL_SOURCES: nothing here can be changed
    readonly property bool needsUpdate: reply.needs_update === true
    property string applyStatus: ""
    property bool applyError: false
    // The device has the switches but not yet in flash
    readonly property bool saving: reply.queued === true
    property bool pairingsForgotten: false

    readonly property color secondary: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    readonly property color orange: isMacOS ? MacColors.orange : "#ff9f0a"
    readonly property string wiredHelp: wifi.strings.wired_only_help || ""

    title: "Bluetooth Input"
    icon: "radiowaves"
    footnote: needsUpdate ? "" : copy.footer || ""

    Component.onCompleted: wifi.refreshInputs()
    Connections {
        target: wifi
        function onInputsChanged() {
            // Another board
            if (wifi.inputs.ok === undefined) wifi.refreshInputs()
        }
        function onOpFinished(name, result) {
            if (name === "set_bt_config") {
                section.applyError = result.ok !== true
                section.applyStatus = result.ok === true ? (wifi.strings.saved || "Saved to the device")
                    : (result.bluetooth_message || (result.error ? (result.error.line || result.error.message) : ""))
            } else if (name === "forget_pairings" || name === "reset_wireless") {
                section.pairingsForgotten = name === "forget_pairings" && result.ok === true
            }
        }
    }

    // A switch that shows `value`, and springs back to it after a flip
    component DraftSwitch: ToggleSwitch {
        property bool value: false
        signal flipped(bool on)
        mini: true
        checked: value
        onToggled: { var want = checked; checked = Qt.binding(function () { return value }); flipped(want) }
    }
    // The row stays enabled so its tooltip works; the switch is what locks
    component DraftRow: SettingsRow {
        id: draftRow
        property int mask: 0
        property bool usable: !section.locked
        trailingAtTop: isMacOS && detail !== ""
        detailTracking: isMacOS ? -0.12 : 0
        opacity: usable ? 1 : 0.45
        iconAlways: true
        DraftSwitch {
            enabled: draftRow.usable
            value: section.bit(draftRow.mask)
            onFlipped: section.edit(draftRow.mask, on)
        }
        MouseArea { id: draftHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton; z: -1 }
        ToolTip.visible: section.readOnly && draftHover.containsMouse
        ToolTip.delay: 400
        ToolTip.text: section.wiredHelp
    }

    WiredOnlyCaption {
        visible: section.readOnly && !section.needsUpdate
        text: section.copy.usb_only_caption || "Connect over USB to change these settings."
    }

    SettingsRow {
        visible: section.needsUpdate
        title: section.copy.update_title || ""
        detail: section.copy.update_note || ""
        icon: "arrow-down-circle"
        iconAlways: true
    }

    // ── Enable ──
    DraftRow {
        visible: !section.needsUpdate
        title: "Enable Bluetooth Input"
        detail: section.copy.enable_caption || ""
        icon: "power"
        mask: 0x01
        warning: section.sinkHeld ? (section.copy.input_source_holds || "") : ""
        usable: !section.locked && !!section.stored && !(section.sinkHeld && section.bit(0x01))
    }

    // ── Status (the stored input on) ──
    SettingsRow {
        visible: !!section.stored && section.stored.sink === true
        title: "Status"
        icon: "radiowaves"
        iconAlways: true
        detail: section.live.pill_detail ? section.live.pill_detail
              : section.live.memory_held === true ? (section.copy.memory_held || "") : ""
        detailColor: !section.live.pill_detail && section.live.memory_held === true ? section.orange : section.secondary
        Row {
            spacing: 5
            Rectangle {
                anchors.verticalCenter: parent.verticalCenter
                width: 6; height: 6; radius: 3
                color: statusPill.c
            }
            Text {
                textFormat: Text.PlainText
                anchors.verticalCenter: parent.verticalCenter
                text: section.live.pill || ""
                font.pixelSize: 13
                color: section.secondary
            }
            RadioPill { id: statusPill; visible: false; tint: section.live.pill_tint || "secondary" }
        }
    }

    // ── Switches under the input ──
    DraftRow {
        visible: section.bit(0x01) && section.reply.scan_modes_supported !== false
        title: "Discoverable"
        detail: "Devices nearby can find this DSPi to pair."
        icon: "eye"
        mask: 0x02
    }
    DraftRow {
        visible: section.bit(0x01) && section.reply.scan_modes_supported !== false
        title: "Connectable"
        detail: "Paired devices can connect."
        icon: "link"
        mask: 0x04
    }
    DraftRow {
        visible: section.bit(0x01) && section.reply.auto_switch_supported === true
        title: "Auto Switch"
        detail: section.copy.auto_switch_detail || ""
        icon: "swap"
        mask: 0x08
    }

    // ── Pairings ──
    SettingsRow {
        readonly property int bonds: section.live.bonds || 0
        visible: !section.needsUpdate && (section.bit(0x01) || bonds > 0)
        title: "Paired Devices"
        icon: "bluetooth"
        iconAlways: true
        detail: (section.live.paired_text || "No devices paired") + (section.live.device_connected === true ? ", one connected now" : "")
        Row {
            spacing: 8
            Spinner {
                visible: section.busy && section.op.op === "forget_pairings"
                anchors.verticalCenter: parent.verticalCenter
                size: 14
            }
            HelpButton {
                anchors.verticalCenter: parent.verticalCenter
                text: "Forget Bluetooth Pairings..."
                usable: (section.live.bonds || 0) > 0 && !section.locked && !!section.stored
                help: section.readOnly ? section.wiredHelp : ""
                onClicked: { section.pairingsForgotten = false; forgetDialog.open() }
            }
        }
    }

    // A failed pairings reset (macOS failureLine, area bluetooth)
    SettingsRow {
        readonly property var error: !section.busy && section.op.op === "forget_pairings" && section.result.ok === false ? section.result.error : null
        visible: !!error
        title: error ? (error.line || error.message || "") : ""
        titleColor: isMacOS ? MacColors.red : "#ff6961"
    }
    Item {
        visible: section.pairingsForgotten && !section.busy
        width: parent ? parent.width : 400
        height: visible ? 34 : 0
        Rectangle { x: 14; width: parent.width - 14; height: 1; color: Qt.rgba(1, 1, 1, 0.07) }
        SettingsStatusLine {
            x: 14
            width: parent.width - 28
            anchors.verticalCenter: parent.verticalCenter
            text: section.copy.pairings_forgotten || ""
        }
    }

    // ── Apply / Revert ──
    Item {
        visible: !section.needsUpdate
        width: parent ? parent.width : 400
        height: 42
        Rectangle { x: 14; width: parent.width - 14; height: 1; color: Qt.rgba(1, 1, 1, 0.07) }
        SettingsStatusLine {
            x: 14
            width: parent.width - buttons.width - 40
            anchors.verticalCenter: parent.verticalCenter
            visible: section.applyStatus !== "" && !section.dirty && !(section.saving && !section.applyError)
            text: section.applyStatus
            error: section.applyError
        }
        Text {
            x: 14
            anchors.verticalCenter: parent.verticalCenter
            visible: section.dirty || (section.saving && !section.applyError)
            text: section.dirty ? "Unapplied changes" : section.copy.saving || ""
            font.pixelSize: 12
            color: section.secondary
        }
        Row {
            id: buttons
            anchors.right: parent.right
            anchors.rightMargin: 14
            anchors.verticalCenter: parent.verticalCenter
            spacing: 10
            Spinner {
                visible: section.busy && section.op.op === "set_bt_config"
                anchors.verticalCenter: parent.verticalCenter
                size: 14
            }
            // A plain text button (macOS .plain, accent while there is something to revert)
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: "Revert"
                font.pixelSize: 13
                readonly property bool usable: section.dirty && !section.busy
                color: usable ? (isMacOS ? MacColors.accent : btRevert.containsMouse ? "#6cb0ff" : "#3a96ff") : Qt.rgba(1, 1, 1, 0.3)
                MouseArea {
                    id: btRevert
                    anchors.fill: parent
                    anchors.margins: -4
                    enabled: parent.usable
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: { wifi.bluetoothEdits = -1; section.applyStatus = "" }
                }
            }
            HelpButton {
                anchors.verticalCenter: parent.verticalCenter
                text: "Apply"
                usable: section.dirty && !section.locked && !(section.sinkHeld && !section.bit(0x01))
                help: section.readOnly ? section.wiredHelp : ""
                onClicked: { section.applyStatus = ""; wifi.setBluetoothConfig(section.draftBits) }
            }
        }
    }

    AppDialog {
        id: forgetDialog
        title: section.copy.forget_title || ""
        message: section.copy.forget_message || ""
        icon: "bluetooth"
        iconTint: isMacOS ? MacColors.red : "#ff453a"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "forget", text: section.copy.forget_action || "Forget Pairings", role: "destructive" }]
        onChosen: if (key === "forget") wifi.forgetPairings()
    }
}

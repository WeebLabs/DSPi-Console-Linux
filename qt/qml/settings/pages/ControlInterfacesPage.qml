import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// UART and I2C control interfaces: an external controller drives DSPi over
// a serial link. Each is edited as a draft and applied; the device checks the
// pins and saves the result to flash.
SettingsPage {
    id: page
    title: "Control Interfaces"
    subtitle: "Let an external microcontroller control DSPi over UART or I2C. Set up over USB only; the configuration survives a factory reset."

    readonly property var hw: bridge.hardware
    readonly property var bauds: [9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600, 1000000]
    // Both pins of an interface must come from one hardware instance (a
    // group in the device's reply): picking a pin of the other instance moves
    // the partner to that instance's first free pin (macOS pinRow)
    function groupOf(a, pin, role) {
        for (var g = 0; a && g < a.masks.length; g++)
            if (a.masks[g][role] && a.masks[g][role].valid.indexOf(pin) >= 0) return g
        return -1
    }
    function partnerFor(key, role, pin, partner) {
        var a = bridge.pinMap && bridge.pinMap.avail ? bridge.pinMap.avail[key] : undefined
        var g = groupOf(a, pin, role), other = 1 - role
        if (g < 0 || groupOf(a, partner, other) === g) return partner
        var free = a.masks[g][other] ? a.masks[g][other].free : []
        return free.length > 0 ? free[0] : partner
    }

    Component.onCompleted: bridge.refreshCtrlIfaces()

    // Drafts, reloaded from the device while not edited
    property bool uartEdited: false
    property bool uartEnabled: false
    property int uartTx: 16
    property int uartRx: 17
    property bool uartNotify: false
    property int uartBaud: 115200
    property bool i2cEdited: false
    property bool i2cEnabled: false
    property int i2cSda: 18
    property int i2cScl: 19
    property int i2cAddress: 0x42

    function loadUart() {
        uartEnabled = hw.uartEnabled === true; uartTx = hw.uartTx; uartRx = hw.uartRx
        uartNotify = hw.uartNotify === true; uartBaud = hw.uartBaud; uartEdited = false
    }
    function loadI2c() {
        i2cEnabled = hw.i2cEnabled === true; i2cSda = hw.i2cSda; i2cScl = hw.i2cScl
        i2cAddress = hw.i2cAddress; i2cEdited = false
    }
    onHwChanged: { if (!uartEdited) loadUart(); if (!i2cEdited) loadI2c() }

    // Outcome of the last Apply, per interface
    property string uartResult: ""
    property bool uartResultError: false
    property string i2cResult: ""
    property bool i2cResultError: false
    function resultText(which, code) {
        var name = which === 0 ? "UART" : "I2C"
        switch (code) {
        case 0: return name + " configuration applied and saved."
        case 1: return "A pin is out of range or lacks the required " + name + " function."
        case 2: {
            // Who holds them, from a fresh claim list (macOS describePinConflict)
            var who = which === 0 ? bridge.pinConflict(10 /* UART */, 0, [uartTx, uartRx])
                                  : bridge.pinConflict(11 /* I2C */, 0, [i2cSda, i2cScl])
            return who !== "" ? who : "A pin is already claimed by another output or interface."
        }
        case 5: return which === 0 ? "Baud rate is out of range (9600 - 1000000)." : "Address is out of range (0x08 - 0x77)."
        default: return "Failed to apply the " + name + " configuration."
        }
    }
    Connections {
        target: bridge
        function onCtrlIfaceApplied(which, status) {
            if (which === 0) { page.uartResult = page.resultText(0, status); page.uartResultError = status !== 0; page.loadUart() }
            else { page.i2cResult = page.resultText(1, status); page.i2cResultError = status !== 0; page.loadI2c() }
        }
    }

    // Enable row with the live state as a pill
    component StatePill: Rectangle {
        property bool enabledInFlash: false
        property bool live: false
        readonly property string label: !enabledInFlash ? "Disabled" : live ? "Active" : "Inactive"
        readonly property color tint: isMacOS ? (!enabledInFlash ? MacColors.secondaryLabel : live ? MacColors.green : MacColors.orange) : !enabledInFlash ? Qt.rgba(1, 1, 1, 0.4) : live ? "#32d74b" : "#ff9f0a"
        width: pillText.implicitWidth + 16
        height: 20
        radius: 10
        color: isMacOS ? MacColors.opacity(tint, 0.15) : Qt.rgba(tint.r, tint.g, tint.b, 0.15)
        border.color: isMacOS ? "transparent" : Qt.rgba(tint.r, tint.g, tint.b, 0.5)
        Text {
            id: pillText
            textFormat: Text.PlainText
            anchors.centerIn: parent
            text: parent.label
            font.pixelSize: 11
            font.weight: Font.DemiBold
            color: parent.tint
        }
    }

    // Revert / Apply for a draft
    component ApplyRow: SettingsRow {
        id: applyRow
        property bool edited: false
        property string result: ""
        property bool resultError: false
        signal apply()
        signal revert()
        title: edited ? "Unapplied changes" : result !== "" ? result : "Applied"
        titleColor: isMacOS ? (resultError && !edited ? MacColors.orange : MacColors.secondaryLabel) : edited ? "white" : resultError ? "#ff9f0a" : Qt.rgba(1, 1, 1, 0.7)
        Row {
            spacing: 8
            Rectangle {
                visible: applyRow.edited
                width: 80; height: 28; radius: 8
                color: isMacOS ? "transparent" : revertMouse.pressed ? Qt.rgba(1, 1, 1, 0.12) : revertMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.07) : "transparent"
                border.color: isMacOS ? "transparent" : Qt.rgba(1, 1, 1, 0.18)
                Text { textFormat: Text.PlainText; anchors.centerIn: parent; text: "Revert"; font.pixelSize: 13; color: isMacOS ? MacColors.accent : "white" }
                MouseArea { id: revertMouse; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: applyRow.revert() }
            }
            Rectangle {
                width: 80; height: 28; radius: 8
                opacity: applyRow.edited ? 1 : 0.4
                color: isMacOS ? (applyMouse.pressed ? Qt.rgba(1, 1, 1, 0.36) : MacColors.control) : applyMouse.pressed ? "#0060cc" : "#0a7cff"
                Text { textFormat: Text.PlainText; anchors.centerIn: parent; text: "Apply"; font.pixelSize: 13; font.weight: Font.DemiBold; color: isMacOS ? MacColors.label : "white" }
                MouseArea { id: applyMouse; anchors.fill: parent; enabled: applyRow.edited; cursorShape: Qt.PointingHandCursor; onClicked: applyRow.apply() }
            }
        }
    }

    // Over Wi-Fi the device refuses these (SET_USB_ONLY): changed over USB only
    readonly property bool uartWiredOnly: bridge.onWifi && wifi.refusedOverWifi(0x0B10, true)
    readonly property bool i2cWiredOnly: bridge.onWifi && wifi.refusedOverWifi(0x0B11, true)
    SettingsSection {
        visible: page.hw.ctrlSupported === true && (page.uartWiredOnly || page.i2cWiredOnly)
        WiredOnlyCaption {}
    }

    Text {
        textFormat: Text.PlainText
        visible: !page.hw.ctrlSupported
        width: parent.width
        wrapMode: Text.WordWrap
        text: bridge.connected ? "The connected firmware has no UART or I2C control interface." : "Connect a DSPi to set up its control interfaces."
        font.pixelSize: 13
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }

    // ── UART ──
    SettingsSection {
        visible: page.hw.ctrlSupported === true
        title: "UART"
        enabled: bridge.connected && !page.uartWiredOnly
        footnote: page.hw.uartEnabled && !page.hw.uartLive
                  ? "Enabled in flash but not running: its pins likely collide with the current wiring. Reassign the conflicting pin or move this interface, then apply."
                  : ""

        SettingsRow {
            title: "Enable UART"
            detail: "Asynchronous 3.3 V serial link, fixed 8N1 framing."
            Row {
                spacing: 12
                StatePill {
                    anchors.verticalCenter: parent.verticalCenter
                    enabledInFlash: page.hw.uartEnabled === true
                    live: page.hw.uartLive === true
                }
                ToggleSwitch {
                    checked: page.uartEnabled
                    onToggled: { page.uartEnabled = checked; page.uartEdited = true }
                }
            }
        }
        // The draft is enabled whenever these show and the apply claims the
        // pins, so held pins are listed but cannot be picked
        SettingsPinRow {
            visible: page.uartEnabled
            title: "TX Pin"
            detail: "GPIO transmitting to the controller's RX."
            key: "uart"
            fn: 10
            role: 0
            mode: 0
            pin: page.uartTx
            onChosen: { page.uartRx = page.partnerFor("uart", 0, pin, page.uartRx); page.uartTx = pin; page.uartEdited = true }
        }
        SettingsPinRow {
            visible: page.uartEnabled
            title: "RX Pin"
            detail: "GPIO receiving from the controller's TX."
            key: "uart"
            fn: 10
            role: 1
            mode: 0
            pin: page.uartRx
            onChosen: { page.uartTx = page.partnerFor("uart", 1, pin, page.uartTx); page.uartRx = pin; page.uartEdited = true }
        }
        SettingsChoiceRow {
            visible: page.uartEnabled
            title: "Baud Rate"
            detail: "Must match the controller."
            options: page.bauds.map(function(b) { return { text: b >= 1000 ? (b / 1000) + "k" : String(b), value: b } })
            value: page.uartBaud
            onChosen: { page.uartBaud = value; page.uartEdited = true }
        }
        SettingsSwitchRow {
            visible: page.uartEnabled
            title: "Push Notifications"
            detail: "Stream live parameter, preset and format changes to the controller instead of having it poll."
            checked: page.uartNotify
            onToggled: { page.uartNotify = checked; page.uartEdited = true }
        }
        ApplyRow {
            edited: page.uartEdited
            result: page.uartResult
            resultError: page.uartResultError
            onRevert: page.loadUart()
            onApply: bridge.setUart(page.uartEnabled, page.uartTx, page.uartRx, page.uartNotify, page.uartBaud)
        }
    }

    // ── I2C ──
    SettingsSection {
        visible: page.hw.ctrlSupported === true
        title: "I2C"
        enabled: bridge.connected && !page.i2cWiredOnly
        footnote: page.hw.i2cEnabled && !page.hw.i2cLive
                  ? "Enabled in flash but not running: its pins likely collide with the current wiring. Reassign the conflicting pin or move this interface, then apply."
                  : "The controller is the bus master; fit 2.2k to 4.7k pull-ups on SDA and SCL. External control protocol version " + (page.hw.ctrlProtocol || 1) + "."

        SettingsRow {
            title: "Enable I2C Target"
            detail: "DSPi answers as an I2C target; the controller polls it (no notifications)."
            Row {
                spacing: 12
                StatePill {
                    anchors.verticalCenter: parent.verticalCenter
                    enabledInFlash: page.hw.i2cEnabled === true
                    live: page.hw.i2cLive === true
                }
                ToggleSwitch {
                    checked: page.i2cEnabled
                    onToggled: { page.i2cEnabled = checked; page.i2cEdited = true }
                }
            }
        }
        SettingsPinRow {
            visible: page.i2cEnabled
            title: "SDA Pin"
            detail: "Serial data line (even GPIO)."
            key: "i2c"
            fn: 11
            role: 0
            mode: 0
            pin: page.i2cSda
            onChosen: { page.i2cScl = page.partnerFor("i2c", 0, pin, page.i2cScl); page.i2cSda = pin; page.i2cEdited = true }
        }
        SettingsPinRow {
            visible: page.i2cEnabled
            title: "SCL Pin"
            detail: "Serial clock line (odd GPIO, same instance as SDA)."
            key: "i2c"
            fn: 11
            role: 1
            mode: 0
            pin: page.i2cScl
            onChosen: { page.i2cSda = page.partnerFor("i2c", 1, pin, page.i2cSda); page.i2cScl = pin; page.i2cEdited = true }
        }
        SettingsRow {
            visible: page.i2cEnabled
            title: "Target Address"
            detail: "7-bit address, 0x08 - 0x77."
            ValueField {
                fieldWidth: 56
                height: 24
                decimals: 0
                minValue: 8
                maxValue: 119
                value: page.i2cAddress
                suffix: "0x" + ("0" + page.i2cAddress.toString(16).toUpperCase()).slice(-2)
                onValueEdited: { page.i2cAddress = Math.round(newValue); page.i2cEdited = true }
            }
        }
        ApplyRow {
            edited: page.i2cEdited
            result: page.i2cResult
            resultError: page.i2cResultError
            onRevert: page.loadI2c()
            onApply: bridge.setI2c(page.i2cEnabled, page.i2cSda, page.i2cScl, page.i2cAddress)
        }
    }
}

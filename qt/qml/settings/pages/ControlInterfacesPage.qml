import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// UART and I2C control interfaces: an external controller drives DSPi over
// a serial link. Each is edited as a draft and applied; the device checks the
// pins and stores the result by itself.
SettingsPage {
    id: page
    wiring: true
    title: "Control Interfaces"
    subtitle: "Let an external microcontroller control DSPi over UART or I2C. Set up over USB only; the configuration is stored on the board."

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

    Component.onCompleted: { draftSerial = serial; held = heldOf(hw); loadUart(); loadI2c(); bridge.refreshCtrlIfaces() }

    // Drafts, reloaded from the device while not edited: a draft put back by
    // hand to what the device holds is no change (macOS uartDirty)
    readonly property bool uartEdited: uartEnabled !== held.uartEnabled || uartTx !== held.uartTx || uartRx !== held.uartRx
                                       || uartNotify !== held.uartNotify || uartBaud !== held.uartBaud
    readonly property bool i2cEdited: i2cEnabled !== held.i2cEnabled || i2cSda !== held.i2cSda || i2cScl !== held.i2cScl
                                      || i2cAddress !== held.i2cAddress
    // What the device held when the drafts were last compared
    property var held: ({})
    function heldOf(h) {
        return { uartEnabled: h.uartEnabled === true, uartTx: h.uartTx, uartRx: h.uartRx, uartNotify: h.uartNotify === true, uartBaud: h.uartBaud,
                 i2cEnabled: h.i2cEnabled === true, i2cSda: h.i2cSda, i2cScl: h.i2cScl, i2cAddress: h.i2cAddress }
    }
    property bool uartEnabled: false
    property int uartTx: 16
    property int uartRx: 17
    property bool uartNotify: false
    property int uartBaud: 115200
    property bool i2cEnabled: false
    property int i2cSda: 18
    property int i2cScl: 19
    property int i2cAddress: 0x42

    function loadUart() {
        uartEnabled = hw.uartEnabled === true; uartTx = hw.uartTx; uartRx = hw.uartRx
        uartNotify = hw.uartNotify === true; uartBaud = hw.uartBaud
    }
    function loadI2c() {
        i2cEnabled = hw.i2cEnabled === true; i2cSda = hw.i2cSda; i2cScl = hw.i2cScl
        i2cAddress = hw.i2cAddress
    }
    // A change from elsewhere replaces a draft only where there were no edits
    onHwChanged: {
        var uart = !uartEdited, i2c = !i2cEdited
        held = heldOf(hw)
        if (uart) loadUart()
        if (i2c) loadI2c()
    }

    // The address is always hexadecimal, with or without "0x"
    function addressText(a) { return "0x" + ("0" + Math.round(a).toString(16).toUpperCase()).slice(-2) }
    // -1 if it isn't one; kept within the range the device takes
    function parseAddress(text) {
        var m = /^(0x)?([0-9a-f]{1,2})$/i.exec(text.trim())
        return m ? Math.max(0x08, Math.min(0x77, parseInt(m[2], 16))) : -1
    }

    // Another board: drafts and results belonged to the previous one, and
    // Apply must not write them here (macOS)
    readonly property string serial: bridge.selectedSerial
    property string draftSerial: ""
    onSerialChanged: {
        if (serial === "" || serial === draftSerial) return
        var first = draftSerial === ""
        draftSerial = serial
        if (first) return
        uartResult = i2cResult = ""
        uartResultError = i2cResultError = false
        held = heldOf(hw)
        loadUart()
        loadI2c()
        bridge.refreshCtrlIfaces()
    }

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
    component StatePill: RadioPill {
        property bool enabledInFlash: false
        property bool live: false
        text: !enabledInFlash ? "Disabled" : live ? "Active" : "Inactive"
        tint: !enabledInFlash ? "secondary" : live ? "green" : "orange"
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
            AppButton { visible: applyRow.edited; width: 80; text: "Revert"; onClicked: applyRow.revert() }
            AppButton { width: 80; text: "Apply"; primary: true; enabled: applyRow.edited; onClicked: applyRow.apply() }
        }
    }

    // Over the air the device refuses these (SET_USB_ONLY): changed over USB only
    readonly property bool uartWiredOnly: bridge.deviceLink !== "usb" && wifi.refusedOverWifi(0x0B10, true)
    readonly property bool i2cWiredOnly: bridge.deviceLink !== "usb" && wifi.refusedOverWifi(0x0B11, true)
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
                    onToggled: { page.uartEnabled = checked }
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
            onChosen: { page.uartRx = page.partnerFor("uart", 0, pin, page.uartRx); page.uartTx = pin }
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
            onChosen: { page.uartTx = page.partnerFor("uart", 1, pin, page.uartTx); page.uartRx = pin }
        }
        SettingsChoiceRow {
            visible: page.uartEnabled
            title: "Baud Rate"
            detail: "Must match the controller."
            options: page.bauds.map(function(b) { return { text: b >= 1000 && b % 1000 === 0 ? (b / 1000) + "k" : String(b), value: b } })
            value: page.uartBaud
            onChosen: { page.uartBaud = value }
        }
        SettingsSwitchRow {
            visible: page.uartEnabled
            title: "Push Notifications"
            detail: "Stream live parameter, preset and format changes to the controller instead of having it poll."
            checked: page.uartNotify
            onToggled: { page.uartNotify = checked }
        }
        ApplyRow {
            edited: page.uartEdited
            result: page.uartResult
            resultError: page.uartResultError
            onRevert: { page.uartResult = ""; page.uartResultError = false; page.loadUart() }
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
                    onToggled: { page.i2cEnabled = checked }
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
            onChosen: { page.i2cScl = page.partnerFor("i2c", 0, pin, page.i2cScl); page.i2cSda = pin }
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
            onChosen: { page.i2cSda = page.partnerFor("i2c", 1, pin, page.i2cSda); page.i2cScl = pin }
        }
        SettingsRow {
            visible: page.i2cEnabled
            title: "Target Address"
            detail: "7-bit hexadecimal address, 0x08 - 0x77."
            ValueField {
                objectName: "i2cAddress"
                fieldWidth: 56
                height: 24
                decimals: 0
                minValue: 8
                maxValue: 119
                rawText: true
                formatter: page.addressText
                value: page.i2cAddress
                onValueEdited: { page.i2cAddress = Math.round(newValue) }
                onTextEntered: {
                    var a = page.parseAddress(text)
                    if (a >= 0 && a !== page.i2cAddress) { page.i2cAddress = a }
                }
            }
        }
        ApplyRow {
            edited: page.i2cEdited
            result: page.i2cResult
            resultError: page.i2cResultError
            onRevert: { page.i2cResult = ""; page.i2cResultError = false; page.loadI2c() }
            onApply: bridge.setI2c(page.i2cEnabled, page.i2cSda, page.i2cScl, page.i2cAddress)
        }
    }
}

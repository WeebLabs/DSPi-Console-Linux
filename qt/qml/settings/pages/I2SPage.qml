import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Window 2.15
import "../"
import "../../components"

// I2S clocking: bit clock pins, master clock and the master-mode sample rate.
SettingsPage {
    id: page
    wiring: true
    title: "I2S Configuration"
    subtitle: "Clock pins and the master clock for I2S outputs and the I2S input. Changes apply at once."

    readonly property var hw: bridge.hardware
    readonly property bool rp2350: hw.rp2350 === true
    readonly property bool anyI2sOutput: {
        // Only the slots in use
        var t = hw.outputTypes || [], used = hw.outputsInUse || []
        for (var i = 0; i < t.length; i++) if (t[i] === 1 && used[i]) return true
        return false
    }
    readonly property bool slaveMode: hw.i2sClockMode === 1
    readonly property bool slaveActive: slaveMode && hw.inputSource === 2
    // 256x would exceed the MCK limit at the rate the device runs at now,
    // which the host or the source may have set (not the stored input rate)
    readonly property bool mck256Blocked: bridge.runningRate >= 96000
    Timer {
        interval: 2000
        repeat: true
        triggeredOnStart: true
        running: page.visible && bridge.connected && Window.visibility !== Window.Minimized
        onTriggered: {
            bridge.refreshRunningRate()
            if (page.slaveActive) bridge.fetchInputLock(0, function (st) { page.detectedRate = st.state === 3 ? st.detectedRate : 0 })
        }
    }
    // What the external master runs at, 0 while not locked
    property int detectedRate: 0
    onSlaveActiveChanged: detectedRate = 0

    property string status: ""
    property bool statusError: false
    function say(text, error) {
        status = text
        statusError = error === true
    }
    function report(code, pin, okText) {
        statusError = code !== 0
        status = code === 0 ? (okText || "") : ctx.statusText(code, pin)
    }
    // The device refuses any pin for a function in this state: say why
    // (macOS pinStateReason)
    function stateReason(key, text) {
        var a = bridge.pinMap && bridge.pinMap.avail ? bridge.pinMap.avail[key] : undefined
        return a && a.stateBlocked ? text : ""
    }

    // macOS: the BCK pin, clock pin mode, slave BCK and MCK setters' messages
    function setBck(pin) {
        var code = bridge.setI2sBckPin(0, pin)
        if (code === 0) say("BCK pin set to GPIO " + pin + ", LRCLK = GPIO " + (pin + 1) + bridge.pinStoredNote(pin, 3, 0))
        else if (code === 4) say("Switch the I2S outputs to S/PDIF or take them out of use before moving their clock pins", true)
        else if (code === 2) {
            var who = []
            for (var p = pin; p <= pin + 1; p++) {
                var o = bridge.pinOwner(p, 3, 0)
                if (o !== "") who.push("GPIO " + p + " is held by " + o)
            }
            say(who.length === 0 ? "GPIO " + pin + " or " + (pin + 1) + " is already in use" : who.join("; "), true)
        } else say("Failed to set BCK pin", true)
    }
    function setClockPinMode(mode) {
        if (mode === hw.clockPinMode) return
        var code = bridge.setI2sClockPinMode(mode), h = bridge.hardware
        if (code === 0) say(mode === 1 ? "Separate clock pins - slave uses GPIO " + h.bckPinSlave + "/" + (h.bckPinSlave + 1)
                                       : "Shared clock pins for master and slave")
        else if (code === 2) say("Slave clock pair GPIO " + h.bckPinSlave + "/" + (h.bckPinSlave + 1) + " conflicts with another function - move it first", true)
        else if (code === 4) say("Switch the I2S outputs to S/PDIF or take them out of use before changing clock pins", true)
        else say("Failed to change clock pins", true)
    }
    function setSlaveBck(pin) {
        var code = bridge.setI2sBckPin(1, pin)
        if (code === 0) say("Slave BCK pin set to GPIO " + pin + ", LRCLK = GPIO " + (pin + 1))
        else if (code === 2) say("GPIO " + pin + " or " + (pin + 1) + " is already in use", true)
        else if (code === 4) say("Can't move the slave clock pins while an I2S output is active", true)
        else if (code === 1) say("GPIO " + pin + " isn't available on this device", true)
        else say("Failed to set slave BCK pin", true)
    }
    function setMck(on) {
        var code = bridge.setMckEnabled(on), pin = bridge.hardware.mckPin
        var who = code === 2 ? bridge.pinOwner(pin, 4, 0) : ""
        if (code === 0) say("Master clock " + (on ? "enabled" : "disabled"))
        else if (code === 2 && who !== "") say("Can't enable the master clock: GPIO " + pin + " is held by " + who, true)
        else say("Failed to " + (on ? "enable" : "disable") + " master clock", true)
    }
    function setMckPin(pin) {
        var code = bridge.setMckPin(pin)
        if (code === 0) say("MCK pin set to GPIO " + pin + bridge.pinStoredNote(pin, 4, 0))
        else if (code === 4) say("Disable MCK before changing its pin", true)
        else if (code === 1) say("GPIO " + pin + " has no clock output", true)
        else say("Failed to set MCK pin", true)
    }

    SettingsSection {
        title: "Bit Clock"
        enabled: bridge.connected

        SettingsPinRow {
            title: "BCK Pin"
            readonly property string reason: page.stateReason("bck:0", "The I2S outputs run on these pins. Switch them to S/PDIF or take them out of use to move the pair.")
            detail: "LRCLK: GPIO " + (page.hw.bckPin + 1) + " (BCK + 1)" + (reason !== "" ? "\n" + reason : "")
            key: "bck:0"
            fn: 3
            fnIndex: 0
            pin: page.hw.bckPin
            onChosen: page.setBck(pin)
        }
        SettingsSegmentedRow {
            title: "Clock Pins"
            detail: page.hw.clockPinMode === 1 ? "Split: separate pins for Master and Slave modes."
                                               : "Unified: Master and Slave modes share pins."
            options: ["Unified", "Split"]
            value: page.hw.clockPinMode === 1 ? 1 : 0
            controlWidth: 168
            onChosen: page.setClockPinMode(index)
        }
        SettingsPinRow {
            title: "Slave BCK Pin"
            detail: page.hw.clockPinMode === 1 ? "LRCLK: GPIO " + (page.hw.bckPinSlave + 1) + " (BCK + 1)"
                                               : "Stored but inactive while clock pins are shared."
            key: "bck:1"
            fn: 3
            fnIndex: 1
            pin: page.hw.bckPinSlave
            onChosen: page.setSlaveBck(pin)
        }
    }

    SettingsSection {
        title: "Master Clock"
        enabled: bridge.connected

        SettingsSwitchRow {
            title: "Master Clock (MCK)"
            detail: page.slaveActive ? "Forced off in I2S slave mode: the external master supplies the clocks."
                                   : "Clock reference for external DACs."
            enabled: !page.slaveActive
            checked: page.hw.mckEnabled === true && !page.slaveActive
            warning: { bridge.pinMap; return bridge.pinStartWarning("mck", 4, 0, page.hw.mckPin) }
            onToggled: page.setMck(checked)
        }
        SettingsPinRow {
            title: "MCK Pin"
            detail: page.stateReason("mck", "Switch the master clock off to change its pin.")
            key: "mck"
            fn: 4
            blocked: page.slaveActive
            pin: page.hw.mckPin
            onChosen: page.setMckPin(pin)
        }
        SettingsChoiceRow {
            title: "MCK Multiplier"
            detail: page.mck256Blocked ? "Locked to 128x at " + (bridge.runningRate / 1000).toFixed(0) + " kHz." : "Use 256x for DACs that need a higher MCK rate."
            enabled: !page.slaveActive && !page.mck256Blocked
            options: [{ text: "128x", value: 0 }, { text: "256x", value: 1 }]
            value: page.hw.mckMultiplier
            onChosen: page.report(bridge.setMckMultiplier(value), undefined, "")
        }
    }

    SettingsSection {
        title: "Input Sample Rate"
        enabled: bridge.connected
        footnote: "Used when DSPi is the clock master for the I2S or ADAT input."
        SettingsChoiceRow {
            title: "Sample Rate"
            detail: page.slaveActive ? "Rate used in master mode. In slave mode the external master sets the rate (detected: "
                                         + (page.detectedRate > 0 ? (page.detectedRate / 1000).toFixed(1) + " kHz" : "-") + ")." : ""
            enabled: !page.slaveActive
            options: [{ text: "44.1 kHz", value: 0 }, { text: "48 kHz", value: 1 }, { text: "96 kHz", value: 2 }]
            value: page.hw.inputRate
            onChosen: bridge.setInputRate(value)
        }
    }

    SettingsStatusLine { text: page.status; error: page.statusError }
}

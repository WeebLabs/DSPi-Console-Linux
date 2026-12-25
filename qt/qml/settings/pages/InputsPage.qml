import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// Input hardware: S/PDIF receivers, the I2S input and the ADAT input.
// Changes apply at once; the board stores them by itself.
SettingsPage {
    id: page
    wiring: true
    title: "Inputs"
    subtitle: "Receivers, pins and clocking for the digital inputs. Select which one plays in the sidebar's Source menu."

    readonly property var hw: bridge.hardware
    readonly property bool rp2350: hw.rp2350 === true
    // S/PDIF inputs this build has (the device's limit) and how many the
    // block holds
    readonly property int spdifLimit: Math.max(1, bridge.pinMap && bridge.pinMap.spdifLimit ? bridge.pinMap.spdifLimit : 4)
    readonly property bool multiSpdif: spdifLimit > 1
    readonly property int spdifCount: multiSpdif ? Math.max(1, Math.min(hw.spdifCount || 1, spdifLimit)) : 1
    readonly property int i2sPairs: Math.max(1, Math.min(4, (hw.i2sChannels || 2) / 2))
    // Stereo pairs the board can take (multichannel I2S is RP2350 only)
    readonly property int i2sMaxPairs: rp2350 ? 4 : 1
    readonly property bool anyI2sOutput: {
        // Only the slots in use
        var t = hw.outputTypes || [], used = hw.outputsInUse || []
        for (var i = 0; i < t.length; i++) if (t[i] === 1 && used[i]) return true
        return false
    }

    // Last outcome, shown under the sections
    property string status: ""
    property bool statusError: false

    // Live lock state of the clocked inputs while they're the source
    readonly property bool watchI2s: hw.i2sClockMode === 1 && hw.inputSource === 2
    readonly property bool watchAdat: rp2350 && hw.inputSource === 3
    property var i2sLock: ({})
    property var adatLock: ({})
    Timer {
        interval: 1000
        repeat: true
        triggeredOnStart: true
        running: page.visible && bridge.connected && (page.watchI2s || page.watchAdat)
        onTriggered: {
            if (page.watchI2s) bridge.fetchInputLock(0, function (st) { page.i2sLock = st })
            if (page.watchAdat) bridge.fetchInputLock(1, function (st) { page.adatLock = st })
        }
    }
    function lockText(st, adat) {
        var names = adat ? ["Inactive", "Acquiring", "Syncing", "Locked", "Relocking"]
                         : ["Inactive", "Acquiring", "Relocking", "Locked"]
        return names[st.state] || "Inactive"
    }
    function lockColor(st, adat) {
        var locked = st.state === 3
        var hunting = adat ? (st.state === 1 || st.state === 2 || st.state === 4) : (st.state === 1 || st.state === 2)
        return isMacOS ? (locked ? MacColors.green : adat ? (st.state === 4 ? MacColors.orange : hunting ? MacColors.yellow : MacColors.gray)
                                           : (st.state === 2 ? MacColors.orange : hunting ? MacColors.yellow : MacColors.gray))
                       : locked ? "#32d74b" : hunting ? "#ff9f0a" : Qt.rgba(1, 1, 1, 0.35)
    }
    function lockDetail(st, adat) {
        if (adat && hw.adatInClockMode !== 1 && st.state !== 3) return "Waiting for a valid ADAT signal on the data pin."
        if (st.state === 3 && st.detectedRate > 0) return "Locked to the external clock at " + (st.detectedRate / 1000).toFixed(1) + " kHz."
        if (st.measuredHz > 0) return "Waiting for the external clock (measured " + (st.measuredHz / 1000).toFixed(1) + " kHz)."
        return "Waiting for the external clock."
    }

    function say(text, error) {
        status = text
        statusError = error === true
    }

    // An input block switch's outcome (macOS handleInputBlockStatus)
    function blockStatus(code, done, what, source, conflict) {
        switch (code) {
        case 0: say(done); break
        case 1: case 2: say("Can't enable " + what + ": " + (conflict || "a pin it needs is in use or invalid"), true); break
        case 4: say("Switch the input source away from " + source + " first", true); break
        case 5: say("The device doesn't support that value", true); break
        default: say("Failed to change " + what, true)
        }
    }

    // Who holds the pins of S/PDIF inputs from..to-1, or two of them sharing
    // a pin (the device checks them as one unit) (macOS spdifClaimConflicts)
    function spdifClaimConflicts(from, to) {
        var pins = [], parts = []
        for (var i = from; i < to; i++) pins.push(hw.spdifRxPins[i])
        for (var n = 0; n < pins.length; n++)
            for (var d = 0; d < n; d++)
                if (pins[d] === pins[n]) {
                    parts.push("GPIO " + pins[n] + " is set on both S/PDIF " + (from + d + 1) + " and " + (from + n + 1))
                    break
                }
        var who = bridge.pinConflict(7 /* S/PDIF RX */, 0, pins)
        if (who !== "") parts.unshift(who)
        return parts.join("; ")
    }

    // The block count (1..N) in one SET: a raise while the block is on claims
    // every new input's pin as one unit; a cut below the input that is
    // playing is refused; while the block is off it is a plain store
    function setSpdifCount(target) {
        var from = spdifCount
        if (target === from) return
        var blockOn = hw.spdifEnabled === true
        var code = bridge.setSpdifRxCount(target)
        var conflict = code === 2 && blockOn && target > from ? spdifClaimConflicts(from, target) : ""
        blockStatus(code, "S/PDIF inputs set to " + target,
                    "S/PDIF " + (target > from ? "inputs " + (from + 1) + "-" + target : "input count"),
                    "S/PDIF " + (target + 1) + " or above", conflict)
    }
    function setSpdifBlock(on) {
        if (on === (hw.spdifEnabled === true)) return
        var count = spdifCount
        var code = bridge.setSpdifRxEnabled(on)
        var conflict = code === 2 && on ? spdifClaimConflicts(0, count) : ""
        blockStatus(code, "S/PDIF input " + (on ? "enabled" : "disabled"), "the S/PDIF input", "S/PDIF", conflict)
    }
    // On reserves the clock pair (when no I2S output already runs it) and the
    // counted data pins as one unit
    function setI2sBlock(on) {
        if (on === (hw.i2sEnabled === true)) return
        var pins = []
        if (!anyI2sOutput) {
            var slave = hw.clockPinMode === 1 && hw.i2sClockMode === 1
            var bck = slave ? hw.bckPinSlave : hw.bckPin
            pins = [bck, bck + 1]
        }
        for (var p = 0; p < i2sPairs; p++) pins.push(hw.i2sRxPins[p])
        var code = bridge.setI2sInputEnabled(on)
        var conflict = code === 2 && on ? bridge.pinConflict(8 /* I2S RX */, 0, pins) : ""
        blockStatus(code, "I2S input " + (on ? "enabled" : "disabled"), "the I2S input", "I2S", conflict)
    }
    function setSpdifPin(index, pin) {
        var code = bridge.setSpdifRxPin(index, pin)
        if (code === 0) {
            var off = !(hw.spdifEnabled === true && index < spdifCount)
            say("S/PDIF " + (index + 1) + " RX pin set to GPIO " + pin + (off ? bridge.pinStoredNote(pin, 7, index) : ""))
        } else if (code === 2) {
            var who = bridge.pinOwner(pin, 7, index)
            say(who !== "" ? "GPIO " + pin + " is already assigned to " + who : "GPIO " + pin + " is already in use", true)
        } else if (code === 1) say("GPIO " + pin + " is not available on this platform", true)
        else say("Failed to set S/PDIF " + (index + 1) + " RX pin", true)
    }

    // ── I2S input (macOS setI2SChannelCount, i2sRaiseConflicts, handleI2SInputStatus) ──
    function i2sStatus(code, label, gpio, pair) {
        if (code === 0) {
            say(gpio !== undefined ? label + " set to GPIO " + gpio + bridge.pinStoredNote(gpio, 8, pair || 0) : label + " updated")
            return
        }
        if (code === 2) {
            var who = gpio !== undefined ? bridge.pinOwner(gpio, 8, pair || 0) : ""
            say(who !== "" ? "GPIO " + gpio + " is already assigned to " + who : "That pin is already in use", true)
        } else if (code === 1) say(gpio !== undefined ? "GPIO " + gpio + " isn't available on this device" : "Invalid " + label, true)
        else if (code === 3) say("Multichannel I2S isn't supported on this device", true)
        else if (code === 4) say("Can't change the bit clock while an I2S output is active", true)
        else say("Failed to set " + label, true)
    }
    function i2sRaiseConflicts(oldCount, newCount) {
        var oldPairs = Math.max(1, Math.floor(oldCount / 2)), newPairs = Math.floor(newCount / 2), out = []
        for (var pair = oldPairs; pair < newPairs; pair++) {
            var pin = hw.i2sRxPins[pair], who = bridge.pinOwner(pin, 8, pair)
            if (who !== "") { out.push("GPIO " + pin + " (pair " + (pair + 1) + ") is used by " + who); continue }
            for (var other = oldPairs; other < pair; other++)
                if (hw.i2sRxPins[other] === pin) {
                    out.push("GPIO " + pin + " is set on both Serial Data " + (other + 1) + " and " + (pair + 1))
                    break
                }
        }
        return out
    }
    function setI2sChannels(count) {
        var oldCount = hw.i2sChannels || 2
        if (count === oldCount) return
        var code = bridge.setI2sInputChannels(count)
        if (code === 0) say("I2S input set to " + count + " channels (" + count / 2 + " pair" + (count / 2 === 1 ? "" : "s") + ")")
        else if (code === 2 && count > oldCount) {
            var c = i2sRaiseConflicts(oldCount, count)
            if (c.length === 0)
                say("Can't switch to " + count + " channels: a required data pin is already in use. Reassign the new pairs' pins, then try again.", true)
            else
                say("Can't switch to " + count + " channels - " + c.join("; ") + ". Reassign " + (c.length === 1 ? "it" : "them") + ", then try again.", true)
        } else i2sStatus(code, "channel count")
    }

    // ── ADAT input (macOS handleAdatInputStatus) ──
    function adatInStatus(code, label, gpio) {
        if (code === 0) {
            if (label === "pin")
                say(gpio !== undefined ? "ADAT input pin set to GPIO " + gpio + (hw.adatInEnabled ? "" : bridge.pinStoredNote(gpio, 6, 0))
                                       : "ADAT input pin cleared")
            else if (label === "enabled") say("ADAT input enabled")
            else if (label === "disabled") say("ADAT input disabled")
            else say("ADAT input " + label + " updated")
            return
        }
        if (code === 2) {
            if (label === "disabled") { say("Switch to another input source before disabling ADAT input", true); return }
            var g = gpio !== undefined ? gpio : (label === "enabled" ? hw.adatInPin : undefined)
            var who = g !== undefined ? bridge.pinOwner(g, 6, 0) : ""
            say(who !== "" ? "GPIO " + g + " is already assigned to " + who : "That pin is already in use", true)
        } else if (code === 1) {
            say(label === "enabled" ? "Assign a valid data pin before enabling ADAT input"
                                    : gpio !== undefined ? "GPIO " + gpio + " isn't available on this device" : "Invalid ADAT input pin", true)
        } else if (code === 3) say("ADAT input isn't supported on this device", true)
        else say("Failed to set ADAT input " + label, true)
    }

    component LockRow: SettingsRow {
        id: lockRow
        property var lockState: ({})
        property bool adat: false
        title: "Lock Status"
        detail: page.lockDetail(lockState, adat)
        Row {
            spacing: 6
            Rectangle {
                width: 8; height: 8; radius: 4
                anchors.verticalCenter: parent.verticalCenter
                color: page.lockColor(lockRow.lockState, lockRow.adat)
            }
            Text {
                textFormat: Text.PlainText
                text: page.lockText(lockRow.lockState, lockRow.adat)
                font.pixelSize: 13
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.75)
            }
        }
    }

    // ── S/PDIF ──
    SettingsSection {
        title: "S/PDIF Input"
        enabled: bridge.connected
        footnote: "Up to four S/PDIF inputs share one receiver; the Source menu picks which one plays."

        SettingsSwitchRow {
            title: "Enable S/PDIF Input"
            detail: "While on, every input below holds its GPIO, so switching between sources never fails on a pin clash. Turn off to free the pins for other functions."
            checked: page.hw.spdifEnabled === true
            onToggled: page.setSpdifBlock(checked)
        }
        SettingsSegmentedRow {
            visible: page.multiSpdif
            title: "Instances"
            detail: page.spdifCount + (page.spdifCount === 1 ? " selectable input" : " selectable inputs") + " sharing one receiver"
            options: ["1", "2", "3", "4"].slice(0, page.spdifLimit)
            value: page.spdifCount - 1
            controlWidth: 50 * page.spdifLimit
            onChosen: page.setSpdifCount(index + 1)
        }
        Repeater {
            model: page.spdifCount
            SettingsPinRow {
                readonly property int pinNow: page.hw.spdifRxPins ? page.hw.spdifRxPins[index] : 0xFF
                title: page.multiSpdif ? "S/PDIF " + (index + 1) : "SPDIF RX"
                detail: page.multiSpdif ? "GPIO pin for S/PDIF input " + (index + 1) + " (TOSLINK RX module or comparator)."
                                        : "GPIO pin for incoming S/PDIF signal from a TOSLINK RX module or comparator."
                warning: { bridge.pinMap; return bridge.pinStartWarning("spdif:" + index, 7, index, pinNow) }
                key: "spdif:" + index
                fn: 7
                fnIndex: index
                pin: pinNow
                onChosen: page.setSpdifPin(index, pin)
            }
        }
        SettingsSwitchRow {
            title: "LG Sound Sync"
            detail: "Decode an LG TV's TOSLINK volume and mute and apply them as the user volume, so the TV remote controls the volume. Stored on the board."
            checked: page.hw.lgEnabled === true
            onToggled: bridge.setLgSoundSync(checked)
        }
    }

    // ── AC-3 / DTS decoding (macOS bitstreamDecodeSection) ──
    // RP2040 only detects and mutes, so it shows the stream alone
    readonly property var dec: bridge.decode
    onVisibleChanged: if (visible && dec.supported) bridge.refreshBitstreamStatus()
    SettingsSection {
        visible: page.dec.supported === true
        title: "AC-3 / DTS Decoding"
        icon: "hifispeaker2"
        enabled: bridge.connected
        footnote: page.dec.capable
                  ? "Decoding adds a delay inherent to each format: 32 ms for AC-3 and 16 ms for DTS. Output latency below 4 ms runs as 4 ms while decoding."
                  : "This device detects AC-3 and DTS on the S/PDIF input and mutes them so they never play as noise. Decoding needs an RP2350 device."

        SettingsRow {
            title: "Stream"
            icon: "wave-search"
            detail: page.dec.detail || ""
            Row {
                spacing: 6
                Rectangle {
                    width: 6; height: 6; radius: 3
                    anchors.verticalCenter: parent.verticalCenter
                    color: page.dec.isDecoding ? (isMacOS ? MacColors.green : "#32d74b")
                         : page.dec.muted ? (isMacOS ? MacColors.orange : "#ff9f0a")
                         : (isMacOS ? MacColors.gray : Qt.rgba(1, 1, 1, 0.35))
                }
                Text {
                    textFormat: Text.PlainText
                    text: page.dec.badge || "PCM"
                    font.pixelSize: 13
                    color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.75)
                }
            }
        }
        SettingsSwitchRow {
            visible: page.dec.capable === true
            title: "Decode AC-3 and DTS"
            icon: "power"
            detail: "Decodes AC-3 and DTS to six channels: L, R, C, LFE, Ls, Rs. When off, these streams are muted."
            checked: page.dec.enabled === true
            onToggled: bridge.setDecodeConfig(checked, page.dec.drc, page.dec.dialnorm)
        }
        // Off, Half, Full in that order (DRC wire values 0, 2, 1)
        SettingsSegmentedRow {
            visible: page.dec.capable === true
            enabled: page.dec.enabled === true
            title: "Dynamic Range Control"
            icon: "dial"
            detail: "AC-3 only. Applies the stream's built-in compression. Off keeps full dynamic range."
            options: ["Off", "Half", "Full"]
            value: [0, 2, 1].indexOf(page.dec.drc)
            controlWidth: 156
            onChosen: bridge.setDecodeConfig(page.dec.enabled, [0, 2, 1][index], page.dec.dialnorm)
        }
        SettingsSegmentedRow {
            visible: page.dec.capable === true
            enabled: page.dec.enabled === true
            title: "Dialogue Normalisation"
            icon: "bubble"
            detail: "Apply levels dialogue across programmes, like an AV receiver. Ignore plays the stream as coded."
            options: ["Ignore", "Apply"]
            value: page.dec.dialnorm === 1 ? 1 : 0
            controlWidth: 120
            onChosen: bridge.setDecodeConfig(page.dec.enabled, page.dec.drc, index)
        }
    }

    // ── I2S ──
    SettingsSection {
        title: "I2S Input"
        enabled: bridge.connected
        footnote: "The bit clock pins and the master-mode sample rate are set in I2S Configuration."

        SettingsSwitchRow {
            title: "Enable I2S Input"
            detail: "While on, the bit clock pair and the data pins below are reserved for the I2S input, so it can be selected without a pin clash. The clocks start only when I2S is the input source."
            checked: page.hw.i2sEnabled === true
            onToggled: page.setI2sBlock(checked)
        }
        SettingsSegmentedRow {
            title: "Clock Mode"
            detail: "Master: DSPi drives BCK/LRCLK. Slave: an external master drives the clocks and the rate is auto-detected."
            options: ["Master", "Slave"]
            value: page.hw.i2sClockMode === 1 ? 1 : 0
            controlWidth: 168
            onChosen: {
                if (index === page.hw.i2sClockMode) return
                if (page.anyI2sOutput) { clockModeDialog.pending = index; clockModeDialog.open() }
                else bridge.setI2sClockMode(index)
            }
        }
        LockRow {
            visible: page.watchI2s
            lockState: page.i2sLock
        }
        SettingsSegmentedRow {
            visible: page.rp2350
            title: "Channels"
            detail: page.i2sPairs + (page.i2sPairs === 1 ? " stereo pair" : " stereo pairs") + " of 24-bit audio, sample-aligned"
            options: ["2", "4", "6", "8"]
            value: page.i2sPairs - 1
            controlWidth: 200
            onChosen: page.setI2sChannels((index + 1) * 2)
        }
        SettingsValueRow {
            visible: !page.rp2350
            title: "Channels"
            detail: "One stereo pair of 24-bit audio"
            value: "2"
        }
        Repeater {
            model: page.i2sPairs
            SettingsPinRow {
                readonly property int pinNow: page.hw.i2sRxPins ? page.hw.i2sRxPins[index] : 0xFF
                title: page.i2sPairs > 1 ? "Serial Data " + (index + 1) : "Serial Data"
                detail: "GPIO data pin for input channels " + (index * 2 + 1) + "-" + (index * 2 + 2) + "."
                warning: { bridge.pinMap; return bridge.pinStartWarning("i2s:" + index, 8, index, pinNow) }
                key: "i2s:" + index
                fn: 8
                fnIndex: index
                pin: pinNow
                onChosen: page.i2sStatus(bridge.setI2sRxPin(index, pin), "Serial Data " + (index + 1), pin, index)
            }
        }
        // The parked pins of the pairs not in use, editable too, so a channel
        // count raise refused for a clash can be fixed first (macOS
        // "Unused pairs" disclosure)
        SettingsRow {
            id: unusedPairs
            property bool expanded: false
            visible: page.i2sMaxPairs > page.i2sPairs
            title: "Unused pairs"
            titleColor: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)
            clickable: true
            onActivated: expanded = !expanded
            Icon {
                name: unusedPairs.expanded ? "chev-up" : "chev-down"
                size: 14
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
        }
        Repeater {
            model: unusedPairs.expanded && unusedPairs.visible ? page.i2sMaxPairs - page.i2sPairs : 0
            SettingsPinRow {
                readonly property int pair: page.i2sPairs + index
                title: "Serial Data " + (pair + 1)
                detail: "Parked data pin for input channels " + (pair * 2 + 1) + "-" + (pair * 2 + 2) + "."
                key: "i2s:" + pair
                fn: 8
                fnIndex: pair
                pin: page.hw.i2sRxPins ? page.hw.i2sRxPins[pair] : 0xFF
                onChosen: page.i2sStatus(bridge.setI2sRxPin(pair, pin), "Serial Data " + (pair + 1), pin, pair)
            }
        }
    }

    // ── ADAT (RP2350) ──
    SettingsSection {
        visible: page.rp2350
        title: "ADAT Input"
        enabled: bridge.connected
        footnote: "Wire an optical receiver's data output to the pin above (an ADA8200 or similar sends 8 channels)."

        SettingsSwitchRow {
            title: "Enable ADAT Input"
            detail: "Receive 8 channels of 24-bit audio (44.1/48 kHz). Assign a data pin below, then select ADAT as the input source."
            warning: { bridge.pinMap; return page.hw.adatInPin === 0xFF ? "" : bridge.pinStartWarning("adatRx", 6, 0, page.hw.adatInPin) }
            enabled: page.hw.adatInPin !== 0xFF || page.hw.adatInEnabled
            checked: page.hw.adatInEnabled === true
            onToggled: page.adatInStatus(bridge.setAdatInputEnabled(checked), checked ? "enabled" : "disabled",
                                         page.hw.adatInPin === 0xFF ? undefined : page.hw.adatInPin)
        }
        SettingsPinRow {
            title: "Serial Data"
            detail: "No default: assign a spare pin. It may match the ADAT output pin for a loopback self-test."
            key: "adatRx"
            fn: 6
            pin: page.hw.adatInPin
            onChosen: page.adatInStatus(bridge.setAdatInputPin(pin), "pin", pin)
        }
        SettingsSegmentedRow {
            title: "Clock Mode"
            detail: "Master runs the input at the rate set in I2S Configuration; Slave follows the ADAT stream's clock."
            options: ["Master", "Slave"]
            value: page.hw.adatInClockMode === 1 ? 1 : 0
            controlWidth: 168
            onChosen: if (index !== page.hw.adatInClockMode) page.adatInStatus(bridge.setAdatInputClockMode(index), "clock mode")
        }
        // A master-mode ADAT input with nothing driving the far end's clock
        SettingsButtonRow {
            visible: page.hw.adatInEnabled && page.hw.adatInClockMode === 0 && !page.hw.adatOutEnabled
            title: "Clock is free-running"
            titleColor: isMacOS ? MacColors.label : "#ff9f0a"
            detail: "In master mode the device sending ADAT must lock to DSPi's clock, which only the ADAT output provides. Turn it on, or switch to Slave above."
            buttonText: "Enable ADAT Output"
            onClicked: {
                // macOS handleAdatStatus for the enable
                var code = bridge.setAdatOutEnabled(true), pin = page.hw.adatOutPin
                if (code === 0) page.say("ADAT output enabled")
                else if (code === 2) {
                    var who = bridge.pinOwner(pin, 5, 0)
                    page.say(who !== "" ? "GPIO " + pin + " is already assigned to " + who : "That pin is already in use", true)
                } else if (code === 1) page.say("GPIO " + pin + " isn't available on this device", true)
                else if (code === 3) page.say("ADAT output isn't supported on this device", true)
                else page.say("Failed to enable ADAT output", true)
            }
        }
        LockRow {
            visible: page.watchAdat
            lockState: page.adatLock
            adat: true
        }
    }

    // ── Bluetooth input (a board with a radio; macOS after ADAT). Firmware
    //    without its settings gets a note to update instead. ──
    Loader {
        width: parent ? parent.width : 400
        active: bridge.bluetoothSupported || bridge.bluetoothNeedsUpdate
        visible: active
        sourceComponent: BluetoothInputSection {}
    }
    // ── AirPlay and VBAN, on firmware that has them ──
    Loader {
        width: parent ? parent.width : 400
        active: bridge.bluetoothSupported && !!wifi.inputs.wifi && wifi.inputs.wifi.shown === true
        visible: active
        sourceComponent: WiFiInputsSection {}
    }

    // ── Source names (macOS "Source Names", last on the page) ──
    SettingsSection {
        visible: bridge.sourceNamesSupported
        title: "Source Names"
        icon: "pencil"
        enabled: bridge.connected
        footnote: "Shown in the sidebar, on the front panel and on every connected computer. An empty name uses the built-in one."
        Repeater {
            model: bridge.allInputSources
            SettingsRow {
                title: modelData.builtIn
                detail: modelData.detail
                icon: modelData.icon
                NameField {
                    name: bridge.sourceNames[modelData.id] || ""
                    clearHelp: "Use the built-in name"
                    onCommitted: bridge.setSourceName(modelData.id, name)
                }
            }
        }
    }

    // Outcome of the last change
    SettingsStatusLine { text: page.status; error: page.statusError }

    AppDialog {
        id: clockModeDialog
        property int pending: 0
        icon: "warning"
        iconTint: isMacOS ? MacColors.yellow : "#ff453a"
        title: "Change I2S clock mode?"
        message: "One or more I2S outputs are active. Switching between Master and Slave modes may cause sustained loud noises to be emitted by the connected I2S DAC if wiring has not been adjusted."
        buttons: [
            { key: "cancel", text: "Cancel" },
            { key: "change", text: "Change Clock Mode", role: "destructive" }
        ]
        onChosen: if (key === "change") bridge.setI2sClockMode(pending)
    }
}

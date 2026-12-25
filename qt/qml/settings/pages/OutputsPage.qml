import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// Output hardware: the main outputs' switch and count, each slot's type and
// pin, and the ADAT optical output.
SettingsPage {
    id: page
    title: "Outputs"
    wiring: true
    subtitle: "Which physical outputs run, and the type and GPIO pin of each. Changes apply at once."

    readonly property var hw: bridge.hardware
    readonly property bool rp2350: hw.rp2350 === true
    readonly property int slots: hw.numPinOutputs || 0

    property string status: ""
    property bool statusError: false
    function say(text, error) {
        status = text
        statusError = error === true
    }
    function outputName(i) { return "Output " + (i + 1) }
    readonly property var typeNames: ["S/PDIF", "I2S", "PWM"]
    readonly property var levelNames: ["Low", "Medium", "High"]
    readonly property bool anyPwm: {
        var t = hw.outputTypes || []
        for (var i = 0; i < t.length; i++) if (t[i] === 2) return true
        return false
    }

    // ── Slot changes (macOS outputTypeBinding, setPinForOutput, setPwmLeftPin,
    // pwmLevelMenu, resetToDefaults) ──
    function setType(slot, kind) {
        var name = outputName(slot)
        var code = bridge.setOutputType(slot, kind)
        var h = bridge.hardware, conflict = ""
        // Starting the clocks or a PWM pair is pin-checked: name who holds the pins
        if (code === 2 && kind === 2) {
            conflict = bridge.pinConflict(13 /* PWM out */, slot, [h.outputPins[slot], h.outputPinsR[slot]])
        } else if (code === 2) {
            var slave = h.clockPinMode === 1 && h.i2sClockMode === 1
            var bck = slave ? h.bckPinSlave : h.bckPin
            conflict = bridge.pinConflict(3 /* I2S clock */, slave ? 1 : 0, [bck, bck + 1])
        }
        if (code === 0) say(name + " set to " + typeNames[kind])
        else if (code === 2 && kind === 2)
            say("Can't switch " + name + " to PWM: " + (conflict || "its pin pair is in use or on a PWM slice the device reserves")
                + ". Move its pin to a free pair first.", true)
        else if (code === 2) say("Can't switch " + name + " to I2S: " + (conflict || "its clock pins are in use"), true)
        else if (code === 1 && kind === 2) say("Can't switch " + name + " to PWM: its two pins are not one PWM slice", true)
        else if (code === 4 && kind === 2)
            say("Can't switch " + name + " to PWM: set the output latency to 3 ms or more in Settings first, at a sample rate PWM supports", true)
        else if (code === 254) say(name + " type not changed: available over USB only", true)
        else say("Failed to change " + name + " type", true)
    }
    // A slot not in use stores a pin another function holds
    function heldNote(slot, pins, fn) {
        if (hw.outputsInUse && hw.outputsInUse[slot]) return ""
        for (var i = 0; i < pins.length; i++) {
            var note = bridge.pinStoredNote(pins[i], fn, slot)
            if (note !== "") return note
        }
        return ""
    }
    // A slot's data pin, through the routine that swaps through a free pin
    // and parks a PWM slot on S/PDIF while its pair moves
    function setPin(slot, pin) {
        var pins = []
        for (var i = 0; i < slots; i++) pins.push(i === slot ? pin : 255)
        bridge.moveOutputPins(pins, false, function (r) {
            if (r.problems.length > 0) say(r.problems.join(". "), true)
            else if (r.notes.length > 0) say(r.notes[0])
            else say(outputName(slot) + " reassigned to GPIO " + pin + heldNote(slot, [pin], 1 /* output */))
        })
    }
    // A PWM slot's left pin in one SET: the device checks the pair as a unit
    // and moves the right pin to the new pin's partner
    function setPwmLeftPin(slot, pin) {
        var name = outputName(slot)
        var code = bridge.setOutputPin(slot, pin)
        var conflict = code === 2 ? bridge.pinConflict(13 /* PWM out */, slot, [pin, pin ^ 1]) : ""
        if (code === 0) say(name + " PWM pins set to GPIO " + pin + "/" + (pin ^ 1) + heldNote(slot, [pin, pin ^ 1], 13 /* PWM out */))
        else if (code === 2) say("Can't move " + name + " to GPIO " + pin + ": " + (conflict || "its PWM pair is in use"), true)
        else if (code === 1) say("GPIO " + pin + " has no free PWM partner for " + name, true)
        else if (code === 254) say(name + " pins not changed: available over USB only", true)
        else if (code === 255) say(name + " pins not changed: the device did not answer", true)
        else say("Failed to set " + name + " pin", true)
    }
    function setLevel(slot, level) {
        bridge.setPwmLevel(slot, level)
        say(outputName(slot) + " PWM Quality set to " + levelNames[level])
    }
    function resetPins() {
        var pins = []
        for (var i = 0; i < slots; i++) pins.push([6, 7, 8, 9][i])
        bridge.moveOutputPins(pins, true, function (r) {
            if (r.problems.length === 0) say("All pins reset to defaults")
            else say("Could not reset every pin: " + r.problems.join(". "), true)
        })
    }
    // macOS handleAdatStatus
    function adatStatus(code, label, gpio) {
        if (code === 0) {
            if (label === "pin")
                say("ADAT data pin set to GPIO " + gpio + (hw.adatOutEnabled ? "" : bridge.pinStoredNote(gpio, 5 /* ADAT TX */, 0)))
            else say("ADAT output " + label)
            return
        }
        if (code === 2) {
            var g = gpio !== undefined ? gpio : (label === "enabled" ? hw.adatOutPin : undefined)
            var who = g !== undefined ? bridge.pinOwner(g, 5, 0) : ""
            say(who !== "" ? "GPIO " + g + " is already assigned to " + who : "That pin is already in use", true)
        } else if (code === 1) say(gpio !== undefined ? "GPIO " + gpio + " isn't available on this device" : "Invalid ADAT pin", true)
        else if (code === 3) say("ADAT output isn't supported on this device", true)
        else if (code === 254) say("ADAT " + label + " not changed: available over USB only", true)
        else say(label === "pin" ? "Failed to set ADAT pin" : "Failed to " + (label === "enabled" ? "enable" : "disable") + " ADAT output", true)
    }

    // ADAT output state while the page shows it
    property var adatState: ({})
    Timer {
        interval: 2000
        repeat: true
        triggeredOnStart: true
        running: page.visible && bridge.connected && page.rp2350 && page.hw.adatOutEnabled === true
        onTriggered: bridge.fetchAdatOutStatus(function (st) { page.adatState = st })
    }

    // ── The main outputs' switch and count (macOS mainOutputsSection) ──
    readonly property bool blockOn: hw.outputsOn !== false
    readonly property int blockCount: hw.outputCount || slots
    readonly property bool blockPending: hw.outputsSwitching === true || hw.outputCountChanging === true
    readonly property bool switchWiredOnly: bridge.deviceLink !== "usb" && wifi.refusedOverWifi(0x0417, true)
    readonly property bool countWiredOnly: bridge.deviceLink !== "usb" && wifi.refusedOverWifi(0x0416, true)
    readonly property bool pinsWiredOnly: bridge.deviceLink !== "usb" && wifi.refusedOverWifi(0x0411, true)
    // What would stop the counted slots from starting while the switch is off
    readonly property var startProblems: { bridge.pinMap; hw; return blockOn ? [] : deviceSaving.outputStartProblems(true, blockCount) }
    readonly property var nothingPlays: { hw; return blockOn ? ({ text: "", silent: false }) : deviceSaving.nothingPlays(bridge.runningRate) }
    // Why the count cannot go up from here, for the first count that would be refused
    readonly property string raiseLimit: {
        bridge.pinMap; hw
        for (var n = blockCount + 1; blockOn && n <= slots; n++) {
            var p = deviceSaving.outputStartProblems(true, n)
            if (p.length > 0) return "Can't raise to " + n + ": " + p[0].text + "."
        }
        return ""
    }
    // The rate decides whether ADAT alone plays
    Timer {
        interval: 2000
        repeat: true
        triggeredOnStart: true
        running: page.visible && bridge.connected && !page.blockOn
        onTriggered: bridge.refreshRunningRate()
    }
    // The device answers at once and makes the change a moment later
    property string settledText: ""
    function blockAnswer(status, done, on, count, enabling) {
        if (status === 0) { settledText = done; return }
        settledText = ""
        say(deviceSaving.outputRefusalText(status, on, count, enabling), true)
    }
    Connections {
        target: deviceSaving
        function onOutputsSettled(landed) {
            if (page.settledText === "") return
            if (landed) page.say(page.settledText)
            else page.say("The device accepted the change but has not made it yet", true)
            page.settledText = ""
        }
    }

    SettingsSection {
        title: "Main Outputs"
        icon: "grid-2x2"
        enabled: bridge.connected
        footnote: "Wire each output to the GPIO shown. The mixer, filters and meters keep working on every channel, whether or not its output is in use."
                  + (page.anyPwm ? "\n\n" + page.pwmNote : "")

        SettingsSwitchRow {
            visible: page.hw.hasOutputSwitch === true
            icon: "power"
            title: "Enable Main Outputs"
            detail: "While on, the outputs below run and hold their GPIO pins. Turn off to stop them all and free the pins for ADAT or other functions. Each output keeps its settings."
                    + (page.nothingPlays.text !== "" && !page.nothingPlays.silent ? "\n" + page.nothingPlays.text : "")
            warning: {
                var w = page.nothingPlays.silent ? [page.nothingPlays.text] : []
                for (var i = 0; i < page.startProblems.length; i++)
                    if (page.startProblems[i].slot < 0) w.push("Can't start: " + page.startProblems[i].text)
                return w.join("\n")
            }
            busy: page.hw.outputsSwitching === true
            enabled: !page.blockPending && !page.switchWiredOnly
            checked: page.blockOn
            onToggled: page.blockAnswer(deviceSaving.setOutputsEnabled(checked), "Main outputs " + (checked ? "enabled" : "disabled"), checked, page.blockCount, checked)
        }
        SettingsSegmentedRow {
            visible: page.slots > 1
            icon: "sliders"
            title: "Outputs"
            detail: page.blockCount + " of " + page.slots + " stereo outputs " + (page.blockOn ? "in use, sample-aligned" : "in use once enabled")
                    + (page.raiseLimit !== "" ? "\n" + page.raiseLimit : "")
            busy: page.hw.outputCountChanging === true
            enabled: !page.blockPending && !page.countWiredOnly
            controlWidth: 46 * page.slots
            options: { var o = []; for (var i = 1; i <= page.slots; i++) o.push(String(i)); return o }
            value: page.blockCount - 1
            onChosen: if (index !== value) page.blockAnswer(deviceSaving.setOutputCount(index + 1), "Main outputs set to " + (index + 1), page.blockOn, index + 1, false)
        }
        Repeater {
            model: page.slots
            SlotRow { slot: index; visible: index < page.blockCount }
        }
        // The slots past the count, folded away but still editable, so a raise
        // refused for a pin clash can be fixed first (macOS unusedGroup)
        SettingsRow {
            id: unusedOutputs
            property bool expanded: false
            visible: page.blockCount < page.slots
            title: "Unused outputs"
            titleColor: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)
            clickable: true
            onActivated: expanded = !expanded
            Icon {
                name: unusedOutputs.expanded ? "chev-up" : "chev-down"
                size: 14
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
        }
        Repeater {
            model: page.slots
            SlotRow { slot: index; visible: unusedOutputs.expanded && index >= page.blockCount }
        }
        SettingsButtonRow {
            visible: !isMacOS
            title: "Reset Pins"
            detail: "Sets every output pin back to its default. Output types are unchanged."
            buttonText: "Reset"
            enabled: !page.pinsWiredOnly
            onClicked: page.resetPins()
        }
    }

    SettingsSection {
        visible: !isMacOS && page.rp2350
        title: "ADAT Output"
        enabled: bridge.connected
        footnote: "ADAT runs at 44.1 and 48 kHz and pauses above that."

        SettingsSwitchRow {
            title: "Enable ADAT"
            detail: "Stream all 8 output channels as one optical ADAT lightpipe (44.1/48 kHz, 24-bit). Runs alongside the existing outputs; drive a TOSLINK transmitter from the data pin."
            warning: { bridge.pinMap; return bridge.pinStartWarning("adatTx", 5, 0, page.hw.adatOutPin) }
            checked: page.hw.adatOutEnabled === true
            onToggled: page.adatStatus(bridge.setAdatOutEnabled(checked), checked ? "enabled" : "disabled", page.hw.adatOutPin)
        }
        SettingsPinRow {
            title: "Serial Data"
            detail: "GPIO driving the ADAT optical output. Default GPIO 12."
            key: "adatTx"
            fn: 5
            pin: page.hw.adatOutPin
            onChosen: page.adatStatus(bridge.setAdatOutPin(pin), "pin", pin)
        }
        SettingsValueRow {
            visible: page.hw.adatOutEnabled === true
            title: "State"
            value: page.adatState.active ? "Streaming"
                 : page.adatState.rateOk === false ? "Suspended (rate above 48 kHz)" : "Enabled"
        }
    }

    SettingsStatusLine { visible: !isMacOS && page.status !== ""; text: page.status; error: page.statusError }

    // ── macOS: the native Outputs page (DSPi_ConsoleApp.swift:8868) ──
    Loader {
        active: isMacOS
        visible: isMacOS
        width: parent.width
        sourceComponent: Column {
            spacing: 11

            SettingsSection {
                visible: page.rp2350
                title: "Bulk Output"
                icon: "fibre"
                iconSize: 24
                enabled: bridge.connected
                SettingsSwitchRow {
                    icon: "fibre"
                    extraPadding: 4
                    title: "Enable ADAT"
                    detail: "Stream all 8 output channels as one optical ADAT lightpipe (44.1/48 kHz, 24-bit). Runs alongside the existing outputs; drive a TOSLINK transmitter from the data pin."
                    warning: { bridge.pinMap; return bridge.pinStartWarning("adatTx", 5, 0, page.hw.adatOutPin) }
                    checked: page.hw.adatOutEnabled === true
                    onToggled: page.adatStatus(bridge.setAdatOutEnabled(checked), checked ? "enabled" : "disabled", page.hw.adatOutPin)
                }
                SettingsPinRow {
                    icon: "connector"
                    title: "Serial Data"
                    detail: "GPIO driving the ADAT optical output. Default GPIO 12."
                    key: "adatTx"
                    fn: 5
                    pin: page.hw.adatOutPin
                    onChosen: page.adatStatus(bridge.setAdatOutPin(pin), "pin", pin)
                }
            }

            // Status on the left, Reset Pins on the right, in a card of its own
            SettingsSection {
                Item {
                    width: parent.width
                    height: 35
                    Row {
                        x: 10
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 6
                        visible: page.status !== ""
                        Icon {
                            anchors.verticalCenter: parent.verticalCenter
                            name: page.statusError ? "warning" : "check-circle"
                            size: 12
                            color: page.statusError ? MacColors.orange : MacColors.green
                        }
                        Text {
                            textFormat: Text.PlainText
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.min(implicitWidth, parent.parent.width - resetText.width - 46)
                            elide: Text.ElideRight
                            text: page.status
                            font.pixelSize: 10
                            color: page.statusError ? MacColors.orange : MacColors.secondaryLabel
                        }
                    }
                    Text {
                        id: resetText
                        anchors.right: parent.right
                        anchors.rightMargin: 10
                        anchors.verticalCenter: parent.verticalCenter
                        text: "Reset Pins"
                        font.pixelSize: 13
                        color: bridge.connected ? MacColors.accent : MacColors.opacity(MacColors.secondaryLabel, 0.5)
                        MouseArea {
                            anchors.fill: parent
                            anchors.margins: -4
                            enabled: bridge.connected && !page.pinsWiredOnly
                            onClicked: page.resetPins()
                        }
                    }
                }
            }
        }
    }

    // One output: what it carries or why it does not run, its type and pins
    // (macOS outputRow)
    component SlotRow: SettingsRow {
        id: slotRow
        property int slot: 0
        readonly property int kind: page.hw.outputTypes ? page.hw.outputTypes[slot] : 0
        readonly property var pins: kind === 2 ? [page.hw.outputPins[slot], page.hw.outputPinsR[slot]] : [page.hw.outputPins ? page.hw.outputPins[slot] : 0xFF]
        icon: "connector"
        title: page.outputName(slot)
        warning: {
            for (var i = 0; i < page.startProblems.length; i++)
                if (page.startProblems[i].slot === slot) return "Can't start: " + page.startProblems[i].text
            return ""
        }
        detail: {
            bridge.pinMap
            var runs = !page.hw.outputsRunning || page.hw.outputsRunning[slot] === true
            var wanted = page.blockOn && slot < page.blockCount
            if (wanted !== runs) return runs ? "Stopping" : "Starting"
            if (runs) return "Channels " + (slot * 2 + 1) + "-" + (slot * 2 + 2)
            if (warning !== "") return "Not running"
            var held = []
            for (var i = 0; i < pins.length; i++) {
                var who = bridge.pinOwner(pins[i], 1 /* output */, slot)
                if (who !== "") held.push("GPIO " + pins[i] + " is held by " + who)
            }
            return held.length > 0 ? "Not running. " + held.join("; ") : "Not running, " + (kind === 2 ? "pins" : "pin") + " free"
        }
        Row {
            spacing: 8
            PwmLevelMenu {
                visible: slotRow.kind === 2
                anchors.verticalCenter: parent.verticalCenter
                slot: slotRow.slot
            }
            StyledComboBox {
                macForm: true
                width: isMacOS ? implicitWidth : 92
                anchors.verticalCenter: parent.verticalCenter
                model: page.typeNames
                currentIndex: slotRow.kind
                onActivated: if (index !== slotRow.kind) page.setType(slotRow.slot, index)
            }
            SlotPinPicker {
                anchors.verticalCenter: parent.verticalCenter
                slot: slotRow.slot
                kind: slotRow.kind
            }
        }
    }

    readonly property string pwmNote: "A PWM output uses two GPIO pins that sit next to each other, one for each channel. The pin menu lists them as left / right, so \"GPIO 8/9\" puts the left channel on GPIO 8 and the right channel on GPIO 9. PWM needs an output latency of 3 ms or more. Low quality suits subwoofers. Medium and High give lower noise and distortion and use more CPU."

    // A PWM slot's quality: a quiet borderless menu beside the type, so the
    // row's primary controls keep the visual weight (macOS pwmLevelMenu)
    component PwmLevelMenu: StyledComboBox {
        property int slot: 0
        readonly property int level: page.hw.pwmLevels ? page.hw.pwmLevels[slot] : 2
        borderless: true
        model: page.levelNames
        currentIndex: level
        faceText: page.levelNames[level] + " Quality"
        onActivated: if (index !== level) page.setLevel(slot, index)
        ToolTip.visible: hovered
        ToolTip.delay: 600
        ToolTip.text: "PWM quality. Higher levels lower in-band noise and distortion at more CPU cost."
    }

    // A slot's pin. A PWM pair is one choice: the left pin's slice partner
    // (pin ^ 1) is the only legal right pin, and a left-pin SET moves it
    // there, so the menu lists pairs; the face shows the actual right pin
    // (macOS pinControl)
    component SlotPinPicker: PinPicker {
        property int slot: 0
        property int kind: 0
        readonly property bool pwm: kind === 2
        readonly property int rightPin: page.hw.outputPinsR ? page.hw.outputPinsR[slot] : 0xFF
        // Sized for the longest face ("GPIO 28/29") so every slot's menu is one width
        width: isMacOS ? 112 : 120
        key: (pwm ? "pwm:" : "output:") + slot
        fn: pwm ? 13 : 1
        fnIndex: slot
        pin: page.hw.outputPins ? page.hw.outputPins[slot] : 0xFF
        faceTitle: pwm ? function (p) { return "GPIO " + p + "/" + rightPin } : null
        rowTitle: pwm ? function (p) { return "GPIO " + p + "/" + (p ^ 1) } : null
        onPicked: pwm ? page.setPwmLeftPin(slot, pin) : page.setPin(slot, pin)
        ToolTip.visible: hovered && (unavailableReason !== "" || pwm)
        ToolTip.text: unavailableReason !== "" ? unavailableReason : "Left channel pin / right channel pin."
    }
}

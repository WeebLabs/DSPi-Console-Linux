import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// Output hardware: each slot's type and pin, and the ADAT optical output.
SettingsPage {
    id: page
    title: "Outputs"
    subtitle: "The type and GPIO pin of each physical output. Changes apply at once."

    readonly property var hw: bridge.hardware
    readonly property bool rp2350: hw.rp2350 === true
    readonly property int slots: hw.numPinOutputs || 0

    property string status: ""
    property bool statusError: false
    function say(text, error) {
        status = text
        statusError = error === true
    }
    function slotName(i) {
        return "OUT " + (2 * i + 1) + "/" + (2 * i + 2)
    }
    // Messages name a slot as macOS does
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
    // A slot's data pin, through the routine that swaps through a free pin
    // and parks a PWM slot on S/PDIF while its pair moves
    function setPin(slot, pin) {
        var pins = []
        for (var i = 0; i < slots; i++) pins.push(i === slot ? pin : 255)
        var r = bridge.moveOutputPins(pins, false)
        if (r.problems.length === 0) say(r.notes.length > 0 ? r.notes[0] : outputName(slot) + " reassigned to GPIO " + pin)
        else say(r.problems.join(". "), true)
    }
    // A PWM slot's left pin in one SET: the device checks the pair as a unit
    // and moves the right pin to the new pin's partner
    function setPwmLeftPin(slot, pin) {
        var name = outputName(slot)
        var code = bridge.setOutputPin(slot, pin)
        var conflict = code === 2 ? bridge.pinConflict(13 /* PWM out */, slot, [pin, pin ^ 1]) : ""
        if (code === 0) say(name + " PWM pins set to GPIO " + pin + "/" + (pin ^ 1))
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
        var r = bridge.moveOutputPins(pins, true)
        if (r.problems.length === 0) say("All pins reset to defaults")
        else say("Could not reset every pin: " + r.problems.join(". "), true)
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
        onTriggered: page.adatState = bridge.fetchAdatOutStatus()
    }

    SettingsSection {
        visible: !isMacOS
        title: "Slots"
        enabled: bridge.connected
        footnote: page.anyPwm ? page.pwmNote : ""

        Repeater {
            model: page.slots
            SettingsRow {
                id: slotRow
                readonly property int slot: index
                readonly property int kind: page.hw.outputTypes ? page.hw.outputTypes[index] : 0
                readonly property int pin: page.hw.outputPins ? page.hw.outputPins[index] : 0xFF
                title: page.slotName(index)
                detail: kind === 2 ? "PWM stereo pair" : kind === 1 ? "I2S stereo pair (clocks in I2S Configuration)" : "S/PDIF stereo pair"

                Row {
                    spacing: 8
                    PwmLevelMenu {
                        visible: slotRow.kind === 2
                        anchors.verticalCenter: parent.verticalCenter
                        slot: slotRow.slot
                    }
                    StyledComboBox {
                        width: 92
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
        }

        SettingsButtonRow {
            title: "Reset Pins"
            detail: "Sets every output pin back to its default. Output types are unchanged."
            buttonText: "Reset"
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

    SettingsSection {
        visible: !isMacOS
        title: "Storage"
        enabled: bridge.connected
        SettingsRow {
            title: bridge.outputConfigMode === 1 ? "Saved with each preset" : "Stored once for the board"
            detail: bridge.outputConfigMode === 1
                    ? "Pins, types, clocks and output limiters change when you load a preset. Save the preset to keep these changes."
                    : "Loading a preset never changes your wiring. Save in the bar below to keep these changes."
        }
        SettingsButtonRow {
            title: "Change where this is stored"
            buttonText: "Global Parameters…"
            onClicked: page.ctx.navigate("global")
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
                title: "Slots"
                icon: "grid-2x2"
                enabled: bridge.connected
                footnote: page.anyPwm ? page.pwmNote : ""
                Repeater {
                    model: page.slots
                    MacSlotRow {}
                }
            }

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
                            enabled: bridge.connected
                            onClicked: page.resetPins()
                        }
                    }
                }
            }
        }
    }

    // A slot row as the native assignmentRow: the output pair's colour dot,
    // its name in a 56 pt column, a "Default" capsule while type and pin are
    // the factory ones, and the type and pin menus on the right
    component MacSlotRow: SettingsRow {
        id: slotRow
        readonly property int slot: index
        readonly property int kind: page.hw.outputTypes ? page.hw.outputTypes[index] : 0
        readonly property int pin: page.hw.outputPins ? page.hw.outputPins[index] : 0xFF
        readonly property int defaultPin: [6, 7, 8, 9][index]
        readonly property bool isDefault: kind === 0 && pin === defaultPin
        // The R channel colour of the pair (ChannelPalette.outputs)
        readonly property color dotColor: ["#59D180", "#F2A64D", "#8CB3F2", "#F299A6"][index % 4]
        title: ""
        height: 41

        // On the row itself, not in its trailing area
        Row {
            parent: slotRow
            x: 10
            anchors.verticalCenter: parent.verticalCenter
            spacing: 8
            Rectangle {
                anchors.verticalCenter: parent.verticalCenter
                width: 8; height: 8; radius: 4
                color: slotRow.dotColor
            }
            Text {
                textFormat: Text.PlainText
                anchors.verticalCenter: parent.verticalCenter
                width: 56
                text: page.slotName(slotRow.slot)
                font.pixelSize: 13
                color: MacColors.label
            }
            Rectangle {
                visible: slotRow.isDefault
                anchors.verticalCenter: parent.verticalCenter
                width: defaultText.implicitWidth + 14
                height: defaultText.implicitHeight + 4
                radius: height / 2
                color: MacColors.opacity(MacColors.secondaryLabel, 0.15)
                Text {
                    id: defaultText
                    anchors.centerIn: parent
                    text: "Default"
                    font.pixelSize: 10
                    font.weight: Font.Medium
                    color: MacColors.secondaryLabel
                }
            }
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
        mode: 0
        pin: page.hw.outputPins ? page.hw.outputPins[slot] : 0xFF
        faceTitle: pwm ? function (p) { return "GPIO " + p + "/" + rightPin } : null
        rowTitle: pwm ? function (p) { return "GPIO " + p + "/" + (p ^ 1) } : null
        onPicked: pwm ? page.setPwmLeftPin(slot, pin) : page.setPin(slot, pin)
        ToolTip.visible: hovered && (unavailableReason !== "" || pwm)
        ToolTip.text: unavailableReason !== "" ? unavailableReason : "Left channel pin / right channel pin."
    }
}

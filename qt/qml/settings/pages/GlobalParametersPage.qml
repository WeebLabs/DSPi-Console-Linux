import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// Board-wide settings. Edits are a draft until Save in the save bar.
SettingsPage {
    id: page
    title: "Global Parameters"
    subtitle: "Board-wide settings that don't belong to any preset. Changes are held until you click Save."

    readonly property var hw: bridge.hardware
    property string dacStatus: ""
    property bool dacStatusError: false
    Connections {
        target: bridge
        function onDacMuteApplied(accepted) {
            page.dacStatusError = !accepted
            page.dacStatus = accepted ? "External mute configuration saved."
                                      : "The device rejected the mute configuration. The pin may be in use by another function."
        }
    }
    function msOptions(list, current) {
        var l = list.slice()
        if (l.indexOf(current) < 0) { l.push(current); l.sort(function(a, b) { return a - b }) }
        return l.map(function(v) { return { text: v + " ms", value: v } })
    }

    // ── Output latency (macOS GlobalSettingsTab latency section) ──
    readonly property var lat: bridge.latency
    readonly property bool anyPwm: lat.anySlotPwm === true
    function latencyMs(us) {
        return us % 1000 === 0 ? (us / 1000) + " ms" : (us / 1000).toFixed(2) + " ms"
    }
    function latencyOption(id) {
        var o = lat.options || []
        for (var i = 0; i < o.length; i++) if (o[i].id === id) return o[i]
        return null
    }
    readonly property var latencyOptions: {
        var o = lat.options || [], list = []
        for (var i = 0; i < o.length; i++) {
            var t = latencyMs(o[i].latencyUs)
            if ((o[i].flags & 0x02) && anyPwm) t += " (unavailable with PWM)"
            else if (o[i].id === 5) t += " (default)"
            list.push({ text: t, value: o[i].id })
        }
        // A stored id the table doesn't list
        if (ctx && ctx.latencyId !== 0 && latencyOption(ctx.latencyId) === null) list.push({ text: "-", value: ctx.latencyId })
        return list
    }
    readonly property string latencyCaption: {
        var text = "Lower values reduce the delay from input to output. Higher values may benefit sources exhibiting high jitter in the event of audio stutters."
        var sel = ctx ? latencyOption(ctx.latencyId) : null
        if (sel && (sel.flags & 0x80) && sel.effectiveUs !== sel.latencyUs)
            text += " At the current sample rate the output buffer is smaller than this, so it runs as " + latencyMs(sel.effectiveUs) + "."
        text += " Values less than 2ms have no effect upon USB Audio."
        if (anyPwm) {
            text += " Values below 3 ms are unavailable while any output slot is set to PWM."
            if (sel && (sel.flags & 0x02))
                text += " The selected value is kept but runs as " + latencyMs(lat.effectiveUs) + " until no slot is PWM."
        }
        if (bridge.decode.isDecoding)
            text += " While an AC-3 or DTS stream decodes, values below 4 ms run as 4 ms."
        return text
    }
    // What the options run as follows the source and the slot types: read
    // the table again when the page shows and when those change
    onVisibleChanged: if (visible) bridge.refreshOutputLatency()
    readonly property int sourceNow: bridge.inputSource
    onSourceNowChanged: if (visible) bridge.refreshOutputLatency()
    onAnyPwmChanged: if (visible) bridge.refreshOutputLatency()

    readonly property var presetOptions: {
        bridge.presetOccupied
        var o = []
        for (var i = 0; i < 10; i++) {
            var name = bridge.presetName(i)
            var label = bridge.isPresetOccupied(i) ? (name === "" ? "Preset " + (i + 1) : name) : "Empty"
            o.push({ text: (i + 1) + ". " + label, value: i })
        }
        return o
    }

    // The board's own name (macOS "Device Name", first on the page)
    SettingsSection {
        visible: bridge.deviceNameSupported
        title: "Device Name"
        icon: "chip"
        enabled: bridge.connected
        footnote: "Stored on the device, so it keeps this name on any computer. Shown in the device picker and on the front panel."
        SettingsRow {
            title: "Name"
            detail: "Serial " + bridge.selectedSerial
            NameField {
                name: ctx && ctx.deviceNameEdit !== undefined ? ctx.deviceNameEdit : bridge.deviceName
                pending: ctx ? ctx.pendingDeviceName !== undefined : false
                clearHelp: "Remove the name"
                onEdited: ctx.deviceNameEdit = text
            }
        }
    }

    SettingsSection {
        title: "Startup Preset"
        enabled: bridge.connected
        SettingsChoiceRow {
            title: "At Power-On"
            options: [{ text: "Specified Default", value: 0 }, { text: "Last Used", value: 1 }]
            value: ctx ? ctx.startupMode : 0
            onChosen: ctx.edit("startupMode", value)
        }
        SettingsChoiceRow {
            title: "Default Preset"
            enabled: ctx ? ctx.startupMode === 0 : true
            options: page.presetOptions
            value: ctx ? ctx.defaultSlot : 0
            onChosen: ctx.edit("defaultSlot", value)
        }
    }

    SettingsSection {
        visible: page.lat.supported === true && (page.lat.options || []).length > 0
        title: "Latency"
        icon: "clock"
        enabled: bridge.connected
        footnote: page.latencyCaption
        SettingsChoiceRow {
            title: "Target"
            options: page.latencyOptions
            value: ctx ? ctx.latencyId : 0
            // An option PWM rules out can't be picked while a slot is PWM
            onChosen: {
                var o = page.latencyOption(value)
                if (page.anyPwm && o && (o.flags & 0x02)) return
                ctx.edit("latencyId", value)
            }
        }
    }

    SettingsSection {
        title: "Master Volume"
        enabled: bridge.connected
        footnote: ctx && ctx.masterVolumeMode === 0
                  ? "Master volume is stored once on the board and applied at power-on. Loading a preset never changes it. Save it from the menu with Save Master Volume."
                  : "Master volume is part of each preset and changes when you load one."
        SettingsChoiceRow {
            title: "Storage"
            options: [{ text: "Independent", value: 0 }, { text: "With Preset", value: 1 }]
            value: ctx ? ctx.masterVolumeMode : 0
            onChosen: ctx.edit("masterVolumeMode", value)
        }
    }

    SettingsSection {
        title: "Hardware Configuration"
        enabled: bridge.connected
        footnote: ctx && ctx.outputConfigMode === 0
                  ? "Pins, output types, clocks, input configuration and output limiters are stored once for the board. Choose this when your hardware is fixed."
                  : "The hardware configuration is part of each preset and changes when you load one."
        SettingsChoiceRow {
            title: "Storage"
            options: [{ text: "Independent", value: 0 }, { text: "With Preset", value: 1 }]
            value: ctx ? ctx.outputConfigMode : 1
            onChosen: ctx.edit("outputConfigMode", value)
        }
    }

    SettingsSection {
        visible: page.hw.dacMuteSupported === true
        title: "External Mute Control"
        enabled: bridge.connected
        footnote: "Stored on the board, not in presets, and kept through a factory reset."

        SettingsRow {
            title: "Adjust only with audio stopped"
            titleColor: isMacOS ? MacColors.label : "#ff9f0a"
            detail: "Changing these settings while audio is playing can send a loud pop or full-level transient to your amplifier and speakers. Stop playback before making changes."
            Icon { name: "warning"; size: 18; color: "#ff9f0a" }
        }
        SettingsSwitchRow {
            title: "Enable Automatic Mute"
            detail: "Briefly mute an external DAC or amplifier to suppress loud pops during system state changes."
            checked: ctx ? ctx.dacEnabled : false
            onToggled: {
                ctx.edit("dacEnabled", checked)
                // The firmware refuses a hold under 1 ms: enable with 5 ms (macOS)
                if (checked && ctx.dacHoldMs < 1) ctx.edit("dacHoldMs", 5)
                // No pin yet: take the first free one
                if (checked && ctx.dacPin === 0xFF) {
                    var rows = bridge.pinChoices("dac", 9 /* DAC mute */, 0, 0, -1, 255, 0)
                    for (var i = 0; i < rows.length; i++)
                        if (!rows[i].note) { ctx.edit("dacPin", rows[i].pin); break }
                }
            }
        }
        SettingsChoiceRow {
            visible: ctx ? ctx.dacEnabled : false
            title: "Polarity"
            detail: "Active Low for PCM5102A or WM8741; Active High for the AK4493 default."
            options: [{ text: "Active Low", value: true }, { text: "Active High", value: false }]
            value: ctx ? ctx.dacActiveLow : true
            onChosen: ctx.edit("dacActiveLow", value)
        }
        SettingsPinRow {
            visible: ctx ? ctx.dacEnabled : false
            title: "Mute Pin"
            detail: "GPIO wired to the DAC or amplifier's mute input."
            // No "None" entry: the switch is the master switch, and the apply
            // claims the pin, so held pins are shown but cannot be picked
            key: "dac"
            fn: 9
            mode: 0
            pin: ctx ? ctx.dacPin : 0xFF
            onChosen: ctx.edit("dacPin", pin)
        }
        SettingsChoiceRow {
            visible: ctx ? ctx.dacEnabled : false
            title: "Hold Time"
            detail: "Wait after muting before the clocks stop."
            options: page.msOptions([5, 10, 20, 50, 100], ctx ? ctx.dacHoldMs : 5)
            value: ctx ? ctx.dacHoldMs : 5
            onChosen: ctx.edit("dacHoldMs", value)
        }
        SettingsChoiceRow {
            visible: ctx ? ctx.dacEnabled : false
            title: "Release Time"
            detail: "Wait after un-muting before audio resumes."
            options: page.msOptions([0, 5, 10, 20, 50, 100], ctx ? ctx.dacReleaseMs : 0)
            value: ctx ? ctx.dacReleaseMs : 0
            onChosen: ctx.edit("dacReleaseMs", value)
        }
        SettingsButtonRow {
            visible: ctx ? ctx.dacEnabled : false
            title: "Test"
            detail: ctx && ctx.dacDirty ? "Save your changes first to test the mute pin."
                                        : "Toggle the mute output for one second to confirm the wiring."
            enabled: page.hw.dacMuteEnabled === true && !(ctx && ctx.dacDirty)
            buttonText: "Start"
            onClicked: {
                var code = bridge.testDacMute()
                page.dacStatusError = code !== 0
                page.dacStatus = code === 0 ? "Mute output pulsed for one second."
                               : code === 3 ? "Enable and save the mute first." : ctx.statusText(code)
            }
        }
    }

    SettingsStatusLine { text: page.dacStatus; error: page.dacStatusError }
}

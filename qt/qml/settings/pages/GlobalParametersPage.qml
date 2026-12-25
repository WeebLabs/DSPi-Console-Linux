import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// What the device keeps besides presets, its pins and its controls (macOS
// GlobalSettingsTab). Changes apply at once; the board stores them by itself.
SettingsPage {
    id: page
    title: "Global Parameters"
    subtitle: "Board-wide settings that don't belong to any preset. Changes apply at once."

    readonly property var hw: bridge.hardware
    property string dacStatus: ""
    property bool dacStatusError: false
    Connections {
        target: bridge
        function onDacMuteApplied(accepted) {
            page.dacStatusError = !accepted
            page.dacStatus = accepted ? "" : "The device rejected the mute configuration. The pin may be in use by another function."
        }
    }
    function msOptions(list, current) {
        var l = list.slice()
        if (l.indexOf(current) < 0) { l.push(current); l.sort(function(a, b) { return a - b }) }
        return l.map(function(v) { return { text: v + " ms", value: v } })
    }

    // ── External mute: one record, sent whole with what changed ──
    readonly property bool mutePinSet: hw.dacMutePin !== undefined && hw.dacMutePin !== 0xFF
    readonly property bool muteWiredOnly: bridge.deviceLink !== "usb" && wifi.refusedOverWifi(0x0440, true)
    function editMute(change) {
        var h = bridge.hardware
        var m = { enabled: h.dacMuteEnabled, activeLow: h.dacMuteActiveLow, pin: h.dacMutePin, hold: h.dacMuteHoldMs, release: h.dacMuteReleaseMs }
        for (var k in change) m[k] = change[k]
        // A board that never stored a mute reads back a hold of 0, which it refuses here
        if (change.enabled && m.hold < 1) m.hold = 5
        bridge.setDacMute(m.enabled, m.activeLow, m.pin, m.hold, m.release)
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
        if (lat.requestedId && latencyOption(lat.requestedId) === null) list.push({ text: "-", value: lat.requestedId })
        return list
    }
    readonly property string latencyCaption: {
        var text = "Lower values reduce the delay from input to output. Higher values may benefit sources exhibiting high jitter in the event of audio stutters."
        var sel = latencyOption(lat.requestedId)
        if (sel && (sel.flags & 0x80) && sel.effectiveUs !== sel.latencyUs)
            text += " At the current sample rate the output buffer is smaller than this, so it runs as " + latencyMs(sel.effectiveUs) + "."
        text += " Values less than 2ms have no effect upon USB Audio."
        if (anyPwm) {
            text += " Values below 3 ms are unavailable while an output in use is set to PWM."
            if (sel && (sel.flags & 0x02))
                text += " The selected value is kept but runs as " + latencyMs(lat.effectiveUs) + " until no output in use is PWM."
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
            o.push({ text: (i + 1) + ": " + label, value: i })
        }
        return o
    }

    readonly property bool decodingNow: bridge.decode.isDecoding === true
    onDecodingNowChanged: if (visible) bridge.refreshOutputLatency()

    // The board's own name (macOS "Device Name", first on the page)
    SettingsSection {
        visible: bridge.deviceNameSupported
        title: "Device Name"
        icon: "chip"
        enabled: bridge.connected
        footnote: "Stored on the device, so it keeps this name on any computer or DSPi Link hub. Shown in the device picker and on the front panel."
        SettingsRow {
            title: "Name"
            detail: "Serial " + bridge.selectedSerial
            NameField {
                name: bridge.deviceName
                clearHelp: "Remove the name"
                onCommitted: bridge.setDeviceName(name)
            }
        }
    }

    SettingsSection {
        title: "Power On"
        icon: "power"
        enabled: bridge.connected
        footnote: "What the device starts with."
        SettingsSegmentedRow {
            title: "Preset"
            controlWidth: 230
            options: ["Always the Same", "Last Used"]
            value: bridge.presetStartupMode
            onChosen: if (index !== value) bridge.setPresetStartup(index, bridge.presetDefaultSlot)
        }
        SettingsChoiceRow {
            visible: bridge.presetStartupMode === 0
            title: "Startup Preset"
            options: page.presetOptions
            value: bridge.presetDefaultSlot
            onChosen: if (value !== bridge.presetDefaultSlot) bridge.setPresetStartup(0, value)
        }
        SettingsSegmentedRow {
            visible: bridge.saving.supported === true
            title: "Master Volume"
            controlWidth: 230
            options: ["Always the Same", "Last Used"]
            value: page.hw.startupVolumeMode === 1 ? 0 : 1
            // The level that is playing is the best first guess
            onChosen: if (index !== value)
                deviceSaving.setStartupVolume(index === 0 ? 1 : 0, index === 0 && bridge.masterVolumeDB > -128 ? bridge.masterVolumeDB : page.hw.startupVolume)
        }
        SettingsNumberRow {
            visible: bridge.saving.supported === true && page.hw.startupVolumeMode === 1
            title: "Startup Volume"
            suffix: "dB"
            minValue: -127
            maxValue: 0
            wheelStep: 0.5
            value: page.hw.startupVolume === undefined ? -20 : page.hw.startupVolume
            onEdited: deviceSaving.setStartupVolume(1, value)
        }
    }

    SettingsSection {
        visible: bridge.saving.supported === true
        title: "Saving"
        icon: "save"
        enabled: bridge.connected
        footnote: "Changes work at once, and the device then stores them by itself. Storing mutes the audio for a moment, so volume and limiter changes always wait until the audio stops. The sound itself is stored with Save Preset."
        SettingsSegmentedRow {
            title: "Save Settings"
            controlWidth: 290
            options: ["After a Delay", "When the Audio Stops"]
            value: bridge.saving.policyMode || 0
            onChosen: if (index !== value) deviceSaving.setPolicy(index, bridge.saving.policySeconds)
        }
        SettingsNumberRow {
            visible: bridge.saving.policyMode === 0
            title: "Delay"
            suffix: "s"
            decimals: 0
            minValue: 1
            maxValue: 60
            value: bridge.saving.policySeconds || 1
            onEdited: deviceSaving.setPolicy(0, value)
        }
    }

    SettingsSection {
        visible: page.hw.dacMuteSupported === true
        title: "External Mute Control"
        icon: "speaker-mute"
        enabled: bridge.connected

        WiredOnlyCaption { visible: page.muteWiredOnly }
        SettingsRow {
            title: "Adjust only with audio stopped"
            titleColor: isMacOS ? MacColors.label : "#ff9f0a"
            detail: "Changing these settings while audio is playing can send a loud pop or full-level transient to your amplifier and speakers. Stop playback before making changes."
            Icon { name: "warning"; size: 18; color: "#ff9f0a" }
        }
        // Pin and polarity come before the switch, so the right pin is chosen
        // by the time the device starts driving it
        SettingsPinRow {
            title: "Mute Pin"
            detail: "GPIO wired to the DAC or amplifier's mute input."
            enabled: !page.muteWiredOnly
            key: "dac"
            fn: 9
            mode: page.hw.dacMuteEnabled ? 0 : 1
            pin: page.hw.dacMutePin === undefined ? 0xFF : page.hw.dacMutePin
            onChosen: page.editMute({ pin: pin })
        }
        SettingsSegmentedRow {
            title: "Polarity"
            detail: "Active Low for PCM5102A or WM8741; Active High for the AK4493 default."
            enabled: !page.muteWiredOnly
            controlWidth: 190
            options: ["Active Low", "Active High"]
            value: page.hw.dacMuteActiveLow === false ? 1 : 0
            onChosen: if (index !== value) page.editMute({ activeLow: index === 0 })
        }
        SettingsSwitchRow {
            title: "Enable Automatic Mute"
            detail: "Briefly mute an external DAC or amplifier to suppress loud pops during system state changes."
                    + (page.mutePinSet ? "" : " Choose the mute pin first.")
            enabled: !page.muteWiredOnly && (page.mutePinSet || page.hw.dacMuteEnabled === true)
            checked: page.hw.dacMuteEnabled === true
            onToggled: page.editMute({ enabled: checked })
        }
        SettingsChoiceRow {
            visible: page.hw.dacMuteEnabled === true
            enabled: !page.muteWiredOnly
            title: "Hold Time"
            detail: "Mute-attack wait before clock-stop."
            options: page.msOptions([5, 10, 20, 50, 100], page.hw.dacMuteHoldMs)
            value: page.hw.dacMuteHoldMs
            onChosen: if (value !== page.hw.dacMuteHoldMs) page.editMute({ hold: value })
        }
        SettingsChoiceRow {
            visible: page.hw.dacMuteEnabled === true
            enabled: !page.muteWiredOnly
            title: "Release Time"
            detail: "Wait after un-mute before audio resumes."
            options: page.msOptions([0, 5, 10, 20, 50, 100], page.hw.dacMuteReleaseMs)
            value: page.hw.dacMuteReleaseMs
            onChosen: if (value !== page.hw.dacMuteReleaseMs) page.editMute({ release: value })
        }
        SettingsButtonRow {
            visible: page.hw.dacMuteEnabled === true
            title: "Test"
            detail: "Toggle automatic mute for one second to confirm hardware configuration."
            enabled: page.mutePinSet
            buttonText: "Start"
            onClicked: {
                var code = bridge.testDacMute()
                page.dacStatusError = code !== 0
                page.dacStatus = code === 0 ? "Mute output pulsed for one second." : ctx.statusText(code)
            }
        }
    }
    SettingsStatusLine { text: page.dacStatus; error: page.dacStatusError }

    SettingsSection {
        visible: page.lat.supported === true && (page.lat.options || []).length > 0
        title: "Latency"
        icon: "clock"
        enabled: bridge.connected
        footnote: page.latencyCaption
        SettingsChoiceRow {
            title: "Target"
            options: page.latencyOptions
            value: page.lat.requestedId
            // An option PWM rules out can't be picked while an output in use is PWM
            onChosen: {
                var o = page.latencyOption(value)
                if (value === page.lat.requestedId || (page.anyPwm && o && (o.flags & 0x02))) return
                bridge.setOutputLatency(value)
            }
        }
    }
}

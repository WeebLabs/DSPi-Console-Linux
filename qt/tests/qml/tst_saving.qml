import QtQuick 2.15
import QtTest 1.15
import "../../qml/components"
import "../../qml/settings"
import "../../qml/settings/pages"

// Saving, presets and the pages they show on, against a stand-in device
Item {
    id: root
    width: 700
    height: 900

    QtObject {
        id: bridge
        property bool connected: true
        property string deviceLink: "usb"
        property bool isRemote: false
        property bool radioPresent: false
        property string selectedSerial: "A"
        property bool presetDirty: false
        property int activePresetSlot: 0
        property int presetOccupied: 3
        property int presetStartupMode: 1
        property int presetDefaultSlot: 2
        property real masterVolumeDB: -31.5
        property int runningRate: 48000
        property var pinMap: ({ avail: {} })
        property bool deviceNameSupported: true
        property string deviceName: "Desk"
        property var decode: ({ isDecoding: false })
        property var latency: ({ supported: false, options: [] })
        property int inputSource: 0
        property var names: ["Desk", "Living Room", "", "", "", "", "", "", "", ""]
        property var saved: ({})
        property var saving: root.state({})
        property var hardware: root.board({})
        property var changes: ["Preamp L: 0.0 dB → -3.0 dB"]
        property var calls: []
        property int answer: 0
        signal dacMuteApplied(bool accepted)
        signal statusChanged()
        signal stateChanged()
        property string operation: ""
        // A device operation answers its last argument, a function, with `answer`
        function call(name, args) {
            var a = Array.prototype.slice.call(args), done = typeof a[a.length - 1] === "function" ? a.pop() : null
            calls = calls.concat([[name].concat(a)])
            if (done) done(name === "pins" ? moved : answer)
            return answer
        }
        property var moved: ({ problems: [], notes: [] })
        function moveOutputPins() { call("pins", arguments) }
        function setOutputPin() { return call("pin", arguments) }
        function pinStoredNote(pin) { var who = pinOwner(pin); return who === "" ? "" : ". Held by " + who + "; free it before enabling" }
        function fetchAdatOutStatus() {}
        function presetName(i) { return names[i] }
        function isPresetOccupied(i) { return (presetOccupied & (1 << i)) !== 0 }
        function presetChanges() { return changes }
        function savePreset() { call("save", arguments) }
        function loadPreset() { call("load", arguments) }
        function copyPreset() { call("copy", arguments) }
        function deletePreset() { call("clear", arguments) }
        function setPresetName() { call("name", arguments) }
        function setPresetStartup() { call("startup", arguments) }
        function setDeviceName() { call("deviceName", arguments) }
        function setDacMute() { call("dac", arguments) }
        function showSuccess() { call("ok", arguments) }
        function sanitizeName(n) { return n }
        function refreshOutputLatency() {}
        function refreshRunningRate() {}
        function watchPinMap() {}
        function pinChoices() { return [] }
        function pinOwner(pin) { return pin === 8 ? "UART RX" : "" }
        function pinStartWarning() { return "" }
        function pinConflict() { return "" }
    }
    QtObject {
        id: deviceSaving
        property bool hasUndo: true
        property bool canUndo: true
        property bool undoing: false
        property string undoSubject: "controls"
        property int recall: 3
        property var problems: []
        signal outputsSettled(bool landed)
        function saveNow() { bridge.call("saveNow", []) }
        function undo() { bridge.call("undo", []) }
        function setPolicy() { bridge.call("policy", arguments) }
        function setStartupVolume() { bridge.call("volume", arguments) }
        function resolveTemporary() { bridge.call("resolve", arguments) }
        function undoPreset() { bridge.call("undoPreset", arguments) }
        function erase() { bridge.call("erase", arguments); return "" }
        function setOutputsEnabled() { return bridge.call("enable", arguments) }
        function setOutputCount() { return bridge.call("count", arguments) }
        function outputStartProblems(on, count) { return problems.filter(function (p) { return p.slot < count }) }
        function outputRefusalText() { return "refused" }
        function nothingPlays() { return { text: "The main outputs are off, so nothing plays.", silent: true } }
    }
    QtObject { id: dspiLink; function lockRefusal() { return "locked" } }
    QtObject { id: wifi; property var inputs: ({}); function refusedOverWifi() { return true } }

    function merged(base, changes) {
        var o = {}, k
        for (k in base) o[k] = base[k]
        for (k in changes) o[k] = changes[k]
        return o
    }
    function state(changes) {
        return merged({ supported: true, status: 1, seconds: 0, policyMode: 0, policySeconds: 5, undoKind: 0, undoSlot: 0,
                        changesPredate: false, automaticText: "", temporaryText: "", temporary: false, temporaryByAutomation: false,
                        temporaryLimiters: 0, temporaryOther: 0, presetWiring: false }, changes)
    }
    function board(changes) {
        return merged({ rp2350: true, numPinOutputs: 4, outputTypes: [0, 0, 0, 0], outputPins: [6, 7, 8, 9], outputPinsR: [255, 255, 255, 255],
                        pwmLevels: [2, 2, 2, 2], outputsOn: true, outputCount: 4, outputsInUse: [true, true, true, true],
                        outputsRunning: [true, true, true, true], hasOutputSwitch: true, outputsSwitching: false, outputCountChanging: false,
                        adatOutEnabled: false, adatOutPin: 12, startupVolumeMode: 0, startupVolume: -20,
                        dacMuteSupported: true, dacMuteEnabled: false, dacMuteActiveLow: true, dacMutePin: 255, dacMuteHoldMs: 0, dacMuteReleaseMs: 0 }, changes)
    }

    SettingsContext { id: context }
    QtObject { id: deviceBackup; signal finished(var r) }
    DeviceSaveBar { id: bar; width: 640; wiringPage: true; presetTitle: "Desk" }
    OutputsPage { id: outputs; y: 120; width: 640; height: 400; ctx: context }
    GlobalParametersPage { id: global; y: 520; width: 640; height: 380; ctx: context }
    PresetActions { id: presets }
    ValueField { id: number; x: 650; value: 3; onValueEdited: bridge.call("number", [newValue]) }
    NameField { id: nameField; x: 650; y: 40; name: "Old"; onCommitted: bridge.call("rename", [name]) }
    TextEntry { id: entry; x: 650; y: 80; text: "Old"; onCommitted: bridge.call("entry", [text]) }

    function texts(item, out) {
        for (var i = 0; i < item.children.length; i++) {
            var c = item.children[i]
            if (!c.visible) continue
            if (c.text !== undefined && c.text !== "") out.push(c.text)
            texts(c, out)
        }
        return out
    }
    function row(item, title) {
        for (var i = 0; i < item.children.length; i++) {
            var c = item.children[i]
            if (c.title === title && c.detail !== undefined && c.visible) return c
            var found = row(c, title)
            if (found) return found
        }
        return null
    }
    // The open dialog, and its answer
    function dialog() {
        var d = presets.data
        for (var i = 0; i < d.length; i++) if (d[i].answered === false && d[i].visible) return d[i]
        return null
    }

    TestCase {
        name: "Saving"
        when: windowShown
        function init() {
            bridge.saving = root.state({})
            bridge.hardware = root.board({})
            bridge.presetDirty = false
            bridge.operation = ""
            bridge.answer = 0
            bridge.calls = []
            bridge.selectedSerial = "A"
            bridge.deviceLink = "usb"
            deviceSaving.problems = []
            number.value = 3
            outputs.say("")
            nameField.name = "Old"
            entry.text = "Old"
            root.forceActiveFocus()
        }
        function shows(item, text) { return root.texts(item, []).indexOf(text) >= 0 }
        function type(field, text) {
            field()
            for (var i = 0; i < text.length; i++) keyClick(text.charAt(i))
            root.forceActiveFocus()
        }

        function test_bar_data() {
            return [
                { tag: "saved", s: { status: 1 }, title: "All changes saved", now: "" },
                { tag: "saving", s: { status: 2, seconds: 4 }, title: "Saving in 4 s", now: "Save Now" },
                { tag: "now", s: { status: 2 }, title: "Saving", now: "Save Now" },
                { tag: "silence", s: { status: 3 }, title: "Saves when the audio stops", now: "Save Now" },
                { tag: "volume", s: { status: 4 }, title: "Volume saves when the audio stops", now: "Save Now" },
                { tag: "held", s: { status: 5 }, title: "Applying changes", now: "" },
                { tag: "failed", s: { status: 6 }, title: "The last save did not work", now: "Try Again" },
                { tag: "own wiring", s: { status: 1, presetWiring: true }, title: "Device settings saved", now: "" },
                { tag: "old firmware", s: { supported: false }, title: "Update the firmware to have the device save its settings", now: "" }
            ]
        }
        function test_bar(data) {
            bridge.saving = root.state(data.s)
            verify(shows(bar, data.title), root.texts(bar, []).join("|"))
            compare(shows(bar, "Save Now"), data.now === "Save Now")
            compare(shows(bar, "Try Again"), data.now === "Try Again")
        }
        // AirPlay and VBAN: stored apart from what the device's save state covers
        function test_bar_while_wifi_inputs_are_stored() {
            wifi.inputs = { wifi: { saving: true } }
            verify(shows(bar, "Saving"))
            verify(!shows(bar, "Save Now"))
            wifi.inputs = { wifi: { saving: false } }
            verify(shows(bar, "Saving"), "long enough to read")
            tryVerify(function () { return shows(bar, "All changes saved") }, 2000)
            // What the device says itself comes first
            wifi.inputs = { wifi: { saving: true } }
            bridge.saving = root.state({ status: 2, seconds: 4 })
            verify(shows(bar, "Saving in 4 s") && shows(bar, "Save Now"))
            bridge.saving = root.state({ status: 6 })
            verify(shows(bar, "The last save did not work"))
            wifi.inputs = {}
        }
        function test_temporary_row() {
            bridge.saving = root.state({ temporary: true, temporaryText: "Limiter of Woofer", temporaryByAutomation: true })
            verify(shows(bar, "Limiter of Woofer changed by an automation"))
            bridge.saving = root.state({ temporary: true, temporaryText: "Output latency" })
            verify(shows(bar, "Output latency changed by a control"))
        }

        // What was not typed is not sent, though the value moved meanwhile
        function test_a_change_from_elsewhere_is_kept() {
            number.beginEdit()
            number.value = 7
            root.forceActiveFocus()
            entry.beginEdit()
            entry.text = "Else"
            root.forceActiveFocus()
            compare(bridge.calls, [])
            type(number.beginEdit, "4")
            compare(bridge.calls, [["number", 4]])
        }
        function test_name_field() {
            var input = nameField.children[1]
            type(function () { input.forceActiveFocus(); input.selectAll() }, "New ")
            compare(bridge.calls, [["rename", "New"]])
            bridge.calls = []
            // Typed for one board, left on another
            input.forceActiveFocus(); input.selectAll()
            keyClick("x")
            bridge.selectedSerial = "B"
            root.forceActiveFocus()
            compare(bridge.calls, [])
            compare(input.text, "Old")
        }

        function test_unsaved_changes() {
            var went = []
            var ask = { aborting: "Nothing was copied.", proceed: function (c) { went.push(c) } }
            presets.withUnsaved(ask)
            compare(went, ["none"])
            bridge.presetDirty = true
            presets.withUnsaved(ask)
            compare(root.dialog().details.length, 1)
            root.dialog().choose("discard")
            compare(went, ["none", "discard"])
            // A failed save stops, and says what did not happen
            bridge.answer = 4
            presets.withUnsaved(ask)
            root.dialog().choose("save")
            compare(went.length, 2)
            compare(root.dialog().message, "The preset could not be saved (error 4). Nothing was copied.")
            root.dialog().choose("ok")
            bridge.changes = []
            bridge.saving = root.state({ changesPredate: true, automaticText: "An automation changed tone." })
            presets.withUnsaved(ask)
            compare(root.dialog().message, "The current preset has unsaved changes from before this app connected. Save before continuing?\n\nAn automation changed tone.")
            root.dialog().choose("cancel")
            compare(went.length, 2)
        }
        function test_save_asks_after_an_automation() {
            presets.save()
            compare(bridge.calls[0], ["save", 0])
            compare(bridge.calls[1][1], "Saved \"Desk\"")
            bridge.calls = []
            bridge.saving = root.state({ automaticText: "An automation changed tone. Saving keeps that in the preset too." })
            presets.save()
            compare(bridge.calls, [])
            compare(root.dialog().title, "Save \"Desk\"?")
            root.dialog().choose("save")
            compare(bridge.calls[0], ["save", 0])
        }
        // The next question waits for the operation the device is busy with,
        // and is dropped when another board is open by then
        function test_actions_wait_their_turn() {
            bridge.operation = "loadPreset"
            presets.save()
            presets.copy(3)
            compare(bridge.calls, [])
            bridge.operation = ""
            compare(bridge.calls.map(function (c) { return c[0] }), ["save", "ok", "name", "copy"])
            bridge.calls = []
            bridge.operation = "loadPreset"
            presets.save()
            bridge.selectedSerial = "B"
            bridge.operation = ""
            compare(bridge.calls, [])
        }
        function test_clear_all_stops_at_a_failure() {
            presets.clearAll()
            root.dialog().choose("clearAll")
            compare(bridge.calls, [["clear", 0], ["clear", 1]])
            bridge.calls = []
            bridge.answer = 4
            presets.clearAll()
            root.dialog().choose("clearAll")
            compare(bridge.calls, [["clear", 0]])
            compare(root.dialog().message, "Failed to clear preset 1 (error 4).")
            root.dialog().choose("ok")
        }
        function test_an_empty_name_takes_the_name_away() {
            presets.rename(1)
            root.dialog().inputText = " "
            root.dialog().choose("rename")
            compare(bridge.calls, [["name", 1, ""]])
        }
        function test_undo_save() {
            compare(presets.undoTitle, "")
            bridge.saving = root.state({ undoKind: 2, undoSlot: 4 })
            compare(presets.undoTitle, "Undo Clear of Preset 5…")
            presets.undo()
            compare(root.dialog().title, "Bring back preset 5?")
            root.dialog().choose("undo")
            compare(bridge.calls, [["undoPreset", 2, 4]])
        }
        function test_erase_needs_a_choice_and_the_same_board() {
            presets.erase()
            var d = root.dialog()
            verify(!d.primaryEnabled)
            compare(d.checks.length, 2)
            d.toggleCheck("1"); d.toggleCheck("2")
            verify(d.primaryEnabled)
            d.choose("erase")
            compare(bridge.calls, [["erase", 3]])
            bridge.calls = []
            presets.erase()
            root.dialog().toggleCheck("1")
            bridge.selectedSerial = "B"
            root.dialog().choose("erase")
            compare(bridge.calls, [])
            compare(root.dialog().title, "Nothing Was Erased")
            root.dialog().choose("ok")
        }

        // ── Global Parameters ──
        function test_power_on_and_saving() {
            verify(!root.row(global, "Startup Volume"))
            root.row(global, "Master Volume").chosen(0)      // starts from what is playing
            root.row(global, "Preset").chosen(0)
            root.row(global, "Save Settings").chosen(1)
            root.row(global, "Delay").edited(12)
            compare(bridge.calls, [["volume", 1, -31.5], ["startup", 0, 2], ["policy", 1, 5], ["policy", 0, 12]])
        }
        function test_mute_goes_over_whole() {
            verify(!root.row(global, "Enable Automatic Mute").enabled)
            bridge.hardware = root.board({ dacMutePin: 22 })
            var toggle = root.row(global, "Enable Automatic Mute")
            verify(toggle.enabled)
            toggle.toggled(true)
            compare(bridge.calls, [["dac", true, true, 22, 5, 0]])
            bridge.deviceLink = "wifi"
            verify(!toggle.enabled)
            bridge.deviceLink = "usb"
            verify(toggle.enabled)
            bridge.deviceLink = "ble"
            verify(!toggle.enabled)
        }

        // ── Outputs ──
        function test_output_rows() {
            compare(root.row(outputs, "Output 3").detail, "Channels 5-6")
            bridge.hardware = root.board({ outputCount: 2, outputsRunning: [true, true, false, false] })
            compare(root.row(outputs, "Output 3"), null)
            root.row(outputs, "Unused outputs").activated()
            compare(root.row(outputs, "Output 3").detail, "Not running. GPIO 8 is held by UART RX")
            compare(root.row(outputs, "Output 4").detail, "Not running, pin free")
            deviceSaving.problems = [{ slot: 2, text: "GPIO 8 is held by UART RX" }]
            bridge.pinMap = ({ avail: {} })
            verify(root.row(outputs, "Outputs").detail.indexOf("Can't raise to 3: GPIO 8 is held by UART RX.") > 0)
            bridge.hardware = root.board({ outputsRunning: [true, true, true, false], outputCountChanging: true })
            compare(root.row(outputs, "Output 4").detail, "Starting")
            verify(!root.row(outputs, "Outputs").enabled)
            deviceSaving.problems = [{ slot: 1, text: "GPIO 7 is held by the UART" }]
            bridge.hardware = root.board({ outputsOn: false, outputsRunning: [false, false, false, false] })
            compare(root.row(outputs, "Output 2").warning, "Can't start: GPIO 7 is held by the UART")
            compare(root.row(outputs, "Output 2").detail, "Not running")
            compare(root.row(outputs, "Enable Main Outputs").warning, "The main outputs are off, so nothing plays.")
        }
        // A slot not in use stores a pin another function holds, and says so
        function test_a_stored_pin_names_its_holder() {
            outputs.setPin(1, 8)
            compare(bridge.calls, [["pins", [255, 8, 255, 255], false]])
            compare(outputs.status, "Output 2 reassigned to GPIO 8")
            bridge.hardware = root.board({ outputsInUse: [true, false, false, true] })
            outputs.setPin(1, 8)
            compare(outputs.status, "Output 2 reassigned to GPIO 8. Held by UART RX; free it before enabling")
            outputs.setPwmLeftPin(2, 9)
            compare(outputs.status, "Output 3 PWM pins set to GPIO 9/8. Held by UART RX; free it before enabling")
            bridge.moved = { problems: ["Output 2: that pin is in use"], notes: [] }
            outputs.setPin(1, 8)
            verify(outputs.statusError)
            bridge.moved = { problems: [], notes: [] }
        }
        // The pickers wait while the device is busy with a preset or an import,
        // not for a reading of its state
        function test_the_wiring_waits_for_an_operation() {
            verify(!outputs.waits)
            bridge.operation = "loadPreset"
            verify(outputs.waits && !global.waits)
            bridge.operation = "reload"
            verify(!outputs.waits)
        }
        function test_output_count_reports_when_it_runs() {
            root.row(outputs, "Outputs").chosen(1)
            compare(bridge.calls, [["count", 2]])
            compare(outputs.status, "")
            deviceSaving.outputsSettled(true)
            compare(outputs.status, "Main outputs set to 2")
            bridge.answer = 2
            root.row(outputs, "Outputs").chosen(2)
            compare(outputs.status, "refused")
            verify(outputs.statusError)
        }
    }
}

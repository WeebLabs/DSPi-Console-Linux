import QtQuick 2.15
import QtQuick.Controls 2.15

// Saving, loading, copying, undoing and clearing presets, resetting the sound
// and erasing the device, with the questions and what the app says about the
// outcome (macOS PresetActions, EraseDevice). Declare one in each window that
// starts them, so the questions show there. The device decides what is
// unsaved; the list of what changed is this app's own and may be incomplete.
Item {
    id: actions
    width: 0; height: 0

    function title(slot) {
        var n = bridge.presetName(slot).trim()
        return n === "" ? "Preset " + (slot + 1) : n
    }
    function label(slot) { return (slot + 1) + ": " + (bridge.isPresetOccupied(slot) ? title(slot) : "Empty") }
    // A failed preset operation: the device lock has the shared wording,
    // anything else its status code (macOS presetFailureText)
    function failureText(status) {
        return status === 0xFE ? dspiLink.lockRefusal() : status === 0xFF ? "the device did not answer" : "error " + status
    }
    function warn(title, text) {
        warnDialog.title = title
        warnDialog.message = text
        warnDialog.open()
    }

    // While the device is busy with one operation, the next question waits:
    // what it asks depends on how that one ends
    property var waiting: []
    function whenIdle(ask) {
        var serial = bridge.selectedSerial
        if (bridge.operation === "") ask()
        else waiting = waiting.concat([function () { if (bridge.selectedSerial === serial) ask() }])
    }
    Connections {
        target: bridge
        function onOperationChanged() {
            while (bridge.operation === "" && actions.waiting.length > 0) {
                var next = actions.waiting[0]
                actions.waiting = actions.waiting.slice(1)
                next()
            }
        }
    }

    // ── Save ──
    // The save itself, to the active preset, then done(status); a failure is
    // reported, and `aborting` names what does not happen then
    function store(aborting, done) {
        var slot = bridge.activePresetSlot
        if (bridge.presetName(slot) === "") bridge.setPresetName(slot, "Preset " + (slot + 1))
        bridge.savePreset(slot, function (status) {
            if (status !== 0 && aborting !== null)
                warn("Save Failed", "The preset could not be saved (" + failureText(status) + ")." + (aborting ? " " + aborting : ""))
            done(status)
        })
    }
    // Save Preset. Asks first when an automation changed the sound
    function save() { whenIdle(askSave) }
    function askSave() {
        if (!bridge.connected) return
        var automatic = bridge.saving.automaticText || ""
        if (automatic === "") { saveNow(); return }
        saveDialog.title = "Save \"" + title(bridge.activePresetSlot) + "\"?"
        saveDialog.message = automatic
        saveDialog.open()
    }
    function saveNow() {
        var t = title(bridge.activePresetSlot)
        store("", function (status) { if (status === 0) bridge.showSuccess("Saved \"" + t + "\"", 3) })
    }

    // ── Unsaved changes ──
    // Before anything that would lose them: Save stores them in the active
    // preset, Discard carries on without, Cancel stops. ask: { proceed(choice),
    // aborting, cancelled(), failed(status), automatic }: `proceed` runs with
    // "none", "save" (already saved) or "discard"; a failed save goes to
    // `failed`, or is reported with `aborting`; `automatic` asks as well when
    // only an automation changed the sound.
    function withUnsaved(ask) { whenIdle(function () { askUnsaved(ask) }) }
    function askUnsaved(ask) {
        var automatic = bridge.saving.automaticText || ""
        if (!bridge.connected || !(bridge.presetDirty || (ask.automatic && automatic !== ""))) { ask.proceed("none"); return }
        var lines = bridge.presetChanges(), predate = bridge.saving.changesPredate === true
        var shown = lines.slice(0, 15).map(function (l) { return { text: l } })
        if (lines.length > 15) {
            var more = lines.length - 15
            shown.push({ text: "…and " + more + " more change" + (more === 1 ? "" : "s") })
        }
        var parts = []
        if (lines.length > 0) {
            parts.push("The current preset has unsaved changes. Save before continuing?")
            if (predate) parts.push("There are also changes from before this app connected.")
        } else {
            parts.push("The current preset has unsaved changes" + (predate ? " from before this app connected" : "") + ". Save before continuing?")
        }
        if (automatic !== "") parts.push(automatic)
        unsavedDialog.message = parts.join("\n\n")
        unsavedDialog.details = shown
        unsavedDialog.ask = ask
        unsavedDialog.open()
    }

    // ── Load, copy ──
    function loadFailed(status) {
        warn("Load Failed", status === 3 ? "The preset is damaged. Nothing was changed."
                                         : "The preset could not be loaded (" + failureText(status) + ").")
    }
    function load(slot) {
        withUnsaved({ aborting: "The preset was not switched.", proceed: function () {
            bridge.loadPreset(slot, function (status) { if (status !== 0) loadFailed(status) })
        } })
    }
    // The live sound into another slot; the active preset stays active
    function copy(destination) { whenIdle(function () { askCopy(destination) }) }
    function askCopy(destination) {
        if (destination === bridge.activePresetSlot) return
        if (!bridge.isPresetOccupied(destination)) { copyAsking(destination); return }
        replaceDialog.destination = destination
        replaceDialog.title = "Replace \"" + title(destination) + "\"?"
        replaceDialog.message = "Preset " + (destination + 1) + " becomes a copy of \"" + title(bridge.activePresetSlot) + "\" and keeps its name."
        replaceDialog.open()
    }
    function copyAsking(destination) {
        var source = bridge.activePresetSlot, serial = bridge.selectedSerial
        withUnsaved({ aborting: "Nothing was copied.", automatic: true, proceed: function (choice) {
            if (choice !== "discard") { copyNow(source, destination, serial); return }
            bridge.loadPreset(source, function (status) {
                if (status !== 0) loadFailed(status)
                else copyNow(source, destination, serial)
            })
        } })
    }

    function copyNow(source, destination, serial) {
        if (bridge.selectedSerial !== serial) return
        if (bridge.presetName(destination) === "") bridge.setPresetName(destination, "Preset " + (destination + 1))
        bridge.copyPreset(source, destination, function (status) {
            if (status === 0) return
            // A save makes its slot active, so the copy itself was made
            if (bridge.activePresetSlot === destination)
                warn("Preset " + (destination + 1) + " Is Now Active", "The copy was made, but \"" + title(source) + "\" could not be loaded again (" + failureText(status) + ").")
            else warn("Copy Failed", "The preset could not be copied (" + failureText(status) + ").")
        })
    }

    // ── Undo the last save or clear ──
    // "" while the device has none to offer
    readonly property int undoKind: bridge.connected ? bridge.saving.undoKind || 0 : 0
    readonly property string undoTitle: undoKind === 0 ? "" : "Undo " + (undoKind === 1 ? "Save" : "Clear") + " of Preset " + (bridge.saving.undoSlot + 1) + "…"
    function undo() { whenIdle(askUndo) }
    function askUndo() {
        if (undoKind === 0) return
        var slot = bridge.saving.undoSlot, isSave = undoKind === 1
        undoDialog.kind = undoKind
        undoDialog.slot = slot
        undoDialog.title = isSave ? "Undo the last save of \"" + title(slot) + "\"?" : "Bring back preset " + (slot + 1) + "?"
        var text = isSave ? "The preset goes back to what it was before that save, or to empty if that was its first. The version saved then is lost."
                          : "The preset comes back with its name, as it was before you cleared it."
        if (slot === bridge.activePresetSlot)
            text += bridge.presetDirty ? " An earlier version is loaded at once, so your unsaved changes are lost too."
                                       : " An earlier version is loaded at once."
        undoDialog.message = text
        undoDialog.buttons = [{ key: "cancel", text: "Cancel" }, { key: "undo", text: isSave ? "Undo Save" : "Bring Back", role: "primary" }]
        undoDialog.open()
    }

    // ── Rename, clear ──
    function rename(slot) {
        renameDialog.slot = slot
        renameDialog.shown = bridge.presetName(slot)
        renameDialog.inputText = renameDialog.shown
        renameDialog.open()
    }
    function clear(slot) { clearDialog.slot = slot; clearDialog.open() }
    function clearAll() { clearAllDialog.open() }

    // ── Revert, Reset Sound, Erase Device ──
    function revert() { revertDialog.open() }
    function resetSound() { resetDialog.open() }
    function erase() {
        eraseDialog.serial = bridge.selectedSerial
        var parts = [{ key: "1", text: "Presets", checked: false },
                     { key: "2", text: "Device settings, with pins and controls", checked: false }]
        if (bridge.radioPresent) parts.push({ key: "4", text: "Wireless settings, with networks and paired devices", checked: false })
        eraseDialog.checks = parts
        eraseDialog.open()
    }

    AppDialog {
        id: warnDialog
        icon: "warning"
        iconTint: "#ff9f0a"
        buttons: [{ key: "ok", text: "OK", role: "primary" }]
    }
    AppDialog {
        id: doneDialog
        icon: "check"
        iconTint: "#32d74b"
        title: "Success"
        buttons: [{ key: "ok", text: "OK", role: "primary" }]
    }
    AppDialog {
        id: saveDialog
        icon: "save"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "save", text: "Save", role: "primary" }]
        onChosen: if (key === "save") actions.saveNow()
    }
    AppDialog {
        id: unsavedDialog
        property var ask: null
        icon: "warning"
        iconTint: "#ff9f0a"
        title: "Unsaved Changes"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "discard", text: "Discard" }, { key: "save", text: "Save", role: "primary" }]
        onChosen: {
            var a = ask
            ask = null
            if (!a) return
            if (key === "cancel") { if (a.cancelled) a.cancelled(); return }
            if (key === "save") {
                actions.store(a.failed ? null : a.aborting || "", function (status) {
                    if (status === 0) a.proceed(key)
                    else if (a.failed) a.failed(status)
                })
                return
            }
            a.proceed(key)
        }
    }
    AppDialog {
        id: replaceDialog
        property int destination: 0
        icon: "copy"
        iconTint: "#ff9f0a"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "replace", text: "Replace", role: "destructive" }]
        onChosen: if (key === "replace") actions.copyAsking(destination)
    }
    AppDialog {
        id: undoDialog
        property int kind: 0
        property int slot: 0
        icon: "revert"
        onChosen: {
            if (key !== "undo") return
            deviceSaving.undoPreset(kind, slot, function (result) {
                if (result === 1) actions.warn("Nothing Was Undone", "Another preset was saved or cleared in the meantime. Open the menu again to undo that instead.")
                else if (result !== 0) actions.warn("Undo Failed", "The device did not bring the earlier version back.")
            })
        }
    }
    AppDialog {
        id: renameDialog
        property int slot: 0
        property string shown: ""
        icon: "pencil"
        title: "Rename Preset " + (slot + 1)
        hasInput: true
        placeholder: "Preset " + (slot + 1)
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "rename", text: "Rename", role: "primary" }]
        onChosen: {
            // Empty takes the name away: the slot shows as "Preset N"
            var name = inputText.trim()
            if (key === "rename" && name !== shown) bridge.setPresetName(slot, name)
        }
    }
    AppDialog {
        id: clearDialog
        property int slot: 0
        icon: "warning"
        iconTint: "#ff6961"
        title: "Clear Preset?"
        message: "Clear \"" + actions.label(slot) + "\" and return it to the default sound? You can bring it back with Undo until you save or clear another preset."
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "clear", text: "Clear", role: "destructive" }]
        onChosen: {
            if (key !== "clear") return
            bridge.deletePreset(slot, function (status) {
                if (status !== 0) actions.warn("Clear Failed", "Failed to clear preset (" + actions.failureText(status) + ").")
            })
        }
    }
    AppDialog {
        id: clearAllDialog
        icon: "warning"
        iconTint: "#ff6961"
        title: "Clear All Presets?"
        message: "This clears every preset and its name. Only the last one can be brought back with Undo."
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "clearAll", text: "Clear All", role: "destructive" }]
        onChosen: {
            if (key === "clearAll") clearFrom(0)
        }
        // The first failure stops
        function clearFrom(slot) {
            while (slot < 10 && !bridge.isPresetOccupied(slot)) slot++
            if (slot >= 10) return
            bridge.deletePreset(slot, function (status) {
                if (status === 0) clearFrom(slot + 1)
                else actions.warn("Clear Failed", "Failed to clear preset " + (slot + 1) + " (" + actions.failureText(status) + ").")
            })
        }
    }
    AppDialog {
        id: revertDialog
        icon: "revert"
        title: "Revert to Saved"
        message: "Go back to the preset as it was last saved?\n\n"
                 + (bridge.saving.presetWiring ? "Changes to the sound and to this preset's own wiring since then will be lost. Other device settings stay as they are."
                                               : "Changes to the sound since then will be lost. Device settings stay as they are.")
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "revert", text: "Revert", role: "primary" }]
        onChosen: {
            if (key !== "revert") return
            bridge.loadParams(function (status) {
                if (status === 0) { doneDialog.message = "Preset reverted successfully"; doneDialog.open() }
                else if (status === 2) actions.warn("No Saved Preset", "No saved preset was found.\n\nThe device is using its default sound.")
                else actions.warn("Error", status === 3 ? "Saved data is corrupted" : "Failed to load the preset")
            })
        }
    }
    AppDialog {
        id: resetDialog
        icon: "warning"
        iconTint: "#ff6961"
        title: "Reset Sound"
        message: "Reset filters, mixer and effects to their defaults?\n\nYour saved presets stay as they are until you use Save Preset. Pins, controls and other device settings are not changed."
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "reset", text: "Reset", role: "destructive" }]
        onChosen: {
            if (key !== "reset") return
            bridge.resetSound(function (status) {
                if (status === 0) { doneDialog.message = "The sound was reset"; doneDialog.open() }
                else actions.warn("Error", "Failed to reset the sound")
            })
        }
    }
    AppDialog {
        id: eraseDialog
        property string serial: ""
        icon: "warning"
        iconTint: "#ff6961"
        title: "Erase Device"
        message: "Choose what goes back to its defaults. The device restarts afterwards. This cannot be undone, so make a backup first if you may want something back (File > Back Up Device)."
        primaryEnabled: checkedKeys.length > 0
        enterChoosesPrimary: false
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "erase", text: "Erase", role: "destructive" }]
        onChosen: {
            if (key !== "erase") return
            // The dialog can stay open while another device takes this one's place
            if (!bridge.connected || bridge.selectedSerial !== serial) {
                actions.warn("Nothing Was Erased", "The device was disconnected or replaced while this dialog was open.")
                return
            }
            var parts = 0
            for (var i = 0; i < checkedKeys.length; i++) parts |= Number(checkedKeys[i])
            var reason = deviceSaving.erase(parts)
            if (reason !== "") actions.warn("Erase Failed", "Nothing was erased (" + reason + ").")
        }
    }
}

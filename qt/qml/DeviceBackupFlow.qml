import QtQuick 2.15
import Qt.labs.platform 1.1 as Platform
import "components"

// File > Export > Device Backup and File > Import > Device Backup, as the
// Windows Console has them (MainWindow.Backup.cs): everything the device
// stores to one .dspibackup file and back. Both runs change the sound and
// hold the device for their whole length, so each sits behind a progress
// dialog that only the end of the run closes: Cancel asks the run to stop
// and the dialog stays until it has. From the first dialog to the last,
// `deviceBackup.busy` keeps the menu items off and the app from quitting.
Item {
    id: flow
    // The Documents folder, where the pickers start
    property url folder

    // Bits of dspi_backup_start_restore
    readonly property int optPresets: 1
    readonly property int optRemovePresets: 2
    readonly property int optHardwareIo: 4
    readonly property int optDeviceSettings: 8
    readonly property int optControlSurfaces: 16
    readonly property int optControlInterfaces: 32
    readonly property int optWireless: 64

    function bulletList(heading, lines) {
        return heading + "\n" + lines.map(function (l) { return "\u2022 " + l }).join("\n")
    }

    // ── Shared ──

    // A short result, or (scrolls) a long one that scrolls and can be copied. kind:
    // "Success", "Information" or "Error", the Windows dialog titles.
    function showResult(kind, text, scrolls) {
        result.title = kind
        result.icon = kind === "Success" ? "check" : kind === "Error" ? "warning" : "info"
        result.iconTint = kind === "Success" ? "#32d74b" : kind === "Error" ? "#ff9f0a" : "#0a7cff"
        result.longMessage = scrolls === true
        result.message = text
        result.open()
    }
    function end() { deviceBackup.dialogsOpen = false }

    AppDialog {
        id: result
        buttons: [{ key: "ok", text: "OK", role: "primary" }]
        onChosen: flow.end()
    }

    // The run's progress. Cancel (or Escape) asks the run to stop and says
    // so; the dialog stays until the run has stopped.
    AppDialog {
        id: progress
        property string cancellingText: ""
        property var startRun: null
        holdOpen: true
        icon: "drive"
        progress: deviceBackup.cancelling ? 0 : deviceBackup.fraction
        progressBusy: deviceBackup.cancelling
        message: deviceBackup.cancelling ? cancellingText : deviceBackup.status
        // Nothing more to press once cancelling
        buttons: deviceBackup.cancelling ? [] : [{ key: "cancel", text: "Cancel" }]
        onChosen: if (key === "cancel") deviceBackup.cancel()
        // The run starts only once the dialog is on screen
        onOpened: {
            var run = startRun
            startRun = null
            if (run && !run()) {
                close()
                flow.showResult("Information", (deviceBackup.kind === "restore" ? "The restore" : "The backup")
                                + " did not start: " + (bridge.connected ? "another backup or restore is running."
                                                                          : "the device is not connected.")
                                + " Nothing was changed.")
            }
        }
    }
    function runWithProgress(title, cancellingText, run) {
        progress.title = title
        progress.cancellingText = cancellingText
        progress.startRun = run
        progress.open()
    }

    Connections {
        target: deviceBackup
        function onFinished(r) {
            progress.close()
            if (r.kind === "backup") flow.backupFinished(r)
            else flow.restoreFinished(r)
        }
    }

    // ── Export > Device Backup ──

    function exportBackup() {
        if (deviceBackup.busy) return
        deviceBackup.dialogsOpen = true
        if (!bridge.connected) { showResult("Error", "Not connected to device"); return }
        confirm.open()
    }

    // Before anything touches the device: what the backup does to the
    // sound, and what it can't take
    AppDialog {
        id: confirm
        icon: "drive"
        title: "Back Up Device"
        message: "A device backup saves everything this device stores to one file: every stored preset, "
                 + "the startup preset, the device's names and settings, and its Control Surfaces, "
                 + "control interface and wireless settings.\n\n"
                 + "To read the stored presets, the device switches to each one in turn for a moment, so the "
                 + "sound will change briefly while the backup runs. Pause playback or turn the amplifier "
                 + "down first.\n\n"
                 + "When it finishes, the preset you are on and any unsaved changes are put back."
        note: "Not included: the Wi-Fi password and Bluetooth pairings, which cannot be read from the device."
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "backup", text: "Back Up", role: "primary" }]
        onChosen: {
            if (key !== "backup") { flow.end(); return }
            // Where to save comes first, so a cancelled picker costs nothing
            saveDialog.currentFile = flow.folder + "/" + deviceBackup.suggestedFileName() + ".dspibackup"
            saveDialog.open()
        }
    }

    Platform.FileDialog {
        id: saveDialog
        title: "Export Device Backup"
        fileMode: Platform.FileDialog.SaveFile
        folder: flow.folder
        nameFilters: ["DSPi Device Backup (*.dspibackup)"]
        defaultSuffix: "dspibackup"
        onRejected: flow.end()
        onAccepted: {
            var target = file
            flow.runWithProgress("Backing Up Device", "Cancelling, putting the device back...",
                                 function () { return deviceBackup.startBackup(target) })
        }
    }

    function backupFinished(r) {
        if (r.writeError) { showResult("Error", "Failed to write file: " + r.writeError); return }
        if (r.ok) { backupSaved(r, ""); return }
        // Every preset was read; only the put-back failed. Still worth keeping.
        if (r.fileName) { backupSaved(r, r.message); return }
        if (r.lockRefused) {
            showResult("Information", r.lastRefusal + ". Nothing was backed up" + (r.retryHint || "") + ".")
            return
        }
        if (r.cancelled) {
            // The core adds what could not be put back, if anything
            var plain = "The backup was cancelled."
            var msg = r.message || ""
            var extra = msg.indexOf(plain + " ") === 0 ? "\n\n" + msg.substring(plain.length + 1) : ""
            showResult("Information", "Backup cancelled, nothing was saved." + extra)
            return
        }
        if (r.crashed) { showResult("Error", "The backup could not be completed: " + r.message); return }
        showResult("Error", r.message)
    }

    function backupSaved(r, putBackProblem) {
        var sections = []
        if (putBackProblem !== "")
            sections.push("The backup was saved, but the device may not be back on its previous preset.\n\n" + putBackProblem)
        else
            sections.push("Device backup saved to \"" + r.fileName + "\".")
        var presets = r.presetCount || 0
        var count = presets === 1 ? "1 stored preset" : presets + " stored presets"
        sections.push(r.unsavedChanges ? count + " backed up, and the unsaved changes you had." : count + " backed up.")
        var warnings = r.warnings || []
        if (warnings.length > 0) sections.push(bulletList("Not everything could be read:", warnings))
        var text = sections.join("\n\n")
        if (putBackProblem === "" && warnings.length === 0) showResult("Success", text)
        else showResult("Information", text, true)
    }

    // ── Import > Device Backup (restore) ──

    function importBackup() {
        if (deviceBackup.busy) return
        deviceBackup.dialogsOpen = true
        if (!bridge.connected) { showResult("Error", "Not connected to device"); return }
        openDialog.open()
    }

    Platform.FileDialog {
        id: openDialog
        title: "Import Device Backup"
        fileMode: Platform.FileDialog.OpenFile
        folder: flow.folder
        nameFilters: ["DSPi Device Backup (*.dspibackup *.json)", "All files (*)"]
        onRejected: flow.end()
        onAccepted: {
            var info = deviceBackup.inspect(file)
            if (!info.ok) { flow.showResult("Error", info.error); return }
            flow.askRestoreOptions(info)
        }
    }

    // Where the backup came from, what restoring it does, and what to
    // restore. Every part is ticked; a part the file doesn't hold is shown
    // off and greyed. Enter doesn't press Restore: it must not replace a
    // device's presets.
    function askRestoreOptions(info) {
        var a = info.available
        var n = info.presetCount
        var presetLabel = n === null || n === undefined ? "Presets"
                        : n === 1 ? "Presets (1 preset)"
                        : n === 0 ? "Presets (no stored presets)"
                        : "Presets (" + n + " presets)"
        function option(key, label, available, extra) {
            var o = { key: key, text: available ? label : label + " (not in this backup)", checked: available, enabled: available }
            for (var k in extra) o[k] = extra[k]
            return o
        }
        options.message = info.provenance + "\n\n"
            + "Restoring replaces the presets and settings on the connected device with the ones ticked below. "
            + "The sound will change while it runs, so pause playback or turn the amplifier down first."
        options.note = info.warning || ""
        options.checks = [
            option("presets", presetLabel, a.presets),
            option("removePresets", "Remove presets that are not in the backup", a.removePresets, { indent: 25, requires: "presets" }),
            option("hardwareIo", "Hardware configuration (pins, clocks, inputs and outputs)", a.hardwareIo),
            option("deviceSettings", "Device settings (device and input names, output latency)", a.deviceSettings),
            option("controlSurfaces", "Control Surfaces", a.controlSurfaces),
            option("controlInterfaces", "Control interfaces (UART / I2C)", a.controlInterfaces),
            option("wireless", "Wireless settings", a.wireless)
        ]
        options.open()
    }

    AppDialog {
        id: options
        readonly property var mainKeys: ["presets", "hardwareIo", "deviceSettings", "controlSurfaces", "controlInterfaces", "wireless"]
        function ticked(key) { return checkedKeys.indexOf(key) >= 0 && checkUsable(checks.filter(function (c) { return c.key === key })[0] || {}) }
        icon: "drive"
        title: "Restore Device Backup"
        enterChoosesPrimary: false
        primaryEnabled: { checkedKeys; return mainKeys.some(function (k) { return options.ticked(k) }) }
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "restore", text: "Restore", role: "primary" }]
        onChosen: {
            if (key !== "restore") { flow.end(); return }
            // Unplugged while the options were up
            if (!bridge.connected) { flow.showResult("Error", "Not connected to device"); return }
            var bits = 0
            if (ticked("presets")) bits |= flow.optPresets
            if (ticked("presets") && ticked("removePresets")) bits |= flow.optRemovePresets
            if (ticked("hardwareIo")) bits |= flow.optHardwareIo
            if (ticked("deviceSettings")) bits |= flow.optDeviceSettings
            if (ticked("controlSurfaces")) bits |= flow.optControlSurfaces
            if (ticked("controlInterfaces")) bits |= flow.optControlInterfaces
            if (ticked("wireless")) bits |= flow.optWireless
            flow.runWithProgress("Restoring Device Backup", "Cancelling, finishing the current step...",
                                 function () { return deviceBackup.startRestore(bits) })
        }
    }

    function restoreFinished(r) {
        if (r.crashed) {
            // Anything but a device problem: nothing is known about the device
            showResult("Error", "The restore stopped partway through: " + r.message + "\n\n"
                       + "The device may now hold a mix of its previous settings and the restored ones. "
                       + "Reconnect and restore again, or load a stored preset to get back to a known state.")
            return
        }
        if (r.lockRefused) {
            showResult("Information", r.lastRefusal + ". Nothing was restored" + (r.retryHint || "") + ".")
            return
        }
        var sections = []
        if (r.cancelled && !r.wroteAnything)
            sections.push("The restore was cancelled before anything was written. The device is as it was.")
        else if (r.cancelled)
            sections.push("The restore was cancelled. The device now holds a mix of restored and previous settings. "
                          + "Restore again to finish, or load a stored preset to get back to a known state.")
        else if (r.abortReason && !r.wroteAnything)
            sections.push(r.abortReason + "\n\nNothing had been written to the device yet.")
        else if (r.abortReason)
            sections.push(r.abortReason + "\n\nThe device may now hold a mix of restored and previous settings. "
                          + "Reconnect and restore again to finish.")
        else if (r.completed)
            sections.push("Device backup restored.")

        var restored = r.presetsRestored || [], removed = r.presetsRemoved || []
        if (restored.length > 0)
            sections.push(restored.length === 1 ? "Restored 1 preset: " + restored[0] + "."
                                                : "Restored " + restored.length + " presets: " + restored.join(", ") + ".")
        if (removed.length > 0)
            sections.push(removed.length === 1 ? "Removed 1 preset that was not in the backup: " + removed[0] + "."
                                               : "Removed " + removed.length + " presets that were not in the backup: " + removed.join(", ") + ".")
        var skipped = (r.presetSkips || []).concat(r.skipped || [])
        if (skipped.length > 0) sections.push(bulletList("Skipped:", skipped))
        if ((r.failed || []).length > 0) sections.push(bulletList("The device did not accept:", r.failed))
        if ((r.notes || []).length > 0) sections.push(bulletList("Notes:", r.notes))

        // Anything skipped, refused or cut short isn't a success
        var clean = r.completed && !r.hasProblems
        var text = sections.join("\n\n")
        if (clean && (r.notes || []).length === 0) showResult("Success", text)
        else showResult(clean ? "Success" : "Information", text, true)
    }
}

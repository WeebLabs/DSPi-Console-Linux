import QtQuick 2.15
import Qt.labs.platform 1.1 as Platform
import "components"

// File > Back Up Device and File > Restore Device from Backup (macOS
// DeviceBackupActions.swift): everything the device stores to one .dspibackup
// file and back. Both runs hold the device for their whole length, so each
// sits behind a progress dialog that only the end of the run closes: Cancel
// asks the run to stop and the dialog stays until it has. From the first
// dialog to the last, `deviceBackup.busy` keeps the menu items off and the
// app from quitting.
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

    readonly property string backupTitle: "Back Up Device"
    readonly property string restoreTitle: "Restore Device from Backup"

    function presetText(n) { return n + " preset" + (n === 1 ? "" : "s") }

    // ── Shared ──

    // How it went: `ok` with a check mark, else with a warning; undefined for
    // neither. A long text scrolls and can be copied.
    function showResult(title, text, ok, scrolls) {
        result.title = title
        result.icon = ok === undefined ? "info" : ok ? "check" : "warning"
        result.iconTint = ok === undefined ? "#0a7cff" : ok ? "#32d74b" : "#ff9f0a"
        result.longMessage = scrolls === true
        result.message = text
        result.open()
    }
    // Ready for a run: connected, and the board has said what it is
    function deviceReady(title) {
        if (!bridge.connected) showResult(title, "No device connected.", false)
        else if (!deviceBackup.check().identified) showResult(title, "Still identifying the device. Try again in a moment.", false)
        else return true
        return false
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
                flow.showResult(title, bridge.connected ? "Another backup or restore is running." : "No device connected.", false)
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

    // ── Back up ──

    function exportBackup() {
        if (deviceBackup.busy) return
        deviceBackup.dialogsOpen = true
        if (!deviceReady(backupTitle)) return
        var state = deviceBackup.check()
        if (state.blocked) { showResult(backupTitle, state.blocked, false); return }
        var questions = []
        if (state.controlsUnreadable)
            questions.push({ title: "Back Up Without Control Surfaces?",
                             text: "This version of DSPi Console cannot read the control surfaces on the connected firmware, so "
                                   + "they would be missing from the backup. Updating the firmware keeps them, and they can be "
                                   + "backed up afterwards." })
        if (state.presetCount > 1)
            questions.push({ title: backupTitle,
                             text: "Each of the " + state.presetCount + " stored presets is loaded in turn to read it, then the "
                                   + "current preset is loaded again. "
                                   + (state.canMute ? "The outputs are muted meanwhile."
                                                    : "This firmware cannot mute the outputs meanwhile, so turn the amplifier down first.") })
        confirm.questions = questions
        confirm.next()
    }

    // What to know before the file is chosen, one question at a time
    AppDialog {
        id: confirm
        property var questions: []
        function next() {
            if (questions.length === 0) {
                saveDialog.currentFile = flow.folder + "/" + deviceBackup.suggestedFileName() + ".dspibackup"
                saveDialog.open()
                return
            }
            title = questions[0].title
            message = questions[0].text
            questions = questions.slice(1)
            open()
        }
        icon: "drive"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "continue", text: "Continue", role: "primary" }]
        onChosen: if (key === "continue") next(); else flow.end()
    }

    Platform.FileDialog {
        id: saveDialog
        title: flow.backupTitle
        fileMode: Platform.FileDialog.SaveFile
        folder: flow.folder
        nameFilters: ["DSPi Device Backup (*.dspibackup)"]
        defaultSuffix: "dspibackup"
        onRejected: flow.end()
        onAccepted: {
            var target = file
            flow.runWithProgress(flow.backupTitle, "Cancelling, putting the device back...",
                                 function () { return deviceBackup.startBackup(target) })
        }
    }

    function backupFinished(r) {
        if (r.writeError) { showResult(backupTitle, "Failed to write file: " + r.writeError, false); return }
        if (!r.ok) {
            showResult(backupTitle, r.crashed ? "The backup was not made. " + r.message : r.message, r.cancelled ? undefined : false)
            return
        }
        var lines = ["Saved " + presetText(r.presetCount) + " and the device settings.",
                     "Wi-Fi network details and DSPi Link pairing are not part of a backup."]
        if (r.problem) lines.push(r.problem + ".")
        showResult(backupTitle, lines.join("\n\n"), !r.problem)
    }

    // ── Restore ──

    function importBackup() {
        if (deviceBackup.busy) return
        deviceBackup.dialogsOpen = true
        if (deviceReady(restoreTitle)) openDialog.open()
    }

    Platform.FileDialog {
        id: openDialog
        title: flow.restoreTitle
        fileMode: Platform.FileDialog.OpenFile
        folder: flow.folder
        nameFilters: ["DSPi Device Backup (*.dspibackup *.json)", "All files (*)"]
        onRejected: flow.end()
        onAccepted: {
            var info = deviceBackup.inspect(file)
            if (!info.ok) { flow.showResult(flow.restoreTitle, info.error, false); return }
            flow.askRestoreOptions(info)
        }
    }

    // Where the backup came from, what restoring it does, and what to
    // restore (macOS restores all of it, and leaves presets the backup does
    // not hold). Every part is ticked; a part the file doesn't hold is shown
    // off and greyed. Enter doesn't press Restore: it must not replace a
    // device's presets.
    function askRestoreOptions(info) {
        var a = info.available
        var n = info.presetCount
        var presetLabel = n === 0 ? "Presets (none stored)" : "Presets (" + n + ")"
        function option(key, label, available, extra) {
            var o = { key: key, text: available ? label : label + " (not in this backup)", checked: available, enabled: available }
            for (var k in extra) o[k] = extra[k]
            return o
        }
        var text = [info.provenance ? "Backed up from " + info.provenance + ", with " + presetText(n) + "."
                                    : "This backup holds " + presetText(n) + ".",
                    "Restoring overwrites what is ticked below. Audio is interrupted while it runs."]
        if (info.soundChanged) text.push("Unsaved changes to the current sound are lost.")
        if (info.platformDiffers || info.firmwareDiffers)
            text.push("The connected device runs " + info.devicePlatform + (info.firmwareDiffers ? " with different firmware" : "")
                      + ". Settings it does not support are skipped and listed when the restore finishes.")
        if (info.newerSchema)
            text.push("This backup was made by a newer DSPi Console. Anything this version does not understand is skipped.")
        if (!info.canMute) text.push("This firmware cannot mute the outputs during the restore, so turn the amplifier down first.")
        options.message = text.join("\n\n")
        options.checks = [
            option("presets", presetLabel, a.presets),
            option("removePresets", "Remove presets that are not in the backup", a.removePresets, { indent: 25, requires: "presets" }),
            option("hardwareIo", "Inputs and outputs (pins, clocks, DAC mute)", a.hardwareIo),
            option("deviceSettings", "Device settings (names, volume, saving, latency)", a.deviceSettings),
            option("controlSurfaces", "Control surfaces and automations", a.controlSurfaces),
            option("controlInterfaces", "UART / I2C interfaces", a.controlInterfaces),
            option("wireless", "Wireless inputs", a.wireless)
        ]
        options.open()
    }

    AppDialog {
        id: options
        readonly property var mainKeys: ["presets", "hardwareIo", "deviceSettings", "controlSurfaces", "controlInterfaces", "wireless"]
        function ticked(key) { return checkedKeys.indexOf(key) >= 0 && checkUsable(checks.filter(function (c) { return c.key === key })[0] || {}) }
        icon: "drive"
        title: flow.restoreTitle
        enterChoosesPrimary: false
        primaryEnabled: { checkedKeys; return mainKeys.some(function (k) { return options.ticked(k) }) }
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "restore", text: "Restore", role: "primary" }]
        onChosen: {
            if (key !== "restore") { flow.end(); return }
            // Unplugged while the options were up
            if (!bridge.connected) { flow.showResult(flow.restoreTitle, "No device connected.", false); return }
            var bits = 0
            if (ticked("presets")) bits |= flow.optPresets
            if (ticked("presets") && ticked("removePresets")) bits |= flow.optRemovePresets
            if (ticked("hardwareIo")) bits |= flow.optHardwareIo
            if (ticked("deviceSettings")) bits |= flow.optDeviceSettings
            if (ticked("controlSurfaces")) bits |= flow.optControlSurfaces
            if (ticked("controlInterfaces")) bits |= flow.optControlInterfaces
            if (ticked("wireless")) bits |= flow.optWireless
            flow.runWithProgress(flow.restoreTitle, "Cancelling, putting the device back...",
                                 function () { return deviceBackup.startRestore(bits) })
        }
    }

    function restoreFinished(r) {
        if (r.lockRefused) { showResult(restoreTitle, "Nothing was restored: " + r.lastRefusal + ".", false); return }
        var lines = [], presets = r.presetsRestored, removed = r.presetsRemoved, settings = r.settingsRestored, skipped = r.skipped
        var stopped = r.cancelled || r.aborted
        if (r.cancelled) lines.push("The restore was cancelled.")
        else if (r.aborted) lines.push("The restore stopped early. " + r.aborted)
        lines.push(presets.length === 0 ? "No presets were restored."
                                        : "Restored " + presetText(presets.length) + ": " + presets.join(", ") + ".")
        if (removed.length > 0)
            lines.push("Removed " + presetText(removed.length) + " not in the backup: " + removed.join(", ") + ".")
        if (settings.length > 0) lines.push("Also restored: " + settings.join(", ") + ".")
        if (r.settingsPutBack) lines.push(r.settingsPutBack)
        if (skipped.length > 0)
            lines.push("Skipped:\n" + skipped.map(function (l) { return "\u2022 " + l }).join("\n"))
        if (!stopped) lines.push("Wi-Fi network details and DSPi Link pairing are not part of a backup and were left as they are.")
        var fine = skipped.length === 0 && !r.aborted
        showResult(restoreTitle, lines.join("\n\n"), r.cancelled && fine ? undefined : fine, true)
    }
}

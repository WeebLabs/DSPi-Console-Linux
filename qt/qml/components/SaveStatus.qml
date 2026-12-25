import QtQuick 2.15

// What the device is doing about changed settings, in words (macOS
// SaveStatus): from bridge.saving, for the bar in Settings and the reminder
// in the main window.
QtObject {
    readonly property var saving: bridge.saving
    readonly property bool supported: saving.supported === true
    // SAVE_STATUS_*: 1 saved, 2 saving, 3 waits for silence, 4 only a volume waits, 5 held, 6 failed
    readonly property int status: supported ? saving.status : 0
    readonly property bool failed: status === 6
    readonly property bool saved: status === 1
    // Settings that would be lost with the power off (a volume alone is not worth a glance)
    readonly property bool waitsForSilence: status === 3
    readonly property bool canSaveNow: status === 2 || status === 3 || status === 4 || failed
    readonly property bool temporary: supported && saving.temporary === true

    readonly property string title: {
        switch (status) {
        case 1: return "All changes saved"
        case 2: return saving.seconds > 0 ? "Saving in " + saving.seconds + " s" : "Saving"
        case 3: return "Saves when the audio stops"
        case 4: return "Volume saves when the audio stops"
        case 5: return "Applying changes"
        case 6: return "The last save did not work"
        }
        return ""
    }
    readonly property string detail: {
        switch (status) {
        case 1: return "Everything on this page is stored on the device."
        case 2: return "Changes are active now. Further changes start the wait again."
        case 3: case 4: return "Changes are active now. Saving mutes the audio for a moment, so the device waits until nothing is playing."
        case 5: return "The device saves everything at once when this has finished."
        case 6: return "Your changes are active but not stored yet. The device tries again after the next change."
        }
        return ""
    }
    readonly property string icon: failed ? "warning" : saved ? "check-circle" : status === 3 || status === 4 ? "clock" : "arrow-down-circle"
    readonly property string saveText: failed ? "Try Again" : "Save Now"
    readonly property string saveHelp: "Save without waiting. Audio is muted for a moment."
}

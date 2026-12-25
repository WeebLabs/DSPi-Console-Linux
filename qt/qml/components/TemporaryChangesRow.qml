import QtQuick 2.15

// Settings that a control or an automation changed, with the choice to keep
// them (macOS TemporaryChangesRow).
StatusNote {
    // Where the change is already in view, naming it again is noise
    property bool namesSubject: true
    readonly property string by: bridge.saving.temporaryByAutomation ? "hanged by an automation" : "hanged by a control"
    icon: bridge.saving.temporaryByAutomation ? "bolt" : "dial"
    title: namesSubject ? bridge.saving.temporaryText + " c" + by : "C" + by
    detail: "Lasts until the device restarts, unless you keep it."
    SmallButton { text: "Discard"; help: "Go back to the stored settings"; onClicked: deviceSaving.resolveTemporary(false) }
    SmallButton { text: "Keep"; help: "Store these settings on the device"; onClicked: deviceSaving.resolveTemporary(true) }
}

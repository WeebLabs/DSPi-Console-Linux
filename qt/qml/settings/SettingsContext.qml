import QtQuick 2.15

// Shared state for the Settings pages: the app and window, and navigation.
// Changes go to the device at once, which stores them by itself (see
// DeviceSaveBar); the Bluetooth input's edits wait in `wifi.bluetoothEdits`.
QtObject {
    id: ctx
    property var app                 // main window (graph preferences live there)
    property var window              // the Settings window
    signal navigateRequested(string pageId)
    function navigate(pageId) { navigateRequested(pageId) }

    // ── Pins ──

    // Who holds a GPIO ("" = free), from the device's claim list
    function ownerOf(pin) { return bridge.pinOwner(pin, 0, 0) }
    function optionIndex(options, value) {
        for (var i = 0; i < options.length; i++) if (options[i].value === value) return i
        return -1
    }

    // A PIN_CONFIG_* status as a sentence ("" for success)
    function statusText(code, pin) {
        switch (code) {
        case 0: return ""
        case 1: return pin !== undefined ? "GPIO " + pin + " can't be used for this." : "That pin can't be used for this."
        case 2: {
            var who = pin !== undefined ? ownerOf(pin) : ""
            return pin !== undefined ? "GPIO " + pin + " is already assigned" + (who !== "" ? " to " + who : "") + "."
                                     : "That pin is already in use."
        }
        case 3: return "This isn't supported on this device."
        case 4: return "Turn this off before changing it."
        case 5: return "That value is out of range."
        case 255: return "The device did not respond."
        default: return "Error " + code + "."
        }
    }
}

import QtQuick 2.15
import QtTest 1.15
import "../../qml"

// The Settings window with no device
Item {
    id: root
    width: 100
    height: 100
    property int titlebarHeight: 30

    QtObject {
        id: bridge
        property string operation: ""
        property bool connected: false
        property bool radioPresent: false
        property bool isRemote: false
        property string selectedSerial: ""
        property var hardware: ({ dacMuteEnabled: false, dacMuteActiveLow: false, dacMutePin: 0, dacMuteHoldMs: 0, dacMuteReleaseMs: 0 })
        property int presetStartupMode: 0
        property int presetDefaultSlot: 0
        property int activePresetSlot: 0
        property bool presetDirty: false
        property var saving: ({ supported: false })
        function presetName() { return "" }
        function isPresetOccupied() { return false }
        property var latency: ({ supported: false })
        signal statusChanged()
        signal stateChanged()
    }
    QtObject {
        id: updater
        property bool canInstall: false
        signal upToDate()
        signal updateFound()
        signal checkFailed()
        signal installStarted()
        signal quitRequested()
    }
    QtObject { id: deviceSaving; property bool hasUndo: false; property bool canUndo: false; property bool undoing: false; property string undoSubject: "" }
    QtObject { id: deviceBackup; property bool running: false; signal finished() }
    QtObject { id: wifi; property var inputs: ({}) }
    QtObject {
        id: controlSurfaces
        property bool supported: false
        property bool hasAutomations: false
        property bool hasAux: false
        property bool loaded: false
        property int revision: 0
        signal changed()
    }
    QtObject { id: windowEffects; property bool blurAvailable: false; function decorate() {} }
    SettingsWindow { id: win }

    TestCase {
        name: "SettingsWindow"
        when: windowShown

        // Device pages stay listed and explain themselves (macOS)
        function test_offline_pages_data() {
            return [
                { tag: "overview", listed: true }, { tag: "outputs", listed: true }, { tag: "i2s", listed: true },
                { tag: "global", listed: true }, { tag: "surfaces", listed: true }, { tag: "about", listed: true },
                { tag: "inputs", listed: false }, { tag: "control", listed: false }, { tag: "automations", listed: false }
            ]
        }
        function test_offline_pages(data) { compare(!!win.pageAvailable(win.findPage(data.tag)), data.listed) }

        // The bar about saving belongs to the pages stored on the device; the
        // pages with an Apply of their own have nothing to undo (macOS)
        function test_save_bar_pages_data() {
            return [
                { tag: "about", bar: false }, { tag: "graphing", bar: false }, { tag: "overview", bar: true, undo: true },
                { tag: "inputs", bar: true, undo: true, wiring: true }, { tag: "outputs", bar: true, undo: true, wiring: true },
                { tag: "i2s", bar: true, undo: true, wiring: true }, { tag: "global", bar: true, undo: true },
                { tag: "surfaces", bar: true, undo: true }, { tag: "control", bar: true, undo: false },
                { tag: "wireless", bar: true, undo: false }
            ]
        }
        function test_save_bar_pages(data) {
            var p = win.findPage(data.tag)
            compare(p.stored === true, data.bar)
            if (!data.bar) return
            compare(p.noUndo !== true, data.undo)
            compare(p.wiring === true, data.wiring === true)
        }
    }
}

import QtQuick 2.15
import QtQuick.Controls 2.15

// Right-click menu of the preset picker (as on the macOS Console), for the
// active slot. `actions` does the work; the Copy to slot list opens under
// `anchorItem`.
Item {
    id: pm
    property Item anchorItem
    property PresetActions actions
    signal optionsRequested()

    readonly property int slot: bridge.activePresetSlot

    function openAt(item, x, y) {
        var items = [{ key: "save", text: "Save", icon: "save" }]
        if (actions.undoTitle !== "") items.push({ key: "undo", text: actions.undoTitle, icon: "revert" })
        items.push({ separator: true },
                   { key: "options", text: "Preset Options…", icon: "sliders" },
                   { key: "rename", text: "Rename…", icon: "pencil" },
                   { key: "default", text: "Set as Default",
                     enabled: !(bridge.presetStartupMode === 0 && bridge.presetDefaultSlot === slot) },
                   { key: "copy", text: "Copy to…", icon: "copy" })
        if (bridge.isPresetOccupied(slot))
            items.push({ separator: true },
                       { key: "clear", text: "Clear \"" + actions.label(slot) + "\"…", danger: true })
        if (bridge.presetOccupied !== 0)
            items.push({ separator: true },
                       { key: "clearAll", text: "Clear All Slots…", danger: true })
        menu.items = items
        menu.openAt(item, x, y)
    }

    ActionMenu {
        id: menu
        parent: Overlay.overlay
        onTriggered: {
            if (key === "save") pm.actions.save()
            else if (key === "undo") pm.actions.undo()
            else if (key === "options") pm.optionsRequested()
            else if (key === "rename") pm.actions.rename(pm.slot)
            else if (key === "default") bridge.setPresetStartup(0, pm.slot)
            else if (key === "clear") pm.actions.clear(pm.slot)
            else if (key === "clearAll") pm.actions.clearAll()
            else if (key === "copy") {
                var o = []
                for (var i = 0; i < 10; i++)
                    if (i !== pm.slot)
                        o.push({ value: i, prefix: String(i + 1), text: bridge.isPresetOccupied(i) ? pm.actions.title(i) : "Empty" })
                copyMenu.options = o
                copyMenu.openAt(pm.anchorItem)
            }
        }
    }

    ChoiceMenu {
        id: copyMenu
        parent: Overlay.overlay
        alignRight: true
        currentValue: -1
        onChosen: pm.actions.copy(value)
    }
}

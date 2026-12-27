import QtQuick 2.15
import QtTest 1.15
import "../../qml/components"
import "../../qml/settings"

// A drop-down shows the stored value: Qt's moves to the first row when a name
// in its list changes, and keeps a pick that was turned down.
Item {
    id: root
    width: 500; height: 400
    property int rev: 0
    property int stored: 1

    QtObject {
        id: bridge
        property bool connected: true
        property var pinMap: ({ avail: {} })
        function pinChoices() { return [{ pin: 4, note: "Output " + root.rev }, { pin: 5 }, { pin: 6 }] }
        function watchPinMap() {}
        function crossoverType() { return 0 }
    }
    Column {
        width: 400
        SettingsChoiceRow {
            id: row
            title: "Slot"
            options: [{ value: 0, text: "First " + root.rev }, { value: 1, text: "Second" }, { value: 2, text: "Third" }]
            value: root.stored
        }
        StyledComboBox { id: type; model: ["S/PDIF", "I2S", "PWM"]; selected: root.stored; onActivated: if (index !== 2) root.stored = index }
        PinPicker { id: pins; key: "mck"; pin: 6 }
    }
    function box(item) {
        for (var i = 0; i < item.children.length; i++) {
            if (item.children[i].displayText !== undefined && item.children[i].popup) return item.children[i]
            var found = box(item.children[i])
            if (found) return found
        }
        return null
    }

    TestCase {
        name: "Choices"
        when: windowShown
        function test_settings_row_keeps_its_choice() {
            root.stored = 1
            var b = root.box(row)
            compare(b.displayText, "Second")
            root.rev++
            compare(b.displayText, "Second")
            root.stored = 2
            compare(b.displayText, "Third")
        }
        function pick(b, i) {
            b.popup.open()
            tryCompare(b.popup, "opened", true)
            b.currentIndex = i      // as Qt does before it reports the pick
            b.activated(i)
            b.popup.close()
        }
        function test_a_pick_turned_down_springs_back() {
            root.stored = 1
            compare(type.displayText, "I2S")
            pick(type, 2)
            compare(type.displayText, "I2S")
            pick(type, 0)
            compare(type.displayText, "S/PDIF")
        }
        function test_pin_keeps_its_check_mark() {
            compare(pins.currentIndex, 2)
            root.rev++
            bridge.pinMap = { avail: {} }
            compare(pins.currentIndex, 2)
        }
    }
}

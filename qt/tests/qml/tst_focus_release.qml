import QtQuick 2.15
import QtQuick.Controls 2.15
import QtTest 1.15
import "../../qml/components"

// A number field gives the keyboard up for good on Enter: it must not get it
// back when a dialog opened later closes.
TestCase {
    id: tc
    name: "FocusRelease"
    when: windowShown
    width: 400; height: 300

    Component {
        id: windowComponent
        ApplicationWindow {
            property alias field: field
            property alias dialog: dialog
            property real stored: 5
            width: 400; height: 300
            visible: true
            // The field sits in a focus scope of its own, as on a channel page
            FocusScope {
                anchors.fill: parent
                ValueField { id: field; x: 20; y: 20; value: stored; onValueEdited: stored = newValue }
            }
            AppDialog { id: dialog; title: "Clear All?"; buttons: [{ key: "cancel", text: "Cancel" }] }
        }
    }

    function test_field_stays_released() {
        var win = createTemporaryObject(windowComponent, tc)
        win.requestActivate()
        tryCompare(win, "active", true)
        win.field.beginEdit()
        tryVerify(function () { return win.activeFocusItem && win.activeFocusItem.selectedText !== undefined })
        keyClick(Qt.Key_Return)
        tryVerify(function () { return win.activeFocusItem.selectedText === undefined })
        win.dialog.open()
        tryCompare(win.dialog, "opened", true)
        win.dialog.close()
        tryCompare(win.dialog, "visible", false)
        verify(!win.activeFocusItem || win.activeFocusItem.selectedText === undefined)
        keyClick(Qt.Key_7)
        keyClick(Qt.Key_Return)
        compare(win.stored, 5)
    }
}

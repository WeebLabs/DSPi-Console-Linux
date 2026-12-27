import QtQuick 2.15
import QtQuick.Controls 2.15
import QtTest 1.2
import "../../qml/components"

// A question opened from a menu has the keyboard: Enter presses its main
// button, Esc cancels it, though the menu is still fading out.
Item {
    id: root
    width: 600; height: 400
    property bool isMacOS: false

    // As the app menu: a menu with its entries in a second one beside it
    Popup {
        id: menu
        focus: true
        width: 100; height: 100
        exit: Transition { NumberAnimation { property: "opacity"; from: 1; to: 0; duration: 90 } }
        contentItem: Item { focus: true }
        onClosed: sub.close()
    }
    ActionMenu {
        id: sub
        items: [{ key: "ask", text: "Ask…", icon: "chip" }]
        onTriggered: { menu.close(); dialog.open() }
        onClosed: if (menu.visible) menu.contentItem.forceActiveFocus()
    }
    AppDialog {
        id: dialog
        property string answer: ""
        title: "Sure?"
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "ok", text: "Go", role: "primary" }]
        onChosen: answer = key
    }

    TestCase {
        name: "DialogKeys"
        when: windowShown
        function ask() {
            dialog.answer = ""
            menu.open()
            tryCompare(menu, "opened", true)
            sub.openAt(root, 110, 20)
            tryCompare(sub, "opened", true)
            mouseClick(sub.contentItem, 20, 14)
            tryCompare(dialog, "opened", true)
            tryCompare(sub, "visible", false)
            wait(50)
        }
        function test_enter() { ask(); keyClick(Qt.Key_Return); tryCompare(dialog, "answer", "ok") }
        function test_escape() { ask(); keyClick(Qt.Key_Escape); tryCompare(dialog, "answer", "cancel") }
    }
}

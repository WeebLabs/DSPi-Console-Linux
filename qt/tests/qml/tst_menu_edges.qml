import QtQuick 2.15
import QtQuick.Window 2.15
import QtTest 1.15
import "../../qml/components"

// A menu opened from a button at the window's right edge stays inside it, and
// a family's choices, open under the pointer, stay open when it is clicked.
Item {
    id: root
    width: 400
    height: 500

    Item { id: button; x: 340; y: 40; width: 50; height: 28 }
    ChoiceMenu {
        id: flat
        parent: root
        options: [{ text: "Increase", value: 0 }, { text: "Decrease", value: 1 }]
        currentValue: 0
    }
    CascadeMenu {
        id: families
        parent: root
        categories: [{ text: "Volume and Mute", options: [{ text: "Volume", value: 0 }, { text: "Mute", value: 1 }] }]
        currentValue: 0
    }

    TestCase {
        name: "MenuEdges"
        when: windowShown

        function inside(m) {
            verify(m.width > 100, "laid out")
            verify(m.x >= 0 && m.x + m.width <= root.width, m.x + " + " + m.width)
        }
        function test_choices() {
            flat.openAt(button)
            tryCompare(flat, "opened", true)
            inside(flat)
            flat.close()
        }
        function test_families_and_their_choices() {
            families.openAt(button)
            tryCompare(families, "opened", true)
            inside(families)
            families.openSub(0, false)
            tryCompare(families.sub, "opened", true)
            inside(families.sub)
            verify(families.sub.x + families.sub.width <= families.x + 4, "beside the families, not over them")
            families.close()
            tryCompare(families, "visible", false)
        }
        function test_a_click_on_an_open_family() {
            families.openAt(button)
            tryCompare(families, "opened", true)
            mouseMove(families.contentItem, 40, 14)
            tryCompare(families.sub, "opened", true)
            mouseClick(families.contentItem, 40, 14)
            wait(200)
            compare(families.sub.opened, true)
            mouseClick(root, 5, 480)
            tryCompare(families, "visible", false)
            tryCompare(families.sub, "visible", false)
        }
    }
}

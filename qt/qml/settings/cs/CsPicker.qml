import QtQuick 2.15
import QtQuick.Controls 2.15
import "../../components"

// A drop-down button: the current choice and a chevron; opens a ChoiceMenu
// (options may carry section headers) or, with `categories`, a CascadeMenu
// of families. Emits chosen(value). With `ownMenu` it is only the button:
// clicked() opens what its owner shows, and `held` keeps it lit meanwhile.
Rectangle {
    id: picker
    property var options: []
    property var categories: null
    property var value
    property string text: {
        for (var i = 0; i < options.length; i++)
            if (options[i].header === undefined && options[i].value === value) return options[i].text
        return ""
    }
    property int maxWidth: 260
    property bool ownMenu: false
    property bool held: false
    property string tip: ""
    signal chosen(var value)
    signal clicked()

    width: Math.min(maxWidth, label.implicitWidth + 40)
    height: 28
    radius: 7
    opacity: enabled ? 1 : 0.45
    readonly property bool menuOpen: held || (menus.item !== null && (menus.item.flat.visible || menus.item.cascade.visible))
    color: isMacOS ? (!picker.categories ? "transparent" : mouse.pressed || menuOpen ? Qt.rgba(1, 1, 1, 0.36) : MacColors.control)
         : mouse.pressed || menuOpen ? Qt.rgba(1, 1, 1, 0.16)
         : mouse.containsMouse ? Qt.rgba(1, 1, 1, 0.12) : Qt.rgba(1, 1, 1, 0.08)
    border.color: isMacOS ? "transparent" : Qt.rgba(1, 1, 1, 0.10)

    Text {
        id: label
        textFormat: Text.PlainText
        x: 10
        width: parent.width - 36
        anchors.verticalCenter: parent.verticalCenter
        text: picker.text
        elide: Text.ElideRight
        font.pixelSize: 13
        color: isMacOS ? MacColors.label : "white"
    }
    Column {
        x: parent.width - width - 9
        anchors.verticalCenter: parent.verticalCenter
        spacing: -4
        Icon { name: "chev-up"; size: 11; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.6) }
        Icon { name: "chev-down"; size: 11; color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.6) }
    }
    MouseArea {
        id: mouse
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: {
            if (picker.ownMenu) { picker.clicked(); return }
            menus.active = true
            if (picker.categories) menus.item.cascade.toggleAt(picker)
            else menus.item.flat.toggleAt(picker)
        }
    }

    ToolTip.text: picker.tip
    ToolTip.visible: picker.tip !== "" && mouse.containsMouse && !menuOpen
    ToolTip.delay: 600

    // The menus are built the first time they're opened: a page holds many
    // pickers, and each menu has a row per option
    Loader {
        id: menus
        active: false
        sourceComponent: QtObject {
            property ChoiceMenu flat: ChoiceMenu {
                parent: picker.Overlay.overlay
                options: picker.categories ? [] : picker.options
                currentValue: picker.value
                onChosen: picker.chosen(value)
            }
            property CascadeMenu cascade: CascadeMenu {
                parent: picker.Overlay.overlay
                categories: picker.categories || []
                currentValue: picker.value
                onChosen: picker.chosen(value)
            }
        }
    }
}

import QtQuick 2.15
import QtQuick.Controls 2.15
import "../components"

// A row that picks a GPIO from the device's availability answer for one
// function (see PinPicker): held pins are listed with their owner, disabled
// while the function is in use, marked "held by" while it is off.
SettingsRow {
    id: row
    property alias key: picker.key
    property alias fn: picker.fn
    property alias fnIndex: picker.fnIndex
    property alias role: picker.role
    property alias group: picker.group
    property alias pin: picker.pin
    property alias mode: picker.mode
    property alias blocked: picker.blocked
    property alias shareable: picker.shareable
    property alias extraRows: picker.extraRows
    property alias rowTitle: picker.rowTitle
    property alias faceTitle: picker.faceTitle
    property int menuWidth: 108
    signal chosen(int pin)

    PinPicker {
        id: picker
        width: isMacOS ? Math.max(92, implicitWidth) : row.menuWidth
        onPicked: row.chosen(pin)
    }
}

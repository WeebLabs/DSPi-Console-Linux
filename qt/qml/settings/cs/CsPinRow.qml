import QtQuick 2.15
import "../../components"

// A Control Surfaces pin row: the device's answer for this slot and binding
// type (CS.BINDING_PIN_AVAIL), held pins listed with their owner and not
// pickable; a button may also take pins only other buttons hold (macOS
// pinCandidates / csDisplayPinRow).
CsRow {
    id: row
    property int slot: 0
    property int type: 0
    property int role: 0
    property int pin: 0xFF
    property int sibling: -1          // the encoder's other pin, left out
    property bool shareable: false
    signal chosen(int pin)

    PinPicker {
        key: "cs:" + row.slot + ":" + row.type
        fn: 12
        fnIndex: row.slot
        role: row.role
        mode: 0
        pin: row.pin
        excludePin: row.sibling
        shareable: row.shareable
        onPicked: row.chosen(pin)
    }
}

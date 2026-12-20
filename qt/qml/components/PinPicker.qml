import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Window 2.15

// A GPIO menu driven by the device (macOS PinPopUpButton + pinMenu): the rows
// come from the function's availability reply, held pins are listed with
// their owner in an aligned second column, disabled while the function is in
// use and marked "held by" while it is off. "GPIO n" on the face.
StyledComboBox {
    id: pick
    // Availability key ("output:0", "pwm:1", "bck:0", "mck", "spdif:2",
    // "i2s:0", "dac", "adatTx", "adatRx", "uart", "i2c", "cs:<slot>:<type>")
    property string key: ""
    // Pin function id and index (owner names leave this function out)
    property int fn: 0
    property int fnIndex: 0
    property int role: 0
    property int group: -1         // -1 = every group
    property int pin: 0xFF         // current pin, 0xFF = none
    property int mode: -1          // -1 follows the in-use flag, 0 claim, 1 store
    property bool shareable: false // a button binding: pins other buttons hold are free
    property bool blocked: false   // a local, non-pin reason the pin can't change now
    property var rowTitle: null    // function(pin) -> row text, default "GPIO n"
    property var faceTitle: null   // function(pin) -> face text, default "GPIO n"
    // Extra rows before the pins (e.g. { text: "Not set", pin: 255 })
    property var extraRows: []
    // A pin left out of the rows (an encoder's other channel)
    property int excludePin: -1
    signal picked(int pin)

    readonly property var avail: {
        var m = bridge.pinMap
        if (!m) return undefined
        return key.indexOf("cs:") === 0 ? (m.cs ? m.cs[key] : undefined) : (m.avail ? m.avail[key] : undefined)
    }
    readonly property string unavailableReason: bridge.pinMap && bridge.pinMap.unavailableReason ? bridge.pinMap.unavailableReason : ""
    readonly property var choices: {
        bridge.pinMap   // re-read whenever the map changes
        if (!bridge.connected || key === "") return []
        var rows = bridge.pinChoices(key, fn, fnIndex, role, group, pin, mode, shareable)
        if (excludePin >= 0) rows = rows.filter(function (c) { return c.pin !== pick.excludePin })
        return extraRows.concat(rows)
    }

    macForm: true
    width: isMacOS ? 92 : 108
    model: choices.map(function (c) {
        return { text: c.text !== undefined ? c.text : (pick.rowTitle ? pick.rowTitle(c.pin) : "GPIO " + c.pin),
                 note: c.note || "", enabled: c.enabled !== false }
    })
    textRole: "text"
    noteRole: "note"
    enabledRole: "enabled"
    faceText: pin === 0xFF ? (extraRows.length > 0 && extraRows[0].pin === 0xFF ? extraRows[0].text : "None")
                           : (faceTitle ? faceTitle(pin) : "GPIO " + pin)
    currentIndex: indexOfPin(choices, pin)
    enabled: bridge.connected && !blocked && !(avail && avail.stateBlocked) && unavailableReason === ""

    function indexOfPin(rows, p) {
        for (var i = 0; i < rows.length; i++) if (rows[i].pin === p) return i
        return -1
    }

    onActivated: {
        var c = choices[index]
        // A held row, or the current pin: nothing to do (and the box keeps
        // showing the current pin)
        if (!c || c.enabled === false || c.pin === pin) {
            currentIndex = Qt.binding(function () { return pick.indexOfPin(pick.choices, pick.pin) })
            return
        }
        picked(c.pin)
        currentIndex = Qt.binding(function () { return pick.indexOfPin(pick.choices, pick.pin) })
    }

    ToolTip.visible: hovered && unavailableReason !== ""
    ToolTip.text: unavailableReason
    ToolTip.delay: 600

    // The availability sweep runs while a picker is on screen
    PinMapWatch {}
}

import QtQuick 2.15
import QtQuick.Controls 2.15

// A numeric value with its unit, editable in place (macOS-style): plain text
// at rest, a soft rounded fill on hover, and a filled field with an accent
// ring while editing. Return commits, Esc cancels.
Row {
    id: valueFieldRoot
    spacing: 4
    height: 24

    property real value: 0
    property string suffix: ""
    property int decimals: 1
    // Up to this many decimals show when the value has them ("0.00##" for
    // decimals 2, maxDecimals 4); typed values keep them
    property int maxDecimals: decimals
    property real minValue: -999
    property real maxValue: 999
    property int fieldWidth: 60
    property int fontSize: 13
    property color textColor: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
    property color unitColor: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45)
    property int unitSize: Math.max(10, fontSize - 2)
    // Values at or below this read as -∞ (e.g. the master volume mute sentinel)
    property real infinityAt: -1e9
    // A value that means "off" reads as offText (e.g. a level at its -30 dB floor)
    property real offAt: NaN
    property string offText: "Off"
    // Compact fields (Matrix Mixer) adjust on plain scrolling; otherwise
    // Ctrl+scroll steps the value and plain scrolling scrolls the page
    property bool plainWheel: false
    property real wheelStep: Math.pow(10, -decimals)
    // False: the field never takes the wheel; it goes to what lies beneath
    property bool wheelEnabled: true
    // True: a typed edit is reported as text (textEntered) for the owner to
    // read, instead of being parsed as a number here
    property bool rawText: false
    // rawText: what the field holds when an edit starts, where that differs
    // from the value at rest (e.g. "2.50k" for 2.50 with a kHz unit)
    property string editText: ""
    // Writes the value another way (e.g. as hex); null: a plain number
    property var formatter: null
    // True: Tab / Shift+Tab report tabbed() instead of moving focus
    property bool tabSignals: false

    signal valueEdited(real newValue)
    signal textEntered(string text)
    signal tabbed(bool backwards)

    // Start typing in the field, its value selected
    function beginEdit() { textField.forceActiveFocus() }
    readonly property bool editing: textField.activeFocus

    TextField {
        id: textField
        width: fieldWidth
        height: parent.height
        font.pixelSize: valueFieldRoot.fontSize
        color: isMacOS ? (textField.activeFocus ? MacColors.accent : valueFieldRoot.textColor) : valueFieldRoot.textColor
        selectionColor: isMacOS ? MacColors.selectedControl : "#0a7cff"
        selectedTextColor: "white"
        horizontalAlignment: Text.AlignRight
        verticalAlignment: Text.AlignVCenter
        selectByMouse: true
        hoverEnabled: true
        leftPadding: 6
        rightPadding: 6
        topPadding: 0
        bottomPadding: 0

        background: Rectangle {
            radius: 5
            color: isMacOS ? "transparent" : textField.activeFocus ? Qt.rgba(1, 1, 1, 0.10)
                 : textField.hovered && textField.enabled ? Qt.rgba(1, 1, 1, 0.06) : "transparent"
            border.width: textField.activeFocus ? 1.5 : 0
            border.color: isMacOS ? MacColors.keyboardFocusIndicator : "#0a7cff"
            Behavior on color { ColorAnimation { duration: 90 } }
        }

        text: formatValue(value)
        property string startText: ""

        function formatValue(v) {
            if (formatter) return formatter(v)
            if (!isNaN(offAt) && Math.abs(v - offAt) < 1e-4) return offText
            if (v <= infinityAt) return "-∞"
            var s = v.toFixed(Math.max(decimals, maxDecimals))
            for (var extra = maxDecimals - decimals; extra > 0 && s.charAt(s.length - 1) === "0"; extra--)
                s = s.slice(0, -1)
            return s.charAt(s.length - 1) === "." ? s.slice(0, -1) : s
        }

        // Only what was typed is sent: text left as it was shown must not
        // write back a value that changed elsewhere meanwhile
        onEditingFinished: {
            if (text !== startText) commitTyped()
            text = formatValue(valueFieldRoot.value)
            startText = text
        }
        function commitTyped() {
            if (valueFieldRoot.rawText) {
                var typed = text.trim()
                if (typed !== "" && typed !== formatValue(valueFieldRoot.value) && typed !== startText) valueFieldRoot.textEntered(typed)
                return
            }
            var cleaned = text.trim()
            var unit = suffix.toLowerCase()
            if (unit !== "" && cleaned.toLowerCase().slice(-unit.length) === unit) cleaned = cleaned.slice(0, -unit.length).trim()
            // Anything that isn't a number ("12abc") leaves the value alone
            var parsed = /^[+-]?(\d+\.?\d*|\.\d+)$/.test(cleaned) ? parseFloat(cleaned) : NaN
            if (!isNaN(parsed) && cleaned !== formatValue(valueFieldRoot.value)) {
                parsed = Math.max(minValue, Math.min(maxValue, parsed))
                valueFieldRoot.valueEdited(parsed)
            }
        }

        onActiveFocusChanged: {
            if (activeFocus) {
                startText = valueFieldRoot.editText !== "" ? valueFieldRoot.editText : formatValue(value)
                text = startText
                selectAll()
            } else {
                text = formatValue(value)
            }
        }

        // Esc drops the edit and the focus
        Keys.onEscapePressed: {
            text = formatValue(valueFieldRoot.value)
            focus = false
        }
        Keys.onTabPressed: function (event) {
            if (valueFieldRoot.tabSignals) valueFieldRoot.tabbed(false); else event.accepted = false
        }
        Keys.onBacktabPressed: function (event) {
            if (valueFieldRoot.tabSignals) valueFieldRoot.tabbed(true); else event.accepted = false
        }

        Connections {
            target: valueFieldRoot
            function onValueChanged() {
                if (!textField.activeFocus)
                    textField.text = textField.formatValue(valueFieldRoot.value)
            }
        }

        MouseArea {
            anchors.fill: parent
            acceptedButtons: Qt.NoButton
            onWheel: {
                if (!wheelEnabled || (!plainWheel && !(wheel.modifiers & Qt.ControlModifier))) { wheel.accepted = false; return }
                var delta = wheel.angleDelta.y > 0 ? wheelStep : -wheelStep
                // A value already outside the range steps from where it is
                // rather than jumping to the limit
                var lo = Math.min(minValue, value), hi = Math.max(maxValue, value)
                var newVal = Math.max(lo, Math.min(hi, value + delta))
                if (newVal !== value) valueFieldRoot.valueEdited(newVal)
            }
        }
    }

    Text {
        textFormat: Text.PlainText
        text: suffix
        font.pixelSize: valueFieldRoot.unitSize
        color: valueFieldRoot.unitColor
        anchors.verticalCenter: parent.verticalCenter
        width: Math.max(20, implicitWidth)   // room for longer units (dBFS)
        visible: suffix !== ""
    }
}

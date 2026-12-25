import QtQuick 2.15
import "../../components"

// An on/off option row.
CsRow {
    id: row
    property bool checked: false
    signal toggled(bool on)
    ToggleSwitch {
        checked: row.checked
        // Shown again as the device holds it, until the change is made: the
        // value never moves when the device refuses it
        onToggled: {
            var want = checked
            checked = Qt.binding(function () { return row.checked })
            row.toggled(want)
        }
    }
}

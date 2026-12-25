import QtQuick 2.15
import "../components"

// A row with a number that is typed, or stepped with Ctrl and the wheel.
SettingsRow {
    id: row
    property alias value: field.value
    property alias suffix: field.suffix
    property alias decimals: field.decimals
    property alias minValue: field.minValue
    property alias maxValue: field.maxValue
    property alias wheelStep: field.wheelStep
    signal edited(real value)

    ValueField {
        id: field
        fieldWidth: 60
        onValueEdited: row.edited(newValue)
    }
}

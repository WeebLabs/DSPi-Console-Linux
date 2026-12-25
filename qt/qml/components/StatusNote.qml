import QtQuick 2.15

// A small icon and up to two lines of text beside the buttons (children) for
// it; the buttons go underneath where it is narrow.
Item {
    id: note
    property string icon: ""
    property color iconColor: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    property string title: ""
    property string detail: ""
    default property alias buttons: buttonRow.data
    readonly property bool narrow: width < 320

    implicitHeight: narrow && buttonRow.width > 0 ? labels.height + 8 + buttonRow.height : Math.max(labels.height, buttonRow.height)
    height: implicitHeight

    Icon {
        id: mark
        width: 16; height: 16
        anchors.verticalCenter: labels.verticalCenter
        name: note.icon
        size: 14
        color: note.iconColor
    }
    Column {
        id: labels
        x: 24
        width: parent.width - 24 - (note.narrow || buttonRow.width === 0 ? 0 : buttonRow.width + 12)
        y: note.narrow ? 0 : Math.round((note.height - height) / 2)
        spacing: 1
        Text {
            textFormat: Text.PlainText
            width: parent.width
            wrapMode: Text.WordWrap
            text: note.title
            font.pixelSize: 12
            color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
        }
        Text {
            textFormat: Text.PlainText
            visible: note.detail !== ""
            width: parent.width
            wrapMode: Text.WordWrap
            text: note.detail
            font.pixelSize: 11
            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
        }
    }
    Row {
        id: buttonRow
        anchors.right: parent.right
        y: note.narrow ? labels.height + 8 : Math.round((note.height - height) / 2)
        spacing: 8
    }
}

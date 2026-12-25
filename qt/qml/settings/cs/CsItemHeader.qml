import QtQuick 2.15

// The line that heads one item of a list inside a card (an automation's
// trigger, condition or action): its number, what it does in words, and its
// buttons (children).
Item {
    id: header
    property int number: 1
    property string text: ""
    default property alias buttons: buttonRow.data
    width: parent ? parent.width : 400
    height: 34

    Rectangle { x: 14; width: parent.width - 14; height: 1; color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07) }
    Text {
        id: num
        textFormat: Text.PlainText
        x: 14
        width: 16
        horizontalAlignment: Text.AlignRight
        anchors.verticalCenter: parent.verticalCenter
        text: header.number
        font.pixelSize: 12
        font.weight: Font.DemiBold
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }
    Text {
        textFormat: Text.PlainText
        anchors.left: num.right
        anchors.leftMargin: 10
        anchors.right: buttonRow.left
        anchors.rightMargin: 8
        anchors.verticalCenter: parent.verticalCenter
        elide: Text.ElideRight
        text: header.text
        font.pixelSize: 12
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.7)
    }
    Row {
        id: buttonRow
        anchors.right: parent.right
        anchors.rightMargin: 12
        anchors.verticalCenter: parent.verticalCenter
        spacing: 2
    }
}

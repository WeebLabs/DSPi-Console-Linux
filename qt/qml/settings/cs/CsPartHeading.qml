import QtQuick 2.15

// Heads one part of an automation: its name in small caps, a few words on
// what it does, and its add button (children) on one line.
Item {
    id: heading
    property string title: ""
    property string detail: ""
    default property alias button: slot.data
    width: parent ? parent.width : 400
    height: 40

    Rectangle { x: 14; width: parent.width - 14; height: 1; color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07) }
    Text {
        id: name
        textFormat: Text.PlainText
        x: 14
        anchors.verticalCenter: parent.verticalCenter
        text: heading.title.toUpperCase()
        font.pixelSize: 11
        font.weight: Font.Bold
        font.letterSpacing: 0.4
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45)
    }
    Text {
        textFormat: Text.PlainText
        anchors.left: name.right
        anchors.leftMargin: 10
        anchors.right: slot.left
        anchors.rightMargin: 10
        anchors.verticalCenter: parent.verticalCenter
        elide: Text.ElideRight
        text: heading.detail
        font.pixelSize: 11
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }
    Item {
        id: slot
        anchors.right: parent.right
        anchors.rightMargin: 14
        anchors.verticalCenter: parent.verticalCenter
        width: childrenRect.width
        height: childrenRect.height
    }
}

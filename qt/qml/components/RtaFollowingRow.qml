import QtQuick 2.15

// Shown while another console drives the spectrum analyser (macOS
// RtaFollowingRow): the views poll what it set up; Take control pushes this
// console's own selection again. The hub does not tell clients the other
// session's name, so the label cannot say which console it is.
Row {
    id: row
    property int fontSize: 11
    property bool compact: false          // a plain text link (status bars)
    visible: dspiLink.rtaSharing.following === true
    spacing: 6

    Icon {
        anchors.verticalCenter: parent.verticalCenter
        name: "people"
        size: row.fontSize + 2
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    }
    Text {
        anchors.verticalCenter: parent.verticalCenter
        text: "Following another console"
        font.pixelSize: row.fontSize
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    }
    // Status bar: an accent text link
    Text {
        visible: row.compact
        anchors.verticalCenter: parent.verticalCenter
        text: "Take control"
        font.pixelSize: row.fontSize
        color: linkMouse.containsMouse ? (isMacOS ? MacColors.label : "white") : (isMacOS ? MacColors.accent : "#3a96ff")
        MouseArea {
            id: linkMouse
            anchors.fill: parent
            anchors.margins: -3
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: dspiLink.takeRtaControl()
        }
    }
    // Popovers: a small outlined button
    Rectangle {
        visible: !row.compact
        anchors.verticalCenter: parent.verticalCenter
        width: takeText.implicitWidth + 16
        height: 22
        radius: 6
        color: takeMouse.pressed ? Qt.rgba(1, 1, 1, 0.14) : takeMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
        border.color: Qt.rgba(1, 1, 1, 0.18)
        Text {
            id: takeText
            anchors.centerIn: parent
            text: "Take control"
            font.pixelSize: row.fontSize
            color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
        }
        MouseArea {
            id: takeMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: dspiLink.takeRtaControl()
        }
    }
}

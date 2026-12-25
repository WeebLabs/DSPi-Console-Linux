import QtQuick 2.15
import "../components"

// One row in a SettingsSection: title and optional detail on the left,
// a trailing control (the row's children) on the right.
Item {
    id: row
    property string title: ""
    property string detail: ""
    property string icon: ""           // macOS: a 16 pt icon column before the text
    property bool iconAlways: false    // show the icon on every platform (a row whose icon says what it is)
    readonly property bool showsIcon: icon !== "" && (isMacOS || iconAlways)
    property int extraPadding: 0       // macOS: a row's own .padding(.vertical)
    property bool trailingAtTop: false // macOS: the control on the first line (Toggle)
    property real detailTracking: 0    // macOS: letter spacing of the detail (.caption is tighter than .caption2)
    // An orange caption under the detail with a warning sign (macOS: a pin
    // another function holds, so switching this on would be refused)
    property string warning: ""
    // A spinner after the title, where its coming and going moves nothing
    property bool busy: false
    property color titleColor: isMacOS ? MacColors.label : "white"
    property color detailColor: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    property real trailingWidth: trailing.childrenRect.width
    property bool clickable: false     // whole row acts as a button
    signal activated()
    default property alias control: trailing.data

    // Hairline above every row except the first shown in its card (a
    // Repeater that makes the rows is not a row)
    readonly property bool firstInCard: {
        if (!parent) return false
        var c = parent.children
        for (var i = 0; i < c.length; i++)
            if (c[i].visible && String(c[i]).indexOf("QQuickRepeater") !== 0) return c[i] === row
        return false
    }

    width: parent ? parent.width : 400
    // macOS: the native grouped form's rows: 10 pt inset, 10.5 pt above and
    // below the content (37 pt for one line of text)
    readonly property int inset: isMacOS ? 10 : 14
    readonly property real textX: showsIcon ? inset + (isMacOS ? 24 : 28) : inset
    height: isMacOS ? Math.max(37, labels.height + 21 + 2 * extraPadding, trailing.height + 21) : Math.max(40, labels.height + 16)
    opacity: enabled ? 1.0 : 0.45

    // Hover highlight and click target for clickable rows (below the controls)
    Rectangle {
        anchors.fill: parent
        anchors.margins: 3
        radius: 7
        visible: row.clickable && rowMouse.containsMouse
        color: Qt.rgba(1, 1, 1, 0.05)
    }
    MouseArea {
        id: rowMouse
        anchors.fill: parent
        enabled: row.clickable
        hoverEnabled: row.clickable
        cursorShape: row.clickable ? Qt.PointingHandCursor : Qt.ArrowCursor
        onClicked: row.activated()
    }

    Rectangle {
        visible: !row.firstInCard
        x: row.inset
        width: parent.width - row.inset
        height: 1
        color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07)
    }

    Icon {
        visible: row.showsIcon
        x: row.inset
        anchors.verticalCenter: labels.verticalCenter
        width: isMacOS ? 16 : 18; height: width
        size: width
        name: row.icon
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
    }

    Column {
        id: labels
        x: row.textX
        width: parent.width - row.textX - row.inset - (row.trailingWidth > 0 ? row.trailingWidth + (isMacOS ? 8 : 16) : 0)
        anchors.verticalCenter: parent.verticalCenter
        spacing: 2
        Text {
            textFormat: Text.PlainText
            width: parent.width
            wrapMode: Text.WordWrap
            text: row.title
            font.pixelSize: 13
            color: row.titleColor
            Loader {
                active: row.busy
                x: parent.contentWidth + 8
                anchors.verticalCenter: parent.verticalCenter
                sourceComponent: Spinner { size: 13 }
            }
        }
        Text {
            textFormat: Text.PlainText
            visible: row.detail !== ""
            width: parent.width
            wrapMode: Text.WordWrap
            text: row.detail
            font.pixelSize: isMacOS ? 10 : 11
            font.letterSpacing: row.detailTracking
            color: row.detailColor
        }
        Row {
            visible: row.warning !== ""
            width: parent.width
            spacing: 4
            Icon {
                id: warnMark
                y: 1
                name: "warning"
                size: 11
                color: isMacOS ? MacColors.orange : "#ff9f0a"
            }
            Text {
                textFormat: Text.PlainText
                width: parent.width - warnMark.width - 4
                wrapMode: Text.WordWrap
                text: row.warning
                font.pixelSize: isMacOS ? 10 : 11
                color: isMacOS ? MacColors.orange : "#ff9f0a"
            }
        }
    }

    Item {
        id: trailing
        anchors.right: parent.right
        anchors.rightMargin: row.inset
        anchors.verticalCenter: row.trailingAtTop ? undefined : parent.verticalCenter
        y: row.trailingAtTop ? labels.y + 8 - height / 2 : 0
        width: childrenRect.width
        height: childrenRect.height
    }
}

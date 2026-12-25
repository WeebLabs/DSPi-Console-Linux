import QtQuick 2.15
import "../../components"

// A card's footer: the reason the last apply failed, anything the card adds
// on the left (e.g. Add Remote Button), then Revert and Apply.
Item {
    id: row
    property bool dirty: false
    property bool canApply: dirty && problem === ""
    property bool busy: false            // an apply is on its way
    property string problem: ""          // why this edit can't be applied, while there is one
    property string message: ""          // why the last apply was refused, shown until the next edit
    property string hint: ""             // why an edit can't be applied yet
    property alias leading: leadRow.data
    signal apply()
    signal revert()

    width: parent ? parent.width : 400
    height: 40

    Rectangle { x: 14; width: parent.width - 14; height: 1; color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07) }
    Row {
        id: leadRow
        x: 14
        anchors.verticalCenter: parent.verticalCenter
        spacing: 8
    }
    Row {
        x: leadRow.width > 0 ? leadRow.x + leadRow.width + 12 : 14
        width: buttons.x - x - 12
        anchors.verticalCenter: parent.verticalCenter
        spacing: 6
        readonly property string text: row.dirty && row.problem !== "" ? row.problem + "." : row.message
        visible: text !== ""
        Icon { name: "warning"; size: 14; color: "#ff9f0a"; anchors.verticalCenter: parent.verticalCenter }
        Text {
            textFormat: Text.PlainText
            width: parent.width - 20
            elide: Text.ElideRight
            text: parent.text
            font.pixelSize: 12
            color: "#ff9f0a"
            anchors.verticalCenter: parent.verticalCenter
        }
    }
    Text {
        textFormat: Text.PlainText
        visible: row.hint !== "" && row.dirty && row.message === "" && row.problem === ""
        x: leadRow.width > 0 ? leadRow.x + leadRow.width + 12 : 14
        width: buttons.x - x - 12
        anchors.verticalCenter: parent.verticalCenter
        elide: Text.ElideRight
        text: row.hint
        font.pixelSize: 12
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }
    Row {
        id: buttons
        anchors.right: parent.right
        anchors.rightMargin: 14
        anchors.verticalCenter: parent.verticalCenter
        spacing: 8
        CsBusyDot { visible: row.busy; anchors.verticalCenter: parent.verticalCenter }
        CsButton { text: "Revert"; enabled: row.dirty && !row.busy; onClicked: row.revert() }
        CsButton { text: "Apply"; primary: true; enabled: row.canApply && !row.busy; onClicked: row.apply() }
    }
}

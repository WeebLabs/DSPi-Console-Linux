import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Window 2.15

// Dark rounded drop-down. Sizes itself to the longest option unless a width
// is given; the list shows a check mark on the current item.
ComboBox {
    id: box
    // macOS: the menu Picker of a grouped Form row - the title, right-aligned,
    // then the up/down chevrons in a small rounded box, no bezel
    property bool macForm: false
    readonly property bool form: isMacOS && macForm
    // Optional per-row roles of an array model: a second column of text in
    // the menu (the owner of a held pin), aligned on one stop, and rows that
    // are listed but cannot be picked
    property string noteRole: ""
    property string enabledRole: ""
    // The row to show, bound to the stored value (use this, not currentIndex).
    // The box always goes back to it: Qt's own moves to the first row when a
    // name in the list changes, and stays on a pick that was turned down.
    property int selected: -2      // -2 = not bound; currentIndex is the box's own
    function follow() { model; return selected }
    Component.onCompleted: if (selected !== -2) currentIndex = Qt.binding(follow)
    onActivated: if (selected !== -2) currentIndex = Qt.binding(follow)
    // Text on the closed box instead of the current row's
    property string faceText: ""
    // macOS borderless menu button (the PWM quality menu): no bezel, grey
    // text and one chevron
    property bool borderless: false
    function rowValue(i, role) {
        var m = box.model
        return role && m && i >= 0 && i < m.length && m[i] ? m[i][role] : undefined
    }
    function rowEnabled(i) { return !enabledRole || rowValue(i, enabledRole) !== false }
    implicitHeight: form ? 20 : borderless ? 22 : 28
    implicitWidth: borderless ? Math.ceil(faceMetrics.advanceWidth) + 22
                 : form ? Math.ceil(widest.advanceWidth) + 22 : Math.max(96, Math.ceil(widest.advanceWidth) + 56)
    font.pixelSize: 13

    // Measures the longest option for implicitWidth
    TextMetrics { id: widest; font: box.font; text: {
        var t = "", m = box.model
        if (m && m.length !== undefined)
            for (var i = 0; i < m.length; i++) {
                var s = String(box.textRole && m[i] ? m[i][box.textRole] : m[i])
                if (s.length > t.length) t = s
            }
        return t
    } }
    TextMetrics { id: widestNote; font: box.font; text: {
        var t = "", m = box.model
        if (box.noteRole && m && m.length !== undefined)
            for (var i = 0; i < m.length; i++) {
                var s = m[i] && m[i][box.noteRole] ? String(m[i][box.noteRole]) : ""
                if (s.length > t.length) t = s
            }
        return t
    } }
    TextMetrics { id: faceMetrics; font: box.font; text: box.faceText !== "" ? box.faceText : box.displayText }
    // Where the note column starts: one stop past the widest row title
    // (macOS PinPopUpButton: max(72, widest + 16))
    readonly property real noteStop: Math.max(72, Math.ceil(widest.advanceWidth) + 16)

    background: Rectangle {
        radius: 7
        visible: !box.form && !box.borderless
        color: isMacOS ? (!box.enabled ? Qt.rgba(1, 1, 1, 0.125) : box.pressed || box.popup.visible ? Qt.rgba(1, 1, 1, 0.36) : Qt.rgba(1, 1, 1, 0.25)) : box.pressed || box.popup.visible ? Qt.rgba(1, 1, 1, 0.16)
             : box.hovered ? Qt.rgba(1, 1, 1, 0.12) : Qt.rgba(1, 1, 1, 0.08)
        border.color: isMacOS ? (box.activeFocus ? MacColors.keyboardFocusIndicator : "transparent") : box.activeFocus ? "#0a7cff" : Qt.rgba(1, 1, 1, 0.10)
    }

    // In the form style the text runs from the left edge to 4 pt before the
    // chevron box, whatever padding the style gives the control
    contentItem: Text {
        textFormat: Text.PlainText
        leftPadding: box.form || box.borderless ? -box.leftPadding : 10
        rightPadding: box.form ? 22 - box.rightPadding : box.borderless ? 16 - box.rightPadding : 26
        text: box.faceText !== "" ? box.faceText : box.displayText
        font: box.font
        color: box.borderless ? (box.hovered && box.enabled ? Qt.rgba(1, 1, 1, 0.8) : Qt.rgba(1, 1, 1, box.enabled ? 0.55 : 0.3))
             : isMacOS ? (box.form ? (box.enabled ? MacColors.label : MacColors.tertiaryLabel) : box.enabled ? Qt.rgba(1, 1, 1, 0.89) : Qt.rgba(1, 1, 1, 0.35)) : box.enabled ? "white" : Qt.rgba(1, 1, 1, 0.4)
        horizontalAlignment: box.form ? Text.AlignRight : Text.AlignLeft
        verticalAlignment: Text.AlignVCenter
        elide: Text.ElideRight
    }

    indicator: Rectangle {
        x: box.form ? box.width - 18 : box.borderless ? box.width - width : box.width - width - 9
        anchors.verticalCenter: parent.verticalCenter
        width: box.form ? 16 : box.borderless ? 12 : chevrons.width
        height: box.form ? 16 : box.borderless ? 12 : chevrons.height
        radius: 4
        color: box.form ? Qt.rgba(1, 1, 1, box.enabled ? 0.1 : 0.05) : "transparent"
        Icon {
            visible: box.borderless
            anchors.centerIn: parent
            name: "chev-down"
            size: 11
            color: Qt.rgba(1, 1, 1, box.enabled ? 0.55 : 0.3)
        }
        Column {
            id: chevrons
            visible: !box.borderless
            anchors.centerIn: parent
            spacing: box.form ? -5 : -4
            Icon { name: "chev-up"; size: box.form ? 10 : 11; color: isMacOS ? (box.form && !box.enabled ? MacColors.tertiaryLabel : "white") : Qt.rgba(1, 1, 1, 0.6) }
            Icon { name: "chev-down"; size: box.form ? 10 : 11; color: isMacOS ? (box.form && !box.enabled ? MacColors.tertiaryLabel : "white") : Qt.rgba(1, 1, 1, 0.6) }
        }
    }

    delegate: ItemDelegate {
        id: opt
        width: box.popup.width - 8
        x: 4
        height: 28
        enabled: box.rowEnabled(index)
        highlighted: box.highlightedIndex === index && enabled
        contentItem: Row {
            spacing: 6
            Icon {
                name: index === box.currentIndex ? "check" : ""
                size: 13
                width: 14
                color: isMacOS ? (opt.highlighted ? "white" : MacColors.label) : "white"
                opacity: opt.enabled ? 1 : 0.35
                anchors.verticalCenter: parent.verticalCenter
            }
            Text {
                textFormat: Text.PlainText
                width: box.noteRole ? box.noteStop : implicitWidth
                text: box.textRole ? (Array.isArray(box.model) ? modelData[box.textRole] : model[box.textRole]) : modelData
                font: box.font
                color: isMacOS ? (opt.highlighted ? "white" : MacColors.label) : "white"
                opacity: opt.enabled ? 1 : 0.35
                anchors.verticalCenter: parent.verticalCenter
            }
            Text {
                textFormat: Text.PlainText
                visible: box.noteRole !== ""
                text: box.noteRole && Array.isArray(box.model) && modelData[box.noteRole] ? modelData[box.noteRole] : ""
                font: box.font
                color: opt.highlighted ? Qt.rgba(1, 1, 1, 0.8) : Qt.rgba(1, 1, 1, 0.5)
                anchors.verticalCenter: parent.verticalCenter
            }
        }
        background: Rectangle {
            radius: 6
            color: isMacOS ? (opt.highlighted ? MacColors.selectedContentBackground : "transparent") : opt.highlighted ? "#0a7cff" : "transparent"
        }
    }

    popup: Popup {
        y: box.height + 4
        // A menu wider than the box opens toward the side with room
        onAboutToShow: {
            var gx = box.mapToItem(null, 0, 0).x, ww = box.Window.width
            x = ww > 0 && gx + width > ww - 8 ? Math.max(8 - gx, box.width - width) : 0
        }
        width: Math.max(box.width, box.noteRole && widestNote.text !== ""
                                   ? box.noteStop + Math.ceil(widestNote.advanceWidth) + 64
                                   : widest.width + 56)
        implicitHeight: Math.min(contentItem.implicitHeight + 8, 320)
        padding: 4
        background: Rectangle {
            radius: 9
            color: "#1d1d1f"
            border.color: Qt.rgba(1, 1, 1, 0.10)
        }
        contentItem: ListView {
            clip: true
            implicitHeight: contentHeight
            model: box.popup.visible ? box.delegateModel : null
            currentIndex: box.highlightedIndex
            boundsBehavior: Flickable.StopAtBounds
            ScrollBar.vertical: ScrollBar {}
        }
    }
}

import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15

// Linkwitz Transform editor: driver (f0, Q0) -> target (fp, Qp). Edits are
// sent only on Apply (or Return); Revert discards them, and closing the
// editor drops anything unapplied.
Popup {
    id: lt
    parent: Overlay.overlay
    width: 270
    padding: 12
    focus: true
    closePolicy: Popup.CloseOnEscape | Popup.CloseOnPressOutside

    enter: Transition {
        ParallelAnimation {
            NumberAnimation { property: "opacity"; from: 0; to: 1; duration: 120; easing.type: Easing.OutCubic }
            NumberAnimation { property: "scale"; from: 0.97; to: 1; duration: 130; easing.type: Easing.OutCubic }
        }
    }
    exit: Transition { NumberAnimation { property: "opacity"; from: 1; to: 0; duration: 80 } }

    background: Item {
        Repeater {
            model: 6
            Rectangle {
                anchors.fill: parent
                anchors.margins: -(index + 1) * 2
                anchors.topMargin: -(index + 1) * 2 + 4
                radius: 12 + (index + 1) * 2
                color: "transparent"
                border.width: 2
                border.color: Qt.rgba(0, 0, 0, 0.10 - index * 0.015)
            }
        }
        Rectangle {
            anchors.fill: parent
            radius: 12
            color: isMacOS ? "#353535" : MenuStyle.background
            border.color: isMacOS ? Qt.rgba(1, 1, 1, 0.15) : MenuStyle.border
        }
    }

    property int channelId: 0
    property int bandIndex: 0
    property real f0: 50
    property real q0: 0.707
    property real fp: 50
    property real qp: 0.707

    function load() {
        f0 = bridge.filterFreq(channelId, bandIndex)
        q0 = bridge.filterQ(channelId, bandIndex)
        fp = bridge.filterGain(channelId, bandIndex)
        qp = bridge.filterQp(channelId, bandIndex)
    }
    // Under the anchor, or above it where there's no room, inside the window
    function openFor(ch, band, anchor) {
        channelId = ch
        bandIndex = band
        load()
        var p = anchor.mapToItem(parent, 0, 0)
        x = Math.max(6, Math.min(p.x, parent.width - width - 6))
        var h = implicitHeight
        y = p.y + anchor.height + 6 + h > parent.height - 6 ? Math.max(6, p.y - 6 - h) : p.y + anchor.height + 6
        open()
    }
    function apply() { bridge.setLinkwitzTransform(channelId, bandIndex, f0, q0, fp, qp) }

    // The device keeps Qp in steps of 1/512
    readonly property bool applied: {
        rev
        return Math.abs(f0 - bridge.filterFreq(channelId, bandIndex)) < 0.01
            && Math.abs(q0 - bridge.filterQ(channelId, bandIndex)) < 0.0005
            && Math.abs(fp - bridge.filterGain(channelId, bandIndex)) < 0.01
            && Math.abs(qp - bridge.filterQp(channelId, bandIndex)) < 0.001
    }
    property int rev: 0
    Connections { target: bridge; enabled: lt.visible; function onStateChanged() { lt.rev++ } }

    // Low-frequency boost of the transform: (f0 / fp)^2, in dB
    readonly property real dcBoost: fp > 0 ? 40 * Math.log(f0 / fp) / Math.LN10 : 0
    readonly property bool bigBoost: dcBoost > 15

    component Caption: Text {
        textFormat: Text.PlainText
        width: parent.width
        wrapMode: Text.WordWrap
        font.pixelSize: 11
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }

    component Field: Row {
        property alias label: lbl.text
        property alias value: vf.value
        property alias suffix: vf.suffix
        property alias decimals: vf.decimals
        property alias minValue: vf.minValue
        property alias maxValue: vf.maxValue
        property alias wheelStep: vf.wheelStep
        signal edited(real v)
        spacing: 6
        Text { id: lbl; textFormat: Text.PlainText; width: 20; font.pixelSize: 12; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6); anchors.verticalCenter: parent.verticalCenter }
        ValueField { id: vf; fieldWidth: 56; height: 22; onValueEdited: parent.edited(newValue) }
    }

    contentItem: Column {
        spacing: 10

        Column {
            width: parent.width
            spacing: 3
            Text { textFormat: Text.PlainText; text: "Linkwitz Transform"; font.pixelSize: 13; font.weight: Font.DemiBold; color: isMacOS ? MacColors.label : "white" }
            Caption { text: "Re-align a sealed woofer's rolloff from the driver's (f0, Q0) to a target (fp, Qp)." }
        }

        Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : MenuStyle.separator }

        Row {
            width: parent.width
            Column {
                width: parent.width / 2
                spacing: 4
                SectionLabel { text: "DRIVER" }
                Field { label: "f0"; suffix: "Hz"; decimals: 1; wheelStep: 1; minValue: 10; maxValue: 21600; value: lt.f0; onEdited: lt.f0 = v }
                Field { label: "Q0"; suffix: ""; decimals: 3; wheelStep: 0.01; minValue: 0.1; maxValue: 20; value: lt.q0; onEdited: lt.q0 = v }
            }
            Column {
                width: parent.width / 2
                spacing: 4
                SectionLabel { text: "TARGET" }
                Field { label: "fp"; suffix: "Hz"; decimals: 1; wheelStep: 1; minValue: 10; maxValue: 21600; value: lt.fp; onEdited: lt.fp = v }
                Field { label: "Qp"; suffix: ""; decimals: 3; wheelStep: 0.01; minValue: 0.1; maxValue: 20; value: lt.qp; onEdited: lt.qp = v }
            }
        }

        Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : MenuStyle.separator }

        Column {
            width: parent.width
            spacing: 3
            RowLayout {
                width: parent.width
                spacing: 5
                SectionLabel { text: "DC BOOST" }
                Item { Layout.fillWidth: true }
                Icon { visible: lt.bigBoost; name: "warning"; size: 13; color: isMacOS ? MacColors.orange : "#ff9f0a" }
                Text {
                    textFormat: Text.PlainText
                    text: (lt.dcBoost >= 0 ? "+" : "") + lt.dcBoost.toFixed(1) + " dB"
                    font.pixelSize: 13
                    color: isMacOS ? (lt.bigBoost ? MacColors.orange : MacColors.label) : lt.bigBoost ? "#ff9f0a" : Qt.rgba(1, 1, 1, 0.9)
                }
            }
            Caption { text: "Real low-frequency gain. It uses driver excursion and amp headroom: reduce the preamp or master volume to match." }
        }

        RowLayout {
            width: parent.width
            spacing: 8
            Text {
                Layout.fillWidth: true
                textFormat: Text.PlainText
                text: lt.applied ? "Applied" : "Not applied yet"
                font.pixelSize: 11
                color: isMacOS ? (lt.applied ? MacColors.secondaryLabel : MacColors.orange) : lt.applied ? Qt.rgba(1, 1, 1, 0.5) : "#ff9f0a"
            }
            AppButton { Layout.preferredWidth: width; height: 26; text: "Revert"; enabled: !lt.applied; onClicked: lt.load() }
            AppButton { Layout.preferredWidth: width; height: 26; primary: true; text: "Apply"; enabled: !lt.applied; onClicked: lt.apply() }
        }
    }

    Shortcut {
        sequences: ["Return", "Enter"]
        enabled: lt.visible
        // Take focus off the field first so a value being typed commits.
        onActivated: { lt.contentItem.forceActiveFocus(); Qt.callLater(lt.apply) }
    }
}

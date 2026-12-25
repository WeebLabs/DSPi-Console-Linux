import QtQuick 2.15
import QtQuick.Controls 2.15

// One PEQ band in the band list: bypass dot, #, TYPE, FREQ, GAIN, WIDTH.
Rectangle {
    id: filterRowRoot
    height: 36
    color: bandIndex % 2 === 0 ? Qt.rgba(1, 1, 1, 0.03) : "transparent"

    property int channelId: 0
    property int bandIndex: 0
    property bool isOutput: false
    property int filterType: 0
    property real filterFreq: 1000
    property real filterGain: 0
    property real filterQ: 0.707
    property bool filterBypass: false
    // Shared with the graph editor: selected there, or under its pointer
    property bool linked: false
    property bool selected: false
    property bool graphHovered: false

    // Full names by firmware type (PEQ types 0..13), as on the macOS Console
    readonly property var typeNames: ["Off", "Peaking", "Low Shelf (12dB)", "High Shelf (12dB)",
        "High Cut (12dB)", "Low Cut (12dB)", "Notch", "All Pass (360°)", "All Pass (180°)",
        "Low Shelf (6dB)", "High Shelf (6dB)", "Linkwitz Transform",
        "High Cut (6dB)", "Low Cut (6dB)"]
    // Each band has its own colour (bypass dot and number)
    readonly property var bandColors: isMacOS ? ["#ED7873", "#F2A35C", "#EBC966", "#8CCC85", "#5CC4AD",
        "#70ADF0", "#9499F0", "#BA91EB", "#E38AB8", "#CC9E80"] : ["#4A8FE3", "#F57373", "#73C78C", "#EDB34D", "#998CEB",
        "#E68CC7", "#66C7D1", "#CCB86B", "#F2A64D", "#8CB3F2"]
    readonly property bool isActive: filterType !== 0
    readonly property bool isLinkwitz: filterType === 11
    readonly property bool hasGain: [1, 2, 3, 9, 10].indexOf(filterType) >= 0
    readonly property bool hasQ: [1, 2, 3, 4, 5, 6, 7].indexOf(filterType) >= 0

    signal filterChanged(int type, real freq, real gain, real q)
    signal typeChosen(int type)
    signal bypassToggled(bool bypass)
    signal numberClicked(int modifiers)
    signal pointerOver(bool over)
    signal menuRequested(real x, real y)

    opacity: isMacOS ? 1.0 : filterBypass ? 0.45 : 1.0

    // Tint while the band is selected or hovered on the graph
    Rectangle {
        anchors.fill: parent
        color: bandColors[bandIndex % bandColors.length]
        opacity: !linked || !isActive ? 0 : selected ? 0.13 : graphHovered ? 0.07 : 0
        Behavior on opacity { NumberAnimation { duration: 120; easing.type: Easing.OutQuad } }
    }
    Rectangle {
        width: 2
        height: parent.height
        color: bandColors[bandIndex % bandColors.length]
        opacity: linked && isActive && selected ? 1 : 0
        Behavior on opacity { NumberAnimation { duration: 120; easing.type: Easing.OutQuad } }
    }

    // Under everything else: the parts with a right-click of their own keep it
    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.RightButton
        onClicked: filterRowRoot.menuRequested(mouse.x, mouse.y)
    }

    // The row under the pointer lights its band on the graph
    HoverHandler {
        enabled: linked && isActive
        onHoveredChanged: filterRowRoot.pointerOver(hovered)
    }

    Row {
        anchors.fill: parent
        anchors.leftMargin: 16
        anchors.rightMargin: 16
        spacing: 0

        BypassDot {
            active: isActive
            bypassed: filterBypass
            dotColor: bandColors[bandIndex % bandColors.length]
            anchors.verticalCenter: parent.verticalCenter
            onToggled: filterRowRoot.bypassToggled(!filterBypass)
        }

        Text {
            textFormat: Text.PlainText
            width: 24
            leftPadding: isMacOS ? 12 : 0     // macOS: the native 12 pt gap after the dot
            text: (bandIndex + 1).toString()
            font.pixelSize: 13
            color: isMacOS ? (isActive && !filterBypass ? MacColors.label : MacColors.opacity(MacColors.secondaryLabel, 0.5)) : numberMouse.containsMouse ? "white" : isActive ? "#e0e0e0" : "#888888"
            anchors.verticalCenter: parent.verticalCenter
            // Selects the band, with the modifiers of a click on its dot
            MouseArea {
                id: numberMouse
                anchors.fill: parent
                anchors.margins: -6
                enabled: linked && isActive
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: filterRowRoot.numberClicked(mouse.modifiers)
            }
        }

        // Type button: name and up/down chevrons; opens the type menu
        Rectangle {
            id: typeBtn
            width: 150
            height: 28
            radius: 6
            anchors.verticalCenter: parent.verticalCenter
            color: isMacOS ? "transparent" : typeMenu.visible ? Qt.rgba(1, 1, 1, 0.10)
                 : typeMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.06) : "transparent"

            Text {
                textFormat: Text.PlainText
                anchors.left: parent.left
                anchors.leftMargin: 6
                anchors.right: typeChevrons.left
                anchors.rightMargin: 2
                anchors.verticalCenter: parent.verticalCenter
                elide: Text.ElideRight
                text: typeNames[filterType] || "Unknown"
                font.pixelSize: 14
                color: isMacOS ? MacColors.opacity(MacColors.label, filterBypass || !isActive ? 0.45 : 1.0) : "#cccccc"
            }
            Column {
                id: typeChevrons
                anchors.right: parent.right
                anchors.rightMargin: 6
                anchors.verticalCenter: parent.verticalCenter
                spacing: -4
                Icon { name: "chev-up"; size: 10; color: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, filterBypass || !isActive ? 0.45 : 1.0) : Qt.rgba(1, 1, 1, typeMouse.containsMouse ? 0.7 : 0.4) }
                Icon { name: "chev-down"; size: 10; color: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, filterBypass || !isActive ? 0.45 : 1.0) : Qt.rgba(1, 1, 1, typeMouse.containsMouse ? 0.7 : 0.4) }
            }
            MouseArea {
                id: typeMouse
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: typeMenu.toggleAt(typeBtn)
            }

            FilterTypeMenu {
                id: typeMenu
                parent: Overlay.overlay
                currentType: filterType
                allowLinkwitz: isOutput
                onChosen: if (type !== filterType) filterRowRoot.typeChosen(type)
            }
        }


        // Linkwitz Transform: one button standing in for FREQ/GAIN/WIDTH
        Rectangle {
            visible: isLinkwitz
            width: 270
            height: 28
            radius: 4
            anchors.verticalCenter: parent.verticalCenter
            color: isMacOS ? "transparent" : ltMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : Qt.rgba(1, 1, 1, 0.04)
            Icon {
                x: 9
                anchors.verticalCenter: parent.verticalCenter
                name: "gear"
                size: 13
                color: ltText.color
            }
            Text {
                id: ltText
                textFormat: Text.PlainText
                anchors.fill: parent
                leftPadding: 28
                verticalAlignment: Text.AlignVCenter
                font.pixelSize: 13
                color: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, filterBypass ? 0.45 : 1.0) : "#cccccc"
                text: "f0 " + filterFreq.toFixed(0) + " Hz → fp " + filterGain.toFixed(0) + " Hz"
            }
            MouseArea {
                id: ltMouse
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: ltEditor.openFor(filterRowRoot.channelId, filterRowRoot.bandIndex, parent)
            }
            LinkwitzEditor { id: ltEditor }
        }

        // Frequency
        Item {
            visible: isActive && !isLinkwitz
            width: 100
            height: parent.height
            ValueField {
                anchors.verticalCenter: parent.verticalCenter
                textColor: isMacOS ? MacColors.opacity(MacColors.label, filterBypass ? 0.45 : 1.0) : "#cccccc"; unitColor: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, filterBypass ? 0.45 : 1.0) : "#888888"; unitSize: 10
                fieldWidth: 70; height: 28; suffix: "Hz"; decimals: 1; wheelStep: 10; minValue: 10; maxValue: 21600
                value: filterFreq
                onValueEdited: filterRowRoot.filterChanged(filterType, newValue, filterGain, filterQ)
            }
        }

        // Gain (peaking and shelves only)
        Item {
            visible: isActive && !isLinkwitz
            width: 90
            height: parent.height
            ValueField {
                visible: hasGain
                anchors.verticalCenter: parent.verticalCenter
                textColor: isMacOS ? MacColors.opacity(MacColors.label, filterBypass ? 0.45 : 1.0) : "#cccccc"; unitColor: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, filterBypass ? 0.45 : 1.0) : "#888888"; unitSize: 10
                fieldWidth: 60; height: 28; suffix: "dB"; decimals: 1; maxDecimals: 3; minValue: -30; maxValue: 30
                value: filterGain
                onValueEdited: filterRowRoot.filterChanged(filterType, filterFreq, newValue, filterQ)
            }
        }

        // Q (hidden for first-order types)
        Item {
            visible: isActive && !isLinkwitz
            width: 80
            height: parent.height
            ValueField {
                visible: hasQ
                anchors.verticalCenter: parent.verticalCenter
                textColor: isMacOS ? MacColors.opacity(MacColors.label, filterBypass ? 0.45 : 1.0) : "#cccccc"; unitColor: isMacOS ? MacColors.opacity(MacColors.secondaryLabel, filterBypass ? 0.45 : 1.0) : "#888888"; unitSize: 10
                fieldWidth: 56; height: 28; suffix: "Q"; decimals: 3; wheelStep: 0.1; minValue: 0.1; maxValue: 20
                value: filterQ
                onValueEdited: filterRowRoot.filterChanged(filterType, filterFreq, filterGain, newValue)
            }
        }
    }
}

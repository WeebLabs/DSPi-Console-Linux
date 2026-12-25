import QtQuick 2.15
import QtQuick.Controls 2.15
import "../components"

// Settings > Inputs: the Wi-Fi audio protocols as a list, then the auto
// switch that governs all of them in a card of its own (macOS
// WiFiInputsSection). Each change is written at once and shows until the
// device has it; over USB only.
Column {
    id: section
    readonly property var copy: wifi.strings.wifi_inputs || ({})
    readonly property var model: wifi.inputs.wifi || ({})
    readonly property var rows: model.rows || []
    readonly property bool grouped: !!model.auto_switch
    readonly property bool readOnly: bridge.onWireless || bridge.isRemote
    readonly property bool locked: readOnly || wifi.op.running === true
    readonly property string wiredHelp: wifi.strings.wired_only_help || ""
    readonly property string footer: (copy.list_footer || "") + " " + (copy.footer || "")

    readonly property int gap: 10
    readonly property int textX: 14 + 28 + gap
    readonly property color secondary: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    readonly property color orange: isMacOS ? MacColors.orange : "#ff9f0a"

    width: parent ? parent.width : 400
    spacing: isMacOS ? 11 : 18

    // The protocol's glyph on a small tile, lit while the protocol is on
    component Badge: Rectangle {
        property string icon: ""
        property bool on: false
        property bool available: true
        width: 28; height: 28; radius: 7
        color: on ? (isMacOS ? MacColors.opacity(MacColors.accent, 0.22) : Qt.rgba(0.04, 0.49, 1, 0.22)) : Qt.rgba(1, 1, 1, available ? 0.08 : 0.04)
        Icon {
            anchors.centerIn: parent
            name: parent.icon
            size: 16
            color: parent.on ? (isMacOS ? MacColors.accent : "#3a96ff") : Qt.rgba(1, 1, 1, parent.available ? 0.6 : 0.3)
        }
    }
    // Shows `value`, and springs back to it after a flip
    component HeldSwitch: ToggleSwitch {
        property bool value: false
        signal flipped(bool on)
        mini: true
        checked: value
        onToggled: { var want = checked; checked = Qt.binding(function () { return value }); flipped(want) }
    }
    // A caption, with a small symbol before it where `icon` is set
    component Note: Row {
        id: note
        property string text: ""
        property string icon: ""
        property color tone: section.secondary
        visible: text !== ""
        width: parent ? parent.width : 300
        spacing: 4
        Icon { id: mark; visible: note.icon !== ""; y: 1; name: note.icon || "warning"; size: 11; color: note.tone }
        Text {
            textFormat: Text.PlainText
            width: note.width - (mark.visible ? mark.width + 4 : 0)
            wrapMode: Text.WordWrap
            text: note.text
            font.pixelSize: isMacOS ? 10 : 11
            color: note.tone
        }
    }
    component Hairline: Rectangle { x: 14; width: parent.width - 14; height: 1; color: Qt.rgba(1, 1, 1, 0.07) }

    SettingsSection {
        title: section.copy.title || "Wi-Fi Inputs"
        icon: "wifi"
        busy: section.model.saving === true
        footnote: section.grouped ? "" : section.footer

        WiredOnlyCaption { visible: section.readOnly }

        // By index: a new reading updates the rows, and a name being typed stays
        Repeater {
            model: section.rows.length
            Item {
                id: row
                readonly property var r: section.rows[index] || ({})
                width: parent ? parent.width : 400
                height: body.height + (r.available ? 20 : 16)

                Hairline { visible: index > 0 || section.readOnly }
                Badge {
                    x: 14
                    y: row.r.available ? 10 : 8
                    icon: row.r.icon || "wifi"
                    on: row.r.on === true
                    available: row.r.available === true
                }
                Column {
                    id: body
                    x: section.textX
                    y: row.r.available ? 10 : 8
                    width: parent.width - x - 14
                    spacing: 4

                    Item {
                        width: parent.width
                        height: Math.max(28, head.height)
                        Column {
                            id: head
                            anchors.verticalCenter: parent.verticalCenter
                            width: parent.width - (row.r.available ? toggle.width : missing.width) - 16
                            spacing: 2
                            Row {
                                spacing: 8
                                Text {
                                    textFormat: Text.PlainText
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: row.r.name || ""
                                    font.pixelSize: 13
                                    color: row.r.available ? (isMacOS ? MacColors.label : "white") : section.secondary
                                }
                                RadioPill {
                                    anchors.verticalCenter: parent.verticalCenter
                                    dot: true
                                    text: row.r.pill || ""
                                    tint: row.r.tint || "secondary"
                                }
                            }
                            Note { visible: row.r.available === true; text: row.r.detail || "" }
                        }
                        HeldSwitch {
                            id: toggle
                            visible: row.r.available === true
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            enabled: !section.locked && row.r.can_toggle === true
                            opacity: enabled ? 1 : 0.45
                            value: row.r.on === true
                            onFlipped: wifi.setWifiInput(row.r.index, on)
                        }
                        Text {
                            id: missing
                            textFormat: Text.PlainText
                            visible: !row.r.available
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            text: row.r.note || ""
                            font.pixelSize: 11
                            color: Qt.rgba(1, 1, 1, 0.35)
                        }
                        MouseArea { id: headHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton; z: -1 }
                        ToolTip.visible: headHover.containsMouse && ToolTip.text !== ""
                        ToolTip.delay: 400
                        ToolTip.text: !row.r.available ? (row.r.detail || "") : section.readOnly ? section.wiredHelp : (row.r.lock_help || "")
                    }
                    Note { text: row.r.status || ""; icon: row.r.locked ? "lock" : "" }
                    Note { text: row.r.error || ""; icon: "warning"; tone: section.orange }

                    // VBAN's own setting: which stream its auto switch takes
                    Column {
                        visible: row.r.shows_stream_name === true
                        width: parent.width
                        spacing: 4
                        topPadding: 2
                        Row {
                            spacing: 8
                            Text {
                                textFormat: Text.PlainText
                                anchors.verticalCenter: parent.verticalCenter
                                text: section.copy.stream_name_label || ""
                                font.pixelSize: 11
                                color: section.secondary
                            }
                            TextEntry {
                                id: nameEntry
                                width: 160
                                enabled: !section.locked
                                text: row.r.stream_name || ""
                                maxLength: 16
                                validator: RegExpValidator { regExp: /[\x20-\x7e]*/ }
                                onCommitted: wifi.setVbanName(text)
                                MouseArea { id: nameHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton }
                                ToolTip.visible: nameHover.containsMouse
                                ToolTip.delay: 500
                                ToolTip.text: section.readOnly ? section.wiredHelp : (section.copy.stream_name_help || "")
                            }
                            Rectangle {
                                visible: (row.r.stream_name || "") !== "" && !section.locked
                                anchors.verticalCenter: parent.verticalCenter
                                width: 20; height: 20; radius: 5
                                color: clearMouse.pressed ? Qt.rgba(1, 1, 1, 0.14) : clearMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
                                Icon { anchors.centerIn: parent; name: "xmark"; size: 10; color: section.secondary }
                                MouseArea {
                                    id: clearMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: wifi.setVbanName("")
                                }
                                ToolTip.visible: clearMouse.containsMouse
                                ToolTip.delay: 500
                                ToolTip.text: section.copy.stream_name_clear || ""
                            }
                        }
                        Note {
                            text: row.r.stream_name_note || ""
                            icon: row.r.stream_name_missing ? "warning" : ""
                            tone: row.r.stream_name_missing ? section.orange : section.secondary
                        }
                        Note { text: row.r.stream_name_error || ""; icon: "warning"; tone: section.orange }
                    }
                }
            }
        }
    }

    // A behaviour of the whole list, so it sits apart from the rows it governs
    SettingsSection {
        visible: section.grouped
        footnote: section.footer
        Item {
            width: parent ? parent.width : 400
            height: autoText.height + 20
            opacity: section.locked ? 0.45 : 1
            Badge { x: 14; anchors.verticalCenter: parent.verticalCenter; icon: "swap" }
            Column {
                id: autoText
                x: section.textX
                anchors.verticalCenter: parent.verticalCenter
                width: parent.width - x - autoSwitch.width - 30
                spacing: 2
                Text {
                    textFormat: Text.PlainText
                    text: section.copy.auto_switch_title || ""
                    font.pixelSize: 13
                    color: isMacOS ? MacColors.label : "white"
                }
                Note { text: section.copy.auto_switch_caption || "" }
                Note { text: section.model.auto_switch_note || ""; icon: section.model.auto_switch === "mixed" ? "half" : "" }
            }
            HeldSwitch {
                id: autoSwitch
                anchors.right: parent.right
                anchors.rightMargin: 14
                anchors.verticalCenter: parent.verticalCenter
                enabled: !section.locked
                value: section.model.auto_switch === "on"
                onFlipped: wifi.setWifiAutoSwitch(on)
            }
            MouseArea { id: autoHover; anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.NoButton; z: -1 }
            ToolTip.visible: section.readOnly && autoHover.containsMouse
            ToolTip.delay: 400
            ToolTip.text: section.wiredHelp
        }
    }
}

import QtQuick 2.15
import QtQuick.Controls 2.15
import "../../components"
import "channels.js" as Channels

// The channel selector of controls, remote buttons, automations and display
// pages (macOS CsChannelPicker): closed, the channels in a few words; open, a
// checklist that stays up while several are ticked. Channels linked for the
// function are one row, since the device moves them together. An auxiliary
// output is a plain drop-down. Emits chosen(targets).
Item {
    id: picker
    property var cs
    property int noun: 0
    property int band: 0
    property int targets: 0
    property int maxWidth: 240
    // The edge that stays put when the words change width: the checklist
    // hangs from it, or it would slide as channels are ticked
    property bool leading: false
    signal chosen(int targets)

    readonly property var nd: cs.nounDesc(noun)
    readonly property bool aux: !!nd && nd.targetKind === Channels.TARGET_AUX
    readonly property bool open: checklist.item !== null && checklist.item.visible

    width: aux ? auxPicker.width : button.width
    height: 28

    CsPicker {
        id: auxPicker
        visible: picker.aux
        maxWidth: picker.maxWidth
        options: picker.aux ? picker.cs.auxOptions(picker.noun, picker.targets) : []
        value: picker.targets
        onChosen: picker.chosen(value)
    }

    CsPicker {
        id: button
        visible: !picker.aux
        maxWidth: picker.maxWidth
        text: picker.aux ? "" : picker.cs.channelSummary(picker.noun, picker.targets, picker.band)
        ownMenu: true
        held: picker.open
        tip: picker.cs.channelNames(picker.noun, picker.targets, picker.band) || "Choose channels"
        onClicked: {
            checklist.active = true
            checklist.item.toggleUnder(edge, picker.leading ? 0 : -checklist.item.width)
        }
    }
    Item { id: edge; height: parent.height; x: picker.leading ? 0 : parent.width }

    Loader {
        id: checklist
        active: false
        sourceComponent: CardPopup {
            id: card
            parent: picker.Overlay.overlay
            objectName: "channelChecklist"
            // Built only while shown: a page holds many pickers
            readonly property var sections: visible && picker.nd ? Channels.sections(picker.cs.layout, picker.nd, picker.noun, picker.band) : []
            readonly property int all: sections.reduce(function (m, s) { return m | Channels.maskOf(s.channels) }, 0)
            FontMetrics { id: metrics; font.pixelSize: 12 }
            // Fits the longest name offered, so one is cut only past the bound
            readonly property int column: {
                var widest = 0
                sections.forEach(function (s) {
                    s.channels.forEach(function (t) { widest = Math.max(widest, metrics.advanceWidth(picker.cs.targetName(picker.nd, t))) })
                })
                return Math.min(230, Math.max(128, Math.ceil(widest) + 24))
            }
            width: 2 * column + 8 + 2 * padding

            Column {
                width: parent.width
                spacing: 10
                Row {
                    id: sets
                    spacing: 6
                    // With one section, All already says this
                    readonly property var choices: [{ text: "All", mask: card.all, tip: "" }]
                        .concat(card.sections.length > 1 ? card.sections.map(function (s) {
                            return { text: s.title, mask: Channels.maskOf(s.channels), tip: "Select only the " + s.title.toLowerCase() }
                        }) : [])
                        .concat([{ text: "None", mask: 0, tip: "" }])
                    Repeater {
                        model: sets.choices
                        CsButton {
                            objectName: "set" + modelData.text
                            width: (card.width - 2 * card.padding - 3 * 6) / 4
                            height: 24
                            text: modelData.text
                            tip: modelData.tip
                            usable: picker.targets !== modelData.mask
                            onClicked: picker.chosen(modelData.mask)
                        }
                    }
                }
                Repeater {
                    model: card.sections
                    Column {
                        width: parent.width
                        spacing: 3
                        SectionLabel { text: modelData.title.toUpperCase(); bottomPadding: 2 }
                        Repeater {
                            model: modelData.rows
                            Loader {
                                width: parent.width
                                property var entry: modelData
                                sourceComponent: modelData.link ? linkRow : pairRow
                            }
                        }
                    }
                }
                Text {
                    visible: Channels.hasBand(picker.nd) && Channels.CROSSOVER_BANDS.indexOf(picker.band) >= 0
                    width: parent.width
                    wrapMode: Text.WordWrap
                    text: "Inputs have no crossover bands. Choose Band 1 to 10 to include them."
                    font.pixelSize: 11
                    color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                }
            }

            Component {
                id: pairRow
                Row {
                    spacing: 8
                    Repeater {
                        model: entry.channels
                        Item {
                            width: card.column
                            height: 22
                            CsCheck {
                                objectName: "channel" + modelData
                                text: picker.cs.targetName(picker.nd, modelData)
                                maxWidth: card.column
                                checked: ((picker.targets >> modelData) & 1) !== 0
                                onToggled: picker.chosen(on ? picker.targets | (1 << modelData) : picker.targets & ~(1 << modelData))
                            }
                        }
                    }
                }
            }
            // Ticked when any of its channels is chosen, since that one moves
            // the rest. Ticking it stores them all, so the record still works
            // where they are not linked
            Component {
                id: linkRow
                Item {
                    readonly property var link: entry.link
                    readonly property string names: Channels.list(link.targets).map(picker.cs.namer(picker.nd)).join(", ")
                    height: link.name !== "" ? 36 : 22
                    CsCheck {
                        id: linkCheck
                        objectName: "link" + Channels.list(parent.link.targets)[0]
                        text: parent.link.name || parent.names
                        tip: "Linked: " + parent.names
                        maxWidth: parent.width - 18
                        checked: (picker.targets & parent.link.targets) !== 0
                        onToggled: picker.chosen(on ? picker.targets | parent.link.targets : picker.targets & ~parent.link.targets)
                    }
                    Icon {
                        anchors.left: linkCheck.right
                        anchors.leftMargin: 5
                        anchors.verticalCenter: linkCheck.verticalCenter
                        name: "link"
                        size: 12
                        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                    }
                    Text {
                        textFormat: Text.PlainText
                        visible: parent.link.name !== ""
                        x: 21
                        y: 20
                        width: parent.width - x
                        elide: Text.ElideRight
                        text: parent.names
                        font.pixelSize: 11
                        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                    }
                }
            }
        }
    }
}

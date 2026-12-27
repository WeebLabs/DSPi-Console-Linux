import QtQuick 2.15
import QtQuick.Controls 2.15
import "../settings/cs"

// The link popover's pages (macOS ChannelLinkPanel): making a link, editing
// the ones this channel is in, and what has to be asked on the way. The rules
// are the core's; channelLinks.commit() returns what to ask, or stores.
Column {
    id: panel
    property int channel: -1
    signal done()

    spacing: 12

    // The link shown, when the channel is in several
    property int editing: -1
    property bool creating: false
    // The channels ticked for a new link, or -1 until one is changed
    property int picked: -1
    // What commit() asked, and the link it is about
    property var question: null
    property var pending: null

    function reset() { editing = -1; creating = false; picked = -1; question = null; pending = null }

    readonly property var holding: { channelLinks.revision; return channelLinks.holding(channel) }
    readonly property int current: {
        if (creating || holding.length === 0) return -1
        for (var i = 0; i < holding.length; i++) if (holding[i].index === editing) return editing
        return holding[0].index
    }
    readonly property var link: { channelLinks.revision; return current >= 0 ? channelLinks.link(current) : null }
    readonly property bool isInput: bridge.isInputChannel(channel)

    function apply(next, moving) {
        var q = channelLinks.commit(next, !!moving)
        pending = next
        question = q.kind ? q : null
    }
    function edited(values) {
        var next = {}
        for (var k in link) next[k] = link[k]
        for (k in values) next[k] = values[k]
        return next
    }
    // (Not in the button: closing the question takes the button away)
    function match(bit) {
        var next = pending
        question = null
        channelLinks.commitMatching(next, bit)
    }
    function make(channels) {
        var next = channelLinks.starting(channels, isInput)
        if (next.index < 0) return
        creating = false
        picked = -1
        editing = next.index
        apply(next)
    }

    component Title: Text {
        width: parent ? parent.width : 0
        textFormat: Text.PlainText
        elide: Text.ElideRight
        font.pixelSize: 13
        font.weight: Font.DemiBold
        color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
    }
    component Body: Text {
        width: parent ? parent.width : 0
        textFormat: Text.PlainText
        wrapMode: Text.WordWrap
        font.pixelSize: 12
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.6)
    }

    // Tick boxes in two columns
    component ChannelGrid: Grid {
        id: grid
        property var choices: []
        property int selected: 0
        property int locked: 0
        signal picked(int channels)
        width: parent ? parent.width : 0
        columns: 2
        columnSpacing: 10
        rowSpacing: 2
        Repeater {
            model: grid.choices
            Item {
                width: (grid.width - 10) / 2
                height: 22
                CsCheck {
                    maxWidth: parent.width
                    text: modelData.name
                    checked: (grid.selected & modelData.bit) !== 0
                    enabled: modelData.bit !== grid.locked
                    onToggled: grid.picked(on ? grid.selected | modelData.bit : grid.selected & ~modelData.bit)
                }
            }
        }
    }

    // One shared setting: name, how it is shared, switch. Always the same
    // height, so turning one on never moves the rest.
    component SettingRow: Item {
        id: row
        property string title: ""
        property bool on: false
        property string detail: ""
        property bool opens: false
        property string tip: ""
        readonly property Item detailItem: detailArea    // an alias reads as undefined from KeepRow (Qt 5.15)
        signal toggled(bool on)
        signal detailClicked()
        width: parent ? parent.width : 0
        height: 26
        opacity: enabled ? 1 : 0.4
        Text {
            id: rowTitle
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: row.title
            font.pixelSize: 13
            color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
        }
        HoverHandler { id: rowHover; enabled: row.tip !== "" && !row.opens }
        Item {
            id: detailArea
            anchors.right: toggle.left
            anchors.rightMargin: 10
            width: detailRow.width
            height: parent.height
            Row {
                id: detailRow
                anchors.verticalCenter: parent.verticalCenter
                spacing: 4
                Text {
                    textFormat: Text.PlainText
                    text: row.detail
                    font.pixelSize: 12
                    color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, detailMouse.containsMouse ? 0.9 : 0.6)
                }
                Icon {
                    visible: row.opens
                    anchors.verticalCenter: parent.verticalCenter
                    name: "chev-down"
                    size: 10
                    color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                }
            }
            MouseArea {
                id: detailMouse
                anchors.fill: parent
                enabled: row.opens
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: row.detailClicked()
            }
        }
        ToggleSwitch {
            id: toggle
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            scale: isMacOS ? 1 : 0.8
            transformOrigin: Item.Right
            mini: true
            checked: row.on
            onToggled: { row.toggled(checked); checked = Qt.binding(function () { return row.on }) }
        }
        ToolTip.visible: row.tip !== "" && (row.opens ? detailMouse.containsMouse : rowHover.hovered)
        ToolTip.delay: 600
        ToolTip.text: row.tip
    }

    // ── A question ──
    Column {
        visible: panel.question !== null
        width: parent.width
        spacing: 12
        Title { text: panel.question ? panel.question.title : ""; wrapMode: Text.WordWrap; elide: Text.ElideNone }
        Body { text: panel.question ? panel.question.text : "" }
        Column {
            visible: choiceRepeater.count > 0
            width: parent.width
            spacing: 6
            Repeater {
                id: choiceRepeater
                model: panel.question && panel.question.choices ? panel.question.choices : []
                AppButton {
                    width: parent.width
                    text: modelData.text
                    onClicked: panel.match(modelData.bit)
                }
            }
        }
        Item {
            width: parent.width
            height: 28
            AppButton { objectName: "linkCancel"; text: "Cancel"; onClicked: panel.question = null }
            AppButton {
                objectName: "linkConfirm"
                visible: choiceRepeater.count === 0
                anchors.right: parent.right
                primary: true
                danger: !!panel.question && panel.question.kind === "remove"
                text: danger ? "Unlink" : "Move to This Link"
                onClicked: {
                    if (danger) { channelLinks.unlink(panel.pending.index); panel.done() }
                    else panel.apply(panel.pending, true)
                }
            }
        }
    }

    // ── A new link ──
    Column {
        id: newPage
        visible: panel.question === null && panel.link === null
        width: parent.width
        spacing: 12
        readonly property int own: { channelLinks.revision; return channelLinks.channelBit(panel.channel) }
        readonly property var choices: { channelLinks.revision; return visible ? channelLinks.linkable(panel.channel) : [] }
        // A first link is nearly always the stereo pair, so its partner starts ticked
        readonly property int selection: {
            channelLinks.revision
            return (panel.picked >= 0 ? panel.picked : panel.holding.length === 0 ? channelLinks.stereoPartnerBit(panel.channel) : 0) | own
        }
        Title { text: "Link " + bridge.channelName(panel.channel) }
        Body {
            visible: newPage.choices.length < 2
            text: panel.isInput ? "There is no other active input to link." : "There is no other enabled output to link."
        }
        Column {
            visible: newPage.choices.length >= 2
            width: parent.width
            spacing: 6
            SectionLabel { text: "CHANNELS" }
            ChannelGrid {
                objectName: "newLinkChannels"
                choices: newPage.choices
                selected: newPage.selection
                locked: newPage.own
                onPicked: panel.picked = channels
            }
        }
        Item {
            visible: newPage.choices.length >= 2
            width: parent.width
            height: 28
            AppButton { visible: panel.creating; text: "Back"; onClicked: { panel.creating = false; panel.picked = -1 } }
            AppButton {
                objectName: "makeLink"
                anchors.right: parent.right
                primary: true
                text: "Link"
                enabled: (newPage.selection & (newPage.selection - 1)) !== 0
                onClicked: panel.make(newPage.selection)
            }
        }
    }

    // ── The link ──
    Column {
        id: editPage
        visible: panel.question === null && panel.link !== null
        width: parent.width
        spacing: 12
        // Kept while the page closes or turns into another
        property var link: ({ channels: 0, settings: 0, keep: 0, eqBands: 0, limiter: {} })
        Connections { target: panel; function onLinkChanged() { if (panel.link) editPage.link = panel.link } }
        Component.onCompleted: if (panel.link) link = panel.link
        function shares(bit) { return (link.settings & bit) !== 0 }
        function keeps(bit) { return (link.keep & bit) !== 0 }
        function setSetting(bit, on) { panel.apply(channelLinks.withSetting(panel.edited({}), bit, on)) }

        Item {
            width: parent.width
            height: 24
            TextEntry {
                objectName: "linkName"
                width: parent.width - linkTools.width - 6
                text: editPage.link.name || ""
                placeholder: editPage.link.channelNames || ""
                maxLength: 15
                onCommitted: channelLinks.rename(panel.current, text)
                HoverHandler { id: nameHover }
                ToolTip.visible: nameHover.hovered
                ToolTip.delay: 800
                ToolTip.text: "The link's name, up to 15 characters. Leave it empty to use the channel names."
            }
            Row {
                id: linkTools
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                spacing: 2
                IconButton {
                    id: pickLink
                    visible: panel.holding.length > 1
                    name: "chev-down"
                    size: 13
                    help: "This channel is in " + panel.holding.length + " links. Choose which one to show."
                    onClicked: linkMenu.toggleAt(pickLink)
                }
                IconButton {
                    readonly property bool full: { channelLinks.revision; return channelLinks.freeIndex() < 0 }
                    name: "plus"
                    size: 13
                    opacity: full ? 0.4 : 1
                    help: full ? "All 12 links are in use" : "Add another link for this channel"
                    onClicked: if (!full) { panel.picked = -1; panel.creating = true }
                }
            }
        }

        // Settings that should be alike and aren't, as a loaded preset can leave them
        Row {
            visible: !!editPage.link.differs
            width: parent.width
            spacing: 7
            Icon { id: warnIcon; y: 2; name: "warning"; size: 13; color: isMacOS ? MacColors.orange : "#ff9f0a" }
            Text {
                width: parent.width - warnIcon.width - matchButton.width - 14
                textFormat: Text.PlainText
                wrapMode: Text.WordWrap
                text: "The channels have different " + (editPage.link.differs || "") + "."
                font.pixelSize: 12
                color: isMacOS ? MacColors.label : Qt.rgba(1, 1, 1, 0.9)
            }
            AppButton {
                id: matchButton
                objectName: "linkMatch"
                height: 24
                width: 72
                text: "Match\u2026"
                onClicked: {
                    var q = channelLinks.matchQuestion(panel.current)
                    if (q.kind) { panel.pending = panel.edited({}); panel.question = q }
                }
            }
        }

        Column {
            width: parent.width
            spacing: 6
            SectionLabel { text: "CHANNELS" }
            ChannelGrid {
                objectName: "linkChannels"
                choices: { channelLinks.revision; return editPage.visible ? channelLinks.linkable(panel.channel, editPage.link.channels) : [] }
                selected: editPage.link.channels
                onPicked: panel.apply(panel.edited({ channels: channels }))
            }
        }

        Column {
            width: parent.width
            spacing: 4
            SectionLabel { text: "SHARED SETTINGS" }
            Column {
                width: parent.width
                SettingRow {
                    id: eqRow
                    objectName: "linkEq"
                    title: "EQ"
                    on: editPage.shares(1)
                    opens: on
                    detail: !on ? "" : panel.bandSummary(editPage.link.eqBands)
                    tip: "Choose which bands are shared"
                    onToggled: editPage.setSetting(1, on)
                    onDetailClicked: bandPopup.toggleUnder(eqRow.detailItem, eqRow.detailItem.width - bandPopup.width)
                }
                SettingRow { visible: !panel.isInput; title: "Crossover"; on: editPage.shares(2); onToggled: editPage.setSetting(2, on) }
                KeepRow { objectName: "linkGain"; title: panel.isInput ? "Preamp" : "Gain"; bit: 4 }
                SettingRow { visible: !panel.isInput; title: "Mute"; on: editPage.shares(8); onToggled: editPage.setSetting(8, on) }
                KeepRow { visible: !panel.isInput; title: "Delay"; bit: 16 }
                // The limiter keeps its own groups, a device setting, because
                // they share gain reduction too
                SettingRow {
                    readonly property var limiter: editPage.link.limiter || ({})
                    visible: !panel.isInput
                    title: "Limiter"
                    on: !!limiter.on
                    detail: limiter.text || ""
                    enabled: on || limiter.group > 0
                    tip: limiter.group > 0 ? "The outputs share gain reduction. A device setting, not part of the preset."
                                           : "All four limiter groups are in use"
                    onToggled: channelLinks.setLimiterLinked(panel.current, on)
                }
            }
        }

        Item {
            width: parent.width
            height: 28
            AppButton {
                objectName: "unlink"
                danger: true
                text: "Unlink"
                onClicked: { channelLinks.unlink(panel.current); panel.done() }
                HoverHandler { id: unlinkHover }
                ToolTip.visible: unlinkHover.hovered
                ToolTip.delay: 600
                ToolTip.text: "Every channel keeps its current settings"
            }
            AppButton { anchors.right: parent.right; primary: true; text: "Done"; onClicked: panel.done() }
        }
    }

    function bandSummary(mask) {
        var on = []
        for (var b = 0; b < 10; b++) if (mask & (1 << b)) on.push(b + 1)
        return on.length === 10 ? "All bands" : on.length === 1 ? "Band " + on[0] : on.length + " of 10 bands"
    }

    // Gain and delay can move together and keep their differences
    component KeepRow: SettingRow {
        id: keepRow
        property int bit: 0
        readonly property bool keeps: editPage.keeps(bit)
        on: editPage.shares(bit)
        opens: on
        detail: !on ? "" : keeps ? "Keep differences" : "Same value"
        tip: keeps ? "The channels move together. Alt-drag a slider to move one channel alone." : "Every channel has the same value."
        onToggled: editPage.setSetting(bit, on)
        onDetailClicked: {
            keepMenu.bit = bit
            keepMenu.toggleAt(keepRow.detailItem)
        }
    }

    ChoiceMenu {
        id: keepMenu
        property int bit: 0
        parent: Overlay.overlay
        alignRight: true
        options: [{ value: true, text: "Keep differences" }, { value: false, text: "Same value" }]
        currentValue: editPage.keeps(bit)
        onChosen: {
            var keep = panel.link.keep
            panel.apply(panel.edited({ keep: value ? keep | bit : keep & ~bit }))
        }
    }
    ChoiceMenu {
        id: linkMenu
        parent: Overlay.overlay
        alignRight: true
        options: panel.holding.map(function (h) { return { value: h.index, text: h.title } })
        currentValue: panel.current
        onChosen: panel.editing = value
    }

    CardPopup {
        id: bandPopup
        width: 290
        padding: 10
        contentItem: Row {
            spacing: 3
            Repeater {
                model: 10
                Rectangle {
                    readonly property bool shared: (editPage.link.eqBands & (1 << index)) !== 0
                    width: (270 - 9 * 3) / 10
                    height: 22
                    radius: 4
                    color: isMacOS ? (shared ? MacColors.opacity(MacColors.accent, 0.35) : MacColors.opacity(MacColors.label, 0.06))
                                   : shared ? Qt.rgba(0.04, 0.49, 1, bandMouse.containsMouse ? 0.45 : 0.35)
                                            : Qt.rgba(1, 1, 1, bandMouse.containsMouse ? 0.1 : 0.06)
                    Text {
                        textFormat: Text.PlainText
                        anchors.centerIn: parent
                        text: index + 1
                        font.pixelSize: 11
                        color: isMacOS ? (parent.shared ? MacColors.label : MacColors.secondaryLabel) : Qt.rgba(1, 1, 1, parent.shared ? 0.9 : 0.5)
                    }
                    MouseArea {
                        id: bandMouse
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: {
                            panel.apply(channelLinks.withBand(panel.edited({}), index, !parent.shared))
                            if (panel.question) bandPopup.close()
                        }
                    }
                    ToolTip.visible: bandMouse.containsMouse
                    ToolTip.delay: 600
                    ToolTip.text: "Band " + (index + 1) + (shared ? " is shared" : " is separate on each channel")
                }
            }
        }
    }
}

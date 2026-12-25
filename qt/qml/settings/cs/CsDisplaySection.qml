import QtQuick 2.15
import QtQuick.Controls 2.15
import "../../components"

// The display card's rows. Wiring is part of the binding (applied with the
// card's Apply); behaviour, editing, appearance and the dashboard pages
// apply as they are edited.
Column {
    id: ds
    property var cs
    property var host                // CsControlsView
    property int slot: 0
    width: parent ? parent.width : 400

    readonly property var b: host.drafts[slot]
    readonly property var cfg: cs.display.config || ({})
    readonly property var pages: cs.display.pages || []
    readonly property var st: controlSurfaces.displayState
    readonly property bool graphic: cs.displayIsGraphic(cs.bindings[slot] ? cs.bindings[slot].index : 0)

    function setB(field, v) { var nb = cs.copy(b); nb[field] = v; host.setDraft(slot, nb) }
    function applyConfig(changes) {
        var c = cs.copy(cfg)
        for (var k in changes) c[k] = changes[k]
        // A cycle mode has a dwell floor
        if (c.mode !== cs.dmodeFixed) c.dwell = Math.max(cs.displayMinDwell, c.dwell)
        // Queued, latest edit wins; the outcome comes back when it has run
        controlSurfaces.apply({ op: "displayConfig", config: c }, function (r) { host.displayStatus = host.result(r) })
    }
    function setCfgFlag(mask, on) { applyConfig({ flags: on ? (cfg.flags | mask) : (cfg.flags & ~mask) }) }
    // Pages the device would refuse for want of a channel: held here, not sent
    property var pageDrafts: ({})
    // What the last change of function dropped, by page
    property var pageDropped: ({})
    function withKey(map, key, v) {
        var o = Object.assign({}, map)
        if (v === undefined) delete o[key]; else o[key] = v
        return o
    }
    function page(i) { return pageDrafts[i] || pages[i] }
    function applyPage(i, p) {
        if (cs.pageActive(p) && cs.channelProblem(p) !== "") { pageDrafts = withKey(pageDrafts, i, p); return }
        if (pageDrafts[i]) pageDrafts = withKey(pageDrafts, i, undefined)
        controlSurfaces.apply({ op: "displayPage", index: i, page: p }, function (r) { host.displayStatus = host.result(r) })
    }
    // Another board, or another console's edit of the same page, ends a draft
    onPagesChanged: {
        for (var k in pageDrafts) if (!cs.pageActive(pages[k])) pageDrafts = withKey(pageDrafts, k, undefined)
    }
    Connections {
        target: controlSurfaces
        function onReloaded() { ds.pageDrafts = ({}); ds.pageDropped = ({}) }
    }
    // Large text is a graphic-OLED feature; character modules ignore it
    readonly property bool showLarge: graphic
    readonly property bool showBar: cs.displayBarSupported
    // Where the bar ends up (macOS displayBarHelp): a four-row panel has a
    // spare bottom row, a two-row one gives up the value's
    readonly property int appliedModel: cs.bindings[slot] ? cs.bindings[slot].index : 0
    readonly property string barHelp: graphic ? "Fills the value's own row behind the text, with no row given up."
                                    : (appliedModel === 2 || appliedModel === 5) ? "Draws the bar on the bottom row."
                                    : "Draws the bar on the bottom row, moving the value up beside its name."
    function setPageNoun(i, p, n) {
        if (n === p.noun) return
        var np = cs.copy(p), kept = cs.retarget(p, n)
        np.noun = n; np.targets = kept.targets; np.index = kept.index
        // The device refuses the whole page rather than ignore a bar it can't draw
        if (!cs.barAllowed(n)) np.flags &= ~cs.dpageBar
        pageDropped = withKey(pageDropped, i, kept.dropped === "" ? undefined : { noun: n, targets: kept.targets, text: kept.dropped })
        applyPage(i, np)
    }
    function removePage(i, empty) { pageDropped = withKey(pageDropped, i, undefined); applyPage(i, empty) }
    function setPage(i, p, field, value) {
        var np = cs.copy(p)
        np[field] = value
        applyPage(i, np)
    }
    function newPage() {
        var n = cs.pageNouns.length > 0 ? cs.pageNouns[0] : 0, t = cs.retarget(null, n)
        return { noun: n, targets: t.targets, index: t.index, flags: cs.dpageActive, label: "" }
    }
    function setPageFlag(i, p, mask, on) {
        var np = cs.copy(p)
        if (on) np.flags |= mask; else np.flags &= ~mask
        applyPage(i, np)
    }
    readonly property bool anyPage: {
        for (var i = 0; i < cs.pageCount; i++) if (cs.pageActive(pages[i])) return true
        return false
    }
    readonly property int firstFreePage: {
        for (var i = 0; i < cs.pageCount; i++) if (!cs.pageActive(pages[i])) return i
        return -1
    }
    // Editing gated with nothing able to arm it: a Browse/Adjust control only browses
    readonly property bool editingUnreachable: {
        if (!(cfg.flags & cs.dcfgEditGated)) return false
        function writes(noun, action) {
            return noun === cs.nounDisplayEdit && action !== cs.actIndEquals && action !== cs.actIndAbove && action !== cs.actIndLevel
        }
        var uses = false, arms = false
        for (var s = 0; s < cs.slotCount; s++) {
            var d = host.drafts[s], l = cs.bindings[s]
            if ((cs.isConfigured(d) && d.noun === cs.nounPageValue) || (cs.isConfigured(l) && l.noun === cs.nounPageValue)) uses = true
            if (writes(d.noun, d.action) || writes(l.noun, l.action)) arms = true
        }
        for (var k = 0; k < cs.irCount; k++) {
            var c = host.irDrafts[k], lc = cs.irCommands[k]
            if ((cs.irConfigured(c) && c.noun === cs.nounPageValue) || (cs.irConfigured(lc) && lc.noun === cs.nounPageValue)) uses = true
            if ((cs.irConfigured(c) && writes(c.noun, c.action)) || (cs.irConfigured(lc) && writes(lc.noun, lc.action))) arms = true
        }
        for (var m = 0; m < cs.macroCount; m++)
            for (var i = 0; i < cs.macros[m].steps.length; i++)
                if (writes(cs.macros[m].steps[i].noun, cs.macros[m].steps[i].action)) arms = true
        return uses && !arms
    }

    CsNote {
        warning: true
        text: ds.host.displayStatus !== 0 ? ds.cs.statusMessage(ds.host.displayStatus) : ""
    }

    // ── Wiring ──
    CsHeading { text: "Wiring" }
    CsPickerRow {
        title: "Model"
        detail: "The type of display connected."
        options: {
            var list = []
            for (var mdl = 1; mdl < Math.max(2, Math.min(ds.cs.modelCount, 9)); mdl++)
                list.push({ value: mdl, text: ds.cs.displayModelName(mdl) })
            return list
        }
        value: ds.b.index
        onChosen: {
            var nb = ds.cs.copy(ds.b)
            // The address follows the model while it is the model's usual one
            if (nb.value !== 0 && (nb.value & 0xFF) === ds.cs.displayDefaultAddress(ds.b.index)) nb.value = 0
            nb.index = value
            ds.host.setDraft(ds.slot, nb)
        }
    }
    // One pin per role; picking a pin on the other bus moves its partner
    // there (macOS csDisplayPinRow)
    CsPinRow {
        title: "SDA Pin"
        detail: "Serial data line."
        slot: ds.slot
        type: ds.cs.typeDisplay
        role: 0
        pin: ds.b.gpio0
        onChosen: ds.host.setDraft(ds.slot, ds.cs.withDisplayPin(ds.b, ds.slot, 0, pin))
    }
    CsPinRow {
        title: "SCL Pin"
        detail: "Serial clock line, on the same I2C bus as SDA."
        slot: ds.slot
        type: ds.cs.typeDisplay
        role: 1
        pin: ds.b.gpio1
        onChosen: ds.host.setDraft(ds.slot, ds.cs.withDisplayPin(ds.b, ds.slot, 1, pin))
    }
    CsPickerRow {
        title: "Address"
        detail: "7-bit I2C address. Default is the model's usual one (0x" + ds.cs.hex(ds.cs.displayDefaultAddress(ds.b.index), 2) + ")."
        options: [{ value: 0, text: "Default" }].concat([0x27, 0x3C, 0x3D, 0x3E, 0x3F].map(function (a) { return { value: a, text: "0x" + ds.cs.hex(a, 2) } }))
        value: ds.b.value
        onChosen: ds.setB("value", value)
    }
    CsRow {
        title: "Panel State"
        detail: ds.st.naks > 0 ? ds.st.naks + " I2C error" + (ds.st.naks === 1 ? "" : "s") + " so far. Check wiring, pull-up resistors, and the address."
                               : "Reported by the device."
        Text {
            textFormat: Text.PlainText
            text: ds.st.init === 2 ? "Running" : ds.st.init === 1 ? "Starting up" : ds.st.init === 3 ? "Not responding" : "Not started"
            font.pixelSize: 12
            color: isMacOS ? (ds.st.init === 2 ? MacColors.green : ds.st.init === 3 ? MacColors.orange : MacColors.secondaryLabel) : ds.st.init === 2 ? "#32d74b" : ds.st.init === 3 ? "#ff9f0a" : Qt.rgba(1, 1, 1, 0.5)
        }
    }

    // ── Behavior ──
    CsHeading { text: "Behavior" }
    CsPickerRow {
        title: "Idle Behavior"
        detail: "What the panel rests on between changes."
        options: [{ value: 0, text: "One page" }, { value: 1, text: "Cycle Dashboard" }, { value: 2, text: "Cycle All" }]
        value: ds.cfg.mode
        onChosen: ds.applyConfig({ mode: value })
    }
    CsPickerRow {
        visible: ds.cfg.mode === ds.cs.dmodeFixed
        title: "Page"
        detail: "Which page rests on screen."
        options: {
            var list = []
            for (var i = 0; i < ds.cs.pageCount; i++) list.push({ value: i, text: ds.cs.pageMenuLabel(i) })
            return list
        }
        value: ds.cfg.homePage
        onChosen: ds.applyConfig({ homePage: value })
    }
    CsRow {
        visible: ds.cfg.mode !== ds.cs.dmodeFixed
        title: "Cycle Every"
        detail: "How long each page stays up."
        ValueField {
            value: ds.cfg.dwell / 10
            suffix: "s"
            decimals: 1
            minValue: 1
            maxValue: 655.3
            wheelStep: 1
            fieldWidth: 48
            onValueEdited: ds.applyConfig({ dwell: Math.max(ds.cs.displayMinDwell, Math.round(newValue * 10)) })
        }
    }
    CsRow {
        title: "Pop-Up Hold"
        detail: "Duration for which a change remains on-screen. Zero turns pop-ups off."
        ValueField {
            value: ds.cfg.overlayHold / 10
            suffix: "s"
            decimals: 1
            minValue: 0
            maxValue: 655.3
            wheelStep: 1
            fieldWidth: 48
            onValueEdited: ds.applyConfig({ overlayHold: Math.round(newValue * 10) })
        }
    }
    CsSwitchRow {
        visible: ds.cfg.overlayHold > 0
        title: "All Changes Pop-Up"
        detail: "Show changes made by a knob, button or remote key even if the parameter doesn't correspond to a dashboard page."
        checked: (ds.cfg.flags & ds.cs.dcfgOverlayAny) !== 0
        onToggled: ds.setCfgFlag(ds.cs.dcfgOverlayAny, on)
    }

    // ── Editing ──
    CsHeading { text: "Editing" }
    CsRow {
        title: "Editing Times Out"
        detail: "Disarm editing after this long untouched. Zero leaves it armed until switched off."
        ValueField {
            value: ds.cfg.editTimeout / 10
            suffix: "s"
            decimals: 1
            minValue: 0
            maxValue: 655.3
            wheelStep: 1
            fieldWidth: 48
            onValueEdited: ds.applyConfig({ editTimeout: Math.round(newValue * 10) })
        }
    }
    CsSwitchRow {
        title: "Arm Before Editing"
        detail: "When enabled, an encoder or button browses pages unless Allow Editing is toggled. When disabled, an encoder or button will always adjust the displayed value."
        checked: (ds.cfg.flags & ds.cs.dcfgEditGated) !== 0
        onToggled: ds.setCfgFlag(ds.cs.dcfgEditGated, on)
    }
    CsNote {
        warning: true
        text: ds.editingUnreachable ? "Nothing can arm editing, so a Browse/Adjust control can only browse pages. Bind a button or remote key to Allow Editing." : ""
    }

    // ── Appearance ──
    CsHeading { text: "Appearance" }
    CsRow {
        title: "Brightness"
        detail: "OLED contrast, applied when the panel next starts. Zero is the driver default."
        ValueField {
            value: ds.cfg.brightness
            decimals: 0
            minValue: 0
            maxValue: 255
            wheelStep: 8
            fieldWidth: 44
            onValueEdited: ds.applyConfig({ brightness: Math.round(newValue) })
        }
    }
    Repeater {
        model: [{ title: "Name Alignment", detail: "Horizontal placement of the current page's name.", shift: 2 },
                { title: "Value Alignment", detail: "Horizontal placement of the current page's value.", shift: 4 }]
        CsPickerRow {
            title: modelData.title
            detail: modelData.detail
            options: [{ value: 0, text: "Left" }, { value: 1, text: "Centre" }, { value: 2, text: "Right" }]
            value: (ds.cfg.flags >> modelData.shift) & 3
            onChosen: ds.applyConfig({ flags: (ds.cfg.flags & ~(3 << modelData.shift)) | (value << modelData.shift) })
        }
    }
    // Caps v24, on a build with text pages (macOS csDisplayScrollSupported)
    CsPickerRow {
        visible: ds.cs.displayScrollSupported
        title: "Text Scroll Speed"
        detail: "How long each character holds when a track name is too long for its line."
        options: visible ? ds.cs.scrollStepOptions(ds.cfg) : []
        value: ds.cfg.scrollStep || 0
        onChosen: ds.applyConfig({ scrollStep: value })
    }

    // ── Dashboard pages ──
    // One page to a line (macOS displayPagesSection): what it shows and for
    // which channels or band, then its label, Large and Bar under their column
    // titles. A row too narrow for its pickers moves the channels and band
    // under the parameter.
    readonly property int labelWidth: 150
    CsHeading { text: "Dashboard Pages" }
    Item {
        visible: ds.anyPage
        width: ds.width
        height: 22
        Text {
            x: 14 + 18 + 8
            anchors.verticalCenter: parent.verticalCenter
            text: "Shows"
            font.pixelSize: 11
            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
        }
        Row {
            anchors.right: parent.right
            anchors.rightMargin: 12
            anchors.verticalCenter: parent.verticalCenter
            spacing: 8
            Text {
                textFormat: Text.PlainText
                width: ds.labelWidth
                text: "Label"
                font.pixelSize: 11
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
            Repeater {
                model: [ds.showLarge ? "Large" : "", ds.showBar ? "Bar" : ""].filter(function (t) { return t !== "" })
                Text {
                    textFormat: Text.PlainText
                    width: 40
                    horizontalAlignment: Text.AlignHCenter
                    text: modelData
                    font.pixelSize: 11
                    color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                }
            }
            Item { width: 24; height: 1 }
        }
    }
    Repeater {
        model: ds.cs.pageCount
        Item {
            id: pageRow
            readonly property var p: ds.page(index) || ({ noun: 0, targets: 0, index: 0, flags: 0, label: "" })
            readonly property var nd: ds.cs.nounDesc(p.noun)
            readonly property bool targeted: ds.cs.isTargeted(nd)
            readonly property bool banded: ds.cs.hasBand(nd)
            readonly property bool shown: ds.st.page === index
            // Room left of the option columns
            readonly property real room: width - pickers.x - options.width - 12 - 8
            readonly property bool oneLine: pickersWide <= room
            readonly property real pickersWide: nounPicker.width + (targeted ? 8 + targetPicker.width : 0)
                                                + (banded ? 8 + bandPicker.width : 0)
            visible: ds.cs.pageActive(p)
            width: ds.width
            height: visible ? 8 + pickers.height + (notes.height > 0 ? notes.height + 2 : 0) : 0
            readonly property bool titled: ds.cs.drawsTitle(p.noun)

            Rectangle { x: 14; width: parent.width - 14; height: 1; color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07) }
            // The page on screen now is picked out in the number column
            Text {
                id: number
                textFormat: Text.PlainText
                x: 14
                y: 4 + (28 - height) / 2
                width: 18
                horizontalAlignment: Text.AlignRight
                text: index + 1
                font.pixelSize: 13
                font.weight: pageRow.shown ? Font.Bold : Font.Normal
                color: pageRow.shown ? (isMacOS ? MacColors.accent : "#3a96ff") : (isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5))
                MouseArea { id: numberMouse; anchors.fill: parent; hoverEnabled: true }
                ToolTip.text: "On the display now"
                ToolTip.visible: pageRow.shown && numberMouse.containsMouse
                ToolTip.delay: 600
            }
            Item {
                id: pickers
                x: 14 + 18 + 8
                y: 4
                width: pageRow.room
                height: pageRow.oneLine || !pageRow.targeted ? 28 : 60
                CsPicker {
                    id: nounPicker
                    maxWidth: 220
                    categories: pageRow.visible ? ds.cs.nounMenu(ds.cs.typeNone, ds.cs.pageNouns) : []
                    value: pageRow.p.noun
                    text: ds.cs.displayPageNounLabel(pageRow.p.noun)
                    onChosen: ds.setPageNoun(index, pageRow.p, value)
                }
                Row {
                    x: pageRow.oneLine ? nounPicker.width + 8 : 0
                    y: pageRow.oneLine ? 0 : 32
                    spacing: 8
                    CsChannelPicker {
                        id: targetPicker
                        visible: pageRow.targeted
                        maxWidth: 200
                        leading: true
                        cs: ds.cs
                        noun: pageRow.p.noun
                        band: pageRow.p.index
                        targets: pageRow.p.targets
                        onChosen: ds.setPage(index, pageRow.p, "targets", targets)
                    }
                    CsPicker {
                        id: bandPicker
                        visible: pageRow.banded
                        maxWidth: 140
                        options: pageRow.visible && pageRow.banded
                                 ? ds.cs.bandOptions(pageRow.p.noun, pageRow.p.targets) : []
                        value: pageRow.p.index
                        onChosen: ds.setPage(index, pageRow.p, "index", value)
                    }
                }
            }
            // What the pickers can't say: the names behind a count, why the
            // crossover bands are missing, and what is wrong or was dropped
            Column {
                id: notes
                x: pickers.x
                y: pickers.y + pickers.height
                width: pageRow.room
                visible: pageRow.targeted
                readonly property string detail: pageRow.targeted
                    ? [ds.cs.collapsedNames(pageRow.p.noun, pageRow.p.targets, pageRow.p.index),
                       ds.cs.inputsHideCrossover(pageRow.p) ? ds.cs.crossoverNeedsOutputs : ""]
                      .filter(function (t) { return t !== "" }).join("\n") : ""
                readonly property var dropped: ds.pageDropped[index]
                readonly property string problem: pageRow.targeted ? ds.cs.channelProblem(pageRow.p) : ""
                Text {
                    textFormat: Text.PlainText
                    visible: notes.detail !== ""
                    width: parent.width
                    topPadding: 3
                    wrapMode: Text.WordWrap
                    text: notes.detail
                    font.pixelSize: 11
                    color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                }
                CsNote {
                    indent: -14
                    text: notes.dropped && notes.dropped.noun === pageRow.p.noun && notes.dropped.targets === pageRow.p.targets ? notes.dropped.text : ""
                }
                CsNote {
                    indent: -14
                    warning: true
                    text: notes.problem === "" ? ""
                        : pageRow.p.targets === 0 && ds.cs.storedWithoutChannels(ds.pages[index]) ? ds.cs.noChannelsStored : notes.problem + "."
                }
            }
            Row {
                id: options
                anchors.right: parent.right
                anchors.rightMargin: 12
                y: 4 + (28 - height) / 2
                spacing: 8
                // The column stays on a page that draws no title
                Item {
                    width: ds.labelWidth
                    height: 24
                    TextEntry {
                        objectName: "pageLabel" + index
                        visible: pageRow.titled
                        width: parent.width
                        fontSize: 12
                        text: pageRow.p.label || ""
                        placeholder: pageRow.visible ? ds.cs.automaticPageLabel(pageRow.p, ds.appliedModel) : ""
                        tip: "The title the display shows for this page, up to 18 characters. Leave it empty for the automatic one."
                        maxBytes: 18
                        commitPause: 300
                        onCommitted: {
                            var t = text.trim()
                            if (pageRow.visible && t !== (pageRow.p.label || "")) ds.setPage(index, pageRow.p, "label", t)
                        }
                    }
                }
                Item {
                    visible: ds.showLarge
                    width: 40
                    height: 24
                    CsCheck {
                        anchors.centerIn: parent
                        tip: "Draw the value in large text."
                        checked: (pageRow.p.flags & ds.cs.dpageLarge) !== 0
                        onToggled: ds.setPageFlag(index, pageRow.p, ds.cs.dpageLarge, on)
                    }
                }
                // Greyed rather than hidden where a bar can't be drawn, so the
                // column stays whole and the tooltip says why
                Item {
                    visible: ds.showBar
                    width: 40
                    height: 24
                    CsCheck {
                        anchors.centerIn: parent
                        usable: ds.cs.barAllowed(pageRow.p.noun)
                        tip: usable ? ds.barHelp : "Only a value with a range can be drawn as a bar."
                        checked: (pageRow.p.flags & ds.cs.dpageBar) !== 0
                        onToggled: ds.setPageFlag(index, pageRow.p, ds.cs.dpageBar, on)
                    }
                }
                CsButton {
                    bare: true
                    icon: "minus-circle"
                    tip: "Remove this page"
                    onClicked: ds.removePage(index, { noun: 0, targets: 0, index: 0, flags: 0, label: "" })
                }
            }
        }
    }
    Item {
        width: parent.width
        height: 44
        Rectangle { x: 14; width: parent.width - 14; height: 1; color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07) }
        CsButton {
            x: 14
            anchors.verticalCenter: parent.verticalCenter
            text: "Add Page"
            icon: "plus"
            enabled: ds.firstFreePage >= 0 && ds.cs.connected
            onClicked: ds.applyPage(ds.firstFreePage, ds.newPage())
        }
        Text {
            textFormat: Text.PlainText
            visible: ds.firstFreePage < 0
            anchors.right: parent.right
            anchors.rightMargin: 14
            anchors.verticalCenter: parent.verticalCenter
            text: "All " + ds.cs.pageCount + " page slots are in use."
            font.pixelSize: 12
            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
        }
    }
}

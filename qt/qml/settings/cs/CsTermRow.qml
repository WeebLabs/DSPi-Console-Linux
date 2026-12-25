import QtQuick 2.15
import "../../components"
import "automations.js" as Automations

// One trigger or condition of an automation: what to read, on which channels,
// and the state it waits for (macOS termRows). Edits come back through
// edited(term).
Column {
    id: row
    property var cs
    property var term
    property var live: null            // the term as the device holds it
    property bool isEvent: true
    property int number: 1
    signal edited(var term)
    signal removed()

    width: parent ? parent.width : 400

    readonly property string subject: isEvent ? "this trigger" : "this condition"
    readonly property var nd: cs.nounDesc(term.noun)
    readonly property int kind: nd ? nd.kind : cs.kindBool
    readonly property int unit: nd ? nd.unit : cs.unitDb
    readonly property var range: cs.nounRange(term.noun)
    property var dropped: null

    function change(values) {
        var t = cs.copy(term)
        for (var k in values) t[k] = values[k]
        edited(t)
    }

    CsItemHeader {
        number: row.number
        text: row.cs.termSummary(row.term)
        CsButton {
            objectName: "removeTerm"
            bare: true
            icon: "minus-circle"
            tip: row.isEvent ? "Remove this trigger" : "Remove this condition"
            onClicked: row.removed()
        }
    }
    CsPickerRow {
        indent: 26
        hairline: false
        title: row.isEvent ? "Watch" : "Check"
        detail: row.isEvent ? "What this trigger waits for." : "What this condition reads."
        categories: row.cs.nounMenu(row.cs.typeLed, row.cs.watchNouns, true)
        value: row.term.noun
        text: row.cs.nounName(row.term.noun, row.cs.typeLed)
        onChosen: {
            if (value === row.term.noun) return
            var next = row.cs.newTerm(value), kept = row.cs.retarget(row.term, value)
            next.targets = kept.targets
            next.index = kept.index
            row.dropped = kept.dropped === "" ? null : { noun: value, targets: kept.targets, text: kept.dropped }
            row.edited(next)
        }
    }
    CsChannelRows {
        cs: row.cs
        rec: row.term
        indent: 26
        subject: row.subject
        verb: "reads"
        unassigned: row.cs.storedWithoutChannels(row.live)
        dropped: row.dropped
        onChosen: row.change({ targets: targets, index: band })
    }

    // ── The comparison: a state, a selection or a threshold ──
    CsPickerRow {
        visible: row.kind === row.cs.kindBool
        indent: 26
        title: "State"
        detail: "The state that counts."
        options: [{ value: 1, text: row.cs.boolLabel(row.term.noun, true) }, { value: 0, text: row.cs.boolLabel(row.term.noun, false) }]
        value: Automations.boolState(row.term) ? 1 : 0
        onChosen: row.change({ op: Automations.OP_EQ, value: value })
    }
    CsRow {
        visible: row.kind === row.cs.kindEnum
        indent: 26
        title: "Selection"
        detail: "The selection that counts."
        Row {
            spacing: 8
            CsPicker {
                options: [{ value: Automations.OP_EQ, text: "is" }, { value: Automations.OP_NE, text: "is not" }]
                value: row.term.op
                onChosen: row.change({ op: value })
            }
            CsPicker {
                options: {
                    if (row.kind !== row.cs.kindEnum) return []
                    var list = []
                    for (var i = 0; i < Math.max(1, row.nd.enumCount); i++) list.push({ value: i, text: row.cs.enumValueLabel(row.term.noun, i) })
                    return list
                }
                value: row.term.value
                onChosen: row.change({ value: value })
            }
        }
    }
    CsRow {
        visible: row.kind === row.cs.kindContinuous
        indent: 26
        title: "Threshold"
        detail: "From " + row.cs.fmtUnit(row.range.lo, row.unit) + " to " + row.cs.fmtUnit(row.range.hi, row.unit) + "."
        Row {
            spacing: 8
            CsPicker {
                options: [{ value: Automations.OP_GE, text: "at least" }, { value: Automations.OP_LT, text: "below" }]
                value: row.term.op
                onChosen: row.change({ op: value })
            }
            ValueField {
                anchors.verticalCenter: parent.verticalCenter
                value: row.cs.decodeValue(row.term.value, row.unit)
                suffix: row.cs.unitSymbol(row.unit)
                decimals: row.cs.unitDecimals(row.unit)
                minValue: row.range.lo
                maxValue: row.range.hi
                wheelStep: row.cs.unitWheelStep(row.unit)
                fieldWidth: 64
                onValueEdited: row.change({ value: row.cs.encodeValue(newValue, row.unit) })
            }
        }
    }
    CsSwitchRow {
        visible: (row.term.targets & (row.term.targets - 1)) !== 0
        indent: 26
        title: "Require Every Channel"
        detail: "Off, one matching channel is enough."
        checked: (row.term.flags & Automations.REQUIRE_ALL) !== 0
        onToggled: row.change({ flags: on ? Automations.REQUIRE_ALL : 0 })
    }
}

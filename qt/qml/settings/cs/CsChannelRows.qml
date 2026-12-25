import QtQuick 2.15

// The channels and band a record acts on, with what is missing or was dropped
// (macOS channelRows). Nothing for a function without channels.
Column {
    id: rows
    property var cs
    property var rec
    property string subject: "this control"     // "Which channels this control affects."
    property string verb: "affects"
    // The device itself holds the record with no channels
    property bool unassigned: false
    property int indent: 0
    // What the last change of function dropped, and the record it left
    property var dropped: null
    signal chosen(int targets, int band)

    readonly property var nd: cs.nounDesc(rec.noun)
    readonly property bool aux: !!nd && nd.targetKind === cs.targetAux
    readonly property string problem: cs.channelProblem(rec)

    width: parent ? parent.width : 400
    visible: cs.isTargeted(nd)

    CsRow {
        indent: rows.indent
        title: rows.aux ? "Auxiliary Output" : "Channels"
        detail: rows.aux ? "Which auxiliary output " + rows.subject + " " + rows.verb + "."
              : rows.cs.collapsedNames(rows.rec.noun, rows.rec.targets, rows.rec.index)
                || "Which channels " + rows.subject + " " + rows.verb + "."
        CsChannelPicker {
            cs: rows.cs
            noun: rows.rec.noun
            band: rows.rec.index
            targets: rows.rec.targets
            onChosen: rows.chosen(targets, rows.rec.index)
        }
    }
    CsPickerRow {
        visible: rows.cs.hasBand(rows.nd)
        indent: rows.indent
        title: "Band"
        detail: rows.cs.inputsHideCrossover(rows.rec) ? rows.cs.crossoverNeedsOutputs
              : "Which filter band " + rows.subject + " " + rows.verb
                + ((rows.rec.targets & (rows.rec.targets - 1)) !== 0 ? ", on every selected channel." : ".")
        options: visible ? rows.cs.bandOptions(rows.rec.noun, rows.rec.targets) : []
        value: rows.rec.index
        onChosen: rows.chosen(rows.rec.targets, value)
    }
    CsNote {
        indent: rows.indent
        text: rows.dropped && rows.dropped.noun === rows.rec.noun && rows.dropped.targets === rows.rec.targets ? rows.dropped.text : ""
    }
    CsNote {
        warning: true
        indent: rows.indent
        text: rows.problem === "" ? "" : rows.unassigned && rows.rec.targets === 0 ? rows.cs.noChannelsStored : rows.problem + "."
    }
}

import QtQuick 2.15
import QtTest 1.15
import "../../qml/components"
import "../../qml/settings/cs"

// Fields and small components whose logic lives in QML. The ids and root
// properties below stand in for the app's context properties.
Item {
    id: root
    width: 700
    height: 400

    SignalSpy { id: edited; signalName: "valueEdited"; target: number }
    ValueField { id: number; decimals: 1; suffix: "dB"; value: 3; minValue: -20; maxValue: 10 }

    // The band panel over the graph, with the editor's side recorded
    QtObject {
        id: editor
        property bool active: true
        property real width: 600
        property real height: 300
        property bool hudShapePage: false
        property bool hudHold: false
        property bool hudBoost: true
        property point hudPoint: Qt.point(300, 150)
        property var hudValues: ({ band: 2, type: 1, freq: 2500, gain: 3, q: 1, usesGain: true, usesQ: true, color: "#4a8fe3" })
        property var texts: []
        signal editFrequencyRequested()
        signal closeShapePageRequested()
        function setBandText(band, key, text) { texts = texts.concat([[band, key, text]]) }
        function chipWheel() {}
        function chipAdjust() {}
        function toggleBypass() {}
        function setShape() {}
    }
    Item { y: 40; width: 600; height: 300; PeqBandHud { id: hud; editor: editor } }

    CsApplyRow { id: applyRow; y: 350; width: 600 }

    function texts(item, out) {
        for (var i = 0; i < item.children.length; i++) {
            var c = item.children[i]
            if (c.visible && c.text !== undefined && c.text !== "") out.push(c.text)
            texts(c, out)
        }
        return out
    }
    // The item with the keyboard, for typing over what it holds
    function type(tc, text) {
        for (var i = 0; i < text.length; i++) tc.keyClick(text.charAt(i))
        tc.keyClick(Qt.Key_Return)
        root.forceActiveFocus()      // the app's TextFocusReleaser
    }

    TestCase {
        name: "Fields"
        when: windowShown
        function init() { edited.clear(); editor.texts = []; root.forceActiveFocus() }

        function test_number_data() {
            return [
                { tag: "plain", typed: "4.5", count: 1, value: 4.5 },
                { tag: "with its unit", typed: "4.5 dB", count: 1, value: 4.5 },
                { tag: "clamped", typed: "99", count: 1, value: 10 },
                { tag: "letters after a number", typed: "12abc", count: 0 },
                { tag: "not a number", typed: "abc", count: 0 },
                { tag: "unchanged", typed: "3.0", count: 0 }
            ]
        }
        function test_number(data) {
            number.beginEdit()
            root.type(this, data.typed)
            compare(edited.count, data.count)
            if (data.count) fuzzyCompare(edited.signalArguments[0][0], data.value, 1e-6)
        }

        // The panel shows 2.50 kHz: opening and closing the field must not
        // turn that into 2.5 Hz, and what is typed goes over as typed
        function test_band_frequency() {
            editor.editFrequencyRequested()
            verify(hud.held)
            root.type(this, "")
            compare(editor.texts.length, 0)
            editor.editFrequencyRequested()
            root.type(this, "800")
            compare(editor.texts, [[2, "freq", "800"]])
            editor.texts = []
            editor.editFrequencyRequested()
            root.type(this, "2k")
            compare(editor.texts, [[2, "freq", "2k"]])
        }

        // A refused apply says why while the edit is still there
        function test_refusal_shows_while_dirty() {
            applyRow.message = "GPIO 5 is in use"
            applyRow.dirty = true
            verify(root.texts(applyRow, []).indexOf("GPIO 5 is in use") >= 0)
            applyRow.message = ""
            applyRow.hint = "Pick a pin"
            verify(root.texts(applyRow, []).indexOf("Pick a pin") >= 0)
        }
    }
}

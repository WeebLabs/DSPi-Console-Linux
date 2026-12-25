import QtQuick 2.15
import QtTest 1.15
import "../../qml"

// The Tone window: which knobs a mode shows, and what they write
Item {
    id: root
    width: 100
    height: 100

    QtObject {
        id: bridge
        property bool connected: true
        property int numOutputChannels: 8
        property int runningRate: 48000
        signal stateChanged()
        function refreshRunningRate() {}
        function channelName(ch) { return "Out " + ch }
    }
    QtObject { id: windowEffects; function decorate() {} }
    QtObject {
        id: tone
        property bool enabled: true
        property int mode: 0
        property int outputMask: 0xFFFF
        property real bass: 0
        property real treble: 0
        property real tilt: 0
        property var writes: []
        property var lastCurve: []
        function setEnabled(on) { enabled = on }
        function setMode(m) { mode = m }
        function setOutputMask(m) { outputMask = m }
        function setKnob(k, db, sendOnly) { writes = writes.concat([[k, db, !!sendOnly]]) }
        function bassName() { return "" }
        function curve(mode, bass, treble, tilt, rate) { lastCurve = [mode, bass, treble, tilt, rate]; return { level: -6, points: [0, -3, -6] } }
    }
    ToneWindow { id: win; visible: true }

    function named(item, name) {
        for (var i = 0; i < item.children.length; i++) {
            if (item.children[i].objectName === name) return item.children[i]
            var found = named(item.children[i], name)
            if (found) return found
        }
        return null
    }

    function slider(item) {
        for (var i = 0; i < item.children.length; i++) {
            if (item.children[i].snapMode !== undefined) return item.children[i]
            var found = slider(item.children[i])
            if (found) return found
        }
        return null
    }

    TestCase {
        name: "Tone"
        when: windowShown
        function init() { tone.mode = 0; tone.bass = 0; tone.treble = 0; tone.tilt = 0; tone.writes = [] }

        function test_knobs_of_a_mode_data() {
            return [{ tag: "standard", mode: 0, shown: ["toneBass", "toneTreble", "toneTilt"], hidden: ["toneBassSwitch"] },
                    { tag: "quad33", mode: 1, shown: ["toneBass", "toneTreble"], hidden: ["toneTilt", "toneBassSwitch"] },
                    { tag: "quad34", mode: 2, shown: ["toneBassSwitch", "toneTilt"], hidden: ["toneBass", "toneTreble"] }]
        }
        function test_knobs_of_a_mode(d) {
            tone.mode = d.mode
            d.shown.forEach(function (n) { verify(root.named(win.contentItem, n).visible, n) })
            d.hidden.forEach(function (n) { verify(!root.named(win.contentItem, n).visible, n) })
        }

        // The switch lights the position the device plays, or none between two
        function test_bass_switch() {
            tone.mode = 2
            var sw = root.named(win.contentItem, "toneBassSwitch")
            var at = [[-9, 0], [-6, 1], [0, 3], [9, 6], [12, 6], [-12, 0], [5, -1]]
            for (var i = 0; i < at.length; i++) { tone.bass = at[i][0]; compare(sw.currentIndex, at[i][1], "bass " + at[i][0]) }
            sw.activated(1)
            compare(tone.writes, [[0, -6, false]])
        }

        // A tilt past the Quad 34's range shows as the end it plays, and is
        // not written back
        function test_ranges() {
            tone.mode = 2
            tone.tilt = -8
            var row = root.named(win.contentItem, "toneTilt")
            compare(row.value, -3)
            compare(row.from, -3)
            compare(tone.writes, [])
            tone.mode = 0
            compare(row.value, -8)
        }

        // The graph follows a slider that is still being dragged
        function test_graph_follows_the_drag() {
            var row = root.named(win.contentItem, "toneBass")
            var slider = root.slider(row)
            mousePress(slider, slider.width / 2, slider.height / 2, Qt.LeftButton)
            mouseMove(slider, slider.width * 0.6, slider.height / 2)
            mouseMove(slider, slider.width * 0.75, slider.height / 2)
            verify(slider.value > 4)
            compare(tone.lastCurve, [0, slider.value, 0, 0, 48000])
            verify(tone.writes.length > 0 && tone.writes[0][2], "sent as a drag's step")
            mouseRelease(slider, slider.width * 0.75, slider.height / 2)
            verify(!tone.writes[tone.writes.length - 1][2], "committed on release")
        }
    }
}

import QtQuick 2.15
import QtQuick.Controls 2.15
import QtTest 1.15
import Qt.labs.settings 1.0
import "../../qml"
import "../../qml/components"
import "../../qml/settings/cs"
import "../../qml/settings/pages"

// On/off switches against a device that refuses the change. The core shows a
// sound setting's change at once and reads the device again after a refusal,
// so the value goes there and back. Control Surfaces and sharing show a change
// once it is made ("late"): refused, the value never moves.
Item {
    id: root
    width: 500
    height: 500

    QtObject {
        id: bridge
        property bool connected: true
        property var saving: ({ temporary: false, temporaryText: "", temporaryLimiters: 0, temporaryByAutomation: false })
        property int namesRevision: 0
        property int numInputChannels: 2
        property int numOutputChannels: 9
        property var activeInputChannels: [0, 1]
        property string mode: "refuse"
        property int asked: 0

        property bool levellerEnabled: false
        property bool levellerLookahead: false
        property real levellerAmount: 50
        property int levellerSpeed: 0
        property real levellerMaxGain: 15
        property real levellerGate: -96
        property int levellerDetectorMask: 3
        property int levellerApplyMask: 3
        property bool crossfeedEnabled: false
        property bool crossfeedITD: false
        property int crossfeedPreset: 0
        property real crossfeedFreq: 700
        property real crossfeedFeed: 4.5
        property int crossfeedOutputPairMask: 1
        property bool loudnessEnabled: false
        property bool loudnessTreble: false
        property real loudnessRefSPL: 83
        property real loudnessIntensity: 100
        property int loudnessOutputMask: 1
        property var tubeParams: zeros()
        property var subharmParams: zeros()
        property int subharmSolo: 0
        property bool limiterOn: false
        signal stateChanged()
        signal statusChanged()

        function zeros() { var a = []; for (var i = 0; i < 32; i++) a.push(0); return a }
        // The write, then the re-read after the refusal
        function write(name, v) {
            asked++
            if (mode === "late") { stateChanged(); return }
            var held = bridge[name]
            bridge[name] = v
            stateChanged()
            if (mode === "refuse") { bridge[name] = held; stateChanged() }
        }
        function writeAt(name, i, v) { var a = bridge[name].slice(); a[i] = v; write(name, a) }
        function inputAppId(i) { return i }
        function channelName(ch) { return "Ch " + ch }
        function peakLevel() { return 0 }
        function fetchSubharmHeadroom() {}
        function fetchSubharmMeter() {}
        function watchLimiters() {}
        function limiterEnabled() { return limiterOn }
        function limiterReduction() { return 0 }
        function limiterThreshold() { return -6 }
        function limiterRelease() { return 250 }
        function limiterLinkGroup() { return 0 }
        function setLimiterEnabled(o, on) { write("limiterOn", on) }
        function setLevellerEnabled(on) { write("levellerEnabled", on) }
        function setLevellerLookahead(on) { write("levellerLookahead", on) }
        function setCrossfeed(on) { write("crossfeedEnabled", on) }
        function setCrossfeedITD(on) { write("crossfeedITD", on) }
        function setLoudness(on) { write("loudnessEnabled", on) }
        function setLoudnessTreble(on) { write("loudnessTreble", on) }
        function setTubeParam(i, v) { writeAt("tubeParams", i, v) }
        function setSubharmParam(i, v) { writeAt("subharmParams", i, v) }
        // A Control Surfaces value: shown once the device has it
        property bool held: false
        function setHeld(on) { write("held", on) }
    }
    // Sharing that does not start: the status says why, and a second try
    // changes nothing in it (LinkController::readStatus tells nobody then)
    QtObject {
        id: dspiLink
        property var status: ({ enabled: false })
        property var clients: []
        property var hubs: []
        property var asked: []
        function setSharing(on) { asked = asked.concat([on]); if (!status.last_error) status = { enabled: false, last_error: "Port in use" } }
        function isValidHubAddress() { return false }
    }
    QtObject {
        id: backgroundMode
        property string loginError: ""
        property bool showInTray: false
        property bool startHidden: false
        property bool startsAtLogin: false
        property bool trayAvailable: true
    }
    QtObject { id: windowEffects; function decorate() {} }

    // The output stage is on the tube window's Advanced page
    Settings { id: tubePrefs; category: "tubeModeller"; property bool advanced: true }

    Component { id: leveller; VolumeLevellerWindow {} }
    Component { id: crossfeed; CrossfeedWindow {} }
    Component { id: loudness; LoudnessWindow {} }
    Component { id: tube; TubeModellerWindow {} }
    Component { id: subharm; SubharmonicSynthWindow {} }

    LimiterButton { id: limiter; outputIndex: 0 }
    CsSwitchRow { id: csRow; y: 100; width: 400; checked: bridge.held; onToggled: bridge.setHeld(on) }

    Component { id: networking; NetworkingPage { width: 500; height: 500 } }

    TestCase {
        name: "Refusals"
        when: windowShown
        function initTestCase() { tubePrefs.setValue("advanced", true); tubePrefs.sync() }

        function switches(item, out) {
            if (!item) return out
            if (item.macMini !== undefined && item.toggled !== undefined) { if (item.visible && out.indexOf(item) < 0) out.push(item); return out }
            var kids = item.contentItem && item.contentItem !== item ? [item.contentItem] : []
            for (var i = 0; item.children && i < item.children.length; i++) kids.push(item.children[i])
            for (i = 0; i < kids.length; i++) switches(kids[i], out)
            return out
        }
        function check(item, count, modes) {
            var all = switches(item, [])
            compare(all.length, count, "switches found")
            var wrong = []
            for (var i = 0; i < all.length; i++) {
                var sw = all[i]
                for (var m of modes || ["refuse"]) {
                    bridge.mode = m
                    var asked = bridge.asked, before = sw.checked
                    mouseClick(sw)
                    compare(bridge.asked, asked + 1, "the click reached the device")
                    if (sw.checked !== before) wrong.push("switch " + i + " after " + m)
                }
            }
            compare(wrong.join(", "), "")
        }
        function test_windows_data() {
            return [
                { tag: "leveller", win: leveller, count: 2 }, { tag: "crossfeed", win: crossfeed, count: 2 },
                { tag: "loudness", win: loudness, count: 2 }, { tag: "tube", win: tube, count: 2 },
                { tag: "subharm", win: subharm, count: 2 }]
        }
        function test_windows(d) {
            var w = d.win.createObject(root)
            w.height = 1500          // nothing scrolled out of reach
            w.visible = true
            w.height = 1500
            wait(50)
            check(w.contentItem, d.count)
            w.destroy()
        }
        function test_limiter() {
            limiter.openSettings()
            wait(200)
            check(limiter.Overlay.overlay, 1)
        }
        function test_sharing_that_does_not_start() {
            var page = networking.createObject(root)
            var sw = switches(page, [])[0]
            mouseClick(sw)
            compare(dspiLink.asked, [true])
            verify(!sw.checked)
            mouseClick(sw)
            compare(dspiLink.asked, [true, true], "asks to share again, not to stop")
            verify(!sw.checked)
            dspiLink.status = { enabled: true }
            verify(sw.checked, "still follows the status")
            page.destroy()
        }
        function test_control_surfaces() {
            check(csRow, 1, ["refuse", "late"])
            bridge.held = true
            verify(switches(csRow, [])[0].checked, "still follows the device")
            bridge.held = false
        }
    }
}

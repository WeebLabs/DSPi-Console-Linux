import QtQuick 2.15
import QtTest 1.15
import "../../qml/components"

// The link popover's flow and the Alt drag, against a stand-in for the
// core's rules (which core/src/links.rs tests)
Item {
    id: root
    width: 700
    height: 700
    property color nativeAltBaseColor: "#222222"

    QtObject {
        id: bridge
        property bool connected: true
        property real preampMaxDB: 24
        property var preamps: []
        signal stateChanged()
        signal statusChanged()
        function isInputChannel(ch) { return ch < 2 }
        function channelName(ch) { return "Channel " + ch }
        function inputPreampDB() { return 0 }
        function setInputPreamp(input, db, sendOnly, alone) { preamps = preamps.concat([{ input: input, sendOnly: !!sendOnly, alone: !!alone }]) }
        function clearPeq() {}
    }
    QtObject {
        id: channelLinks
        property int revision: 0
        property var table: ({})             // index -> link
        property var answer: ({})            // what commit() asks
        property var calls: []
        property bool alt: false
        property bool lastMoving: false
        function record(what) { calls = calls.concat([what]) }
        function holding() { return Object.keys(table).map(function (i) { return { index: Number(i), title: "Link " + i } }) }
        function link(i) { return table[i] }
        function linkable() { return [{ bit: 256, name: "Left" }, { bit: 512, name: "Right" }, { bit: 1024, name: "Sub" }] }
        function channelBit() { return 256 }
        function stereoPartnerBit() { return 512 }
        function freeIndex() { return 3 }
        function starting(channels) { return { index: 3, channels: channels, settings: 15, keep: 4, eqBands: 4095, name: "", limiter: {} } }
        function withSetting(l, bit, on) { l.settings = on ? l.settings | bit : l.settings & ~bit; return l }
        function withBand(l, band, on) { l.eqBands = on ? l.eqBands | 1 << band : l.eqBands & ~(1 << band); return l }
        function commit(l, moving) {
            record("commit"); lastMoving = moving
            if (answer.kind && !moving) return answer
            store(l)
            return {}
        }
        function store(l) { var t = {}; for (var k in table) t[k] = table[k]; t[l.index] = l; table = t; revision++ }
        function commitMatching(l, bit) { record("match " + bit); store(l) }
        function matchQuestion() { return {} }
        function unlink(i) { record("unlink " + i); var t = {}; for (var k in table) if (Number(k) !== i) t[k] = table[k]; table = t; revision++ }
        function rename(i, name) { record("rename " + i + " " + name) }
        function setLimiterLinked(i, on) { record("limiter " + on) }
        function status() { return { linked: true, mismatched: false, sharesEq: true, tip: "" } }
        function soloHeld() { return alt }
    }

    ChannelLinkPanel { id: panel; width: 236; channel: 2 }
    SignalSpy { id: done; target: panel; signalName: "done" }
    InputHeaderCard { id: header; x: 0; y: 600; width: 700; channelId: 0 }

    function named(item, name) {
        for (var i = 0; i < item.children.length; i++) {
            if (item.children[i].objectName === name) return item.children[i]
            var found = named(item.children[i], name)
            if (found) return found
        }
        return null
    }
    function find(item, test) {
        for (var i = 0; i < item.children.length; i++) {
            if (test(item.children[i])) return item.children[i]
            var found = find(item.children[i], test)
            if (found) return found
        }
        return null
    }

    TestCase {
        name: "Links"
        when: windowShown
        function init() {
            channelLinks.table = {}; channelLinks.answer = {}; channelLinks.calls = []; channelLinks.alt = false
            channelLinks.revision++
            bridge.preamps = []
            panel.reset(); done.clear()
        }
        function press(name) { var b = root.named(panel, name); verify(b && b.visible, name); mouseClick(b) }

        // The stereo partner starts ticked, and the new link is then shown
        function test_make_a_link() {
            var grid = root.named(panel, "newLinkChannels")
            compare(grid.selected, 256 | 512)
            compare(grid.locked, 256)
            press("makeLink")
            compare(channelLinks.table[3].channels, 256 | 512)
            compare(panel.current, 3)
            verify(!root.named(panel, "makeLink").visible)
            verify(root.named(panel, "unlink").visible)
        }

        // With links already, another one starts with this channel alone
        function test_another_link_starts_empty() {
            channelLinks.store(channelLinks.starting(256 | 512))
            panel.creating = true
            compare(root.named(panel, "newLinkChannels").selected, 256)
            verify(!root.named(panel, "makeLink").enabled)
        }

        function test_taking_settings_from_another_link() {
            channelLinks.answer = { kind: "move", title: "Already linked", text: "" }
            press("makeLink")
            compare(channelLinks.table[3], undefined)
            press("linkConfirm")
            verify(channelLinks.lastMoving)
            compare(channelLinks.table[3].channels, 256 | 512)
            compare(panel.question, null)
        }

        // Cancelling leaves things as they were
        function test_cancel() {
            channelLinks.answer = { kind: "move", title: "Already linked", text: "" }
            press("makeLink")
            press("linkCancel")
            compare(channelLinks.calls, ["commit"])
            verify(root.named(panel, "makeLink").visible)
        }

        function test_which_channel_to_match() {
            channelLinks.answer = { kind: "match", title: "Which", text: "", choices: [{ bit: 256, text: "Keep Left" }, { bit: 512, text: "Keep Right" }] }
            press("makeLink")
            verify(!root.named(panel, "linkConfirm").visible)
            var b = root.find(panel, function (c) { return c.text === "Keep Right" && c.clicked !== undefined })
            waitForRendering(b)
            mouseClick(b)
            compare(channelLinks.calls, ["commit", "match 512"])
            compare(panel.question, null)
        }

        function test_unticking_the_last_partner_removes_the_link() {
            channelLinks.store(channelLinks.starting(256 | 512))
            channelLinks.answer = { kind: "remove", title: "Remove this link?", text: "" }
            root.named(panel, "linkChannels").picked(256)
            var b = root.named(panel, "linkConfirm")
            compare(b.text, "Unlink")
            press("linkConfirm")
            compare(channelLinks.calls, ["commit", "unlink 3"])
            compare(done.count, 1)
        }

        // Turned down, the switch shows what the link still holds
        function test_setting_switches() {
            channelLinks.store(channelLinks.starting(256 | 512))
            var row = root.named(panel, "linkEq")
            verify(row.on)
            var sw = root.find(row, function (c) { return c.checked !== undefined && c.indicator !== undefined })
            mouseClick(sw)
            compare(channelLinks.table[3].settings, 14)
            verify(!row.on)
            compare(row.detail, "")
            channelLinks.answer = { kind: "remove", title: "Remove this link?", text: "" }
            mouseClick(sw)
            verify(!row.on && !sw.checked)
        }

        // Gain's "Keep differences" opens its choice
        function test_same_value() {
            channelLinks.store(channelLinks.starting(256 | 512))
            compare(channelLinks.table[3].keep, 4)
            mouseClick(root.named(panel, "linkGain").detailItem)
            wait(200)
            keyClick(Qt.Key_Down)
            keyClick(Qt.Key_Return)
            compare(channelLinks.table[3].keep, 0)
        }

        // Alt, read as the slider is grabbed, holds for the drag and its commit
        function test_alt_drag_moves_one_alone_data() { return [{ tag: "alone", alt: true }, { tag: "together", alt: false }] }
        function test_alt_drag_moves_one_alone(d) {
            var slider = root.find(header, function (c) { return c.dragged !== undefined })
            channelLinks.alt = d.alt
            mousePress(slider, slider.width / 2, slider.height / 2)
            channelLinks.alt = !d.alt
            mouseMove(slider, slider.width / 2 - 30, slider.height / 2)
            mouseMove(slider, slider.width / 2 - 60, slider.height / 2)
            mouseRelease(slider, slider.width / 2 - 60, slider.height / 2)
            verify(bridge.preamps.length >= 2)
            verify(bridge.preamps[0].sendOnly)
            verify(!bridge.preamps[bridge.preamps.length - 1].sendOnly)
            for (var i = 0; i < bridge.preamps.length; i++) compare(bridge.preamps[i].alone, d.alt)
        }
    }
}

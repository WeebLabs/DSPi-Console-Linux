import QtQuick 2.15
import QtQuick.Controls 2.15
import QtTest 1.15
import "../../qml/components"
import "../../qml/settings/cs"
import "cs_device.js" as Device

// The control cards (adding, applying, removing) and the output limiter's
// popup, with the device played by `controlSurfaces` and `bridge`
Item {
    id: root
    width: 760
    height: 700

    QtObject {
        id: bridge
        property bool connected: true
        property int numInputChannels: 2
        property int numOutputChannels: 9
        property int namesRevision: 0
        property var sourceNames: ["USB", "S/PDIF"]
        property var latency: ({ supported: false })
        property var pinMap: ({ free: [], cs: {} })
        property var saving: ({ temporary: false, temporaryText: "", temporaryByAutomation: false })
        property int limiterWatchers: 0
        property bool limiterOn: true
        property real reduction: 0
        property var calls: []
        function inputAppId(i) { return i < 2 ? i : i + 9 }
        function channelName(ch) { return ch < 2 ? ["Master L", "Master R"][ch] : "Out " + (ch - 1) }
        function presetName(i) { return "Preset " + i }
        function inputSourceTitle(i) { return sourceNames[i] }
        function pinChoices() { return [] }
        function watchCsPins() {}
        function watchPinMap() {}
        function watchLimiters(on) { limiterWatchers += on ? 1 : -1 }
        function limiterEnabled() { return limiterOn }
        function limiterReduction() { return reduction }
        function limiterThreshold() { return -6 }
        function limiterRelease() { return 250 }
        function limiterLinkGroup(o) { return o === 0 || o === 2 || o === 3 ? 1 : 0 }
        function setLimiterThreshold(o, v) { calls = calls.concat(["threshold " + v]) }
        function setLimiterRelease(o, v) { calls = calls.concat(["release " + v]) }
        signal stateChanged()
        signal statusChanged()
    }
    QtObject {
        id: channelLinks
        function all() { return [] }
        signal changed()
    }
    QtObject {
        id: controlSurfaces
        property var model: Device.model
        property var catalog: Device.catalog
        property var runs: Device.runs
        property bool bluetoothAvailable: true
        property bool watchRuns: false
        property bool watchDisplay: false
        property var displayState: ({ init: 2, naks: 0, page: 0 })
        property var auxLive: ({})
        property int rereads: 0
        property var ops: []
        property var reply: null
        signal changed()
        signal reloaded()
        signal learnFinished(int state, int protocol, int code)
        function reread() { rereads++ }
        function apply(op, cb) { ops = ops.concat([op]); reply = cb || null }
        function applySequence(list, cb) { ops = ops.concat(list); reply = cb || null }
        function sendOnly(op) {}
        function statusMessage(c) { return "Refused " + c }
        function store(slot, binding) {
            var m = JSON.parse(JSON.stringify(model))
            m.bindings[slot] = binding
            model = m
            changed()
        }
    }

    CsHelper { id: helper }
    Component { id: viewComponent; CsControlsView { cs: helper; width: root.width } }
    Component { id: limiterComponent; LimiterButton { x: 300; y: 20 } }

    TestCase {
        name: "Controls"
        when: windowShown
        property var view: null

        function init() {
            controlSurfaces.model = Device.model
            controlSurfaces.ops = []
            controlSurfaces.reply = null
            controlSurfaces.rereads = 0
            bridge.calls = []
            bridge.reduction = 0
            bridge.limiterOn = true
        }
        function cleanup() { if (view) view.destroy(); view = null; wait(0) }
        function open(props) { view = viewComponent.createObject(root, props || {}) }
        function button(slot) {
            var b = helper.makeBinding(1, slot)
            b.gpio0 = 10 + slot
            return b
        }

        // Another console may have changed the controls: the device is read
        // again when the page opens
        function test_the_page_reads_the_device_as_it_opens() {
            open()
            compare(controlSurfaces.rereads, 1)
        }
        function test_a_card_is_busy_until_the_device_answers() {
            controlSurfaces.store(0, button(0))
            open()
            var edit = helper.copy(view.drafts[0]); edit.gpio0 = 20
            view.setDraft(0, edit)
            verify(view.slotDirty(0))
            view.applySlot(0)
            compare(view.applying[0], true)
            controlSurfaces.store(0, edit)
            controlSurfaces.reply({ ok: true, status: 0 })
            compare(view.applying[0], undefined)
            verify(!view.slotDirty(0))
        }
        function test_an_edit_made_while_applying_is_kept() {
            controlSurfaces.store(0, button(0))
            open()
            var sent = helper.copy(view.drafts[0]); sent.gpio0 = 20
            view.setDraft(0, sent)
            view.applySlot(0)
            var later = helper.copy(sent); later.gpio0 = 21
            view.setDraft(0, later)
            controlSurfaces.store(0, sent)
            controlSurfaces.reply({ ok: true, status: 0 })
            compare(view.drafts[0].gpio0, 21)
            verify(view.slotDirty(0))
        }
        // It leaves at once: never an empty "None" card on the way
        function test_a_removed_control_leaves_at_once() {
            controlSurfaces.store(0, button(0))
            open()
            compare(view.visibleSlots, [0])
            view.removeControl(0)
            compare(view.visibleSlots, [])
            verify(view.firstFreeSlot !== 0, "its slot is not free before the device says so")
            controlSurfaces.store(0, helper.emptyBinding())
            controlSurfaces.reply({ ok: true, status: 0 })
            compare(view.visibleSlots, [])
            compare(view.firstFreeSlot, 0)
        }
        function test_a_refused_removal_brings_the_card_back() {
            controlSurfaces.store(0, button(0))
            open()
            view.removeControl(0)
            controlSurfaces.reply({ ok: false, status: 9 })
            compare(view.visibleSlots, [0])
            compare(view.messages[0], helper.statusMessage(9))
        }

        // ── The limiter ──
        function test_the_limiter_meter_is_read_only_while_shown() {
            view = limiterComponent.createObject(root)
            tryCompare(bridge, "limiterWatchers", 1)
            view.visible = false
            compare(bridge.limiterWatchers, 0)
            view.visible = true
            compare(bridge.limiterWatchers, 1)
            view.destroy(); view = null
            tryCompare(bridge, "limiterWatchers", 0)
        }
        function test_the_limiter_names_its_group() {
            view = limiterComponent.createObject(root)
            compare(view.linkSummary, "Linked with Out 3 and Out 4.")
        }
        // Everything in the popup stays inside it, and a right-click on a
        // setting puts it back to its default
        function test_the_limiter_popup() {
            view = limiterComponent.createObject(root)
            view.openSettings()
            wait(200)
            var fields = []
            function walk(item) {
                for (var i = 0; i < item.children.length; i++) {
                    var c = item.children[i]
                    if (c.suffix !== undefined && c.valueEdited !== undefined) fields.push(c)
                    walk(c)
                }
            }
            walk(root.Overlay.overlay)
            compare(fields.length, 2)
            for (var f = 0; f < 2; f++) {
                var box = fields[f].children[0], right = box.mapToItem(root, box.width, 0).x
                verify(right < fields[f].mapToItem(root, fields[f].width, 0).x && box.mapToItem(root, 0, 0).x > 0)
                compare(fields[f].children[0].text, ["-6.0", "250"][f])
                mouseClick(fields[f], 20, 10, Qt.RightButton)
            }
            compare(bridge.calls, ["threshold -1", "release 100"])
            keyClick(Qt.Key_Escape)
        }
    }
}

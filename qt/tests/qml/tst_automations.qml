import QtQuick 2.15
import QtQuick.Controls 2.15
import QtTest 1.15
import "../../qml/settings/pages"
import "../../qml/settings/cs"
import "cs_device.js" as Device

// The Automations page, the channel checklist and the display page rows on a
// device model read from a board, with the device played by `controlSurfaces`
Item {
    id: root
    width: 760
    height: 900
    property int titlebarHeight: 30

    QtObject {
        id: bridge
        property bool connected: true
        property int numInputChannels: 2
        property int numOutputChannels: 9
        property var sourceNames: ["USB", "S/PDIF"]
        property var latency: ({ supported: false })
        property var pinMap: ({ free: [], cs: {} })
        function inputAppId(i) { return i < 2 ? i : i + 9 }
        function channelName(ch) { return ch < 2 ? ["Master L", "Master R"][ch] : "Out " + (ch - 1) }
        function limiterLinkGroup(o) { return 0 }
        function presetName(i) { return "Preset " + i }
        function inputSourceTitle(i) { return sourceNames[i] }
        function pinChoices() { return [] }
        function watchCsPins() {}
        function watchPinMap() {}
        signal stateChanged()
    }
    QtObject {
        id: channelLinks
        property var links: []
        function all() { return links }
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
        signal changed()
        signal reloaded()
        signal learnFinished(int state, int protocol, int code)
        property var ops: []
        property var reply: null            // the last op's callback
        function apply(op, cb) { ops = ops.concat([op]); reply = cb || null }
        function applySequence(list, cb) { ops = ops.concat(list); reply = cb || null }
        function sendOnly(op) {}
        function statusMessage(c) { return "Refused " + c }
        function set(index, macro, trigger) {
            var m = JSON.parse(JSON.stringify(model))
            m.macros[index] = macro
            m.triggers[index] = trigger
            model = m
            changed()
        }
        function setRuns(values) {
            var r = JSON.parse(JSON.stringify(runs))
            for (var k in values) r[k] = values[k]
            runs = r
        }
        function last(name) { for (var i = ops.length - 1; i >= 0; i--) if (ops[i].op === name) return ops[i]; return null }
    }

    Component { id: pageComponent; AutomationsPage { width: root.width; height: root.height } }
    Component {
        id: displayComponent
        Item {
            width: 700
            height: 1600
            property alias section: ds
            QtObject {
                id: host
                property var drafts: controlSurfaces.model.bindings
                property var irDrafts: controlSurfaces.model.ir
                property int displayStatus: 0
                function result(r) { return r.status }
            }
            CsHelper { id: helper }
            CsDisplaySection { id: ds; cs: helper; host: host; slot: 0 }
        }
    }

    TestCase {
        id: tc
        name: "Automations"
        when: windowShown
        property var page: null

        readonly property var levelTerm: ({ noun: 28, op: 3, flags: 0, index: 0, targets: 1, value: -10240 })
        function step() { return { noun: 2, action: 5, flags: 0, targets: 0, index: 0, value: 1, step: 0, preDelay: 0 } }
        function trigger(flags) { return { flags: flags, holdOff: 50, release: 0, events: [levelTerm], conditions: [] } }

        function init() {
            controlSurfaces.ops = []
            controlSurfaces.model = Device.model
            controlSurfaces.runs = Device.runs
            channelLinks.links = []
            page = null
        }
        function cleanup() { if (page) page.destroy() }
        function open() { page = pageComponent.createObject(root); waitForRendering(page) }
        function named(name, from) { var c = findChild(from || page, name); verify(c, name); return c }
        // A control on the page, scrolled to and clicked
        function press(item) {
            var y = item.mapToItem(page.contentItem, 0, 0).y
            page.contentY = Math.max(0, Math.min(y - 200, page.contentHeight - page.height))
            wait(0)
            mouseClick(item)
        }

        function test_add_edits_and_applies_both_halves() {
            open()
            compare(page.any, false)
            page.add()
            var card = named("automation0")
            compare(card.expanded, true)
            compare(card.name, "Automation 1")
            compare(controlSurfaces.last("automation"), null, "nothing is stored until it is applied")
            press(named("addAction"))
            compare(page.drafts[0].macro.steps.length, 1)
            page.setTrigger(0, trigger(1))
            verify(card.dirty)
            compare(card.summary.indexOf("When "), 0)
            page.applyDraft(0, false)
            var op = controlSurfaces.last("automation")
            compare(op.index, 0)
            compare(op.macro.steps.length, 1)
            compare(op.trigger.events.length, 1)
        }
        function test_a_refused_apply_keeps_the_edit() {
            controlSurfaces.set(0, { name: "Night", steps: [step()] }, trigger(1))
            open()
            page.setMacro(0, { name: "Night", steps: [step(), step()] })
            page.applyDraft(0, false)
            verify(page.applying[0])
            // The device paused the trigger, then refused the actions
            controlSurfaces.set(0, { name: "Night", steps: [step()] }, trigger(0))
            controlSurfaces.reply({ status: 5 })
            compare(page.drafts[0].macro.steps.length, 2)
            verify(!page.applying[0])
            compare(page.messages[0], "Refused 5. It will not start by itself until it is applied again")
        }
        function test_a_refused_removal_shows_it_again() {
            controlSurfaces.set(0, { name: "Night", steps: [step()] }, trigger(1))
            open()
            page.remove(0)
            compare(controlSurfaces.last("automation").macro.steps.length, 0)
            compare(controlSurfaces.last("automation").trigger.events.length, 0)
            controlSurfaces.reply({ status: 5 })
            compare(page.drafts[0].macro.name, "Night")
            compare(page.messages[0], "Refused 5")
        }
        function test_missing_channels_block_apply() {
            open()
            page.add()
            var t = trigger(1), other = JSON.parse(JSON.stringify(levelTerm))
            other.targets = 0
            t.events = [levelTerm, other]
            page.setTrigger(0, t)
            page.setMacro(0, { name: "A", steps: [step()] })
            compare(page.problem(page.drafts[0]), "Trigger 2: choose at least one channel")
        }
        function test_the_switch_shows_while_paused() {
            open()
            verify(!page.showsArmSwitch)
            controlSurfaces.setRuns({ armed: false })
            verify(page.showsArmSwitch)
            compare(page.armShown, false)
            page.setArmed(true)
            compare(controlSurfaces.last("autoArm").mode, 2)
            controlSurfaces.reply({ ok: false })
            compare(page.armShown, false, "the switch goes back")
            verify(page.armFailed)
        }
        function test_runs_are_watched_only_with_a_trigger() {
            open()
            compare(controlSurfaces.watchRuns, false)
            compare(controlSurfaces.last("autoStatus").op, "autoStatus")
            controlSurfaces.set(0, { name: "", steps: [step()] }, trigger(1))
            compare(controlSurfaces.watchRuns, true)
            controlSurfaces.set(0, { name: "", steps: [step()] }, trigger(0))
            compare(controlSurfaces.watchRuns, false)
            controlSurfaces.set(0, { name: "", steps: [step()] }, trigger(1))
            page.destroy(); page = null
            wait(0)
            compare(controlSurfaces.watchRuns, false)
        }
        function test_a_tripped_limit_offers_to_resume() {
            controlSurfaces.set(0, { name: "", steps: [step()] }, trigger(1))
            controlSurfaces.setRuns({ tripped: 1, running: 0, step: 0 })
            open()
            compare(named("automation0").summary, "Running - action 1 of 1.")
            press(named("resume"))
            compare(controlSurfaces.last("autoArm").mode, 2)
            press(named("run"))
            compare(controlSurfaces.last("macroCancel").op, "macroCancel")
        }
        function test_the_checklist_picks_several_channels() {
            controlSurfaces.set(0, { name: "", steps: [step()] }, trigger(1))
            open()
            page.setMap("expanded", 0, true)
            waitForRendering(page)
            var row = named("events0"), picker = null
            function find(o) { if (o.targets !== undefined && o.maxWidth !== undefined && o.chosen) picker = o; for (var i = 0; !picker && i < o.children.length; i++) find(o.children[i]) }
            find(row)
            verify(picker)
            press(picker)
            tryVerify(function () { return picker.open })
            var overlay = page.Overlay.overlay
            tryVerify(function () { return findChild(overlay, "channel1") !== null })
            wait(200)
            mouseClick(findChild(overlay, "channel1"), 8, 8)
            compare(page.drafts[0].trigger.events[0].targets, 3)
            verify(picker.open, "it stays up")
            mouseClick(findChild(overlay, "setNone"))
            compare(page.drafts[0].trigger.events[0].targets, 0)
            keyClick(Qt.Key_Escape)
            tryVerify(function () { return !picker.open })
        }
        // The device moves linked channels together, so they are one row
        function test_linked_channels_are_one_row() {
            channelLinks.links = [{ index: 0, channels: 0x0C, settings: 4, keep: 0, eqBands: 0, name: "Woofers", input: false }]
            var t = trigger(1)
            t.events = [{ noun: 17, op: 3, flags: 0, index: 0, targets: 2, value: 0 }]
            controlSurfaces.set(0, { name: "", steps: [step()] }, t)
            open()
            channelLinks.changed()
            var cs = page.csHelper
            compare(cs.channelSummary(17, 1, 0), "Woofers")
            compare(cs.isOneLink({ noun: 17, index: 0, targets: 3 }), true)
            page.setMap("expanded", 0, true)
            waitForRendering(page)
            var picker = null
            function find(o) { if (o.targets !== undefined && o.maxWidth !== undefined && o.chosen) picker = o; for (var i = 0; !picker && i < o.children.length; i++) find(o.children[i]) }
            find(named("events0"))
            press(picker)
            var overlay = page.Overlay.overlay
            tryVerify(function () { return findChild(overlay, "link0") !== null })
            verify(findChild(overlay, "channel0") === null)
            verify(findChild(overlay, "channel2") !== null)
            wait(200)
            compare(findChild(overlay, "link0").checked, true)
            mouseClick(findChild(overlay, "link0"), 8, 8)
            compare(page.drafts[0].trigger.events[0].targets, 0)
            mouseClick(findChild(overlay, "link0"), 8, 8)
            compare(page.drafts[0].trigger.events[0].targets, 3, "ticking it stores them all")
        }
        function test_a_change_of_function_says_what_it_drops() {
            open()
            var cs = page.csHelper
            // Filter Gain on Master L and Out 1, then Output Gain
            var next = cs.changedNoun({ noun: 21, action: 5, flags: 0x40, targets: 5, index: 4, value: 0, step: 0, preDelay: 0 }, 17, "step")
            compare(next.rec.targets, 1)
            compare(next.rec.flags & 0x40, 0)
            compare(next.dropped, "Master L removed. Output Gain does not apply there.")
        }
        function test_display_pages() {
            var m = JSON.parse(JSON.stringify(Device.model))
            m.bindings[0].type = 8; m.bindings[0].index = 1
            m.display.pages[0] = { noun: 17, index: 0, targets: 1, flags: 1, label: "" }
            controlSurfaces.model = m
            page = displayComponent.createObject(root)
            var s = page.section, field = named("pageLabel0")
            compare(field.placeholder, s.cs.automaticPageLabel(m.display.pages[0], 1))
            verify(field.placeholder.length > 0)
            // The title is what the device can store, sent after a pause
            field.beginEdit()
            field.committed("  Kööö ")
            compare(controlSurfaces.last("displayPage").page.label, "Kööö")
            var input = null
            function find(o) { if (o.maximumLength !== undefined) input = o; for (var i = 0; !input && i < o.children.length; i++) find(o.children[i]) }
            find(field)
            input.text = "\u00fc\u00fc\u00fc\u00fc\u00fc\u00fc\u00fc\u00fc\ud83d\ude00"
            input.textEdited()
            compare(input.text, "\u00fc\u00fc\u00fc\u00fc\u00fc\u00fc\u00fc\u00fc", "18 bytes, never half a character")
            controlSurfaces.ops = []
            tryVerify(function () { return controlSurfaces.last("displayPage") !== null }, 1000)
            compare(controlSurfaces.last("displayPage").page.label.length, 8)
            // Without a channel it waits here
            controlSurfaces.ops = []
            s.setPage(0, m.display.pages[0], "targets", 0)
            compare(controlSurfaces.ops.length, 0)
            compare(s.page(0).targets, 0)
            s.setPage(0, s.page(0), "targets", 6)
            compare(controlSurfaces.last("displayPage").page.targets, 6)
            compare(Object.keys(s.pageDrafts).length, 0)
        }
    }
}

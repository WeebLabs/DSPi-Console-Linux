import QtQuick 2.15
import QtTest 1.15
import "../../qml/settings/cs"
import "../../qml/settings/cs/automations.js" as Automations
import "../../qml/settings/cs/channels.js" as Channels
import "cs_device.js" as Device
import "cs_firmware.js" as Firmware

// Whatever the pages let the user put together, the firmware's validators
// take: every function and action of every component, with every option the
// editor offers switched on, then moved to every other kind of function
Item {
    QtObject {
        id: bridge
        property bool connected: true
        property int numInputChannels: 8
        property int numOutputChannels: 9
        property int namesRevision: 0
        property var sourceNames: ["USB", "S/PDIF"]
        property var latency: ({ supported: false })
        property var pinMap: ({ free: [], cs: {} })
        function inputAppId(i) { return i < 2 ? i : i + 9 }
        function channelName(ch) { return "Ch " + ch }
        function limiterLinkGroup() { return 0 }
        function presetName(i) { return "Preset " + i }
        function inputSourceTitle(i) { return "Source " + i }
        function pinChoices() { return [] }
        function watchCsPins() {}
        signal stateChanged()
    }
    QtObject { id: channelLinks; function all() { return [] } signal changed() }
    QtObject {
        id: controlSurfaces
        property var model: {
            // Two auxiliary outputs, so functions that drive one have a target
            var m = JSON.parse(JSON.stringify(Device.model))
            m.bindings[14].type = 9
            m.bindings[15].type = 10
            return m
        }
        property var catalog: Device.catalog
        property var runs: Device.runs
        property bool bluetoothAvailable: true
        signal changed()
        signal reloaded()
        function statusMessage(c) { return "Refused " + c }
    }
    CsHelper { id: cs }

    TestCase {
        name: "CsValidators"
        when: windowShown

        readonly property int slot: 3
        property var dev: null
        property var kinds: []           // one function of each shape
        property int checked: 0

        function initTestCase() {
            dev = { types: cs.types, nouns: cs.nouns, inputs: cs.layout.inputs, macro: cs.nounMacro, pageValue: cs.nounPageValue,
                    displayPage: cs.nounDisplayPage, displayEdit: cs.nounDisplayEdit,
                    slotType: function (s) { return cs.bindings[s].type },
                    opEq: Automations.OP_EQ, opNe: Automations.OP_NE, enabled: Automations.ENABLED,
                    triggerFlags: Automations.ENABLED | Automations.GATE_MANUAL | Automations.FIRE_AT_BOOT | Automations.ALL_EVENTS }
            verify(dev.nouns.length > 100 && dev.inputs === 8)
        }
        // One of `list` for every combination of kind, targets and actions
        function shapes(list) {
            var seen = {}, out = []
            list.forEach(function (n) {
                var d = cs.nounDesc(n), k = [d.kind, d.targetKind, d.actions, n === cs.nounPageValue, n === 20 || n === 24, n === cs.nounAuxLevel].join()
                if (!seen[k]) { seen[k] = true; out.push(n) }
            })
            return out
        }
        // As the channel rows report a choice of every channel on offer
        function onEveryChannel(rec) {
            var nd = cs.nounDesc(rec.noun)
            if (cs.isTargeted(nd) && nd.targetKind !== 5) rec.targets = Channels.maskOf(Channels.choices(cs.layout, nd, rec.noun, rec.index))
            return cs.withChannelFlags(rec)
        }
        // The rows of CsRecordEditor, everything they offer switched on
        function dressed(rec, event) {
            var b = onEveryChannel(cs.copy(rec)), nd = cs.nounDesc(b.noun), a = b.action, stepping = a === cs.actStep || a === cs.actInc || a === cs.actDec
            var kind = b.noun === cs.nounPageValue ? 255 : nd.kind, several = (b.targets & (b.targets - 1)) !== 0
            b.flags |= cs.flagInvert
            if (b.type === cs.typeButton && a !== cs.actMomentary) { b.event = event; b = cs.withPressRules(b) }
            if (b.type === cs.typePot || b.type === cs.typeEncoder) b.flags |= cs.flagReverse
            if (b.type === cs.typeEncoder) b.flags |= cs.flagAccel
            if (nd.kind === cs.kindEnum && stepping) b.flags |= cs.flagWrap
            if (b.type === cs.typeButton && b.event === 0 && (a === cs.actInc || a === cs.actDec)) b.flags |= cs.flagRepeat
            if (several && a === cs.actAdjust && kind === cs.kindContinuous) b.flags |= cs.flagMatchAbs
            if (several && (a === cs.actIndEquals || a === cs.actIndAbove)) b.flags |= cs.flagRequireAll
            if (kind === cs.kindContinuous && (a === cs.actAdjust || a === cs.actIndLevel)) { b.rangeMin = nd.min; b.rangeMax = nd.max }
            if (kind === cs.kindContinuous && stepping) b.step = cs.encodeStep(100, nd.unit)
            if (kind === cs.kindEnum && stepping) b.step = Math.max(1, nd.enumCount - 1)
            if (kind === cs.kindEnum && (a === cs.actSet || a === cs.actIndEquals)) b.value = nd.enumCount - 1
            if (cs.delaysAllowed(b.type, a)) { b.onDelay = 65535; b.offDelay = 1 }
            if (b.type === cs.typeLedPwm) b.baseBright = 100
            return b
        }
        // The device takes what the page lets through, and Apply is held back
        // only over channels the device would refuse too
        function judge(r, rec, what) {
            checked++
            if (cs.channelProblem(rec) !== "") {
                if (r !== "target" && r !== "aux") fail(what + ": held back, but the device says '" + r + "' " + JSON.stringify(rec))
            } else if (r !== "") fail(what + ": " + r + " " + JSON.stringify(rec))
        }
        function accepted(b, what) { judge(Firmware.binding(b, slot, dev), b, what) }
        function test_bindings_data() {
            return [1, 2, 3, 4, 5, 6].map(function (t) { return { tag: cs.typeName(t), type: t } })
        }
        function test_bindings(d) {
            var nouns = cs.validNouns(d.type), into = shapes(nouns)
            verify(nouns.length > 0)
            checked = 0
            nouns.forEach(function (n) {
                cs.validActions(d.type, n).forEach(function (a) {
                    var b = cs.emptyBinding()
                    b.type = d.type
                    b = cs.withAction(cs.changedNoun(b, n, "binding").rec, a)
                    accepted(b, cs.nounName(n, d.type) + " " + a)
                    ;[0, 1, 2].slice(0, d.type === cs.typeButton ? 3 : 1).forEach(function (event) {
                        var full = dressed(b, event)
                        accepted(full, "all options, " + cs.nounName(n, d.type) + " " + a)
                        cs.validActions(d.type, n).forEach(function (next) { accepted(cs.withAction(full, next), "action " + a + " to " + next) })
                        into.forEach(function (m) { accepted(cs.changedNoun(full, m, "binding").rec, cs.nounName(n, d.type) + " to " + cs.nounName(m, d.type)) })
                    })
                })
            })
            verify(checked > 100)
        }
        function test_remote_buttons() {
            var into = shapes(cs.validNouns(cs.typeIr))
            function ok(c, what) { judge(Firmware.irCommand(c, dev), c, what) }
            ok(cs.newIrCommand(), "a new one")
            cs.validNouns(cs.typeIr).forEach(function (n) {
                cs.validActions(cs.typeIr, n).forEach(function (a) {
                    var c = cs.changedNoun(cs.emptyIr(), n, "ir").rec
                    c.action = a
                    c = onEveryChannel(cs.defaultIrOperands(c))
                    ok(c, cs.nounName(n, 7) + " " + a)
                    if (a === cs.actInc || a === cs.actDec) c.flags |= cs.flagRepeat | (cs.nounDesc(n).kind === cs.kindEnum ? cs.flagWrap : 0)
                    ok(c, cs.nounName(n, 7) + " " + a + " with options")
                    into.forEach(function (m) { ok(cs.changedNoun(c, m, "ir").rec, "moved") })
                })
            })
        }
        function test_automation_actions() {
            var into = shapes(cs.stepNouns)
            function ok(s, what) { judge(Firmware.step(s, dev), s, what) }
            ok(cs.newStep(), "a new one")
            cs.stepNouns.forEach(function (n) {
                cs.stepActions(n).forEach(function (a) {
                    var s = cs.changedNoun(cs.emptyStep(), n, "step").rec
                    s.action = a
                    s = onEveryChannel(cs.defaultStepOperands(s))
                    if (cs.nounDesc(n).kind === cs.kindEnum && (a === cs.actInc || a === cs.actDec)) s.flags |= cs.flagWrap
                    ok(s, cs.nounName(n, 1) + " " + a)
                    into.forEach(function (m) { ok(cs.changedNoun(s, m, "step").rec, "moved") })
                })
            })
        }
        function test_display_pages() {
            verify(cs.pageNouns.length > 50)
            var into = shapes(cs.pageNouns)
            cs.pageNouns.forEach(function (n) {
                var t = cs.retarget(null, n)
                var p = { noun: n, targets: t.targets, index: t.index, flags: cs.dpageActive | cs.dpageLarge, label: "" }
                if (cs.barAllowed(n)) p.flags |= cs.dpageBar
                p = onEveryChannel(p)
                judge(Firmware.page(p, dev), p, cs.nounName(n, 0))
                into.forEach(function (m) {
                    var kept = cs.retarget(p, m), np = cs.copy(p)
                    np.noun = m; np.targets = kept.targets; np.index = kept.index
                    if (!cs.barAllowed(m)) np.flags &= ~cs.dpageBar
                    judge(Firmware.page(np, dev), np, "to " + cs.nounName(m, 0))
                })
            })
        }
        function test_automation_terms() {
            verify(cs.watchNouns.length > 20)
            var t = Automations.empty()
            compare(Firmware.trigger(t, dev), "")
            cs.watchNouns.forEach(function (n) {
                var k = cs.newTerm(n)
                compare(Firmware.term(k, dev), "", cs.nounName(n, 5))
                var all = onEveryChannel(cs.copy(k))
                if ((all.targets & (all.targets - 1)) !== 0) all.flags |= Automations.REQUIRE_ALL
                compare(Firmware.term(all, dev), "", cs.nounName(n, 5) + " on every channel")
                var one = cs.copy(all); one.targets = all.targets & -all.targets
                var part = Automations.withTerm(Automations.added(t, "events", all), "events", 0, one)
                compare(Firmware.trigger(part, dev), "", cs.nounName(n, 5) + " back to one channel")
                compare(Firmware.trigger(Automations.removed(part, "events", 0), dev), "")
            })
        }
    }
}

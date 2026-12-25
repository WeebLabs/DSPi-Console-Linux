import QtQuick 2.15
import QtTest 1.15
import "../../qml/settings/cs/automations.js" as Automations

// The editing rules of a trigger (macOS AutomationsTests, "Editing")
TestCase {
    name: "AutomationRules"

    readonly property var dts: ({ noun: 107, op: 1, flags: 0, index: 0, targets: 0, value: 2 })
    readonly property var quiet: ({ noun: 28, op: 4, flags: 0x80, index: 0, targets: 0x0201, value: -45 * 256 })

    function test_first_event_brings_its_defaults_and_the_last_takes_them_away() {
        var t = Automations.added(Automations.empty(), "events", dts)
        compare(t.flags, Automations.ENABLED | Automations.FIRE_AT_BOOT)
        compare(t.holdOff, 50)
        t = Automations.withFlag(t, Automations.FIRE_AT_BOOT, false)
        t = Automations.added(t, "events", quiet)
        compare(t.flags, Automations.ENABLED, "a second event leaves the settings alone")
        t = Automations.withRelease(Automations.withFlag(t, Automations.ALL_EVENTS, true), 5)
        t = Automations.removed(t, "events", 0)
        compare(t.events, [quiet], "the gap closes")
        compare(t.flags, Automations.ENABLED)
        t = Automations.removed(t, "events", 0)
        verify(!Automations.configured(t), "an emptied trigger is the all-zero record")
    }
    function test_conditions_with_no_events_gate_manual_runs() {
        var t = Automations.added(Automations.empty(), "conditions", dts)
        compare(t.flags, Automations.GATE_MANUAL)
        verify(!Automations.conditionsUnused(t))
        t = Automations.withFlag(t, Automations.GATE_MANUAL, false)
        verify(Automations.conditionsUnused(t))
        t = Automations.added(t, "events", quiet)
        verify(!Automations.conditionsUnused(t))
        t = Automations.removed(Automations.withFlag(t, Automations.GATE_MANUAL, true), "conditions", 0)
        compare(t.conditions, [])
        compare(t.flags & Automations.GATE_MANUAL, 0)
    }
    function test_only_three_of_each() {
        var t = Automations.empty()
        for (var i = 0; i < 5; i++) t = Automations.added(Automations.added(t, "events", dts), "conditions", dts)
        compare([t.events.length, t.conditions.length], [3, 3])
    }
    // The device refuses "every channel" on a term with only one
    function test_require_all_goes_with_the_second_channel() {
        var one = Automations.copy(quiet)
        one.targets = 1
        var t = Automations.added(Automations.empty(), "events", one)
        compare(t.events[0].flags, 0)
        compare(Automations.withTerm(t, "events", 0, quiet).events[0].flags, 0x80)
    }
    function test_bool_state_reads_both_comparisons() {
        function state(op, v) { return Automations.boolState({ op: op, value: v }) }
        compare([state(1, 1), state(1, 0), state(2, 1), state(2, 0)], [true, false, false, true])
    }
    // Raw 0 means the default, so no other entry may land on it
    function test_release_default() {
        var t = Automations.empty()
        compare(Automations.releaseSeconds(t), 2)
        compare([0, 3.5, 2].map(function (s) { return Automations.withRelease(t, s).release }), [1, 350, 0])
    }
    function test_new_terms() {
        function nt(nd) { var t = Automations.newTerm(5, nd, 1); return [t.op, t.value, t.targets] }
        compare(nt({ kind: 1 }), [1, 1, 1])
        compare(nt({ kind: 2 }), [1, 0, 1])
        compare(nt({ kind: 0, min: -60 * 256, max: 0 }), [3, -45 * 256, 1])
    }
    function test_usual_families_first() {
        var g = ["Volume & Mute", "Loudness", "Device", "Status"].map(function (n) { return { cat: { name: n } } })
        compare(Automations.ordered(g).map(function (x) { return x.cat.name }), ["Status", "Device", "Volume & Mute", "Loudness"])
    }
}

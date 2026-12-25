import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQml 2.15
import QtQuick.Window 2.15
import "../"
import "../cs"
import "../cs/automations.js" as Automations
import "../../components"

// Automations: short lists of actions, started by a control, by Run, or by
// the device itself when something it watches becomes true. One is a macro
// (its actions) plus the trigger with the same number; "macro" in code means
// the actions half. Each card edits a draft, and Apply sends both halves as
// one operation (core/src/cs/automation.rs keeps the order safe).
SettingsPage {
    id: page
    readonly property Item view: page
    title: "Automations"
    subtitle: "Have the DSPi run a list of actions: from one press, or by itself when something it watches becomes true."

    CsHelper { id: cs }
    readonly property var csHelper: cs

    // ── Drafts: per slot {macro, trigger} ──
    property var drafts: []
    property var live: []
    property var expanded: ({})
    property var messages: ({})      // slot -> why the last Apply or Run was refused
    property var applying: ({})      // slot -> an apply is on its way
    property bool armShown: true
    property bool armFailed: false

    function stored() {
        return cs.macros.map(function (mc, i) { return { macro: cs.copy(mc), trigger: cs.copy(cs.triggers[i]) } })
    }
    function same(a, b) { return !!a && !!b && cs.sameMacro(a.macro, b.macro) && Automations.same(a.trigger, b.trigger) }
    function configured(d) { return !!d && (cs.macroConfigured(d.macro) || Automations.configured(d.trigger)) }
    function seed() {
        live = stored()
        drafts = stored()
        messages = ({})
        applying = ({})
        armFailed = false
    }
    // Follow the device in every slot without an edit of its own
    function follow() {
        var now = stored(), d = drafts.slice(), moved = false
        if (d.length !== now.length) { seed(); return }
        for (var m = 0; m < now.length; m++) {
            if (same(now[m], live[m])) continue
            moved = true
            if (same(d[m], live[m])) d[m] = cs.copy(now[m])
        }
        if (!moved) return
        drafts = d
        live = now
    }
    Connections {
        target: controlSurfaces
        function onChanged() { page.follow() }
        function onReloaded() { page.seed() }
        function onRunsChanged() { page.armShown = page.armed }
    }
    Component.onCompleted: {
        seed()
        armShown = armed
        if (cs.supported && cs.connected) controlSurfaces.apply({ op: "autoStatus" })
    }
    Component.onDestruction: controlSurfaces.watchRuns = false

    function setMap(name, key, v) {
        var o = Object.assign({}, page[name])
        if (v === undefined) delete o[key]; else o[key] = v
        page[name] = o
    }
    // An edit answers the reason the last Apply was refused
    function setDraft(m, d) {
        var all = drafts.slice(); all[m] = d; drafts = all
        if (messages[m] !== undefined) setMap("messages", m, undefined)
    }
    function setMacro(m, mc) { setDraft(m, { macro: mc, trigger: drafts[m].trigger }) }
    function setTrigger(m, t) { setDraft(m, { macro: drafts[m].macro, trigger: t }) }

    function inUse(m) { return configured(drafts[m]) || configured(live[m]) }
    readonly property int slots: Math.min(cs.macroCount, drafts.length)
    readonly property bool any: { for (var m = 0; m < slots; m++) if (inUse(m)) return true; return false }
    readonly property int firstFree: { for (var m = 0; m < slots; m++) if (!inUse(m)) return m; return -1 }

    // ── What the device is doing ──
    readonly property bool armed: cs.runs.armed !== false
    readonly property int running: cs.runs.running === undefined ? 0xFF : cs.runs.running
    // The switch matters once something can start by itself. It also shows
    // while off, so a bound button can never leave it off unseen
    readonly property bool showsArmSwitch: cs.supported && slots > 0
        && (!armed || live.some(function (d) { return Automations.configured(d.trigger) }))
    Binding {
        target: controlSurfaces
        restoreMode: Binding.RestoreNone
        property: "watchRuns"
        value: page.visible && cs.supported && cs.connected && page.Window.visibility !== Window.Hidden
               && page.live.some(function (d) { return Automations.enabled(d.trigger) })
    }
    // Applied at once, like the device's own switch for it. Turning it on
    // also restarts any automation the run limit stopped
    function setArmed(on) {
        armShown = on
        armFailed = false
        controlSurfaces.apply({ op: "autoArm", mode: on ? 2 : 0 }, function (r) {
            page.armFailed = !r.ok
            page.armShown = page.armed
        })
    }
    function bit(mask, m) { return ((mask || 0) >> m & 1) === 1 }
    // The first thing the device reports wrong with an applied automation
    function health(m) {
        if (cs.macroConfigured(live[m].macro) && cs.runs.macroStatus && cs.runs.macroStatus[m]) return cs.runs.macroStatus[m]
        return Automations.configured(live[m].trigger) && cs.runs.triggerStatus ? cs.runs.triggerStatus[m] : 0
    }

    // ── Words ──
    function wait(mc) { return mc.steps.reduce(function (t, st) { return t + st.preDelay / 100 }, 0) }
    function macroSummary(mc) {
        var n = mc.steps.length, total = wait(mc)
        if (n === 0) return "No actions yet."
        return n + " action" + (n === 1 ? "" : "s") + (total > 0 ? ", " + cs.fmtSeconds(total) + " total" : "")
    }
    // "When S/PDIF Format is DTS, if Input Source is S/PDIF: 2 actions"
    function summary(m, d) {
        if (running === m) return "Running - action " + ((cs.runs.step || 0) + 1) + " of " + d.macro.steps.length + "."
        var t = d.trigger, clauses = [], text = macroSummary(d.macro)
        function joined(terms, word) { return terms.map(cs.termSummary).join(" " + word + " ") }
        if (t.events.length > 0) clauses.push("When " + joined(t.events, t.flags & Automations.ALL_EVENTS ? "and" : "or"))
        if (t.conditions.length > 0 && !Automations.conditionsUnused(t))
            clauses.push((clauses.length === 0 ? "Only if " : "if ") + joined(t.conditions, "and"))
        if (clauses.length > 0) text = clauses.join(", ") + ": " + text.charAt(0).toLowerCase() + text.substring(1)
        if (!Automations.configured(live[m].trigger)) return text
        if (text.slice(-1) !== ".") text += "."
        if (bit(cs.runs.pending, m)) text += " Waiting to run."
        var runs = cs.runs.runs ? cs.runs.runs[m] : 0
        if (runs > 0) text += " Ran " + (runs === 255 ? "at least 255 times" : runs === 1 ? "once" : runs + " times") + " by itself since power-on."
        return text
    }
    function problem(d) {
        return cs.listProblem(d.trigger.events, "Trigger") || cs.listProblem(d.trigger.conditions, "Condition")
            || cs.listProblem(d.macro.steps, "Action")
    }

    // ── Add, apply, remove, run ──
    // Not applied yet: there is nothing worth storing until it has actions
    function add() {
        var m = firstFree
        if (m < 0) return
        setDraft(m, { macro: { name: "Automation " + (m + 1), steps: [] }, trigger: Automations.empty() })
        setMap("expanded", m, true)
    }
    // A refused edit stays in the card to be corrected; a refused removal
    // shows the automation again
    function applyDraft(m, removing) {
        var sent = cs.copy(drafts[m]), wasEnabled = Automations.enabled(live[m].trigger)
        setMap("messages", m, undefined)
        setMap("applying", m, true)
        controlSurfaces.apply({ op: "automation", index: m, macro: sent.macro, trigger: sent.trigger }, function (r) {
            var st = r.status !== undefined ? r.status : 0xFF
            page.setMap("applying", m, undefined)
            // An edit made while this one was on its way stays
            if (page.same(page.drafts[m], sent) && (st === 0 || removing)) page.setDraft(m, page.stored()[m])
            if (st === 0) return
            page.setMap("messages", m, cs.statusMessage(st)
                + (wasEnabled && !Automations.enabled(cs.triggers[m]) ? ". It will not start by itself until it is applied again" : ""))
        })
    }
    function remove(m) {
        setMap("expanded", m, undefined)
        var stored = configured(live[m])
        setDraft(m, { macro: { name: "", steps: [] }, trigger: Automations.empty() })
        if (stored) applyDraft(m, true)
    }
    function revert(m) {
        setMap("messages", m, undefined)
        setDraft(m, cs.copy(live[m]))
    }
    function run(m) {
        setMap("messages", m, undefined)
        if (running === m) { controlSurfaces.apply({ op: "macroCancel" }); return }
        controlSurfaces.apply({ op: "macroFire", index: m }, function (r) {
            if (r.status !== 0) page.setMap("messages", m, cs.statusMessage(r.status !== undefined ? r.status : 0xFF))
        })
    }

    // ── Actions ──
    function setStep(m, s, st) { var mc = cs.copy(drafts[m].macro); mc.steps[s] = st; setMacro(m, mc) }
    function addStep(m) {
        var mc = cs.copy(drafts[m].macro)
        if (mc.steps.length >= cs.stepCount) return
        mc.steps.push(cs.newStep())
        setMacro(m, mc)
    }
    function moveStep(m, s, delta) {
        var mc = cs.copy(drafts[m].macro), dest = s + delta
        if (dest < 0 || dest >= mc.steps.length) return
        var t = mc.steps[s]; mc.steps[s] = mc.steps[dest]; mc.steps[dest] = t
        setMacro(m, mc)
    }
    function removeStep(m, s) { var mc = cs.copy(drafts[m].macro); mc.steps.splice(s, 1); setMacro(m, mc) }

    // Picking the function is the first step of adding, so a term never
    // starts out as something the user did not choose
    CascadeMenu {
        id: termMenu
        property int slot: 0
        property string part: "events"
        parent: page.Overlay.overlay
        categories: cs.nounMenu(cs.typeLed, cs.watchNouns, true)
        onChosen: page.setTrigger(slot, Automations.added(page.drafts[slot].trigger, part, cs.newTerm(value)))
        function toggleFor(button, m, p) {
            if (!visible) { slot = m; part = p }
            toggleAt(button)
        }
    }

    function chooseTerm(button, m, part) { termMenu.toggleFor(button, m, part) }

    // ── Layout ──
    Text {
        visible: !cs.supported
        width: parent.width
        text: "Reading control-surface capabilities from the device..."
        font.pixelSize: 12
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }

    SettingsSection {
        visible: page.showsArmSwitch
        CsSwitchRow {
            objectName: "armRow"
            hairline: false
            enabled: cs.connected
            title: "Automatic Runs"
            detail: page.armShown ? "Automations start by themselves when they are triggered."
                                  : "Paused. Automations run only from a button, a remote key or Run."
            checked: page.armShown
            onToggled: page.setArmed(on)
        }
        CsNote {
            warning: true
            text: page.armFailed ? "The device did not accept the change. Try again." : ""
        }
    }

    Column {
        width: parent.width
        spacing: 12

        CsEmptyState {
            visible: cs.supported && !page.any
            title: "No Automations Configured"
            text: "Have the DSPi act by itself: load a preset when a DTS signal arrives, or switch input when Bluetooth connects."
            Icon { name: "bolt"; size: 28; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45) }
            action: CsButton {
                text: "Add Automation"; icon: "plus"; primary: true
                enabled: page.firstFree >= 0 && cs.connected
                onClicked: page.add()
            }
        }

        Repeater {
            model: page.slots
            delegate: Loader {
                property int slot: index
                width: page.width - (isMacOS ? 40 : 48)
                active: page.inUse(index)
                visible: active
                sourceComponent: CsAutomationCard { cs: page.csHelper; page: view; m: slot }
            }
        }

        Item {
            visible: cs.supported && page.any
            width: parent.width
            height: 30
            CsButton {
                text: "Add Automation"; icon: "plus"
                enabled: page.firstFree >= 0 && cs.connected
                anchors.verticalCenter: parent.verticalCenter
                onClicked: page.add()
            }
            Text {
                textFormat: Text.PlainText
                visible: page.firstFree < 0
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                text: "All " + cs.macroCount + " automation slots are in use."
                font.pixelSize: 12
                color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
            }
        }
    }

    Text {
        textFormat: Text.PlainText
        width: parent.width
        wrapMode: Text.WordWrap
        leftPadding: 4
        rightPadding: 4
        text: "An automation runs a short list of actions for you. Triggers start it: a DTS signal arriving, Bluetooth connecting, a level falling. Conditions are checked at that moment, and if one is not true it does not run. With or without triggers, a button, switch or remote key set to \"Run Automation\" can start it too.\n\nOne automation runs at a time. One that starts by itself waits its turn, and one you start by hand takes over from whatever is running. A setting that an automation changes does not start another one, but what follows from it can, such as a signal locking.\n\nThe device stores automations by itself, together with the controls."
        font.pixelSize: 11
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.45)
    }
}

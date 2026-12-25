import QtQuick 2.15
import QtQuick.Controls 2.15
import "../../components"
import "automations.js" as Automations

// One automation on the Automations page: what starts it, what is checked at
// that moment, and the actions that run (macOS automationSection). It edits
// the page's draft; the page sends it.
CsCard {
    id: card
    property var cs
    property var page                    // AutomationsPage
    property int m: 0
    readonly property var d: card.page.drafts[m] || ({ macro: { name: "", steps: [] }, trigger: Automations.empty() })
    readonly property var mc: d.macro
    readonly property var t: d.trigger
    readonly property var liveD: card.page.live[m] || d
    readonly property var noTerm: ({ noun: 0, op: 0, flags: 0, index: 0, targets: 0, value: 0 })
    readonly property bool dirty: !card.page.same(d, liveD)
    readonly property bool isRunning: card.page.running === m
    readonly property bool automatic: Automations.enabled(t)
    readonly property int health: card.page.health(m)
    readonly property color runningColor: isMacOS ? MacColors.green : "#32d74b"
    readonly property color quietColor: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    readonly property real waits: card.page.wait(mc)

    objectName: "automation" + m
    expanded: card.page.expanded[m] === true
    name: mc.name
    placeholder: "Automation " + (m + 1)
    summary: card.page.summary(m, d)
    summaryColor: isRunning ? runningColor : quietColor
    summaryLines: 3
    removeTip: "Remove this automation"
    removeEnabled: !card.page.applying[m] && (cs.connected || !card.page.configured(liveD))
    onToggle: card.page.setMap("expanded", m, expanded ? undefined : true)
    onNameEdited: { var n = cs.copy(card.mc); n.name = text; card.page.setMacro(card.m, n) }
    onRemoveClicked: card.page.remove(m)

    badge: Icon {
        name: card.isRunning ? "play" : card.automatic ? "bolt" : "list-number"
        size: 18
        color: card.isRunning ? card.runningColor : card.automatic && !card.page.armed ? card.quietColor
             : isMacOS ? MacColors.accent : "#3a96ff"
    }
    trailing: Row {
        spacing: 4
        Icon {
            visible: card.health !== 0
            name: "warning"
            size: 14
            color: "#ff9f0a"
            anchors.verticalCenter: parent.verticalCenter
            ToolTip.text: cs.statusMessage(card.health)
            ToolTip.visible: warnMouse.containsMouse
            MouseArea { id: warnMouse; anchors.fill: parent; hoverEnabled: true }
        }
        // Runs what is stored on the device, so only once applied
        CsButton {
            objectName: "run"
            bare: true
            icon: card.isRunning ? "stop" : "play"
            tip: card.isRunning ? "Stop this automation" : "Run this automation now"
            usable: cs.connected && (card.isRunning || (!card.page.applying[card.m] && card.liveD.macro.steps.length > 0))
            onClicked: card.page.run(card.m)
        }
    }

    // Stopped by the device's run limit. Not shown while everything is
    // paused, since resuming one would unpause them all
    notice: CsNote {
        warning: true
        text: card.page.armed && card.page.bit(cs.runs.tripped, card.m)
              ? "Stopped after running too often. Something may be starting it over and over." : ""
        CsButton {
            objectName: "resume"
            text: "Resume"
            tip: "Let stopped automations start by themselves again"
            usable: cs.connected
            onClicked: card.page.setArmed(true)
        }
    }

    // ── Triggers ──
    CsPartHeading {
        title: "Triggers"
        detail: card.t.events.length > 1 && (card.t.flags & Automations.ALL_EVENTS)
                ? "Optional. Runs when all of these are true together." : "Optional. Runs when any of these become true."
        CsButton {
            objectName: "add-events"
            text: "Add"
            icon: "plus"
            usable: card.t.events.length < Automations.MAX_TERMS
            tip: usable ? "Add Trigger" : "An automation holds up to " + Automations.MAX_TERMS + " triggers"
            onClicked: card.page.chooseTerm(this, card.m, "events")
        }
    }
    Repeater {
        model: card.expanded ? card.t.events.length : 0
        CsTermRow {
            objectName: "events" + index
            cs: card.cs
            isEvent: true
            number: index + 1
            term: card.t.events[index] || card.noTerm
            live: card.liveD.trigger.events[index] || null
            onEdited: card.page.setTrigger(card.m, Automations.withTerm(card.t, "events", index, term))
            onRemoved: card.page.setTrigger(card.m, Automations.removed(card.t, "events", index))
        }
    }
    Column {
        width: parent.width
        visible: card.t.events.length > 0
        CsPickerRow {
            visible: card.t.events.length > 1
            title: "Start On"
            detail: "Whether one trigger is enough."
            options: [{ value: 0, text: "Any trigger" }, { value: 1, text: "All triggers together" }]
            value: card.t.flags & Automations.ALL_EVENTS ? 1 : 0
            onChosen: card.page.setTrigger(card.m, Automations.withFlag(card.t, Automations.ALL_EVENTS, value === 1))
        }
        CsRow {
            title: "Must Last"
            detail: "How long a trigger has to stay true before it counts."
            ValueField {
                value: card.t.holdOff / 100
                suffix: "s"
                decimals: 2
                minValue: 0
                maxValue: 655.35
                wheelStep: 0.1
                fieldWidth: 64
                onValueEdited: { var n = cs.copy(card.t); n.holdOff = Automations.encodeTime(newValue); card.page.setTrigger(card.m, n) }
            }
        }
        CsRow {
            title: "Reset After"
            detail: "How long a trigger has to be over before it can count again."
            ValueField {
                value: Automations.releaseSeconds(card.t)
                suffix: "s"
                decimals: 2
                minValue: 0.01
                maxValue: 655.35
                wheelStep: 0.1
                fieldWidth: 64
                onValueEdited: card.page.setTrigger(card.m, Automations.withRelease(card.t, newValue))
            }
        }
        CsSwitchRow {
            title: "Run at Power-On"
            detail: "Also start if a trigger is already true when the DSPi powers on."
            checked: (card.t.flags & Automations.FIRE_AT_BOOT) !== 0
            onToggled: card.page.setTrigger(card.m, Automations.withFlag(card.t, Automations.FIRE_AT_BOOT, on))
        }
        CsSwitchRow {
            objectName: "startByItself"
            title: "Start by Itself"
            detail: "Turn off to keep these triggers without acting on them."
            checked: (card.t.flags & Automations.ENABLED) !== 0
            onToggled: card.page.setTrigger(card.m, Automations.withFlag(card.t, Automations.ENABLED, on))
        }
    }

    // ── Conditions ──
    CsPartHeading {
        title: "Conditions"
        detail: "Optional. Runs only if all of these are also true."
        CsButton {
            objectName: "add-conditions"
            text: "Add"
            icon: "plus"
            usable: card.t.conditions.length < Automations.MAX_TERMS
            tip: usable ? "Add Condition" : "An automation holds up to " + Automations.MAX_TERMS + " conditions"
            onClicked: card.page.chooseTerm(this, card.m, "conditions")
        }
    }
    Repeater {
        model: card.expanded ? card.t.conditions.length : 0
        CsTermRow {
            objectName: "conditions" + index
            cs: card.cs
            isEvent: false
            number: index + 1
            term: card.t.conditions[index] || card.noTerm
            live: card.liveD.trigger.conditions[index] || null
            onEdited: card.page.setTrigger(card.m, Automations.withTerm(card.t, "conditions", index, term))
            onRemoved: card.page.setTrigger(card.m, Automations.removed(card.t, "conditions", index))
        }
    }
    CsSwitchRow {
        visible: card.t.conditions.length > 0
        title: "Check for Manual Runs Too"
        detail: "Also refuse a button, remote key or Run when these are not true."
        checked: (card.t.flags & Automations.GATE_MANUAL) !== 0
        onToggled: card.page.setTrigger(card.m, Automations.withFlag(card.t, Automations.GATE_MANUAL, on))
    }
    CsNote {
        warning: true
        text: Automations.conditionsUnused(card.t) ? "Nothing checks these. Add a trigger, or turn on Check for Manual Runs Too." : ""
    }

    // ── Actions ──
    CsPartHeading {
        title: "Actions"
        // An automatic run holds the one sequencer for as long as its waits last
        detail: card.waits > 10 && card.automatic ? "Run in order. Other automations wait " + cs.fmtSeconds(card.waits) + "."
                                                  : "Run in order."
        CsButton {
            objectName: "addAction"
            text: "Add"
            icon: "plus"
            usable: card.mc.steps.length < cs.stepCount
            tip: usable ? "Add Action" : "An automation holds up to " + cs.stepCount + " actions"
            onClicked: card.page.addStep(card.m)
        }
    }
    Repeater {
        model: card.expanded ? card.mc.steps.length : 0
        Column {
            id: action
            readonly property int s: index
            readonly property var st: card.mc.steps[s] || cs.emptyStep()
            width: card.width
            CsItemHeader {
                number: action.s + 1
                text: cs.macroStepSummary(action.st)
                CsButton { bare: true; icon: "arrow-up"; tip: "Move up"; usable: action.s > 0; onClicked: card.page.moveStep(card.m, action.s, -1) }
                CsButton { bare: true; icon: "arrow-down"; tip: "Move down"; usable: action.s < card.mc.steps.length - 1; onClicked: card.page.moveStep(card.m, action.s, 1) }
                CsButton { bare: true; icon: "minus-circle"; tip: "Remove this action"; onClicked: card.page.removeStep(card.m, action.s) }
            }
            CsRecordEditor {
                cs: card.cs
                mode: "step"
                indent: 26
                rec: action.st
                live: card.liveD.macro.steps[action.s] || null
                onEdited: card.page.setStep(card.m, action.s, rec)
            }
        }
    }

    footer: CsApplyRow {
        visible: card.expanded || card.dirty || !!card.page.applying[card.m] || card.page.messages[card.m] !== undefined
        dirty: card.dirty
        busy: card.page.applying[card.m] === true
        canApply: dirty && problem === "" && cs.connected
        problem: card.page.problem(card.d)
        message: card.page.messages[card.m] || ""
        onApply: card.page.applyDraft(card.m, false)
        onRevert: card.page.revert(card.m)
    }
}

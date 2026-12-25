import QtQuick 2.15
import "channels.js" as Channels
import "automations.js" as Automations

// Control Surfaces model helpers shared by the Control pages: the device's
// capability tables (`controlSurfaces.model`), the noun catalogue
// (`controlSurfaces.catalog`, core/src/cs/catalog.rs: the macOS Console's
// names, families and labels), its phrases, the wire encodings, and the
// rules for new and edited records (channels.js and automations.js hold those
// about channels and triggers). Records are plain objects with the
// core's field names (see core/src/cs.rs).
QtObject {
    id: cs

    readonly property var m: controlSurfaces.model
    readonly property var cat: controlSurfaces.catalog
    // Changes only on connect / disconnect (bridge.connected notifies on
    // every status poll)
    readonly property bool connected: bridge.connected
    // What the automations are doing (polled, apart from the model)
    readonly property var runs: controlSurfaces.runs

    // ── Enums (firmware control_surfaces.h) ──
    readonly property int typeNone: 0
    readonly property int typeButton: 1
    readonly property int typeSwitch: 2
    readonly property int typePot: 3
    readonly property int typeEncoder: 4
    readonly property int typeLed: 5
    readonly property int typeLedPwm: 6
    readonly property int typeIr: 7
    readonly property int typeDisplay: 8
    readonly property int typeAuxOut: 9
    readonly property int typeAuxPwm: 10

    readonly property int actAdjust: 0
    readonly property int actStep: 1
    readonly property int actInc: 2
    readonly property int actDec: 3
    readonly property int actToggle: 4
    readonly property int actSet: 5
    readonly property int actFollow: 6
    readonly property int actTrigger: 7
    readonly property int actIndEquals: 8
    readonly property int actMomentary: 9
    readonly property int actIndAbove: 10
    readonly property int actIndLevel: 11

    readonly property int flagInvert: 0x01
    readonly property int flagReverse: 0x02
    readonly property int flagWrap: 0x04
    readonly property int flagAccel: 0x08
    readonly property int flagRepeat: 0x10
    readonly property int flagMatchAbs: 0x40       // Adjust: every channel to the same value
    readonly property int flagRequireAll: 0x80     // indicators: every channel must match

    readonly property int kindContinuous: 0
    readonly property int kindBool: 1
    readonly property int kindEnum: 2
    readonly property int kindText: 3          // caps v24: display pages only

    readonly property int unitNone: 0
    readonly property int unitDb: 1
    readonly property int unitHz: 2
    readonly property int unitQ: 3
    readonly property int unitPercent: 4
    readonly property int unitMs: 5
    readonly property int unitMsLog: 6
    readonly property int unitKbps: 7

    readonly property int targetNone: 0
    readonly property int targetInput: 1
    readonly property int targetOutput: 2
    readonly property int targetDsp: 3
    readonly property int targetBand: 4
    readonly property int targetAux: 5

    readonly property int eventPress: 0
    readonly property int eventLong: 1
    readonly property int eventDouble: 2

    readonly property int auxBootOn: 0x01
    readonly property int auxBootSaved: 0x02
    readonly property int auxLinear: 0x04

    readonly property int dmodeFixed: 0
    readonly property int dmodeCycleSelected: 1
    readonly property int dmodeCycleAll: 2
    readonly property int dcfgOverlayAny: 0x01
    readonly property int dcfgEditGated: 0x02
    readonly property int dpageActive: 0x01
    readonly property int dpageLarge: 0x04
    readonly property int dpageBar: 0x08

    // Nouns used by name in the rules below
    readonly property int nounUserVolume: 0
    readonly property int nounMasterVolume: 1
    readonly property int nounUserMute: 2
    readonly property int nounPreset: 6
    readonly property int nounInputSource: 7
    readonly property int nounClip: 8
    readonly property int nounFilterFreq: 20
    readonly property int nounFilterBypass: 24
    readonly property int nounDacMuteTest: 26
    readonly property int nounClipCh: 27
    readonly property int nounPresetReload: 48
    readonly property int nounMacro: 52
    readonly property int nounDisplayPage: 54
    readonly property int nounDisplayEdit: 55
    readonly property int nounPageValue: 56
    readonly property int nounAux: 68
    readonly property int nounAuxLevel: 69
    readonly property int nounLimiterLink: 77
    readonly property int nounPresetSave: 79
    readonly property int nounOutputLatency: 80
    readonly property int nounBtPlaying: 90
    readonly property int nounWifiConnected: 97
    readonly property int nounBtConnected: 108

    readonly property var adcPins: [26, 27, 28]
    readonly property var macroStepActions: [actSet, actToggle, actInc, actDec, actTrigger]
    readonly property int ledBrightMax: 100
    readonly property int delayMaxSeconds: 6553       // the 0.1 s field, in whole seconds
    readonly property int displayMinDwell: 10         // 0.1 s units, cycle modes

    // ── Device tables ──
    readonly property bool supported: m.supported === true
    readonly property int slotCount: supported ? Math.min(16, m.maxBindings) : 0
    readonly property int irCount: supported ? Math.min(16, m.maxIr) : 0
    readonly property int macroCount: supported ? Math.min(8, m.maxMacros) : 0
    readonly property int stepCount: supported ? Math.min(8, m.maxSteps) : 0
    readonly property int pageCount: supported && m.display ? Math.min(16, m.display.maxPages) : 0
    readonly property int modelCount: supported && m.display ? m.display.modelCount : 0
    readonly property var types: supported ? m.types : []
    readonly property var nouns: supported ? m.nouns : []
    readonly property var bindings: supported ? m.bindings : []
    readonly property var names: supported ? m.names : []
    readonly property var irCommands: supported ? m.ir : []
    readonly property var macros: supported ? m.macros : []
    // What starts each macro by itself, under the same index
    readonly property var triggers: supported ? m.triggers : []
    readonly property var status: supported ? m.status : ({})
    readonly property var display: supported ? m.display : ({})
    readonly property bool auxSupported: types.length > typeAuxPwm
    readonly property bool displaySupported: types.length > typeDisplay

    function typeDesc(t) { return t >= 0 && t < types.length ? types[t] : null }
    function nounDesc(n) { return n >= 0 && n < nouns.length ? nouns[n] : null }
    function isTargeted(nd) { return Channels.isTargeted(nd) }
    function hasBand(nd) { return Channels.hasBand(nd) }
    function isSlotActive(slot) { return !!status.activeMask && ((status.activeMask >> slot) & 1) === 1 }
    function slotHealth(slot) { return status.slotStatus ? status.slotStatus[slot] : 0 }
    function isConfigured(b) { return !!b && b.type !== typeNone }
    function irConfigured(c) { return !!c && c.protocol !== 0 }
    function isAuxType(t) { return t === typeAuxOut || t === typeAuxPwm }
    function isIndicatorType(t) { return t === typeLed || t === typeLedPwm }
    function actBit(a) { return 1 << a }

    // ── Records ──
    readonly property var bindingKeys: ["type", "noun", "action", "flags", "gpio0", "gpio1", "event", "targets",
        "index", "baseBright", "value", "step", "rangeMin", "rangeMax", "onDelay", "offDelay", "extras"]
    readonly property var irKeys: ["noun", "action", "flags", "targets", "index", "protocol", "value", "step", "code"]
    readonly property var stepKeys: ["noun", "action", "flags", "targets", "index", "value", "step", "preDelay"]

    function blank(keys) {
        var o = {}
        for (var i = 0; i < keys.length; i++) o[keys[i]] = 0
        return o
    }
    function emptyBinding() { var b = blank(bindingKeys); b.gpio1 = 0xFF; return b }
    function emptyIr() { return blank(irKeys) }
    function emptyStep() { return blank(stepKeys) }
    function copy(o) { return JSON.parse(JSON.stringify(o)) }
    function same(a, b, keys) {
        if (!a || !b) return a === b
        for (var i = 0; i < keys.length; i++) if (a[keys[i]] !== b[keys[i]]) return false
        return true
    }
    function sameBinding(a, b) { return same(a, b, bindingKeys) }
    function sameIr(a, b) { return same(a, b, irKeys) }
    function sameMacro(a, b) {
        if (!a || !b || a.name !== b.name || a.steps.length !== b.steps.length) return false
        for (var i = 0; i < a.steps.length; i++) if (!same(a.steps[i], b.steps[i], stepKeys)) return false
        return true
    }
    function stepConfigured(s) { return !same(s, emptyStep(), stepKeys) }
    function macroConfigured(mc) { return !!mc && (mc.steps.length > 0 || mc.name !== "") }

    // ── Names ──
    function typeName(t) {
        switch (t) {
        case typeNone: return "None"
        case typeButton: return "Push Button"
        case typeSwitch: return "Toggle Switch"
        case typePot: return "Potentiometer / Fader"
        case typeEncoder: return "Rotary Encoder"
        case typeLed: return "Indicator LED"
        case typeLedPwm: return "Dimmable LED"
        case typeIr: return "IR Remote"
        case typeDisplay: return "Display"
        case typeAuxOut: return "On/Off Output"
        case typeAuxPwm: return "Dimmable Output"
        default: return "Type " + t
        }
    }
    function typeIcon(t) {
        switch (t) {
        case typeButton: return "cs-button"
        case typeSwitch: return "cs-switch"
        case typePot: return "cs-pot"
        case typeEncoder: return "cs-encoder"
        case typeLed: return "cs-led"
        case typeLedPwm: return "sun"
        case typeIr: return "cs-ir"
        case typeDisplay: return "cs-display"
        case typeAuxOut: return "power"
        case typeAuxPwm: return "sun"
        default: return "cs-pot"
        }
    }
    // Cool hues for inputs, warm for the LEDs (they are lights)
    function typeTint(t) {
        switch (t) {
        case typeButton: return Qt.rgba(0.20, 0.62, 0.74, 1)
        case typeSwitch: return Qt.rgba(0.15, 0.49, 0.62, 1)
        case typePot: return Qt.rgba(0.21, 0.49, 0.82, 1)
        case typeEncoder: return Qt.rgba(0.34, 0.37, 0.80, 1)
        case typeLed: return Qt.rgba(0.93, 0.63, 0.18, 1)
        case typeLedPwm: return Qt.rgba(0.90, 0.45, 0.20, 1)
        case typeIr: return Qt.rgba(0.55, 0.35, 0.72, 1)
        case typeDisplay: return Qt.rgba(0.016, 0.522, 0.435, 1)
        case typeAuxOut: return Qt.rgba(0.478, 0.353, 0.675, 1)
        case typeAuxPwm: return Qt.rgba(0.62, 0.40, 0.62, 1)
        default: return Qt.rgba(0.46, 0.53, 0.62, 1)
        }
    }

    // Names from the catalogue. A few read differently on a control than on
    // an LED: a button clears clipping, an LED shows it
    function nounName(n, type) {
        var list = isIndicatorType(type) ? cat.indicatorNames : cat.names
        return list && n >= 0 && n < list.length ? list[n] : "Parameter " + n
    }

    // The function menu's families (macOS CsCatalog.categories). `strip`
    // drops a prefix the family title already says; the family's on/off
    // noun reads Enable/Disable inside it.
    readonly property var nounCategories: (cat.categories || []).map(function (c) {
        return { name: c.name, nouns: c.nouns, strip: c.strip, enable: c.enable >= 0 ? c.enable : undefined }
    })

    // The Bluetooth family may be offered (controlSurfaces.bluetoothAvailable:
    // the device's descriptors alone decide unless the radio check says no)
    readonly property bool bluetoothOffered: controlSurfaces.bluetoothAvailable
    function offered(n) { return bluetoothOffered || (cat.bluetooth || []).indexOf(n) < 0 }

    function nounMenuLabel(n, type, family) {
        var full = nounName(n, type)
        if (!family) return full
        // An LED or a display page (typeNone) shows the state rather than changing it
        if (family.enable === n) return isIndicatorType(type) || type === typeNone ? "Enabled" : "Enable/Disable"
        var strip = family.strip || []
        for (var i = 0; i < strip.length; i++)
            if (full.indexOf(strip[i] + " ") === 0) return full.substring(strip[i].length + 1)
        return full
    }

    function actionName(a, noun) {
        var nd = nounDesc(noun)
        var isEnum = !!nd && nd.kind === kindEnum
        if (noun === nounPageValue) {
            if (a === actInc) return "Up"
            if (a === actDec) return "Down"
        }
        switch (a) {
        case actAdjust: return "Adjust"
        case actStep: return "Step"
        case actInc: return isEnum ? "Next" : "Increase"
        case actDec: return isEnum ? "Previous" : "Decrease"
        case actToggle: return "Toggle"
        case actSet: return "Set value"
        case actFollow: return "Follow position"
        case actTrigger: return "Trigger"
        case actIndEquals: return "Indicate"
        case actMomentary: return "Hold"
        case actIndAbove: return "Indicate above"
        case actIndLevel: return "Show level"
        default: return "Action " + a
        }
    }

    function boolLabel(noun, on) {
        switch (noun) {
        case 8: case 27: return on ? "Clipping" : "Not clipping"
        case 2: case 18: case 34: return on ? "Muted" : "Unmuted"
        case 29: return on ? "Locked" : "Unlocked"
        case 31: case 32: case 25: return on ? "Active" : "Idle"
        case 33: return on ? "Present" : "Absent"
        case nounBtPlaying: return on ? "Playing" : "Not playing"
        case nounWifiConnected: return on ? "Connected" : "Offline"
        case nounBtConnected: return on ? "Connected" : "Not connected"
        default: return on ? "On" : "Off"
        }
    }

    // The user's source name where set, else the built-in one
    function inputSourceName(v) {
        bridge.sourceNames      // re-evaluate when a name changes
        return bridge.inputSourceTitle(v)
    }

    // "0.67 ms", "4 ms" (macOS formatLatencyMs)
    function latencyMs(us) { return us % 1000 === 0 ? (us / 1000) + " ms" : (us / 1000).toFixed(2) + " ms" }

    function enumValueLabel(noun, v) {
        var fixed = cat.enumLabels ? cat.enumLabels["" + noun] : undefined
        switch (noun) {
        case nounMacro: return macroName(v)
        case nounPreset: {
            var name = bridge.presetName(v)
            return name ? "Preset " + (v + 1) + " - " + name : "Preset " + (v + 1)
        }
        case nounInputSource: return inputSourceName(v)
        case nounLimiterLink: return v === 0 ? "Unlinked" : "Group " + v
        case nounOutputLatency: {
            // The nominal target from the device's option table (value = id - 1)
            var opts = bridge.latency && bridge.latency.options ? bridge.latency.options : []
            for (var i = 0; i < opts.length; i++) if (opts[i].id === v + 1) return latencyMs(opts[i].latencyUs)
            return fixed && v >= 0 && v < fixed.length ? fixed[v] : "Option " + (v + 1)
        }
        case nounDisplayPage: return pageMenuLabel(v)
        }
        if (fixed) {
            if (v >= 0 && v < fixed.length) return fixed[v]
            switch (noun) {
            case 30: return "Rate " + v
            case 14: return "Speed " + v
            case 11: return "Preset " + v
            case 107: return "Format " + v
            case 72: case 23: return "Type " + v
            default: return "Mode " + v
            }
        }
        return "" + v
    }

    function macroName(i) {
        var mc = macros[i]
        return mc && mc.name !== "" ? mc.name : "Automation " + (i + 1)
    }
    function auxName(slot) {
        return names[slot] ? names[slot] : "Aux " + (slot + 1)
    }

    // ── Channels and targets ──
    // What the channel rules (channels.js) go by. Moves only when a channel,
    // a link, a limiter group or a name does
    property var layout: ({ inputs: 0, outputs: 0, links: [], limiterGroups: [], names: [] })
    function readLayout() {
        var ins = bridge.numInputChannels, outs = bridge.numOutputChannels
        var next = { inputs: ins, outputs: outs, links: channelLinks.all(), limiterGroups: [], names: [] }
        for (var i = 0; i < ins; i++) next.names.push(bridge.channelName(bridge.inputAppId(i)))
        for (var o = 0; o < outs; o++) {
            next.names.push(bridge.channelName(2 + o))
            next.limiterGroups.push(bridge.limiterLinkGroup(o))
        }
        if (JSON.stringify(next) !== JSON.stringify(layout)) layout = next
    }
    property Connections layoutFollowsBridge: Connections {
        target: bridge
        function onStateChanged() { cs.readLayout() }
    }
    property Connections layoutFollowsLinks: Connections {
        target: channelLinks
        function onChanged() { cs.readLayout() }
    }
    Component.onCompleted: readLayout()

    // A target's name. DSP channels are numbered inputs first, then outputs
    function targetName(nd, t) {
        if (nd.targetKind === targetAux) return auxName(t)
        var wire = nd.targetKind === targetOutput ? layout.inputs + t : t
        return layout.names[wire] || "Channel " + (wire + 1)
    }
    function namer(nd) { return function (t) { return cs.targetName(nd, t) } }
    function bandName(b) { return b >= 20 && b <= 23 ? "Crossover " + (b - 19) : "Band " + (b + 1) }

    // The slots an aux noun may name: those holding an aux output on the
    // device (a dimmable one for the level noun)
    function auxChoices(noun) {
        var list = []
        for (var s = 0; s < slotCount; s++) {
            var ty = bindings[s].type
            if (noun === nounAuxLevel ? ty === typeAuxPwm : isAuxType(ty)) list.push(s)
        }
        return list
    }
    // The aux output picker's entries; one that is gone keeps its own
    function auxOptions(noun, targets) {
        var list = auxChoices(noun), current = Channels.list(targets)
        if (current.length > 0 && list.indexOf(current[0]) < 0) list = list.concat(current[0]).sort(function (a, b) { return a - b })
        var opts = list.map(function (s) { return { value: 1 << s, text: cs.auxName(s) } })
        return targets === 0 ? [{ value: 0, text: "Choose..." }].concat(opts) : opts
    }
    function bandOptions(noun, targets) {
        return Channels.bands(layout, nounDesc(noun), noun, targets).map(function (b) { return { value: b, text: cs.bandName(b) } })
    }

    // The channels as a closed picker shows them, and in full
    function channelSummary(noun, targets, band) {
        var nd = nounDesc(noun)
        return isTargeted(nd) ? Channels.summary(layout, nd, noun, band, targets, namer(nd)) : ""
    }
    function channelNames(noun, targets, band) {
        var nd = nounDesc(noun)
        return isTargeted(nd) ? Channels.list(Channels.moved(layout, nd, noun, band, targets)).map(namer(nd)).join(", ") : ""
    }
    function collapsedNames(noun, targets, band) {
        var nd = nounDesc(noun)
        return isTargeted(nd) ? Channels.collapsedNames(layout, nd, noun, band, targets, namer(nd)) : ""
    }
    function isOneLink(rec) { return isTargeted(nounDesc(rec.noun)) && Channels.isOneLink(layout, nounDesc(rec.noun), rec.noun, rec.index, rec.targets) }
    function inputsHideCrossover(rec) { return Channels.inputsHideCrossover(layout, nounDesc(rec.noun), rec.noun, rec.targets) }
    // Why a record cannot be applied because of its channels, or ""
    function channelProblem(rec) { return Channels.problem(layout, nounDesc(rec.noun), rec.noun, rec.index, rec.targets) }
    // The first of a list that cannot be: "Action 2: choose at least one channel"
    function listProblem(records, what) {
        for (var i = 0; i < records.length; i++) {
            var p = channelProblem(records[i])
            if (p !== "") return what + " " + (i + 1) + ": " + p.charAt(0).toLowerCase() + p.substring(1)
        }
        return ""
    }
    // The device holds this record without a channel, which only a settings
    // upgrade can leave behind. (An empty record has noun 0, which takes none.)
    function storedWithoutChannels(rec) { return !!rec && rec.targets === 0 && isTargeted(nounDesc(rec.noun)) }
    readonly property string noChannelsStored: "No channels are selected, so this does nothing. It used a channel group that was empty or did not fit."
    readonly property string crossoverNeedsOutputs: "Crossover bands appear when only outputs are selected."

    // The channels and band a record keeps when its function changes: {targets,
    // index, dropped}, `dropped` saying what went. `rec` is null for a new one
    function retarget(rec, noun) {
        var nd = nounDesc(noun), old = rec ? nounDesc(rec.noun) : null
        if (!nd) return { targets: 0, index: 0, dropped: "" }
        var next = Channels.retarget(layout, rec ? rec.targets : 0, rec ? rec.index : 0, old, nd, noun)
        if (nd.targetKind === targetAux) {
            var choices = auxChoices(noun)
            next.targets &= Channels.maskOf(choices)
            if (next.targets === 0) next.targets = Channels.maskOf(choices.slice(0, 1))
        }
        var names = next.dropped.map(namer(old))
        var gone = names.length > 1 ? names.slice(0, -1).join(", ") + " and " + names[names.length - 1] : names.join("")
        return { targets: next.targets, index: next.band,
                 dropped: gone === "" ? "" : gone + " removed. " + nounName(noun) + " does not apply there." }
    }
    // The device refuses the flags about several channels on a single one
    function withChannelFlags(rec) {
        var nd = nounDesc(rec.noun), several = Channels.count(rec.targets) > 1
        if (!(several && rec.action === actAdjust && nd && nd.kind === kindContinuous)) rec.flags &= ~flagMatchAbs
        if (!(several && (rec.action === actIndEquals || rec.action === actIndAbove))) rec.flags &= ~flagRequireAll
        return rec
    }

    // Holding the button is Repeat's and Hold's own, on the plain press; the
    // device refuses either with another gesture, and Repeat with an action
    // that does not step
    function withPressRules(b) {
        if (b.type !== typeButton) return b
        if (b.action === actMomentary) b.event = eventPress
        if (b.event !== eventPress || (b.action !== actInc && b.action !== actDec)) b.flags &= ~flagRepeat
        return b
    }

    // ── Display pages ──
    function pageActive(p) { return !!p && (p.flags & dpageActive) !== 0 }
    // The page's own label, or its channels and function when it has none
    function pageSummary(p) {
        if (p.label && Channels.drawsTitle(p.noun)) return p.label
        var noun = nounName(p.noun, typeNone), nd = nounDesc(p.noun)
        if (!isTargeted(nd)) return noun
        return channelSummary(p.noun, p.targets, p.index) + " " + (hasBand(nd) ? bandName(p.index) + " " : "") + noun
    }
    // A page within a sentence: "page 2 (Sub Trim)" (macOS displayPageName)
    function pageName(i) {
        var p = display.pages ? display.pages[i] : null
        return "page " + (i + 1) + (pageActive(p) ? " (" + pageSummary(p) + ")" : "")
    }
    function pageMenuLabel(i) {
        var p = display.pages ? display.pages[i] : null
        if (!p) return "Page " + (i + 1)
        return pageActive(p) ? (i + 1) + ". " + pageSummary(p) : "Page " + (i + 1) + " (empty)"
    }
    // The title the panel draws for a page with no label of its own
    function automaticPageLabel(p, model) {
        var base = cat.pageLabels && cat.pageLabels[p.noun] ? cat.pageLabels[p.noun] : "?"
        return Channels.pageLabel(layout, nounDesc(p.noun), p, base, Channels.displayColumns(model),
                                  function (s) { return cs.names[s] || "" })
    }
    function drawsTitle(noun) { return Channels.drawsTitle(noun) }

    // ── Units ──
    function unitIsFixed(u) { return u === unitDb || u === unitQ || u === unitPercent || u === unitMs }
    function unitIsLog(u) { return u === unitHz || u === unitQ || u === unitMsLog }
    function clamp16(v) { return Math.max(-32768, Math.min(32767, Math.round(v))) }
    function encodeValue(v, u) { return clamp16(unitIsFixed(u) ? v * 256 : v) }
    function decodeValue(q, u) { return unitIsFixed(u) ? q / 256 : q }
    function encodeStep(v, u) { return clamp16(u === unitNone ? v : v * 256) }
    function decodeStep(q, u) { return u === unitNone ? q : q / 256 }
    function defaultStep(u) {
        if (unitIsLog(u)) return 1 / 12
        return u === unitMs ? 0.1 : 1
    }
    function unitSymbol(u) {
        switch (u) {
        case unitDb: return "dB"
        case unitHz: return "Hz"
        case unitQ: return "Q"
        case unitPercent: return "%"
        case unitMs: case unitMsLog: return "ms"
        case unitKbps: return "kbps"
        default: return ""
        }
    }
    function fmtUnit(v, u) {
        switch (u) {
        case unitHz: return v.toFixed(0) + " Hz"
        case unitQ: return "Q " + v.toFixed(2)
        case unitPercent: return v.toFixed(0) + " %"
        case unitDb: return v.toFixed(1) + " dB"
        case unitMs: return v.toFixed(2) + " ms"
        case unitMsLog: return v.toFixed(0) + " ms"
        case unitKbps: return v.toFixed(0) + " kbps"
        default: return v.toFixed(0)
        }
    }
    function unitWheelStep(u) {
        switch (u) {
        case unitHz: case unitMsLog: case unitKbps: return 10
        case unitQ: case unitMs: return 0.1
        case unitPercent: return 1
        default: return 0.5
        }
    }
    function unitDecimals(u) {
        switch (u) {
        case unitHz: case unitPercent: case unitMsLog: case unitKbps: return 0
        case unitQ: case unitMs: return 2
        default: return 1
        }
    }
    function unitMinStep(u) { return u === unitMs ? 0.01 : 0.1 }
    function nounUnit(noun) { var nd = nounDesc(noun); return nd ? nd.unit : unitDb }
    function nounRange(noun) {
        var nd = nounDesc(noun), u = nd ? nd.unit : unitDb
        return { lo: decodeValue(nd ? nd.min : 0, u), hi: decodeValue(nd ? nd.max : 0, u) }
    }

    // Binding delays: 0.1 s units, entered in whole seconds
    function fmtDelay(raw) {
        var total = Math.floor(raw / 10), mins = Math.floor(total / 60), secs = total % 60
        if (mins === 0) return secs + " s"
        return secs === 0 ? mins + " min" : mins + " min " + secs + " s"
    }
    // Action waits: 10 ms units
    function fmtSeconds(s) {
        if (s < 60) return (s < 10 ? Number(s.toPrecision(2)) : Math.round(s)) + " s"
        var mins = s / 60
        return (mins === Math.round(mins) ? mins.toFixed(0) : mins.toFixed(1)) + " min"
    }

    // ── Rules ──
    readonly property var realTypes: {
        var list = []
        for (var t = 1; t < types.length; t++) list.push(t)
        return list
    }

    // Nouns a component type can drive (macOS CsCatalog.bindableNouns):
    // text never binds
    function validNouns(type) {
        var td = typeDesc(type), list = []
        if (!td) return list
        for (var n = 0; n < nouns.length; n++)
            if (nouns[n].bindable && (nouns[n].actions & td.actions) !== 0 && offered(n)) list.push(n)
        return list
    }
    // Nouns a display page can show: text included, trigger-only and the
    // display nouns left out (macOS CsCatalog.displayPageNouns)
    readonly property var pageNouns: {
        var list = []
        for (var n = 0; n < nouns.length; n++) if (nouns[n].pageNoun && offered(n)) list.push(n)
        return list
    }
    // A page's level bar: caps v13, and a noun with a range (Now Playing
    // plots the track progress)
    readonly property bool displayBarSupported: m.displayBar === true
    function barAllowed(noun) { var nd = nounDesc(noun); return !!nd && nd.barAllowed === true }
    // Text Scroll Speed: caps v24, on a build that serves text pages
    readonly property bool displayScrollSupported: {
        if (m.displayScroll !== true) return false
        for (var i = 0; i < pageNouns.length; i++) if (nouns[pageNouns[i]].kind === kindText) return true
        return false
    }
    // Its choices; a value another host set off the list shows as itself
    function scrollStepOptions(config) {
        var list = (cat.scrollSteps || []).slice(), current = config.scrollStep || 0
        if (!list.some(function (o) { return o.value === current })) {
            list.push({ value: current, text: config.scrollLabel || "" + current })
            list.sort(function (a, b) { return a.value - b.value })
        }
        return list
    }
    // The page picker's title: "Freq" fits the page row
    function displayPageNounLabel(n) { return nounName(n, typeNone).replace("Frequency", "Freq") }
    function btCommand(n) { return cat.btCommands ? cat.btCommands["" + n] : undefined }
    // The families for a component type: [{ cat, nouns }], unknown nouns under Other
    function nounGroups(type, nounList) {
        var valid = nounList || validNouns(type), used = {}, out = []
        for (var c = 0; c < nounCategories.length; c++) {
            var cat = nounCategories[c], ns = []
            for (var i = 0; i < cat.nouns.length; i++)
                if (valid.indexOf(cat.nouns[i]) >= 0) { ns.push(cat.nouns[i]); used[cat.nouns[i]] = true }
            if (ns.length > 0) out.push({ cat: cat, nouns: ns })
        }
        var others = valid.filter(function (n) { return !used[n] })
        if (others.length > 0) out.push({ cat: { name: "Other" }, nouns: others })
        return out
    }
    // Menu data for the function picker: CascadeMenu categories
    // (`usualFirst`: in the order automations are usually about)
    function nounMenu(type, nounList, usualFirst) {
        var groupsFor = nounGroups(type, nounList), out = []
        if (usualFirst) groupsFor = Automations.ordered(groupsFor)
        for (var g = 0; g < groupsFor.length; g++) {
            var opts = []
            for (var i = 0; i < groupsFor[g].nouns.length; i++) {
                var n = groupsFor[g].nouns[i]
                opts.push({ value: n, text: nounMenuLabel(n, type, groupsFor.length > 1 ? groupsFor[g].cat : null) })
            }
            out.push({ text: groupsFor[g].cat.name, options: opts })
        }
        return out
    }

    function validActions(type, noun) {
        var td = typeDesc(type), nd = nounDesc(noun), list = []
        if (!td || !nd) return list
        var eff = td.actions & nd.actions
        for (var a = 0; a < 16; a++) if (eff & (1 << a)) list.push(a)
        return list
    }
    function defaultAction(type, noun) {
        var avail = validActions(type, noun)
        if (avail.length === 0) return 0
        var pref = []
        switch (type) {
        case typePot: pref = [actAdjust]; break
        case typeEncoder: pref = [actStep]; break
        case typeSwitch: pref = [actFollow]; break
        case typeLed: pref = [actIndEquals, actIndAbove]; break
        case typeLedPwm: pref = [actIndLevel, actIndAbove, actIndEquals]; break
        case typeButton: case typeIr: pref = [actToggle, actTrigger, actInc, actSet, actDec, actMomentary]; break
        }
        for (var i = 0; i < pref.length; i++) if (avail.indexOf(pref[i]) >= 0) return pref[i]
        return avail[0]
    }

    // Delays are allowed on an LED following a condition, and on aux outputs
    function delaysAllowed(type, action) {
        return isAuxType(type) || (isIndicatorType(type) && (action === actIndEquals || action === actIndAbove))
    }

    // Reset the operands for the binding's action and kind; channels and band stay
    function defaultOperands(binding) {
        var b = copy(binding)
        var nd = nounDesc(b.noun)
        var kind = nd ? nd.kind : kindBool
        var unit = nd ? nd.unit : unitDb
        b.value = 0; b.step = 0; b.rangeMin = 0; b.rangeMax = 0
        if (!delaysAllowed(b.type, b.action)) { b.onDelay = 0; b.offDelay = 0 }
        switch (b.action) {
        case actStep: case actInc: case actDec:
            if (kind === kindEnum) b.step = 1
            break
        case actSet: case actMomentary:
            if (kind === kindContinuous) b.value = nd.max
            else if (kind === kindBool) b.value = 1
            break
        case actIndEquals:
            if (kind === kindBool) b.value = 1
            break
        case actIndAbove:
            // A quarter of the way up the range (-45 dB on a -60..0 meter)
            if (kind === kindContinuous) {
                var lo = decodeValue(nd.min, unit), hi = decodeValue(nd.max, unit)
                b.value = encodeValue(lo + 0.25 * (hi - lo), unit)
            }
            break
        }
        if (b.noun === nounPageValue) { b.value = 0; b.step = 0; b.rangeMin = 0; b.rangeMax = 0 }
        return withPressRules(withChannelFlags(b))
    }

    // A remote button's operands for its action and kind; the learned code,
    // channels and band stay
    function defaultIrOperands(c) {
        var d = nounDesc(c.noun)
        var k = c.noun === nounPageValue ? 255 : (d ? d.kind : kindBool)
        c.value = 0; c.step = 0; c.flags = 0
        if ((c.action === actInc || c.action === actDec) && k === kindEnum) c.step = 1
        if (c.action === actSet || c.action === actMomentary) {
            if (k === kindContinuous) c.value = d.max
            else if (k === kindBool) c.value = 1
        }
        return withChannelFlags(c)
    }
    // A macro step's operands; only WRAP is legal on a step
    function defaultStepOperands(st) {
        var d = nounDesc(st.noun)
        var k = d ? d.kind : kindBool
        st.value = 0; st.step = 0
        if (!(k === kindEnum && (st.action === actInc || st.action === actDec))) st.flags &= ~flagWrap
        if (st.action === actSet) {
            if (k === kindContinuous) st.value = d.max
            else if (k === kindBool) st.value = 1
        }
        return withChannelFlags(st)
    }
    readonly property var stepNouns: {
        var mask = 0, list = []
        for (var i = 0; i < macroStepActions.length; i++) mask |= 1 << macroStepActions[i]
        for (var n = 0; n < nouns.length; n++)
            if (n !== nounMacro && n !== nounPageValue && nouns[n].bindable && (nouns[n].actions & mask) !== 0 && offered(n))
                list.push(n)
        return list
    }
    function stepActions(noun) {
        var d = nounDesc(noun)
        return d ? macroStepActions.filter(function (a) { return (d.actions & (1 << a)) !== 0 }) : []
    }
    function onFirstChannels(rec) {
        var t = retarget(null, rec.noun)
        rec.targets = t.targets
        rec.index = t.index
    }
    function newIrCommand() {
        var c = emptyIr()
        var vn = validNouns(typeIr)
        c.noun = vn.length > 0 ? vn[0] : nounUserVolume
        onFirstChannels(c)
        c.action = defaultAction(typeIr, c.noun)
        return defaultIrOperands(c)
    }
    function newStep() {
        var st = emptyStep()
        st.noun = stepNouns.length > 0 ? stepNouns[0] : nounUserMute
        onFirstChannels(st)
        var acts = stepActions(st.noun)
        st.action = acts.length > 0 ? acts[0] : actSet
        return defaultStepOperands(st)
    }

    // A record moved to another function, its channels kept where they fit:
    // {rec, dropped}. `mode` is "binding", "ir" or "step"
    function changedNoun(rec, noun, mode) {
        var r = copy(rec), t = retarget(rec, noun)
        r.noun = noun; r.targets = t.targets; r.index = t.index
        if (mode === "step") {
            var acts = stepActions(noun)
            if (acts.indexOf(r.action) < 0) r.action = acts.length > 0 ? acts[0] : actSet
            return { rec: defaultStepOperands(r), dropped: t.dropped }
        }
        var type = mode === "ir" ? typeIr : r.type
        if (validActions(type, noun).indexOf(r.action) < 0) r.action = defaultAction(type, noun)
        return { rec: mode === "ir" ? defaultIrOperands(r) : defaultOperands(r), dropped: t.dropped }
    }
    function withAction(binding, action) {
        var b = copy(binding)
        b.action = action
        return defaultOperands(b)
    }

    // A fresh binding of `type` in `slot`, with free pins chosen from the
    // device's answer for the slot and type (macOS makeBinding)
    function makeBinding(type, slot) {
        var b = emptyBinding()
        if (type === typeNone) return b
        b.type = type
        if (type === typeIr || isAuxType(type)) {
            var free = freePins(slot, type, 0)
            b.gpio0 = free.length > 0 ? free[0] : fallbackPin()
            return b
        }
        if (type === typeDisplay) {
            var pair = freeI2CPair(slot)
            b.gpio0 = pair.sda; b.gpio1 = pair.scl
            b.index = 6          // OLED 128x64 (SSD1306)
            b.value = 0          // the model's usual address
            return b
        }
        var vn = validNouns(type)
        b.noun = vn.length > 0 ? vn[0] : nounMasterVolume
        b.action = defaultAction(type, b.noun)
        onFirstChannels(b)
        var td = typeDesc(type)
        var twoPin = !!td && td.pins >= 2
        var pins = freePins(slot, type, 0), a = csAvail(slot, type)
        var valid = a && a.masks.length > 0 && a.masks[0][0] ? a.masks[0][0].valid : []
        b.gpio0 = pins.length > 0 ? pins[0] : valid.length > 0 ? valid[0] : fallbackPin()
        if (twoPin) {
            var second = freePins(slot, type, 1).filter(function (p) { return p !== b.gpio0 })
            b.gpio1 = second.length > 0 ? second[0] : (b.gpio0 === 0 ? 1 : 0)
        } else {
            b.gpio1 = 0xFF
        }
        return defaultOperands(b)
    }

    // ── Pins ──
    // Every pin rule (mux pairs, ADC pins, PWM slices, button sharing, the
    // I2C bus the control interface holds) is the device's: the rows come
    // from CS.BINDING_PIN_AVAIL for the slot and type
    function slotOwner(slot) { return "Control Surface " + (slot + 1) }
    function csAvail(slot, type) {
        var m = bridge.pinMap
        return m && m.cs ? m.cs["cs:" + slot + ":" + type] : undefined
    }
    // A pin to seed with when the device has not answered yet
    function fallbackPin() {
        var g = bridge.pinMap && bridge.pinMap.gpios ? bridge.pinMap.gpios : []
        return g.length > 0 ? g[0] : 0
    }
    // Free pins for a binding of `type` in `slot` and `role`, in pin order,
    // across groups
    function freePins(slot, type, role) {
        var a = csAvail(slot, type), out = []
        for (var g = 0; a && g < a.masks.length; g++) {
            var m = a.masks[g][role || 0]
            if (m) for (var i = 0; i < m.free.length; i++) if (out.indexOf(m.free[i]) < 0) out.push(m.free[i])
        }
        return out.sort(function (x, y) { return x - y })
    }
    // The first free SDA/SCL pair on one I2C bus
    function freeI2CPair(slot) {
        var a = csAvail(slot, typeDisplay)
        for (var g = 0; a && g < a.masks.length; g++) {
            var sda = a.masks[g][0] ? a.masks[g][0].free : [], scl = a.masks[g][1] ? a.masks[g][1].free : []
            if (sda.length > 0 && scl.length > 0) return { sda: sda[0], scl: scl[0] }
        }
        var f = fallbackPin()
        return { sda: f, scl: f + 1 }
    }
    // The group (I2C bus) of `pin` for `role` in the slot's display answer, or -1
    function displayGroup(slot, pin, role) {
        var a = csAvail(slot, typeDisplay)
        for (var g = 0; a && g < a.masks.length; g++)
            if (a.masks[g][role] && a.masks[g][role].valid.indexOf(pin) >= 0) return g
        return -1
    }
    // Picking a display pin on the other bus moves its partner there
    function withDisplayPin(b, slot, role, pin) {
        var nb = copy(b)
        if (role === 0) nb.gpio0 = pin; else nb.gpio1 = pin
        var g = displayGroup(slot, pin, role)
        var partner = role === 0 ? nb.gpio1 : nb.gpio0
        if (g >= 0 && displayGroup(slot, partner, 1 - role) !== g) {
            var a = csAvail(slot, typeDisplay), m = a.masks[g][1 - role]
            if (m && m.free.length > 0) { if (role === 0) nb.gpio1 = m.free[0]; else nb.gpio0 = m.free[0] }
        }
        return nb
    }

    // ── Wording ──
    function pinDetail(type) {
        switch (type) {
        case typePot: return "ADC-capable pin, wiper to the pin."
        case typeLed: case typeLedPwm: return "Output pin driving the LED."
        case typeIr: return "GPIO wired to the receiver module's OUT (VCC to 3V3, GND to GND)."
        case typeAuxOut: return "Output pin driving the relay or MOSFET input."
        case typeAuxPwm: return "PWM output pin driving the dimmer or fan input."
        default: return "Wired between this GPIO and GND."
        }
    }
    function invertTitle(type) {
        switch (type) {
        case typeLed: case typeLedPwm: return "Active-Low LED"
        case typePot: case typeEncoder: return "Pull-Down Wiring"
        case typeIr: return "Idle-Low Receiver"
        case typeAuxOut: case typeAuxPwm: return "Active-Low Output"
        default: return "Active-High Wiring"
        }
    }
    function invertDetail(type) {
        switch (type) {
        case typeLed: return "Drive the pin low to light the LED (LED wired to 3V3 through a resistor)."
        case typeLedPwm: return "Invert the PWM duty for an LED wired to 3V3 through a resistor."
        case typePot: case typeEncoder: return "Wire the common terminal to 3V3 instead of GND (internal pull-down)."
        case typeIr: return "The receiver idles low and pulls high on a mark; default is the usual idle-high, active-low module."
        case typeAuxOut: return "Drive the pin low to switch the load on, which is what most relay and opto-isolator boards expect."
        case typeAuxPwm: return "Invert the PWM duty for a driver that switches on when the pin goes low."
        default: return "Component wired to 3V3 with the internal pull-down; default is to GND with pull-up."
        }
    }

    function pressWord(b) {
        if (b.type !== typeButton) return "Press"
        return b.event === eventLong ? "Long-press" : b.event === eventDouble ? "Double-press" : "Press"
    }
    function targetSuffix(rec) {
        var nd = nounDesc(rec.noun)
        if (!isTargeted(nd)) return ""
        return " (" + channelSummary(rec.noun, rec.targets, rec.index) + (hasBand(nd) ? ", " + bandName(rec.index) : "") + ")"
    }
    function displayModelName(model) {
        switch (model) {
        case 1: return "LCD 16x2 (HD44780)"
        case 2: return "LCD 20x4 (HD44780)"
        case 3: return "Character OLED 16x2"
        case 4: return "Character OLED 20x2"
        case 5: return "Character OLED 20x4"
        case 6: return "OLED 128x64 (SSD1306)"
        case 7: return "OLED 128x32 (SSD1306)"
        case 8: return "OLED 128x64 (SH1106)"
        default: return "Model " + model
        }
    }
    function displayDefaultAddress(model) { return model === 1 || model === 2 ? 0x27 : 0x3C }
    function displayIsGraphic(model) { return model >= 6 }
    function hex(v, digits) { return ("00000000" + v.toString(16).toUpperCase()).slice(-digits) }
    function irProtocolName(p) {
        switch (p) {
        case 1: return "NEC"
        case 2: return "RC5"
        case 3: return "RC6"
        case 4: return "Generic"
        default: return "None"
        }
    }
    readonly property bool editGated: !!display.config && (display.config.flags & dcfgEditGated) !== 0

    function pageValuePhrase(b) {
        var press = pressWord(b)
        switch (b.action) {
        case actStep: return editGated ? "Turn to move through pages, or to adjust the shown value once editing is armed."
                                       : "Turn to adjust the shown value."
        case actInc: return editGated ? press + " for the next page, or to raise the shown value once editing is armed."
                                      : press + " to raise the shown value."
        case actDec: return editGated ? press + " for the previous page, or to lower the shown value once editing is armed."
                                      : press + " to lower the shown value."
        case actToggle: return editGated ? press + " to toggle the shown value, once editing is armed. Only acts on a page showing an on/off setting."
                                         : press + " to toggle the shown value. Only acts on a page showing an on/off setting."
        default: return ""
        }
    }
    function displayPagePhrase(b) {
        var press = pressWord(b)
        switch (b.action) {
        case actStep: return "Turn to move through the pages on screen."
        case actInc: return press + " to show the next page."
        case actDec: return press + " to show the previous page."
        case actSet: return press + " to show " + pageName(b.value) + "."
        case actIndEquals: return "Lights while " + pageName(b.value) + " is on screen."
        default: return ""
        }
    }
    function actionPhrase(b) {
        if (b.type === typeIr) return "Receives commands from an IR remote."
        if (isAuxType(b.type)) {
            var boots = (b.extras & auxBootSaved) ? "comes back as you left it"
                      : (b.extras & auxBootOn) ? "starts on" : "starts off"
            return (b.type === typeAuxPwm ? "Dimmable output" : "On/off output") + " on GPIO " + b.gpio0 + ", " + boots + "."
        }
        if (b.type === typeDisplay) {
            var addr = b.value === 0 ? displayDefaultAddress(b.index) : (b.value & 0xFF)
            return displayModelName(b.index) + " on I2C, address 0x" + hex(addr, 2) + "."
        }
        if (b.noun === nounPageValue) return pageValuePhrase(b)
        if (b.noun === nounDisplayPage) return displayPagePhrase(b)
        var noun = nounName(b.noun, b.type) + targetSuffix(b)
        var nd = nounDesc(b.noun), isEnum = !!nd && nd.kind === kindEnum
        var press = pressWord(b)
        switch (b.action) {
        case actAdjust: return "Turn to set " + noun + "."
        case actStep: return "Turn to step " + noun + "."
        case actInc: return isEnum ? press + " to select the next " + noun + "." : press + " to raise " + noun + "."
        case actDec: return isEnum ? press + " to select the previous " + noun + "." : press + " to lower " + noun + "."
        case actToggle: return press + " to toggle " + noun + "."
        case actSet: return press + " to set " + noun + "."
        case actMomentary: return "Hold to engage " + noun + "; releases when let go."
        case actFollow: return noun + " follows the switch position."
        // The noun name carries the verb for a trigger ("Clear Clipping")
        case actTrigger: {
            var cmd = btCommand(b.noun)
            return cmd ? press + " to send " + cmd + " to the Bluetooth device." : press + " to " + noun.toLowerCase() + "."
        }
        case actIndEquals: return "Lights to indicate " + noun + "."
        case actIndAbove: return "Lights when " + noun + " is above a level."
        case actIndLevel: return "Brightness follows " + noun + "."
        default: return ""
        }
    }
    function verbPhrase(b) {
        var phrase = actionPhrase(b)
        if (b.onDelay !== 0 || b.offDelay !== 0) {
            var parts = []
            if (b.onDelay !== 0) parts.push(fmtDelay(b.onDelay) + " on")
            if (b.offDelay !== 0) parts.push(fmtDelay(b.offDelay) + " off")
            phrase += " Delayed " + parts.join(", ") + "."
        }
        if (b.baseBright !== 0 && b.baseBright < ledBrightMax) phrase += " Up to " + b.baseBright + "% bright."
        return phrase
    }
    function irVerbPhrase(c) {
        if (c.noun === nounDisplayPage) {
            switch (c.action) {
            case actInc: return "Show the next page"
            case actDec: return "Show the previous page"
            case actSet: return "Show " + pageName(c.value)
            default: return "Show Page"
            }
        }
        if (c.noun === nounPageValue) {
            switch (c.action) {
            case actInc: return editGated ? "Next page, or value up when armed" : "Shown value up"
            case actDec: return editGated ? "Previous page, or value down when armed" : "Shown value down"
            case actToggle: return "Toggle the shown value (on/off pages only)"
            default: return "Browse/Adjust"
            }
        }
        var noun = nounName(c.noun, typeIr) + targetSuffix(c)
        var nd = nounDesc(c.noun), isEnum = !!nd && nd.kind === kindEnum
        switch (c.action) {
        case actInc: return (isEnum ? "Next " : "Raise ") + noun
        case actDec: return (isEnum ? "Previous " : "Lower ") + noun
        case actToggle: return "Toggle " + noun
        case actSet: return "Set " + noun
        case actMomentary: return "Hold " + noun
        default: return noun
        }
    }
    function macroStepSummary(st) {
        var noun = nounName(st.noun, typeButton)
        var target = targetSuffix(st)
        var wait = st.preDelay === 0 ? "" : "After " + fmtSeconds(st.preDelay / 100) + ", "
        var verb
        switch (st.action) {
        case actSet: verb = "set " + noun + target; break
        case actToggle: verb = "toggle " + noun + target; break
        case actInc: verb = "raise " + noun + target; break
        case actDec: verb = "lower " + noun + target; break
        case actTrigger: {
            var cmd = btCommand(st.noun)
            verb = cmd ? "send " + cmd + " to the Bluetooth device" : noun.toLowerCase()
            break
        }
        default: verb = noun
        }
        return wait === "" ? verb.charAt(0).toUpperCase() + verb.substring(1) : wait + verb
    }

    // ── Automations ──
    // An automation is a macro (its actions) plus the trigger with the same
    // number (what starts it, and what it checks)
    readonly property var watchNouns: {
        var list = []
        for (var n = 0; n < nouns.length; n++) if (nouns[n].watchable && offered(n)) list.push(n)
        return list
    }
    function newTerm(noun) {
        var t = retarget(null, noun)
        return Automations.newTerm(noun, nounDesc(noun), t.targets, t.index)
    }
    // "S/PDIF Format is DTS", "Input Signal Level is below -45.0 dB"
    function termSummary(t) {
        var nd = nounDesc(t.noun), kind = nd ? nd.kind : kindBool
        var name = nounName(t.noun, typeLed), where = targetSuffix(t)
        if (kind === kindBool) {
            // "Bluetooth Connected is Connected" says it twice
            var on = " " + boolLabel(t.noun, true)
            if (name.slice(-on.length) === on) name = name.slice(0, -on.length)
            return name + where + " is " + boolLabel(t.noun, Automations.boolState(t)).toLowerCase()
        }
        if (kind === kindEnum)
            return name + where + " is " + (t.op === Automations.OP_NE ? "not " : "") + enumValueLabel(t.noun, t.value)
        return name + where + " is " + (t.op === Automations.OP_LT ? "below" : "at least") + " " + fmtUnit(decodeValue(t.value, nd.unit), nd.unit)
    }

    function statusMessage(code) { return controlSurfaces.statusMessage(code) }
}

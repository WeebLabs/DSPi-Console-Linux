.pragma library

// Which channels a control surface record may name, and how they read on
// screen (macOS ControlSurfaceChannels.swift). Masks are in the noun's own
// target space, exactly as they go on the wire. A layout is {inputs, outputs,
// links: [{name, channels, settings, eqBands}], limiterGroups: [per output]};
// a noun is {targetKind, targetCount, ...} (core/src/cs.rs).

var TARGET_NONE = 0, TARGET_INPUT = 1, TARGET_OUTPUT = 2, TARGET_DSP = 3, TARGET_BAND = 4, TARGET_AUX = 5

var PEQ_BANDS = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]
var CROSSOVER_BANDS = [20, 21, 22, 23]

// Longest list of names a closed picker shows whole; beyond it, a count
var SUMMARY_LIMIT = 28

// Nouns with rules of their own
var PREAMP = 16, OUTPUT_GAIN = 17, OUTPUT_MUTE = 18, FILTER_FREQ = 20, FILTER_BYPASS = 24, OUTPUT_DELAY = 47
var AUX_LEVEL = 69, LIMITER = 74, LIMITER_RELEASE = 76
var UNTITLED = [92, 93, 94]             // Now Playing, Track, Wi-Fi Status

// The settings a channel link shares (LINK_S_*)
var LINK_EQ = 1, LINK_CROSSOVER = 2, LINK_GAIN = 4, LINK_MUTE = 8, LINK_DELAY = 16

function list(mask) {
    var out = []
    for (var i = 0; i < 16; i++) if ((mask >> i) & 1) out.push(i)
    return out
}
function maskOf(targets) {
    return targets.reduce(function (m, t) { return t >= 0 && t < 16 ? m | (1 << t) : m }, 0)
}
function count(mask) { return list(mask).length }

function isTargeted(nd) { return !!nd && nd.targetKind !== TARGET_NONE && nd.targetCount > 0 }
function hasBand(nd) { return !!nd && nd.targetKind === TARGET_BAND }
function isAux(nd) { return !!nd && nd.targetKind === TARGET_AUX }

// Targets this device has for a noun, never more than the mask can hold
function targetCount(layout, nd) {
    if (!isTargeted(nd)) return 0
    var n = Math.min(nd.targetCount, 16)
    switch (nd.targetKind) {
    case TARGET_INPUT: return Math.min(n, layout.inputs)
    case TARGET_OUTPUT: return Math.min(n, layout.outputs)
    case TARGET_AUX: return n
    default: return Math.min(n, layout.inputs + layout.outputs)
    }
}
function targets(layout, nd) {
    var out = []
    for (var t = 0; t < targetCount(layout, nd); t++) out.push(t)
    return out
}

// ── Validity ──

// PEQ bands fit every channel; crossover bands only outputs, and only for
// filter frequency and bypass
function bandValid(layout, noun, band, dspChannel) {
    if (PEQ_BANDS.indexOf(band) >= 0) return true
    return CROSSOVER_BANDS.indexOf(band) >= 0 && dspChannel >= layout.inputs
        && (noun === FILTER_FREQ || noun === FILTER_BYPASS)
}
// Targets the picker offers. `band` matters only to a filter noun
function choices(layout, nd, noun, band) {
    return targets(layout, nd).filter(function (t) { return !hasBand(nd) || bandValid(layout, noun, band, t) })
}
// Bands valid on every selected channel, so choosing one never drops any.
// With nothing selected, every band some channel could take
function bands(layout, nd, noun, mask) {
    if (!hasBand(nd)) return []
    var selected = list(mask), all = PEQ_BANDS.concat(CROSSOVER_BANDS)
    function fits(band) { return function (t) { return bandValid(layout, noun, band, t) } }
    if (selected.length === 0) return all.filter(function (b) { return targets(layout, nd).some(fits(b)) })
    return all.filter(function (b) { return selected.every(fits(b)) })
}
// Why a record with these targets would be refused, or ""
function problem(layout, nd, noun, band, mask) {
    if (!isTargeted(nd)) return ""
    if (mask === 0) return isAux(nd) ? "Choose an auxiliary output" : "Choose at least one channel"
    if (isAux(nd) && count(mask) > 1) return "Choose a single auxiliary output"
    return (mask & ~maskOf(choices(layout, nd, noun, band))) === 0 ? "" : "A selected channel does not fit this function"
}
// True when a selected input is what keeps the crossover bands off the list
function inputsHideCrossover(layout, nd, noun, mask) {
    return hasBand(nd) && bandValid(layout, noun, CROSSOVER_BANDS[0], layout.inputs)
        && list(mask).some(function (t) { return t < layout.inputs })
}

// ── Linked channels ──

// The channel-link setting a function changes, or 0
function linkSetting(noun, band) {
    if (noun === PREAMP || noun === OUTPUT_GAIN) return LINK_GAIN
    if (noun === OUTPUT_MUTE) return LINK_MUTE
    if (noun === OUTPUT_DELAY) return LINK_DELAY
    if (noun >= FILTER_FREQ && noun <= FILTER_BYPASS) return CROSSOVER_BANDS.indexOf(band) >= 0 ? LINK_CROSSOVER : LINK_EQ
    return 0
}
// The targets that share what this function changes, two or more to a group:
// [{targets, name}]
function linked(layout, nd, noun, band) {
    var offered = maskOf(choices(layout, nd, noun, band)), groups = []
    var setting = linkSetting(noun, band)
    if (setting !== 0) {
        // Targets that number outputs from zero sit below the DSP channels
        // by the input count
        var shift = nd.targetKind === TARGET_OUTPUT ? layout.inputs : 0
        groups = (layout.links || []).filter(function (l) {
            return (l.settings & setting) !== 0 && (setting !== LINK_EQ || ((l.eqBands >> band) & 1) !== 0)
        }).map(function (l) { return { targets: (l.channels >> shift) & offered, name: l.name || "" } })
    } else if (noun >= LIMITER && noun <= LIMITER_RELEASE) {
        for (var g = 1; g <= 4; g++) {
            var outs = []
            for (var o = 0; o < (layout.limiterGroups || []).length; o++) if (layout.limiterGroups[o] === g) outs.push(o)
            groups.push({ targets: maskOf(outs) & offered, name: "Limiter Group " + g })
        }
    }
    return groups.filter(function (g) { return count(g.targets) > 1 })
}
// `mask` with the rest of every group it touches: the channels that move
function moved(layout, nd, noun, band, mask) {
    return linked(layout, nd, noun, band).reduce(function (m, g) { return (g.targets & mask) !== 0 ? m | g.targets : m }, mask)
}
// Everything selected is one link
function isOneLink(layout, nd, noun, band, mask) {
    return mask !== 0 && linked(layout, nd, noun, band).some(function (g) { return (mask & ~g.targets) === 0 })
}

// ── Changing the function ──

// The selection after a function change: {targets, band, dropped}. What still
// fits stays, with a band that fits it; `dropped` holds old targets. `old` is
// null for a new record
function retarget(layout, mask, band, old, nd, noun) {
    var kept = 0, dropped = []
    if (isTargeted(old)) {
        list(mask).forEach(function (t) {
            var to = -1
            if (isAux(old) || isAux(nd)) to = isAux(old) && isAux(nd) ? t : -1
            else {
                var ch = old.targetKind === TARGET_OUTPUT ? t + layout.inputs : t
                to = nd.targetKind === TARGET_OUTPUT ? ch - layout.inputs : ch
            }
            if (to >= 0 && to < targetCount(layout, nd)) kept |= 1 << to; else dropped.push(t)
        })
    }
    if (!isTargeted(nd)) return { targets: 0, band: 0, dropped: [] }
    // A control new to channels starts on the first one, like every other
    // field's default
    if (kept === 0 && dropped.length === 0 && !isTargeted(old) && targetCount(layout, nd) > 0)
        kept = moved(layout, nd, noun, 0, 1)
    if (!hasBand(nd)) return { targets: kept, band: 0, dropped: dropped }
    var fit = bands(layout, nd, noun, kept)
    return { targets: kept, band: fit.indexOf(band) >= 0 ? band : fit.length > 0 ? fit[0] : 0, dropped: dropped }
}

// ── Text ──

// Short text for a closed picker and for summaries: names while they fit,
// "All Outputs" for a whole set, else a count (collapsedNames has the list).
// Linked channels read as their link
function summary(layout, nd, noun, band, selected, name) {
    var mask = moved(layout, nd, noun, band, selected), ts = list(mask)
    if (isAux(nd)) return ts.length === 0 ? "No Auxiliary Output" : ts.map(name).join(", ")
    if (ts.length === 0) return "No Channels"
    if (ts.length > 1) {
        var all = targets(layout, nd)
        if (mask === maskOf(all))
            return nd.targetKind === TARGET_INPUT ? "All Inputs" : nd.targetKind === TARGET_OUTPUT ? "All Outputs" : "All Channels"
        if (nd.targetKind !== TARGET_INPUT && nd.targetKind !== TARGET_OUTPUT) {
            if (mask === maskOf(all.filter(function (t) { return t < layout.inputs }))) return "All Inputs"
            if (mask === maskOf(all.filter(function (t) { return t >= layout.inputs }))) return "All Outputs"
        }
    }
    var groups = linked(layout, nd, noun, band).filter(function (g) { return g.name !== "" && (g.targets & mask) !== 0 })
    var items = []
    ts.forEach(function (t) {
        var g = groups.filter(function (g) { return ((g.targets >> t) & 1) !== 0 })[0]
        if (!g) items.push(name(t))
        else if (list(g.targets)[0] === t) items.push(g.name)
    })
    var names = items.join(", ")
    return items.length === 1 || (items.length <= 3 && names.length <= SUMMARY_LIMIT) ? names : ts.length + " Channels"
}
// The channel names when `summary` shows a count or a link's name instead, else ""
function collapsedNames(layout, nd, noun, band, selected, name) {
    var ts = list(moved(layout, nd, noun, band, selected)), names = ts.map(name).join(", ")
    var short = summary(layout, nd, noun, band, selected, name)
    return isAux(nd) || ts.length === 0 || short === names || short.indexOf("All ") === 0 ? "" : names
}

// ── The checklist ──

// The picker's sections, a stereo pair to a row and a link as one row where
// its first channel would be: [{title, channels, rows: [{channels} | {link}]}]
function sections(layout, nd, noun, band) {
    var all = choices(layout, nd, noun, band), groups = linked(layout, nd, noun, band), out = []
    function add(title, channels) {
        if (channels.length === 0) return
        var rows = []
        channels.forEach(function (ch) {
            var link = groups.filter(function (g) { return ((g.targets >> ch) & 1) !== 0 })[0]
            var pair = rows.filter(function (r) { return !r.link && r.channels[0] >> 1 === ch >> 1 })[0]
            if (link) { if (list(link.targets)[0] === ch) rows.push({ channels: [ch], link: link }) }
            else if (pair) pair.channels.push(ch)
            else rows.push({ channels: [ch], link: null })
        })
        out.push({ title: title, channels: channels, rows: rows })
    }
    if (nd.targetKind === TARGET_INPUT) add("Inputs", all)
    else if (nd.targetKind === TARGET_OUTPUT) add("Outputs", all)
    else {
        add("Inputs", all.filter(function (t) { return t < layout.inputs }))
        add("Outputs", all.filter(function (t) { return t >= layout.inputs }))
    }
    return out
}

// ── Automatic page labels ──

// False for the text pages whose own content fills the title row
function drawsTitle(noun) { return UNTITLED.indexOf(noun) < 0 }

// The title a display draws for a page without a label (the firmware's
// disp_format_label). `base` is the noun's short name, `columns` the panel's
// row width: a list too long for it becomes a count
function pageLabel(layout, nd, page, base, columns, auxName) {
    var ts = list(page.targets)
    if (!isTargeted(nd) || ts.length === 0) return base
    var first = ts[0]
    if (isAux(nd)) return (auxName(first) || base + " " + (first + 1)) + (page.noun === AUX_LEVEL ? " Level" : "")
    var x = CROSSOVER_BANDS[0]
    var band = !hasBand(nd) ? "" : page.index >= x ? "X" + (page.index - x + 1) + " " : "B" + (page.index + 1) + " "
    // DSP channels are named as the inputs or outputs they are; a mixed set
    // is counted
    var dsp = nd.targetKind !== TARGET_INPUT && nd.targetKind !== TARGET_OUTPUT
    var isOut = dsp ? first >= layout.inputs : nd.targetKind === TARGET_OUTPUT
    var offset = dsp && isOut ? layout.inputs : 0, total = targetCount(layout, nd), prefix = isOut ? "Out" : "In"
    var side = !dsp ? total : isOut ? total - layout.inputs : Math.min(layout.inputs, total)
    var last = ts[ts.length - 1], n = ts.length, channels
    if (dsp && n > 1 && n === total) channels = "All Ch"
    else if (dsp && !isOut && last >= layout.inputs) channels = n + " ch"
    else if (n > 1 && n === side) channels = "All " + prefix
    else if (n > 2 && last - first === n - 1) channels = prefix + (first - offset + 1) + "-" + (last - offset + 1)
    else channels = prefix + ts.map(function (t) { return t - offset + 1 }).join(",")
    var label = channels + " " + band + base
    return n > 1 && label.length > columns ? n + " ch " + band + base : label
}
// Text columns of a display model's title row
function displayColumns(model) {
    return model === 1 || model === 3 ? 16 : model === 2 || model === 4 || model === 5 ? 20 : 21
}

.pragma library

// The editing rules of an automation's trigger (macOS CsAutoTrigger). A
// trigger is {flags, holdOff, release, events: [], conditions: []}, a term
// {noun, op, flags, index, targets, value} (core/src/cs/automation.rs). Every
// function here returns a new record.

var ENABLED = 1, GATE_MANUAL = 2, FIRE_AT_BOOT = 4, ALL_EVENTS = 8
var OP_EQ = 1, OP_NE = 2, OP_GE = 3, OP_LT = 4
var REQUIRE_ALL = 0x80
var MAX_TERMS = 3                       // of events, and of conditions
var HOLD_OFF_DEFAULT = 50               // 10 ms units
var RELEASE_DEFAULT = 2                 // seconds; stored as 0
// Categories automations are usually about, offered first
var FIRST_CATEGORIES = ["Status", "Device", "Bluetooth", "Wi-Fi", "AirPlay", "Volume & Mute"]

function empty() { return { flags: 0, holdOff: 0, release: 0, events: [], conditions: [] } }
function copy(t) { return JSON.parse(JSON.stringify(t)) }

var TERM_KEYS = ["noun", "op", "flags", "index", "targets", "value"]
function sameTerms(a, b) {
    return a.length === b.length && a.every(function (t, i) {
        return TERM_KEYS.every(function (k) { return t[k] === b[i][k] })
    })
}
function same(a, b) {
    if (!a || !b) return a === b
    return a.flags === b.flags && a.holdOff === b.holdOff && a.release === b.release
        && sameTerms(a.events, b.events) && sameTerms(a.conditions, b.conditions)
}
function configured(t) { return !!t && !same(t, empty()) }
function enabled(t) { return !!t && (t.flags & ENABLED) !== 0 }

// Nothing starts this automation and manual runs ignore the conditions
function conditionsUnused(t) { return t.conditions.length > 0 && (t.flags & (ENABLED | GATE_MANUAL)) === 0 }

// The state an on/off term waits for. "Is not On" and "is Off" are one test
function boolState(term) { return (term.op === OP_NE) !== (term.value !== 0) }

// The device refuses "every channel" on a term with only one
function sanitized(term) {
    var t = copy(term)
    if ((t.targets & (t.targets - 1)) === 0) t.flags &= ~REQUIRE_ALL
    return t
}

function withFlag(t, flag, on) {
    var r = copy(t)
    r.flags = on ? r.flags | flag : r.flags & ~flag
    return r
}
function withTerm(t, part, i, term) {
    var r = copy(t)
    r[part][i] = sanitized(term)
    return r
}
// The first event brings the defaults, and a condition with nothing to start
// the automation applies to manual runs
function added(t, part, term) {
    if (t[part].length >= MAX_TERMS) return t
    var r = copy(t)
    if (part === "events" && r.events.length === 0) {
        r.flags |= ENABLED | FIRE_AT_BOOT
        r.holdOff = HOLD_OFF_DEFAULT
    }
    if (part === "conditions" && r.conditions.length === 0 && r.events.length === 0) r.flags |= GATE_MANUAL
    r[part].push(sanitized(term))
    return r
}
// Settings that lose their meaning go with a term, so an emptied trigger is
// the all-zero record again
function removed(t, part, i) {
    var r = copy(t)
    r[part].splice(i, 1)
    if (r.events.length < 2) r.flags &= ~ALL_EVENTS
    if (r.events.length === 0) {
        r.flags &= ~(ENABLED | FIRE_AT_BOOT)
        r.holdOff = 0
        r.release = 0
    }
    if (r.conditions.length === 0) r.flags &= ~GATE_MANUAL
    return r
}

function encodeTime(seconds) { return Math.max(0, Math.min(65535, Math.round(seconds * 100))) }
// The release in effect, in seconds. Raw 0 means the default, so no other
// entry may land on it
function releaseSeconds(t) { return t.release === 0 ? RELEASE_DEFAULT : t.release / 100 }
function withRelease(t, seconds) {
    var r = copy(t)
    r.release = seconds === RELEASE_DEFAULT ? 0 : Math.max(1, encodeTime(seconds))
    return r
}

// A valid term for a function: on, the first selection, or a quarter of the
// way up its range
function newTerm(noun, nd, targets, index) {
    var t = { noun: noun, op: OP_EQ, flags: 0, index: index || 0, targets: targets || 0, value: 0 }
    var kind = nd ? nd.kind : 1
    if (kind === 1) t.value = 1
    else if (kind === 0) { t.op = OP_GE; t.value = nd.min + Math.trunc((nd.max - nd.min) / 4) }
    return t
}

// Function groups ([{cat, nouns}]) with the usual ones first
function ordered(groups) {
    function rank(g) { var i = FIRST_CATEGORIES.indexOf(g.cat.name); return i < 0 ? FIRST_CATEGORIES.length : i }
    return groups.map(function (g, i) { return { g: g, i: i } })
        .sort(function (a, b) { return rank(a.g) - rank(b.g) || a.i - b.i })
        .map(function (e) { return e.g })
}

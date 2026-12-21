.pragma library

// Upmixer v2 presentation and layouts, shared by the Stereo Upmixer window
// and the Matrix Mixer's UPMIX marks (macOS UpmixerView.swift / UpmixGen /
// UpmixTemplate, DSPViewModel.upmixClaims).
//
// A profile is the bridge's upmixProfiles entry:
// { params: [18 by UPMIX_PARAM_*], routes: [7 x { mask, trimDb, invert }] }

// Parameter ids (core UPMIX_PARAM_*)
var P_ENABLED = 0, P_CENTER_MODE = 1, P_SURROUND_MODE = 2, P_STRENGTH = 3, P_WIDTH = 4,
    P_THRESHOLD = 5, P_ATTACK = 6, P_RELEASE = 7, P_DET_HPF = 8, P_SUR_DELAY = 9,
    P_SUR_HPF = 10, P_SUR_LPF = 11, P_DECORR = 12, P_PRESENCE = 13,
    P_SOURCE_A = 14, P_SOURCE_B = 15, P_COUNTS = 16, P_BACK_OFFSET = 17

// Centre: 0 passive (Sinner), 1 adaptive (Logician), 2 off.
// Surround: 0 off, 1 passive, 2 adaptive.
var CENTER_PASSIVE = 0, CENTER_ADAPTIVE = 1, CENTER_OFF = 2
var SURROUND_OFF = 0, SURROUND_PASSIVE = 1, SURROUND_ADAPTIVE = 2

var GEN_A = 0, GEN_B = 1, GEN_C = 2, GEN_SA = 3, GEN_SB = 4, GEN_BA = 5, GEN_BB = 6
var NUM_GEN = 7

var names = ["Front A", "Front B", "Centre", "Side A", "Side B", "Back A", "Back B"]
var colors = ["#529eff", "#f7616b", "#42d185", "#a880ff", "#f275cc", "#ffa342", "#fad147"]
// Degrees clockwise from straight ahead
var angles = [-30, 30, 0, -100, 100, -145, 145]

function help(g) {
    switch (g) {
    case GEN_A: return "Source A with the centre taken out (or left in, by Centre Width)."
    case GEN_B: return "Source B with the centre taken out (or left in, by Centre Width)."
    case GEN_C: return "What A and B have in common: voices and anything panned to the middle. It can reach +3 dBFS, so -3 dB is a safe trim."
    case GEN_SA: return "Ambience for the A side: the difference signal, delayed, band-limited and decorrelated."
    case GEN_SB: return "Ambience for the B side."
    case GEN_BA: return "A later tap of the ambience for a rear speaker on the A side. Runs only while routed."
    default: return "A later tap of the ambience for a rear speaker on the B side. Runs only while routed."
    }
}

function param(p, id) { return p && p.params ? Number(p.params[id]) : 0 }
function enabled(p) { return param(p, P_ENABLED) > 0 }
function counts(p) { return Math.round(param(p, P_COUNTS)) }
function routeMask(p, g) { return p && p.routes && p.routes[g] ? p.routes[g].mask : 0 }

function routedMask(p) {
    var m = 0
    for (var g = 0; g < NUM_GEN; g++) m |= routeMask(p, g)
    return m
}

// Whether generated channel g is silent because its engine is off
function silent(g, p) {
    return (g === GEN_C && Math.round(param(p, P_CENTER_MODE)) === CENTER_OFF)
        || (g >= GEN_SA && Math.round(param(p, P_SURROUND_MODE)) === SURROUND_OFF)
}

// "2/6 ch", or "none" (PresetSnapshot.upmixCountsText)
function countsText(m) {
    var s = []
    for (var k = 0; k < 4; k++) if (m & (1 << k)) s.push(String(2 * (k + 1)))
    return s.length === 0 ? "none" : s.join("/") + " ch"
}

function serves(p, inputCount) {
    if (inputCount < 2 || inputCount > 8 || inputCount % 2 !== 0) return false
    return (counts(p) & (1 << (inputCount / 2 - 1))) !== 0
}

// The profile the device runs for this many input channels, or -1: the
// lowest enabled one serving the count, if it routes something and both its
// sources are in the input.
function runningProfile(profiles, inputCount) {
    if (!profiles) return -1
    for (var i = 0; i < profiles.length; i++) {
        var p = profiles[i]
        if (!enabled(p) || !serves(p, inputCount)) continue
        if (routedMask(p) === 0 || param(p, P_SOURCE_A) >= inputCount || param(p, P_SOURCE_B) >= inputCount) return -1
        return i
    }
    return -1
}

// Generated channels of the running profile that take `output` in place of
// matrix row `row` (one of the profile's sources) while the upmixer runs
function claims(profiles, inputCount, row, output) {
    var r = runningProfile(profiles, inputCount)
    if (r < 0) return []
    var p = profiles[r]
    if (row !== Math.round(param(p, P_SOURCE_A)) && row !== Math.round(param(p, P_SOURCE_B))) return []
    var gens = []
    for (var g = 0; g < NUM_GEN; g++) if (routeMask(p, g) & (1 << output)) gens.push(g)
    return gens
}

function claimText(gens) {
    return gens.map(function (g) { return names[g] }).join(" + ")
}

// Trims are stored in 0.5 dB steps, -40 to +6 dB
function snapTrim(db) { return Math.max(-40, Math.min(6, Math.round(db * 2) / 2)) }

function copyProfile(p) {
    var params = [], routes = []
    for (var i = 0; i < 18; i++) params.push(p && p.params ? Number(p.params[i]) : 0)
    for (var g = 0; g < NUM_GEN; g++) {
        var r = p && p.routes && p.routes[g] ? p.routes[g] : { mask: 0, trimDb: 0, invert: false }
        routes.push({ mask: r.mask, trimDb: r.trimDb, invert: r.invert === true })
    }
    return { params: params, routes: routes }
}

// ── Layouts (v2 spec §9) ──
// Output numbers follow the common 8-channel order (L R C LFE Ls Rs Lb Rb).

function route(outputs, trim) {
    var m = 0
    for (var i = 0; i < outputs.length; i++) m |= 1 << outputs[i]
    return { mask: m, trimDb: snapTrim(trim || 0), invert: false }
}

// Starts from the profile's own tuning and sets what the use case needs
function base(p, centre, surround) {
    var q = copyProfile(p)
    q.params[P_ENABLED] = 1
    q.params[P_SOURCE_A] = 0
    q.params[P_SOURCE_B] = 1
    q.params[P_COUNTS] = 0x01
    q.params[P_CENTER_MODE] = centre
    q.params[P_SURROUND_MODE] = surround
    for (var g = 0; g < NUM_GEN; g++) q.routes[g] = { mask: 0, trimDb: 0, invert: false }
    return q
}

var templates = [
    { name: "3.0", detail: "Left, centre and right: fronts on outputs 1-2, centre on output 3. Stereo input only.",
      build: function (p) {
          var q = base(p, CENTER_ADAPTIVE, SURROUND_OFF)
          q.routes[GEN_A] = route([0]); q.routes[GEN_B] = route([1])
          q.routes[GEN_C] = route([2], -3)
          return q
      } },
    { name: "5.0", detail: "Adds side ambience on outputs 5-6. Keep the sub on the matrix (L+R) on output 4.",
      build: function (p) {
          var q = base(p, CENTER_ADAPTIVE, SURROUND_ADAPTIVE)
          q.routes[GEN_A] = route([0]); q.routes[GEN_B] = route([1])
          q.routes[GEN_C] = route([2], -3)
          q.routes[GEN_SA] = route([4]); q.routes[GEN_SB] = route([5])
          return q
      } },
    { name: "7.0", detail: "Adds back ambience on outputs 7-8. More back distance comes from those outputs' delay.",
      build: function (p) {
          var q = base(p, CENTER_ADAPTIVE, SURROUND_ADAPTIVE)
          q.routes[GEN_A] = route([0]); q.routes[GEN_B] = route([1])
          q.routes[GEN_C] = route([2], -3)
          q.routes[GEN_SA] = route([4]); q.routes[GEN_SB] = route([5])
          q.routes[GEN_BA] = route([6]); q.routes[GEN_BB] = route([7])
          return q
      } },
    { name: "5.1 to 7.1", detail: "Works on the surround pair (inputs 5-6) of a 6 or 8-channel stream: sides on outputs 5-6, a back centre on outputs 7-8.",
      build: function (p) {
          var q = base(p, CENTER_ADAPTIVE, SURROUND_OFF)
          q.params[P_SOURCE_A] = 4; q.params[P_SOURCE_B] = 5
          q.params[P_COUNTS] = 0x0C
          q.routes[GEN_A] = route([4]); q.routes[GEN_B] = route([5])
          q.routes[GEN_C] = route([6, 7], -3)
          return q
      } },
    { name: "Centre Fill", detail: "The extracted centre alone on output 3, for a fill or centre-only speaker. Fronts stay on the matrix.",
      build: function (p) {
          var q = base(p, CENTER_ADAPTIVE, SURROUND_OFF)
          q.params[P_WIDTH] = 100
          q.routes[GEN_C] = route([2], -3)
          return q
      } },
    { name: "Dialogue", detail: "Fronts on outputs 1-2 with the centre added back underneath and a presence lift, so voices come forward.",
      build: function (p) {
          var q = base(p, CENTER_ADAPTIVE, SURROUND_OFF)
          q.params[P_WIDTH] = 100
          q.params[P_PRESENCE] = 3
          q.routes[GEN_A] = route([0]); q.routes[GEN_B] = route([1])
          q.routes[GEN_C] = route([0, 1], -9)
          return q
      } },
    { name: "Vocal Cut", detail: "Removes the centre from outputs 1-2 and discards it (karaoke-style).",
      build: function (p) {
          var q = base(p, CENTER_ADAPTIVE, SURROUND_OFF)
          q.params[P_WIDTH] = 0
          q.params[P_STRENGTH] = 100
          q.routes[GEN_A] = route([0]); q.routes[GEN_B] = route([1])
          return q
      } }
]

function sameRoute(a, b) {
    return a.mask === b.mask && Math.round(a.trimDb * 2) === Math.round(b.trimDb * 2) && (a.invert === true) === (b.invert === true)
}

// True when p is layout t: same sources, engines and routes. The tuning is
// free, so moving a slider keeps the layout selected.
function matches(t, p) {
    if (!p || !p.params) return false
    var q = t.build(p)
    for (var g = 0; g < NUM_GEN; g++) if (!sameRoute(q.routes[g], copyProfile(p).routes[g])) return false
    var ids = [P_SOURCE_A, P_SOURCE_B, P_CENTER_MODE, P_SURROUND_MODE]
    for (var i = 0; i < ids.length; i++) if (Math.round(q.params[ids[i]]) !== Math.round(param(p, ids[i]))) return false
    return true
}

function currentTemplate(p) {
    for (var i = 0; i < templates.length; i++) if (matches(templates[i], p)) return i
    return -1
}

// The generated channels a layout routes, for its card icon
function routedChannels(t) {
    var q = t.build(null), list = []
    for (var g = 0; g < NUM_GEN; g++) list.push(q.routes[g].mask !== 0)
    return list
}

// Live level 0 (-50 dBFS or below) to 1 (0 dBFS)
function level(peak) {
    return Math.min(1, Math.max(0, (20 * Math.log(Math.max(peak, 1e-5)) / Math.LN10 + 50) / 50))
}

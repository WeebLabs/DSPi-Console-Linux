.pragma library
// The firmware's own checks of a control surface record, line by line
// (control_surfaces.c cs_validate, cs_validate_ir_cmd, cs_validate_macro_step,
// control_surfaces_nouns.c cs_noun_validate_targets, cs_automation.c
// validate_term and validate_trigger; firmware 1.1.7-beta4). Pins are the
// device's to judge and are not checked. Each returns "" or what is refused.
var ADJUST = 0, STEP = 1, INC = 2, DEC = 3, TOGGLE = 4, SET = 5, FOLLOW = 6, TRIGGER = 7, EQUALS = 8, MOMENTARY = 9, ABOVE = 10, LEVEL = 11
var INVERT = 1, REVERSE = 2, WRAP = 4, ACCEL = 8, REPEAT = 0x10, MATCH_ABS = 0x40, REQUIRE_ALL = 0x80
var FLAG_MASK = INVERT | REVERSE | WRAP | ACCEL | REPEAT | MATCH_ABS | REQUIRE_ALL
var BUTTON = 1, ENCODER = 4, LED = 5, LED_PWM = 6, IR = 7
var CONTINUOUS = 0, BOOL = 1, ENUM = 2

function multi(t) { return (t & (t - 1)) !== 0 }
function bit(mask, a) { return (mask & (1 << a)) !== 0 }

function targetCh(noun, nd, ch, index, dev) {
    switch (nd.targetKind) {
    case 1: case 2: case 3:
        return ch >= nd.targetCount || index !== 0 ? "target" : ""
    case 5: {
        if (ch >= nd.targetCount || index !== 0) return "target"
        var t = dev.slotType(ch)
        return (noun === 69 ? t === 10 : t === 9 || t === 10) ? "" : "aux"
    }
    case 4: {
        if (ch >= nd.targetCount) return "target"
        var peq = index < 10, xover = index >= 20 && index < 24 && ch >= dev.inputs
        return peq || ((noun === 20 || noun === 24) && xover) ? "" : "target"
    }
    }
    return "target"
}
function targets(noun, nd, mask, index, dev) {
    if (nd.targetKind === 0) return mask === 0 && index === 0 ? "" : "target"
    if (mask === 0) return "target"
    if (nd.targetKind === 5 && multi(mask)) return "target"
    for (var c = 0; c < 16; c++) {
        if (!bit(mask, c)) continue
        var r = targetCh(noun, nd, c, index, dev)
        if (r !== "") return r
    }
    return ""
}
function multiFlags(flags, action, mask, nd) {
    if (flags & ~FLAG_MASK & 0xFF) return "flags"
    if ((flags & (MATCH_ABS | REQUIRE_ALL)) && !multi(mask)) return "flags need several channels"
    if ((flags & MATCH_ABS) && (action !== ADJUST || nd.kind !== CONTINUOUS)) return "match"
    if ((flags & REQUIRE_ALL) && action !== EQUALS && action !== ABOVE) return "require all"
    return ""
}
function values(b, nd) {
    var a = b.action
    if (nd.kind === CONTINUOUS) {
        if ((a === SET || a === ABOVE) && (b.value < nd.min || b.value > nd.max)) return "value"
        if (b.step < 0) return "step"
        if ((a === ADJUST || a === LEVEL) && (b.rangeMin || b.rangeMax)
            && (b.rangeMin >= b.rangeMax || b.rangeMin < nd.min || b.rangeMax > nd.max)) return "range"
    } else if (nd.kind === BOOL) {
        if ((a === SET || a === EQUALS || a === MOMENTARY) && (b.value < 0 || b.value > 1)) return "value"
    } else if (nd.kind === ENUM) {
        if ((a === SET || a === EQUALS) && (b.value < 0 || b.value >= nd.enumCount)) return "value"
    }
    return ""
}
// A control with a function of its own
function binding(b, slot, dev) {
    var td = dev.types[b.type], nd = dev.nouns[b.noun], r
    if (!td) return "type"
    if (!nd) return "noun"
    if ((r = multiFlags(b.flags, b.action, b.targets, nd)) !== "") return r
    if (b.extras !== 0) return "extras"
    if (b.baseBright > 100 || (b.baseBright !== 0 && b.type !== LED_PWM)) return "brightness"
    if ((b.onDelay || b.offDelay) && !((b.type === LED || b.type === LED_PWM) && (b.action === EQUALS || b.action === ABOVE))) return "delay"
    if (!bit(td.actions, b.action) || !bit(nd.actions, b.action)) return "action"
    if (b.type === BUTTON) {
        if (b.event > 2) return "event"
        if ((b.action === MOMENTARY || (b.flags & REPEAT)) && b.event !== 0) return "event"
    } else if (b.event !== 0) return "event"
    if ((b.flags & REPEAT) && (b.type !== BUTTON || (b.action !== INC && b.action !== DEC))) return "repeat"
    if ((b.flags & ACCEL) && b.type !== ENCODER) return "acceleration"
    if ((r = targets(b.noun, nd, b.targets, b.index, dev)) !== "") return r
    if (nd.targetKind === 5 && b.targets === 1 << slot) return "its own slot"
    if ((r = values(b, nd)) !== "") return r
    if (b.noun === dev.pageValue && (b.value || b.step || b.rangeMin || b.rangeMax)) return "page value"
    return ""
}
function irCommand(c, dev) {
    var nd = dev.nouns[c.noun]
    if (!nd) return "noun"
    if (c.flags & ~(WRAP | REPEAT)) return "flags"
    if ((c.flags & REPEAT) && c.action !== INC && c.action !== DEC) return "repeat"
    if (c.noun === dev.pageValue && (c.value || c.step)) return "page value"
    if (!bit(dev.types[IR].actions, c.action) || !bit(nd.actions, c.action)) return "action"
    return targets(c.noun, nd, c.targets, c.index, dev) || values(c, nd)
}
function step(s, dev) {
    var nd = dev.nouns[s.noun]
    if (!nd || s.noun === dev.macro || s.noun === dev.pageValue) return "noun"
    if ([SET, TOGGLE, INC, DEC, TRIGGER].indexOf(s.action) < 0) return "action"
    if (s.flags & ~WRAP) return "flags"
    if (!bit(nd.actions, s.action)) return "action"
    return targets(s.noun, nd, s.targets, s.index, dev) || values(s, nd)
}
// control_surfaces_display.c disp_validate_page
function page(p, dev) {
    if (p.flags & ~(1 | 4 | 8)) return "flags"
    var nd = dev.nouns[p.noun]
    if (!nd) return "noun"
    if ((p.flags & 8) && p.noun !== 92 && !(nd.kind === CONTINUOUS && nd.max > nd.min)) return "bar"
    if (p.noun === dev.displayPage || p.noun === dev.displayEdit || p.noun === dev.pageValue) return "page noun"
    if (nd.kind !== 3 && !(nd.actions & ~(1 << TRIGGER))) return "trigger only"
    return targets(p.noun, nd, p.targets, p.index, dev)
}
function term(t, dev) {
    var nd = dev.nouns[t.noun]
    if (!nd || t.noun === dev.macro) return "noun"
    if (!(nd.actions & (1 << EQUALS | 1 << ABOVE | 1 << LEVEL))) return "not readable"
    if (t.flags & ~REQUIRE_ALL) return "flags"
    if ((t.flags & REQUIRE_ALL) && !multi(t.targets)) return "require all"
    var r = targets(t.noun, nd, t.targets, t.index, dev)
    if (r !== "") return r
    var equality = t.op === dev.opEq || t.op === dev.opNe
    if (nd.kind === CONTINUOUS ? equality : !equality) return "comparison"
    var lo = nd.kind === CONTINUOUS ? nd.min : 0, hi = nd.kind === CONTINUOUS ? nd.max : nd.kind === BOOL ? 1 : nd.enumCount - 1
    return t.value < lo || t.value > hi ? "value" : ""
}
function trigger(t, dev) {
    if (t.flags & ~dev.triggerFlags) return "flags"
    if ((t.flags & dev.enabled) && t.events.length === 0) return "enabled without an event"
    return t.events.concat(t.conditions).map(function (k) { return term(k, dev) }).filter(function (r) { return r !== "" })[0] || ""
}

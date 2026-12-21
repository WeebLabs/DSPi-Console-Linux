.pragma library

// Top-down stage drawing shared by the Stereo Spatializer stage and the
// Stereo Upmixer room (macOS SpatializerView.swift StageGeometry /
// StagePainter), for a QML Canvas 2D context. Angles are degrees from
// straight ahead, positive to the right. Qt 5's Canvas has no line dash, so
// dashed strokes are drawn as segments.

var ink = { image: "#529eff", bass: "#ffa342", cancel: "#f75c6b", virtual: "#a880ff" }

// "#rrggbb" (or a QML color's string) at alpha a, as a CSS rgba() string
function rgba(c, a) {
    var s = String(c)
    if (s.charAt(0) === "#" && s.length >= 7) {
        var o = s.length === 9 ? 3 : 1      // #aarrggbb from a QML color
        var r = parseInt(s.substr(o, 2), 16), g = parseInt(s.substr(o + 2, 2), 16), b = parseInt(s.substr(o + 4, 2), 16)
        return "rgba(" + r + "," + g + "," + b + "," + Math.max(0, Math.min(1, a)) + ")"
    }
    return s
}

// Listener near the bottom (front stage) or centred (a room)
function geometry(w, h, headY) {
    var hy = headY === undefined ? 0.80 : headY
    var g = { w: w, h: h, hx: w / 2, hy: h * hy, radius: Math.min(w * 0.42, h * 0.64) }
    g.point = function (deg, r) {
        var a = deg * Math.PI / 180
        return { x: g.hx + r * Math.sin(a), y: g.hy - r * Math.cos(a) }
    }
    return g
}

function rad(deg) { return deg * Math.PI / 180 }

// Arc of `half` degrees either side of straight ahead
function arcPath(ctx, g, half, r) {
    ctx.beginPath()
    ctx.arc(g.hx, g.hy, r, rad(-90 - half), rad(-90 + half), false)
}

function dashedLine(ctx, ax, ay, bx, by, on, off) {
    var dx = bx - ax, dy = by - ay, len = Math.sqrt(dx * dx + dy * dy)
    if (len < 0.5) return
    var ux = dx / len, uy = dy / len
    ctx.beginPath()
    for (var t = 0; t < len; t += on + off) {
        var e = Math.min(len, t + on)
        ctx.moveTo(ax + ux * t, ay + uy * t)
        ctx.lineTo(ax + ux * e, ay + uy * e)
    }
    ctx.stroke()
}

// Dashed arc around (cx, cy), from a0 to a1 radians
function dashedArc(ctx, cx, cy, r, a0, a1, on, off) {
    if (r <= 0) return
    var step = (on + off) / r, seg = on / r
    var dir = a1 >= a0 ? 1 : -1
    ctx.beginPath()
    for (var a = a0; dir > 0 ? a < a1 : a > a1; a += dir * step) {
        var e = dir > 0 ? Math.min(a1, a + seg) : Math.max(a1, a - seg)
        ctx.moveTo(cx + r * Math.cos(a), cy + r * Math.sin(a))
        ctx.arc(cx, cy, r, a, e, dir < 0)
    }
    ctx.stroke()
}

// Dashed ellipse (rx, ry radii) around (cx, cy)
function dashedEllipse(ctx, cx, cy, rx, ry, on, off) {
    var n = Math.max(12, Math.round(2 * Math.PI * Math.max(rx, ry) / (on + off)))
    ctx.beginPath()
    for (var i = 0; i < n; i++) {
        var a0 = 2 * Math.PI * i / n, a1 = a0 + 2 * Math.PI / n * on / (on + off)
        ctx.moveTo(cx + rx * Math.cos(a0), cy + ry * Math.sin(a0))
        for (var k = 1; k <= 3; k++) {
            var a = a0 + (a1 - a0) * k / 3
            ctx.lineTo(cx + rx * Math.cos(a), cy + ry * Math.sin(a))
        }
    }
    ctx.stroke()
}

function roundRect(ctx, x, y, w, h, r) {
    ctx.beginPath()
    ctx.moveTo(x + r, y)
    ctx.lineTo(x + w - r, y)
    ctx.arcTo(x + w, y, x + w, y + r, r)
    ctx.lineTo(x + w, y + h - r)
    ctx.arcTo(x + w, y + h, x + w - r, y + h, r)
    ctx.lineTo(x + r, y + h)
    ctx.arcTo(x, y + h, x, y + h - r, r)
    ctx.lineTo(x, y + r)
    ctx.arcTo(x, y, x + r, y, r)
    ctx.closePath()
}

// Dashed outline of a rounded rectangle (corners drawn solid-ish)
function dashedRoundRect(ctx, x, y, w, h, r, on, off) {
    dashedLine(ctx, x + r, y, x + w - r, y, on, off)
    dashedLine(ctx, x + w, y + r, x + w, y + h - r, on, off)
    dashedLine(ctx, x + w - r, y + h, x + r, y + h, on, off)
    dashedLine(ctx, x, y + h - r, x, y + r, on, off)
    var c = [[x + r, y + r, Math.PI, 1.5 * Math.PI], [x + w - r, y + r, 1.5 * Math.PI, 2 * Math.PI],
             [x + w - r, y + h - r, 0, 0.5 * Math.PI], [x + r, y + h - r, 0.5 * Math.PI, Math.PI]]
    for (var i = 0; i < 4; i++) {
        ctx.beginPath()
        ctx.arc(c[i][0], c[i][1], r, c[i][2] + 0.25, c[i][3] - 0.25, false)
        ctx.stroke()
    }
}

// Range rings and angle spokes, like a polar plot seen from above
function grid(ctx, g, fg) {
    var R = g.radius
    var f = [0.34, 0.67, 1.0]
    ctx.lineWidth = 1
    for (var i = 0; i < f.length; i++) {
        ctx.strokeStyle = rgba(fg, f[i] === 1 ? 0.10 : 0.06)
        arcPath(ctx, g, 90, R * f[i])
        ctx.stroke()
    }
    ctx.strokeStyle = rgba(fg, 0.045)
    ctx.beginPath()
    for (var d = -90; d <= 90; d += 15) {
        var a = g.point(d, R * 0.16), b = g.point(d, R)
        ctx.moveTo(a.x, a.y)
        ctx.lineTo(b.x, b.y)
    }
    ctx.stroke()
    ctx.fillStyle = rgba(fg, 0.38)
    ctx.font = "9px 'Noto Sans'"
    ctx.textAlign = "center"
    ctx.textBaseline = "middle"
    var marks = [-90, -60, 60, 90]
    for (var m = 0; m < marks.length; m++) {
        var p = g.point(marks[m], R + 10)
        ctx.fillText(Math.abs(marks[m]) + "°", p.x, p.y)
    }
}

// A cabinet seen from above, its baffle and waves facing the listener
function speaker(ctx, g, deg, r, tint, ghost, waves) {
    var p = g.point(deg, r)
    ctx.save()
    ctx.translate(p.x, p.y)
    ctx.rotate(rad(deg))          // local +y now points at the listener
    if (ghost) {
        ctx.fillStyle = rgba(tint, 0.10)
        roundRect(ctx, -11, -13, 22, 26, 5)
        ctx.fill()
        ctx.strokeStyle = rgba(tint, 0.85)
        ctx.lineWidth = 1.2
        dashedRoundRect(ctx, -11, -13, 22, 26, 5, 3, 2.5)
    } else {
        ctx.save()
        ctx.shadowColor = "rgba(0,0,0,0.35)"
        ctx.shadowBlur = 6
        ctx.shadowOffsetY = 2
        var grad = ctx.createLinearGradient(-11, -13, 11, 13)
        grad.addColorStop(0, "#757575")
        grad.addColorStop(1, "#333333")
        ctx.fillStyle = grad
        roundRect(ctx, -11, -13, 22, 26, 5)
        ctx.fill()
        ctx.restore()
        ctx.strokeStyle = "rgba(255,255,255,0.18)"
        ctx.lineWidth = 0.8
        roundRect(ctx, -11, -13, 22, 26, 5)
        ctx.stroke()
        ctx.fillStyle = String(tint)
        roundRect(ctx, -11, 8.5, 22, 4.5, 2.2)
        ctx.fill()
    }
    ctx.lineCap = "round"
    ctx.lineWidth = 1.4
    for (var i = 0; i < waves; i++) {
        var wr = 9 + i * 6.5
        ctx.strokeStyle = rgba(tint, (ghost ? 0.4 : 0.7) - 0.18 * i)
        ctx.beginPath()
        ctx.arc(0, 13, wr, rad(58), rad(122), false)
        ctx.stroke()
    }
    ctx.restore()
}

function ellipse(ctx, cx, cy, rx, ry) {
    ctx.beginPath()
    ctx.ellipse(cx - rx, cy - ry, 2 * rx, 2 * ry)
}

// The listener from above at (hx, hy): a soft halo, ears and a nose
// pointing ahead; headphones on request
function listener(ctx, hx, hy, tint, headphones) {
    var halo = ctx.createRadialGradient(hx, hy, 0, hx, hy, 46)
    halo.addColorStop(0, rgba(tint, 0.22))
    halo.addColorStop(1, rgba(tint, 0))
    ctx.fillStyle = halo
    ellipse(ctx, hx, hy, 46, 46)
    ctx.fill()

    var skin = ctx.createLinearGradient(hx, hy - 16, hx, hy + 16)
    skin.addColorStop(0, "rgba(255,255,255,0.80)")
    skin.addColorStop(1, "rgba(255,255,255,0.55)")
    ctx.fillStyle = skin
    ellipse(ctx, hx - 14, hy + 1, 3.5, 5.5)
    ctx.fill()
    ellipse(ctx, hx + 14, hy + 1, 3.5, 5.5)
    ctx.fill()
    ctx.save()
    ctx.shadowColor = "rgba(0,0,0,0.3)"
    ctx.shadowBlur = 5
    ctx.shadowOffsetY = 1.5
    ellipse(ctx, hx, hy, 13, 15)
    ctx.fill()
    ctx.restore()
    ctx.fillStyle = "rgba(255,255,255,0.75)"
    ctx.beginPath()
    ctx.moveTo(hx - 4, hy - 13)
    ctx.lineTo(hx, hy - 20)
    ctx.lineTo(hx + 4, hy - 13)
    ctx.closePath()
    ctx.fill()

    if (!headphones) return
    ctx.strokeStyle = String(tint)
    ctx.lineWidth = 3.5
    ctx.lineCap = "round"
    ctx.beginPath()
    ctx.moveTo(hx - 15, hy)
    ctx.quadraticCurveTo(hx, hy + 3, hx + 15, hy)
    ctx.stroke()
    for (var s = -1; s <= 1; s += 2) {
        ctx.save()
        ctx.shadowColor = rgba(tint, 0.6)
        ctx.shadowBlur = 8
        var cup = ctx.createLinearGradient(hx, hy - 9, hx, hy + 10)
        cup.addColorStop(0, String(tint))
        cup.addColorStop(1, rgba(tint, 0.7))
        ctx.fillStyle = cup
        roundRect(ctx, hx + s * 17 - 5, hy - 9, 10, 19, 4.5)
        ctx.fill()
        ctx.restore()
        ctx.strokeStyle = "rgba(255,255,255,0.35)"
        ctx.lineWidth = 0.8
        roundRect(ctx, hx + s * 17 - 5, hy - 9, 10, 19, 4.5)
        ctx.stroke()
    }
}

// A glowing band of sound: a radial fill and a bright edge with end caps
function field(ctx, g, half, r0, r1, tint, edge) {
    var h = Math.max(half, 0.8)
    var grad = ctx.createRadialGradient(g.hx, g.hy, r0, g.hx, g.hy, r1)
    grad.addColorStop(0, rgba(tint, 0))
    grad.addColorStop(0.5, rgba(tint, 0.12))
    grad.addColorStop(1, rgba(tint, 0.34))
    ctx.fillStyle = grad
    ctx.beginPath()
    ctx.arc(g.hx, g.hy, r1, rad(-90 - h), rad(-90 + h), false)
    ctx.arc(g.hx, g.hy, r0, rad(-90 + h), rad(-90 - h), true)
    ctx.closePath()
    ctx.fill()
    // Glow: wide soft strokes under the edge
    ctx.lineCap = "round"
    for (var k = 3; k >= 1; k--) {
        ctx.strokeStyle = rgba(tint, 0.12)
        ctx.lineWidth = edge + 3 * k
        arcPath(ctx, g, h, r1)
        ctx.stroke()
    }
    ctx.strokeStyle = String(tint)
    ctx.lineWidth = edge
    arcPath(ctx, g, h, r1)
    ctx.stroke()
    var ends = [-h, h]
    for (var i = 0; i < 2; i++) {
        var p = g.point(ends[i], r1)
        ctx.fillStyle = "white"
        ellipse(ctx, p.x, p.y, edge, edge)
        ctx.fill()
        ctx.strokeStyle = String(tint)
        ctx.lineWidth = 1.5
        ctx.stroke()
    }
}

function tick(ctx, g, deg, r) {
    var a = g.point(deg, r - 6), b = g.point(deg, r + 6)
    ctx.strokeStyle = "rgba(255,255,255,0.35)"
    ctx.lineWidth = 1.2
    ctx.lineCap = "round"
    ctx.beginPath()
    ctx.moveTo(a.x, a.y)
    ctx.lineTo(b.x, b.y)
    ctx.stroke()
}

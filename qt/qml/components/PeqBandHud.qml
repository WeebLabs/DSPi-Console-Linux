import QtQuick 2.15
import QtQuick.Controls 2.15

// The on-graph band panel: shape button (opens the shape card), bypass, and
// the band's values: drag one up or down, scroll over it, or double-click it
// to type. Placed on the side of the dot away from 0 dB, kept inside the
// graph; held open while the pointer is on it.
Rectangle {
    id: hud
    property var editor                  // PeqEditorItem
    // The shape page replaces the values while choosing a shape
    property bool shapePage: false
    onShapePageChanged: if (editor) editor.hudShapePage = shapePage
    onBandChanged: { shapePage = false; shapeChooser.reset() }
    // Held open while the pointer is on it, a shape is being picked, or a value typed
    readonly property bool held: shapePage || hoverHandler.hovered || freqField.editing || gainField.editing || qField.editing
    onHeldChanged: if (editor) editor.hudHold = held
    Connections {
        target: hud.editor
        function onEditFrequencyRequested() { if (!hud.linkwitz) freqField.beginEdit() }
        function onCloseShapePageRequested() { hud.shapePage = false }
    }
    // Tab / Shift+Tab apply the value and move to the next or previous one
    function tabFrom(field, backwards) {
        var list = [freqField, gainField, qField].filter(function (f) { return f.parent.visible })
        var i = list.indexOf(field)
        if (i < 0 || list.length < 2) return
        list[(i + (backwards ? list.length - 1 : 1)) % list.length].beginEdit()
    }

    readonly property var v: editor ? editor.hudValues : ({})
    readonly property int band: v.band !== undefined ? v.band : -1
    readonly property int type: v.type || 0
    readonly property bool bypass: v.bypass === true
    readonly property color tint: v.color || "white"
    readonly property var codes: ({ 1: "PK", 2: "LS", 9: "LS", 3: "HS", 10: "HS", 4: "HC", 12: "HC",
                                    5: "LC", 13: "LC", 6: "NT", 7: "AP", 8: "AP", 11: "LT" })
    readonly property bool firstOrderCut: type === 12 || type === 13
    readonly property bool linkwitz: type === 11

    width: 110
    // The shape page needs room for two rows of shapes
    height: shapePage ? Math.max(valuesHeight, 64) : valuesHeight
    readonly property real valuesHeight: header.height + rows.height + 6
    radius: 8
    color: "#1e1e21"
    border.color: Qt.rgba(1, 1, 1, 0.10)
    visible: opacity > 0
    opacity: editor && editor.active && band >= 0 ? 1 : 0
    Behavior on opacity { NumberAnimation { duration: hud.opacity > 0 ? 150 : 120 } }

    // Position by the dot (macOS panelFrame): on the side away from 0 dB,
    // above a dot at or above it and below one under it; where there isn't
    // room, to the right, then the left, then the other side; always inside
    // the graph
    readonly property point dot: editor ? editor.hudPoint : Qt.point(0, 0)
    readonly property real gap: 16
    readonly property point spot: {
        if (!editor) return Qt.point(0, 0)
        var w = width, h = height, ax = 4, ay = 4, aw = editor.width - 8, ah = editor.height - 8
        function cx(x) { return Math.min(Math.max(x, ax), Math.max(ax + aw - w, ax)) }
        function cy(y) { return Math.min(Math.max(y, ay), Math.max(ay + ah - h, ay)) }
        function inside(r) { return r.x >= ax && r.y >= ay && r.x + w <= ax + aw && r.y + h <= ay + ah }
        var above = { x: cx(dot.x - w / 2), y: dot.y - gap - h }, below = { x: cx(dot.x - w / 2), y: dot.y + gap }
        var right = { x: dot.x + gap, y: cy(dot.y - h / 2) }, left = { x: dot.x - gap - w, y: cy(dot.y - h / 2) }
        var order = editor.hudBoost ? [above, right, left, below] : [below, right, left, above], pick = order[0]
        for (var i = 0; i < order.length; i++) if (inside(order[i])) { pick = order[i]; break }
        return Qt.point(cx(pick.x), cy(pick.y))
    }
    // The shape page holds still where it opened: a pick moves the dot
    property point pagedSpot: Qt.point(0, 0)
    x: shapePage ? pagedSpot.x : spot.x
    y: shapePage && editor ? Math.max(4, Math.min(pagedSpot.y, editor.height - height - 4)) : spot.y

    // Soft shadow
    Repeater {
        model: 3
        Rectangle {
            z: -1
            anchors.fill: parent
            anchors.margins: -(index + 1)
            anchors.topMargin: -(index + 1) + 2
            radius: hud.radius + index + 1
            color: "transparent"
            border.width: 1
            border.color: Qt.rgba(0, 0, 0, 0.18 - index * 0.05)
        }
    }

    HoverHandler {
        id: hoverHandler
    }

    // The wheel anywhere on the chip but its values acts as over its band on
    // the graph: Q, or gain with Ctrl, on the selection it belongs to
    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.NoButton
        onWheel: hud.editor.chipWheel("", wheel.angleDelta.y, wheel.pixelDelta.y, wheel.modifiers)
    }

    PeqShapeChooser {
        id: shapeChooser
        visible: hud.shapePage
        anchors.fill: parent
        ownType: hud.type
        markColor: isMacOS ? (hud.bypass ? Qt.rgba(1, 1, 1, 0.4) : hud.tint) : hud.tint
        backTip: "Back to the band"
        onBack: hud.shapePage = false
        // The band, or the whole selection it is part of
        onPicked: { hud.editor.setShape(hud.band, type); hud.shapePage = false }
    }

    // Over a value: drag up or down to change it (Shift fine), scroll over it
    // (only that value, on this band; Ctrl-scroll is the selection's gain),
    // double-click to type
    component ValueGrip: MouseArea {
        property var field                // the ValueField
        property string key: ""           // "freq", "gain", "q"
        property real lastY: 0
        property real travel: 0
        anchors.fill: field
        enabled: !field.editing
        cursorShape: Qt.SizeVerCursor
        onPressed: {
            lastY = mapToGlobal(mouse.x, mouse.y).y
            travel = 0
            hud.editor.chipAdjust(key, 0, 0)
        }
        onPositionChanged: {
            // Screen position: the chip follows the dot as the value changes
            var y = mapToGlobal(mouse.x, mouse.y).y
            travel += (lastY - y) * ((mouse.modifiers & Qt.ShiftModifier) ? 0.12 : 1)
            lastY = y
            hud.editor.chipAdjust(key, travel, 1)
        }
        onReleased: hud.editor.chipAdjust(key, travel, 2)
        onCanceled: hud.editor.chipAdjust(key, travel, 2)
        onDoubleClicked: field.beginEdit()
        onWheel: hud.editor.chipWheel(key, wheel.angleDelta.y, wheel.pixelDelta.y, wheel.modifiers)
    }

    // Header: shape button and bypass
    Item {
        id: header
        visible: !hud.shapePage
        width: parent.width
        height: 22
        Rectangle {
            id: shapeButton
            x: 3
            anchors.verticalCenter: parent.verticalCenter
            width: shapeRow.width + 10
            height: 18
            radius: 5
            color: isMacOS ? (shapeMouse.containsMouse && !hud.linkwitz ? Qt.rgba(1, 1, 1, 0.09) : "transparent") : shapeMouse.containsMouse && !hud.linkwitz ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
            Row {
                id: shapeRow
                x: 5
                anchors.verticalCenter: parent.verticalCenter
                spacing: 4
                PeqShapeGlyph { type: hud.type; color: isMacOS ? (hud.bypass ? Qt.rgba(1, 1, 1, 0.4) : hud.tint) : hud.tint; width: 16; height: 10; anchors.verticalCenter: parent.verticalCenter }
                Text {
                    textFormat: Text.PlainText
                    text: hud.codes[hud.type] || "?"
                    font.pixelSize: 10
                    font.weight: Font.DemiBold
                    color: isMacOS ? Qt.rgba(1, 1, 1, hud.linkwitz ? 0.7 : hud.bypass ? 0.5 : 0.85) : hud.tint
                    anchors.verticalCenter: parent.verticalCenter
                }
                Icon { visible: !hud.linkwitz; name: "chev-down"; size: 9; color: isMacOS ? Qt.rgba(1, 1, 1, 0.42) : Qt.rgba(1, 1, 1, 0.5); anchors.verticalCenter: parent.verticalCenter }
            }
            MouseArea {
                id: shapeMouse
                anchors.fill: parent
                hoverEnabled: true
                enabled: !hud.linkwitz
                cursorShape: Qt.PointingHandCursor
                onClicked: { shapeChooser.reset(); hud.pagedSpot = hud.spot; hud.shapePage = true }
            }
            ToolTip.visible: shapeMouse.containsMouse
            ToolTip.delay: 600
            ToolTip.text: "Change the filter shape"
        }
        Rectangle {
            anchors.right: parent.right
            anchors.rightMargin: 3
            anchors.verticalCenter: parent.verticalCenter
            width: 18; height: 18; radius: 5
            color: isMacOS ? (powerMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.09) : "transparent") : powerMouse.containsMouse ? Qt.rgba(1, 1, 1, 0.08) : "transparent"
            Icon {
                anchors.centerIn: parent
                name: "power"
                size: 11
                color: isMacOS ? (hud.bypass ? Qt.rgba(1, 1, 1, 0.4) : hud.tint) : hud.bypass ? Qt.rgba(1, 1, 1, 0.35) : hud.tint
            }
            MouseArea {
                id: powerMouse
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: hud.editor.toggleBypass(hud.band)
            }
            ToolTip.visible: powerMouse.containsMouse
            ToolTip.delay: 600
            ToolTip.text: hud.bypass ? "Enable this band" : "Bypass this band"
        }
        Rectangle { anchors.bottom: parent.bottom; width: parent.width; height: 1; color: isMacOS ? Qt.rgba(1, 1, 1, 0.09) : Qt.rgba(1, 1, 1, 0.08) }
    }

    component Label: Text {
        font.pixelSize: 9
        color: isMacOS ? Qt.rgba(1, 1, 1, hud.bypass ? 0.28 / 0.6 : 0.45) : Qt.rgba(1, 1, 1, hud.bypass ? 0.3 : 0.45)
        anchors.verticalCenter: parent.verticalCenter
    }
    component ReadRow: Item {
        property string label: ""
        property string value: ""
        width: rows.width
        height: 16
        Label { textFormat: Text.PlainText; text: parent.label }
        Text {
            textFormat: Text.PlainText
            anchors.right: parent.right
            anchors.rightMargin: 4
            anchors.verticalCenter: parent.verticalCenter
            text: parent.value
            font.pixelSize: 10
            color: isMacOS ? Qt.rgba(1, 1, 1, hud.bypass ? 0.45 / 0.6 : 0.45) : Qt.rgba(1, 1, 1, hud.bypass ? 0.45 : 0.88)
        }
    }

    Column {
        id: rows
        visible: !hud.shapePage
        x: 7
        y: header.height + 2
        width: parent.width - 9
        opacity: hud.bypass ? 0.6 : 1

        // Frequency in Hz below 1 kHz, kHz above
        Item {
            visible: !hud.linkwitz
            width: rows.width
            height: 16
            readonly property bool khz: (hud.v.freq || 0) >= 1000
            Label { textFormat: Text.PlainText; text: "Freq" }
            ValueField {
                id: freqField
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                fieldWidth: 44
                height: 18
                fontSize: 10
                wheelEnabled: false
                rawText: true
                tabSignals: true
                suffix: parent.khz ? "kHz" : "Hz"
                decimals: parent.khz ? 2 : 1
                value: parent.khz ? hud.v.freq / 1000 : (hud.v.freq || 0)
                // Editing starts from "2.50k", so a bare number is always Hz;
                // "2k", "2.5 kHz" and notes ("A4", "C#2+13") work too
                editText: {
                    var hz = hud.v.freq || 0
                    return hz >= 10000 ? (hz / 1000).toFixed(1) + "k" : hz >= 1000 ? (hz / 1000).toFixed(2) + "k"
                         : hz.toFixed(hz >= 100 ? 0 : 1)
                }
                onTextEntered: hud.editor.setBandText(hud.band, "freq", text)
                onTabbed: hud.tabFrom(freqField, backwards)
            }
            ValueGrip { field: freqField; key: "freq" }
        }
        Item {
            visible: hud.v.usesGain === true
            width: rows.width
            height: 16
            Label { textFormat: Text.PlainText; text: "Gain" }
            ValueField {
                id: gainField
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                fieldWidth: 44
                height: 18
                fontSize: 10
                wheelEnabled: false
                rawText: true
                tabSignals: true
                suffix: "dB"
                decimals: 2
                value: hud.v.gain || 0
                onTextEntered: hud.editor.setBandText(hud.band, "gain", text)
                onTabbed: hud.tabFrom(gainField, backwards)
            }
            ValueGrip { field: gainField; key: "gain" }
        }
        Item {
            visible: hud.v.usesQ === true
            width: rows.width
            height: 16
            Label { textFormat: Text.PlainText; text: "Width" }
            ValueField {
                id: qField
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                fieldWidth: 44
                height: 18
                fontSize: 10
                wheelEnabled: false
                rawText: true
                tabSignals: true
                suffix: "Q"
                decimals: 2
                value: hud.v.q || 0.707
                onTextEntered: hud.editor.setBandText(hud.band, "q", text)
                onTabbed: hud.tabFrom(qField, backwards)
            }
            ValueGrip { field: qField; key: "q" }
        }
        ReadRow { visible: hud.firstOrderCut; label: "Slope"; value: "6 dB/oct" }
        ReadRow { visible: hud.type === 8; label: "Order"; value: "1st" }
        ReadRow { visible: hud.linkwitz; label: "f0"; value: (hud.v.freq || 0).toFixed(0) + " Hz" }
        ReadRow { visible: hud.linkwitz; label: "fp"; value: (hud.v.gain || 0).toFixed(0) + " Hz" }
    }
}

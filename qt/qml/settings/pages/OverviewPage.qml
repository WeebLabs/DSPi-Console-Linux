import QtQuick 2.15
import QtQuick.Controls 2.15
import "../"
import "../../components"

// Which GPIO does what, as the device reports it (macOS PinOverviewTab): a
// map of the board's GPIOs coloured by role, a list per role, and the pins
// kept for functions that are switched off. Read-only; change pins on the
// Inputs, Outputs, I2S and Control Interfaces pages.
SettingsPage {
    id: page
    title: "Overview"
    subtitle: "Every GPIO the device has claimed, by what uses it."

    readonly property var roles: [
        { key: "output", title: "Outputs", color: "#0278c7" },
        { key: "clock", title: "Clocks", color: "#ba3822" },
        { key: "input", title: "Inputs", color: "#04856f" },
        { key: "control", title: "Control", color: "#9543a7" },
        { key: "other", title: "Other", color: "#807701" }]
    function roleColor(key) {
        for (var i = 0; i < roles.length; i++) if (roles[i].key === key) return roles[i].color
        return "#807701"
    }

    // Not bound to bridge.connected directly: that notifies on every status poll
    readonly property bool connected: bridge.connected
    readonly property var map: bridge.pinMap
    readonly property string unavailable: map && map.unavailableReason ? map.unavailableReason : ""
    readonly property var gpios: connected && map && map.gpios ? map.gpios : []

    // Claims of one kind as rows, one per pin; several owners of one pin
    // (shared buttons, the ADAT loopback) are joined
    function rows(active) {
        var byPin = {}, claims = connected && map && map.claims ? map.claims : []
        for (var i = 0; i < claims.length; i++) {
            var c = claims[i]
            if (c.active !== active) continue
            var row = byPin[c.gpio]
            if (!row) byPin[c.gpio] = { pin: c.gpio, owner: c.owner, role: c.group, names: [c.owner] }
            else if (row.names.indexOf(c.owner) < 0) {
                row.names.push(c.owner)
                row.owner = row.names.join(", ")
            }
        }
        var out = []
        for (var k in byPin) out.push(byPin[k])
        return out.sort(function (a, b) { return a.pin - b.pin })
    }
    readonly property var owners: rows(true)
    readonly property var stored: rows(false)
    readonly property var byPin: {
        var m = {}
        for (var i = 0; i < owners.length; i++) m[owners[i].pin] = owners[i]
        return m
    }
    readonly property int freeCount: gpios.length - owners.length

    PinMapWatch {}

    // ── Not connected ──
    SettingsSection {
        visible: !page.connected
        title: "Pins"
        SettingsRow {
            title: "No Device Connected"
            detail: "Pin assignments live on the device. Connect a DSPi to see which GPIOs are in use."
        }
    }

    // ── The device cannot report its pins ──
    SettingsSection {
        visible: page.connected && page.unavailable !== ""
        title: "Pins"
        SettingsRow { title: page.unavailable }
    }

    // ── Map ──
    SettingsSection {
        visible: page.connected && page.unavailable === "" && page.owners.length > 0
        title: page.owners.length + " of " + page.gpios.length + " GPIOs in use"
        footnote: page.freeCount > 0 ? page.freeCount + " free" : "None free"

        Item {
            width: parent.width
            height: chips.height + 28
            Flow {
                id: chips
                x: 14
                y: 14
                width: parent.width - 28
                spacing: 6
                Repeater {
                    model: page.gpios
                    Rectangle {
                        readonly property var owner: page.byPin[modelData]
                        width: 52
                        height: 30
                        radius: 7
                        color: isMacOS ? (owner ? page.roleColor(owner.role) : MacColors.opacity(MacColors.secondaryLabel, 0.12)) : owner ? Qt.darker(page.roleColor(owner.role), 1.15) : Qt.rgba(1, 1, 1, 0.05)
                        border.color: isMacOS ? "transparent" : owner ? Qt.lighter(page.roleColor(owner.role), 1.3) : Qt.rgba(1, 1, 1, 0.08)
                        Text {
                            textFormat: Text.PlainText
                            anchors.centerIn: parent
                            text: "GP" + modelData
                            font.pixelSize: 11
                            font.weight: Font.DemiBold
                            color: isMacOS ? (parent.owner ? "white" : MacColors.secondaryLabel) : parent.owner ? "white" : Qt.rgba(1, 1, 1, 0.4)
                        }
                        MouseArea {
                            id: chipHover
                            anchors.fill: parent
                            hoverEnabled: true
                        }
                        ToolTip.visible: chipHover.containsMouse
                        ToolTip.delay: 300
                        ToolTip.text: owner ? owner.owner : "GP" + modelData + " - available"
                    }
                }
            }
        }
        // Legend
        Item {
            width: parent.width
            height: 34
            Row {
                x: 14
                anchors.verticalCenter: parent.verticalCenter
                spacing: 14
                Repeater {
                    model: page.roles
                    Row {
                        spacing: 5
                        Rectangle { width: 10; height: 10; radius: 3; color: modelData.color; anchors.verticalCenter: parent.verticalCenter }
                        Text { textFormat: Text.PlainText; text: modelData.title; font.pixelSize: 11; color: Qt.rgba(1, 1, 1, 0.6) }
                    }
                }
            }
        }
    }

    // ── Per role ──
    Repeater {
        model: page.connected && page.unavailable === "" ? page.roles : []
        SettingsSection {
            id: roleSection
            readonly property var members: page.owners.filter(function(o) { return o.role === modelData.key })
            visible: members.length > 0
            title: modelData.title
            Repeater {
                model: roleSection.members
                SettingsValueRow {
                    title: modelData.owner
                    value: "GPIO " + modelData.pin
                }
            }
        }
    }

    // ── Stored pins of functions that are off ──
    SettingsSection {
        visible: page.connected && page.unavailable === "" && page.owners.length > 0 && page.stored.length > 0
        title: "Stored, Not in Use"
        footnote: "Pins kept for functions that are switched off. They hold nothing until the function is switched on."
        Repeater {
            model: page.stored
            SettingsValueRow {
                title: modelData.owner
                titleColor: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
                value: "GPIO " + modelData.pin
            }
        }
    }

    Text {
        visible: page.connected && page.unavailable === "" && page.owners.length === 0
        text: "No GPIOs are currently claimed."
        font.pixelSize: 13
        color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
    }
}

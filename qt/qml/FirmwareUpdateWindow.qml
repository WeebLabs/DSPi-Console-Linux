import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Window 2.15
import "components"

// Firmware Update (Tools menu, the version banner): installs the firmware
// bundled with this Console onto the connected DSPi or a board already in
// BOOTSEL. The user confirms once; the updater does the rest - restart into
// the bootloader, write, wait for the device, check the version it reports.
AppWindow {
    id: win
    title: "Firmware Update"
    visible: false
    width: 460
    height: 470 + titlebarHeight
    minimumWidth: width
    maximumWidth: width
    minimumHeight: height
    maximumHeight: height

    // Opening asked for an export of the configuration first
    signal exportRequested()

    property bool confirmed: false      // the user committed to the update
    property bool rebootRequested: false
    readonly property string phase: firmware.state
    // Any open board, a 1.1.6 one included: it can still be restarted into BOOTSEL
    readonly property bool connected: bridge.deviceOpen
    readonly property bool newer: firmware.match === 3
    readonly property string bundled: firmware.expectedVersion || "unknown"
    readonly property string primaryTitle: newer ? "Downgrade" : "Update Firmware"
    readonly property int step: phase === "writing" ? 1 : phase === "waitingForDevice" ? 2 : phase === "verified" ? 3 : 0

    // Every open starts over at detection
    onVisibleChanged: {
        if (visible) { confirmed = false; rebootRequested = false; firmware.reset(); firmware.beginWatching() }
        else firmware.stopWatching()
    }

    function start() {
        confirmed = true
        firmware.installWhenReady()
        if (connected && !rebootRequested) {
            rebootRequested = true
            // The device drops off the bus answering this
            firmware.enterBootloader()
        }
    }
    function resetRun() {
        confirmed = false
        rebootRequested = false
        firmware.reset()
    }

    // The status card's contents for the current state
    readonly property var card: {
        switch (phase) {
        case "idle": case "waitingForBoard":
            if (confirmed) return { icon: "search", spin: true, title: "Looking for the board",
                text: "Waiting for it to appear in bootloader mode. If nothing happens after a few seconds, unplug the board, hold BOOTSEL, and plug it back in." }
            // A board on a DSPi Link hub: the install copies to a drive on
            // this computer, so it is updated where it is plugged in (macOS
            // isRemoteBoard)
            if (bridge.isRemote) return { icon: "network", tint: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5), title: "Update over USB",
                text: "This board is connected to " + (bridge.remoteHubName !== "" ? "\"" + bridge.remoteHubName + "\"" : "another computer") + " and can only be updated over USB. Update it with DSPi Console on the computer it is plugged into, or plug it into this computer." }
            // Over the air the bootloader request could only travel the radio
            // (macOS firmwareInstallAvailable)
            if (bridge.onWireless) return { icon: bridge.onBluetooth ? "bluetooth" : "wifi", tint: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5), title: "Update over USB",
                text: wifi.strings.firmware_over_wifi_help || "Connect the device over USB to install firmware." }
            if (connected) return { icon: "check-circle", tint: isMacOS ? MacColors.accent : "#3a96ff", title: "Ready when you are",
                text: "Click " + primaryTitle + " to begin. The device will restart into bootloader mode, and audio will stop until the update finishes. Nothing is written without this click." }
            return { icon: "plug", tint: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5), title: "Connect a board",
                text: "No device is connected. Hold the BOOTSEL button while plugging a board in, and it will appear here." }
        case "waitingForVolume":
            return { icon: "drive", spin: true, title: firmware.chipName + " found",
                text: "The board is in bootloader mode. Waiting for its " + firmware.volumeName + " drive to mount - this usually takes a second or two." }
        case "ready":
            if (confirmed) return { icon: "drive", spin: true, title: "Preparing to write",
                text: "Opening the " + firmware.chipName + "'s " + firmware.volumeName + " drive." }
            return { icon: "drive", tint: isMacOS ? MacColors.green : "#32d74b", title: firmware.chipName + " ready",
                text: "The board is in bootloader mode and ready to receive firmware " + bundled + ". Click " + primaryTitle + " to begin." }
        case "waitingForDevice":
            return { icon: "revert", spin: true, title: "Firmware written",
                text: "The board is restarting with its new firmware. This can take up to half a minute; leave it plugged in." }
        case "verified":
            return { icon: "check-circle", tint: isMacOS ? MacColors.green : "#32d74b", size: 36, title: "Update complete",
                text: "The device is back and confirmed running firmware " + firmware.verifiedVersion + "." }
        case "failed":
            return { icon: firmware.failureMundane ? "question-circle" : "warning", tint: isMacOS ? MacColors.orange : "#ff9f0a",
                title: firmware.failureMundane ? "Not quite ready" : "The update did not complete", text: firmware.failure }
        default:
            return { icon: "", title: "", text: "" }
        }
    }
    readonly property bool showBootselHint: ((phase === "idle" || phase === "waitingForBoard") && (confirmed || !connected))
                                            || (phase === "failed" && firmware.noBoardFailure)
    // Not over the air: the bootloader request is wired-only (macOS
    // showManualBootloaderHint, firmwareInstallAvailable)
    readonly property bool showManualHint: connected && !confirmed && !bridge.onWireless && (phase === "idle" || phase === "waitingForBoard")

    component Panel: Rectangle {
        radius: 8
        color: isMacOS ? MacColors.opacity(MacColors.controlBackground, 0.6) : Qt.rgba(1, 1, 1, 0.045)
        border.color: isMacOS ? MacColors.opacity(MacColors.gray, 0.2) : Qt.rgba(1, 1, 1, 0.07)
    }
    Column {
        anchors.fill: parent

        // ── Header ──
        Item {
            width: parent.width
            height: 56
            Rectangle {
                id: tile
                x: 16
                anchors.verticalCenter: parent.verticalCenter
                width: 28; height: 28; radius: 7
                color: isMacOS ? "transparent" : "#0a7cff"
                Icon { anchors.centerIn: parent; name: "chip"; size: 17; color: isMacOS ? MacColors.accent : "white" }
            }
            Column {
                anchors.left: tile.right
                anchors.leftMargin: 10
                anchors.verticalCenter: parent.verticalCenter
                spacing: 1
                Text { textFormat: Text.PlainText; text: "Firmware Update"; font.pixelSize: 13; font.weight: Font.DemiBold; color: isMacOS ? MacColors.label : "white" }
                Text { textFormat: Text.PlainText; text: "Install firmware " + win.bundled + " onto a DSPi board"; font.pixelSize: 11; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5) }
            }
            Rectangle { anchors.bottom: parent.bottom; width: parent.width; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.07) }
        }

        Item {
            width: parent.width
            height: win.height - win.titlebarHeight - 56 - 52

            Column {
                id: body
                x: 16
                y: 14
                width: parent.width - 32
                spacing: 12

                // The two versions in play
                Panel {
                    width: parent.width
                    height: versions.height + 20
                    Column {
                        id: versions
                        x: 12
                        y: 10
                        width: parent.width - 24
                        spacing: 6
                        LabelValueRow { label: "This Console"; value: win.bundled }
                        LabelValueRow { label: "Connected device"; value: firmware.deviceVersion || "None"; secondary: !firmware.deviceVersion }
                        Row {
                            visible: win.newer
                            spacing: 6
                            Icon { name: "arrow-down-circle"; size: 13; color: isMacOS ? MacColors.orange : "#ff9f0a"; anchors.verticalCenter: parent.verticalCenter }
                            Text {
                                width: versions.width - 20
                                wrapMode: Text.WordWrap
                                text: "The device is newer than this Console, so this would be a downgrade."
                                font.pixelSize: 11
                                color: isMacOS ? MacColors.orange : "#ff9f0a"
                            }
                        }
                    }
                }

                // Prepare - Write - Verify - Done
                StepStrip {
                    width: parent.width
                    labels: ["Prepare", "Write", "Verify", "Done"]
                    current: win.step
                    dimmed: win.phase === "failed"
                }

                // What is happening now, and what the user does next
                Item {
                    id: statusCard
                    width: parent.width
                    height: body.parent.height - body.y - y - (hints.visible ? hints.height + body.spacing : 0) - 14
                    InstallStateCard {
                        anchors.fill: parent
                        visible: win.phase !== "writing"
                        icon: win.card.icon
                        tint: isMacOS ? (win.card.tint || MacColors.accent) : win.card.tint || "#3a96ff"
                        spin: win.card.spin === true
                        iconSize: win.card.size || 28
                        title: win.card.title
                        text: win.card.text
                    }
                    InstallWritingCard {
                        anchors.fill: parent
                        visible: win.phase === "writing"
                        progress: firmware.progress
                        boardName: firmware.chipName
                        version: win.bundled
                    }
                }

                // BOOTSEL, or flashing a UF2 of one's own
                Item {
                    id: hints
                    visible: win.showBootselHint || win.showManualHint
                    width: parent.width
                    height: win.showBootselHint ? bootsel.height : manual.height
                    Row {
                        id: bootsel
                        visible: win.showBootselHint
                        spacing: 8
                        Icon { name: "cs-button"; size: 14; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5) }
                        Text {
                            width: hints.width - 22
                            wrapMode: Text.WordWrap
                            text: "Hold the BOOTSEL button on your Pico-compatible device while plugging it into your computer."
                            font.pixelSize: 11
                            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5)
                        }
                    }
                    Row {
                        id: manual
                        visible: !win.showBootselHint && win.showManualHint
                        spacing: 4
                        Text { textFormat: Text.PlainText; text: "Flashing a UF2 of your own?"; font.pixelSize: 11; color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.5) }
                        Text {
                            text: "Enter bootloader mode without installing"
                            font.pixelSize: 11
                            font.underline: linkMouse.containsMouse
                            color: isMacOS ? MacColors.link : "#3a96ff"
                            MouseArea {
                                id: linkMouse
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: Qt.PointingHandCursor
                                onClicked: firmware.enterBootloader()
                            }
                        }
                    }
                }
            }
        }

        // ── Buttons ──
        Item {
            width: parent.width
            height: 52
            Rectangle { width: parent.width; height: 1; color: isMacOS ? MacColors.separator : Qt.rgba(1, 1, 1, 0.07) }
            Row {
                x: 16
                anchors.verticalCenter: parent.verticalCenter
                spacing: 8
                AppButton {
                    visible: win.phase === "verified"
                    text: "Update Another Board"
                    onClicked: win.resetRun()
                }
                AppButton {
                    visible: win.phase !== "verified"
                    text: "Cancel"
                    onClicked: win.close()
                }
                // A UF2 write leaves presets alone, but a format change between
                // versions can make them unreadable: offer a backup first
                AppButton {
                    visible: win.phase !== "verified" && bridge.connected && !win.confirmed
                    text: "Export Configuration…"
                    onClicked: win.exportRequested()
                }
            }
            Row {
                anchors.right: parent.right
                anchors.rightMargin: 16
                anchors.verticalCenter: parent.verticalCenter
                spacing: 8
                AppButton {
                    visible: win.phase === "verified"
                    text: "Done"
                    primary: true
                    onClicked: win.close()
                }
                AppButton {
                    visible: win.phase === "failed"
                    text: "Try Again"
                    primary: true
                    onClicked: win.resetRun()
                }
                AppButton {
                    visible: win.phase !== "verified" && win.phase !== "failed" && win.phase !== "writing" && win.phase !== "waitingForDevice"
                    text: win.primaryTitle
                    primary: true
                    // A remote board can't be updated from here: arming would
                    // only wait for a local drive that never appears
                    // Over the air the status card above says why (macOS .help)
                    enabled: !win.confirmed && !bridge.isRemote && !bridge.onWireless
                    onClicked: win.start()
                }
            }
        }
    }

    Shortcut { sequence: "Escape"; enabled: win.phase !== "writing" && win.phase !== "waitingForDevice"; onActivated: win.close() }
}

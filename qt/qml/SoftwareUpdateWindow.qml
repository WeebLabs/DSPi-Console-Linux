import QtQuick 2.15
import QtQuick.Window 2.15
import "components"

// Progress of an update install, as the macOS Console's "Software Update"
// panel: the download with Cancel, the check, then Relaunch or the reason it
// failed. Closing it cancels a download.
AppWindow {
    id: win
    title: "Software Update"
    visible: false
    width: 360
    height: body.height + 32 + 28 + 14 + titlebarHeight
    minimumWidth: width
    maximumWidth: width
    minimumHeight: height
    maximumHeight: height

    readonly property string installState: updater.installState

    onVisibleChanged: {
        if (visible) return
        if (installState === "downloading") updater.cancelInstall()
        else updater.clearFailure()
    }
    // A cancelled download has nothing more to show
    onInstallStateChanged: if (installState === "idle") close()

    Column {
        id: body
        x: 16
        y: 16
        width: parent.width - 32
        spacing: 8
        Text {
            textFormat: Text.PlainText
            width: parent.width
            wrapMode: Text.WordWrap
            text: {
                switch (win.installState) {
                case "downloading": return "Downloading update…"
                case "verifying": return "Verifying update…"
                case "ready": return "DSPi Console " + updater.installedVersion + " is installed."
                case "failed": return "The update couldn't be installed."
                }
                return ""
            }
            font.pixelSize: 13
            font.weight: win.installState === "failed" ? Font.DemiBold : Font.Normal
            color: isMacOS ? MacColors.label : "white"
        }
        Text {
            textFormat: Text.PlainText
            visible: text !== ""
            width: parent.width
            wrapMode: Text.WordWrap
            text: win.installState === "failed" ? updater.failure
                : win.installState === "ready" ? (updater.relaunchPending ? "Relaunching…" : "Relaunch DSPi Console to start using it.")
                : ""
            font.pixelSize: 12
            color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
        }
        Rectangle {
            visible: win.installState === "downloading" || win.installState === "verifying"
            width: parent.width
            height: 4
            radius: 2
            color: isMacOS ? MacColors.quaternaryLabel : Qt.rgba(1, 1, 1, 0.14)
            Rectangle {
                width: parent.width * (win.installState === "verifying" ? 1 : updater.progress)
                height: parent.height
                radius: 2
                color: isMacOS ? MacColors.accent : "#0a7cff"
            }
        }
    }
    Row {
        anchors.right: parent.right
        anchors.rightMargin: 16
        anchors.bottom: parent.bottom
        anchors.bottomMargin: 14
        spacing: 8
        AppButton {
            visible: win.installState === "downloading"
            text: "Cancel"
            onClicked: updater.cancelInstall()
        }
        AppButton {
            visible: win.installState === "ready" || win.installState === "failed"
            text: "Close"
            onClicked: win.close()
        }
        AppButton {
            visible: win.installState === "ready"
            enabled: !updater.relaunchPending
            primary: true
            text: "Relaunch"
            onClicked: updater.relaunch()
        }
    }
}

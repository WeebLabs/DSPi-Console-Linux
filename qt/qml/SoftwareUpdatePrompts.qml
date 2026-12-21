import QtQuick 2.15
import "components"

// The Software Update prompts, as the macOS Console's alerts: a new release
// (Install and Relaunch or View Release, Later, Skip This Version), and the
// answers to a check from the menu or Settings. One sits in the main window
// and one in Settings; `isTarget` picks the window they appear in. The
// primary one also hosts the install progress window and quits for a relaunch.
Item {
    id: prompts
    property bool isTarget: true
    property bool primary: false
    // The main window, closed (through its unsaved-changes prompt) to relaunch
    property var app: null

    readonly property bool installable: updater.canInstall

    function offerMessage() {
        var text = "You have version " + updater.currentVersion + ". The new version includes matching DSPi firmware, "
                 + "which it will offer to install when your device is connected."
        if (updater.availableSigned && updater.installKind === "appimage" && !updater.canReplace)
            text += "<br><br>To let DSPi Console update itself, move the AppImage to a folder you can write to, such as ~/.local/bin."
        else if (updater.installKind === "package")
            text += "<br><br>Install it with your package manager, or download it from the release page."
        if (installable && updater.releasePage.toString() !== "")
            text += "<br><br><a href=\"" + updater.releasePage + "\">View release notes</a>"
        return text
    }

    AppDialog {
        id: offer
        icon: "arrow-down-circle"
        // offerMessage() is markup (line breaks and the release notes link)
        richMessage: true
        title: "DSPi Console " + updater.availableVersion + " is available"
        buttons: [{ key: "go", text: prompts.installable ? "Install and Relaunch" : "View Release", role: "primary" },
                  { key: "later", text: "Later" },
                  { key: "skip", text: "Skip This Version" }]
        onChosen: {
            if (key === "go") {
                if (prompts.installable) updater.install(true)
                else if (updater.releasePage.toString() !== "") Qt.openUrlExternally(updater.releasePage)
            } else if (key === "skip") {
                updater.skipAvailable()
            }
        }
    }
    AppDialog {
        id: upToDate
        icon: "check-circle"
        iconTint: "#32d74b"
        title: "DSPi Console is up to date"
        message: "Version " + updater.currentVersion + " is the newest version available."
        buttons: [{ key: "ok", text: "OK", role: "primary" }]
    }
    AppDialog {
        id: checkFailed
        icon: "warning"
        iconTint: "#ff9f0a"
        title: "Couldn't check for updates"
        buttons: [{ key: "ok", text: "OK", role: "primary" }]
    }

    Connections {
        target: updater
        enabled: prompts.isTarget
        function onUpdateFound() {
            offer.message = prompts.offerMessage()
            offer.open()
        }
        function onUpToDate() { upToDate.open() }
        function onCheckFailed(message) {
            checkFailed.message = message
            checkFailed.open()
        }
    }

    // Install progress, and the quit that reopens the new copy
    Loader {
        id: progressLoader
        active: prompts.primary
        sourceComponent: SoftwareUpdateWindow {}
    }
    Connections {
        target: updater
        enabled: prompts.primary
        function onInstallStarted() {
            var w = progressLoader.item
            if (!w) return
            w.visible = true
            w.raise()
            w.requestActivate()
        }
        // Quits for real even with the tray icon on (closing the window would
        // only hide it), through the unsaved-changes prompt
        function onQuitRequested() { if (prompts.app) prompts.app.quitApp() }
    }
}

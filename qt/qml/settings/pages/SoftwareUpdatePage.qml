import QtQuick 2.15
import "../"
import "../../components"

// Settings > Software Update, as on macOS (SoftwareUpdateSettingsTab): the
// status of the last check or install with its buttons, then the automatic
// check and beta switches. The check itself is AppUpdater (`updater`).
SettingsPage {
    id: page
    title: "Software Update"

    // For "last checked 5 minutes ago": taken when the page opens and when
    // the updater changes, never on a timer
    property date now: new Date()
    Connections {
        target: updater
        function onChanged() { page.now = new Date() }
    }

    readonly property string installState: updater.installState

    readonly property string statusTitle: {
        switch (installState) {
        case "downloading": return "Downloading update…"
        case "verifying": return "Verifying update…"
        case "ready": return "Update ready"
        case "failed": return "The update couldn't be installed"
        }
        if (updater.checking) return "Checking for updates…"
        if (updater.available) return "DSPi Console " + updater.availableVersion + " is available"
        return isNaN(updater.lastChecked.getTime()) ? "Not checked yet" : "DSPi Console is up to date"
    }
    readonly property string statusDetail: {
        if (installState === "ready") return "Version " + updater.installedVersion + " is installed. Relaunch DSPi Console to start using it."
        if (installState === "failed") return updater.failure
        var version = "Version " + updater.currentVersion
        if (isNaN(updater.lastChecked.getTime()) || updater.checking) return version
        return version + " - last checked " + relative(updater.lastChecked)
    }
    readonly property bool attention: installState === "failed"
    readonly property bool downloadIcon: installState === "downloading" || installState === "verifying" || installState === "ready" || updater.available

    function relative(d) {
        var s = Math.max(0, (now.getTime() - d.getTime()) / 1000)
        if (s < 60) return "just now"
        if (s < 3600) { var m = Math.floor(s / 60); return m + (m === 1 ? " minute ago" : " minutes ago") }
        if (s < 86400) { var h = Math.floor(s / 3600); return h + (h === 1 ? " hour ago" : " hours ago") }
        var days = Math.floor(s / 86400)
        if (days === 1) return "yesterday"
        if (days < 7) return days + " days ago"
        return "on " + Qt.formatDate(d, Qt.DefaultLocaleShortDate)
    }

    // Who keeps this copy up to date, for the footnote
    readonly property string footnote: {
        if (updater.canReplace)
            return "DSPi Console checks GitHub for new releases at launch and once a day. Each release includes matching DSPi firmware, "
                 + "which the app offers to install when your device is connected. Betas bring new features first and may have rough edges."
        if (updater.installKind === "appimage")
            return "DSPi Console can't update itself from where it is running. Move the AppImage to a folder you can write to, "
                 + "such as ~/.local/bin, to install updates from here; until then, updates open the release page."
        if (updater.installKind === "package")
            return "This copy of DSPi Console was installed by your package manager, so it updates with it (apt, dnf or your AUR helper). "
                 + "Console still checks GitHub at launch and once a day, and opens the release page when there is something new."
        return "This copy of DSPi Console was built from source, so it can't update itself. "
             + "Console still checks GitHub at launch and once a day, and opens the release page when there is something new."
    }

    SettingsSection {
        title: "Status"
        icon: "arrow-down-circle"

        Item {
            width: parent.width
            height: status.height + 28

            Icon {
                id: statusIcon
                x: 14
                y: 14 + (titleText.height - 24) / 2
                size: 24
                name: page.attention ? "warning" : page.downloadIcon ? "arrow-down-circle" : "check-circle"
                color: page.attention ? (isMacOS ? MacColors.orange : "#ff9f0a")
                     : page.downloadIcon ? (isMacOS ? MacColors.accent : "#3a96ff")
                     : (isMacOS ? MacColors.green : "#32d74b")
            }
            Column {
                id: status
                x: statusIcon.x + statusIcon.width + 12
                y: 14
                width: parent.width - x - 14
                spacing: 4
                Text {
                    id: titleText
                    textFormat: Text.PlainText
                    width: parent.width
                    wrapMode: Text.WordWrap
                    text: page.statusTitle
                    font.pixelSize: 13
                    font.weight: Font.DemiBold
                    color: isMacOS ? MacColors.label : "white"
                }
                Text {
                    textFormat: Text.PlainText
                    width: parent.width
                    wrapMode: Text.WordWrap
                    text: page.statusDetail
                    font.pixelSize: 12
                    color: isMacOS ? MacColors.secondaryLabel : Qt.rgba(1, 1, 1, 0.55)
                }
                // Download progress (full while the download is checked)
                Item {
                    visible: page.installState === "downloading" || page.installState === "verifying"
                    width: parent.width
                    height: 12
                    Rectangle {
                        anchors.bottom: parent.bottom
                        width: parent.width
                        height: 4
                        radius: 2
                        color: isMacOS ? MacColors.quaternaryLabel : Qt.rgba(1, 1, 1, 0.14)
                        Rectangle {
                            width: parent.width * (page.installState === "verifying" ? 1 : updater.progress)
                            height: parent.height
                            radius: 2
                            color: isMacOS ? MacColors.accent : "#0a7cff"
                        }
                    }
                }
            }
        }

        // Buttons: Release Notes on the left, the actions on the right
        Item {
            width: parent.width
            height: 28 + 20
            Rectangle {
                x: 14
                width: parent.width - 14
                height: 1
                color: isMacOS ? Qt.rgba(1, 1, 1, 0.047) : Qt.rgba(1, 1, 1, 0.07)
            }
            AppButton {
                visible: updater.available && updater.releasePage.toString() !== ""
                x: 14
                anchors.verticalCenter: parent.verticalCenter
                text: "Release Notes"
                onClicked: Qt.openUrlExternally(updater.releasePage)
            }
            Row {
                anchors.right: parent.right
                anchors.rightMargin: 14
                anchors.verticalCenter: parent.verticalCenter
                spacing: 8
                AppButton {
                    visible: page.installState === "downloading"
                    text: "Cancel"
                    onClicked: updater.cancelInstall()
                }
                AppButton {
                    visible: page.installState === "ready"
                    primary: true
                    text: "Relaunch"
                    onClicked: updater.relaunch()
                }
                AppButton {
                    visible: page.installState !== "downloading" && page.installState !== "ready" && updater.available && updater.canInstall
                    enabled: !updater.installing
                    primary: true
                    text: "Install and Relaunch"
                    onClicked: updater.install(true)
                }
                AppButton {
                    enabled: !updater.checking && !updater.installing
                    text: "Check Now"
                    onClicked: updater.checkInteractively()
                }
            }
        }
    }

    SettingsSection {
        footnote: page.footnote
        SettingsSwitchRow {
            title: "Check for updates automatically"
            checked: updater.checkAutomatically
            onToggled: updater.checkAutomatically = checked
        }
        SettingsSwitchRow {
            title: "Include beta releases"
            checked: updater.includeBetas
            onToggled: updater.includeBetas = checked
        }
    }
}

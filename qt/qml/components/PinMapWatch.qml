import QtQuick 2.15
import QtQuick.Window 2.15

// Keeps the pin map's availability sweep running while this item is on
// screen (macOS PinMapWatcher); a hidden window stops it.
Item {
    width: 0
    height: 0
    readonly property bool watching: Window.window !== null && Window.visibility !== Window.Hidden
    property bool watched: false
    onWatchingChanged: sync()
    Component.onCompleted: sync()
    Component.onDestruction: if (watched) bridge.watchPinMap(false)
    function sync() {
        if (watching === watched) return
        watched = watching
        bridge.watchPinMap(watched)
    }
}

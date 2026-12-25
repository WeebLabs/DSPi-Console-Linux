import QtQuick 2.15
import DSPi 1.0

MeterItem {
    id: meterBar

    property real targetLevel: 0
    property alias clipping: meterBar.clipping
    property alias barColor: meterBar.barColor

    level: smoothedLevel

    property real smoothedLevel: 0

    // Over Bluetooth the device sends levels 4 times a second: glide from one
    // to the next instead of stepping (macOS MeterBarNSView.slowGlide)
    Behavior on smoothedLevel {
        NumberAnimation {
            duration: bridge.onBluetooth ? 250 : 60
            easing.type: Easing.Linear
        }
    }

    onTargetLevelChanged: smoothedLevel = targetLevel
}

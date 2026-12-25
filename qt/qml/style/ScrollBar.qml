import QtQuick 2.15
import QtQuick.Templates 2.15 as T

// App-wide scroll bar in the macOS overlay style: a thin rounded handle over
// the content, shown while scrolling or while the pointer is at that edge,
// then fading out.
T.ScrollBar {
    id: control

    implicitWidth: implicitContentWidth + leftPadding + rightPadding
    implicitHeight: implicitContentHeight + topPadding + bottomPadding

    padding: 2
    visible: policy !== T.ScrollBar.AlwaysOff && size < 1.0
    // Never shorter than 28 px, however long the page
    minimumSize: Math.min(1, 28 / Math.max(1, orientation === Qt.Horizontal ? width : height))

    contentItem: Rectangle {
        implicitWidth: 6
        implicitHeight: 6
        radius: 3
        color: Qt.rgba(1, 1, 1, control.pressed ? 0.55 : control.hovered ? 0.42 : 0.3)
        opacity: 0

        states: State {
            name: "shown"
            when: control.policy === T.ScrollBar.AlwaysOn || control.active
            PropertyChanges { target: control.contentItem; opacity: 1 }
        }
        transitions: [
            Transition {
                to: "shown"
                NumberAnimation { property: "opacity"; duration: 100; easing.type: Easing.OutCubic }
            },
            Transition {
                from: "shown"
                SequentialAnimation {
                    PauseAnimation { duration: 500 }
                    NumberAnimation { property: "opacity"; duration: 250; easing.type: Easing.InOutQuad }
                }
            }
        ]
    }
}

import QtQuick 2.15
import QtTest 1.15
import "../../qml/components"

// The Linkwitz editor's "Applied", against a stand-in that keeps Qp in steps
// of 1/512 as the device does.
Item {
    id: root
    width: 500; height: 500

    QtObject {
        id: bridge
        property var band: ({ f0: 50, q0: 0.707, fp: 50, qp: 0.70703125 })
        signal stateChanged()
        function filterFreq() { return band.f0 }
        function filterQ() { return band.q0 }
        function filterGain() { return band.fp }
        function filterQp() { return band.qp }
        function setLinkwitzTransform(ch, b, f0, q0, fp, qp) {
            // In place: only stateChanged tells, as with the real bridge
            band.f0 = f0; band.q0 = q0; band.fp = fp; band.qp = Math.round(qp * 512) / 512
            stateChanged()
        }
    }
    Item { id: anchor; x: 20; y: 20; width: 100; height: 28 }
    LinkwitzEditor { id: editor }

    TestCase {
        name: "Linkwitz"
        when: windowShown
        function test_applied() {
            editor.openFor(2, 0, anchor)
            verify(editor.applied)
            editor.fp = 30
            editor.qp = 0.61
            verify(!editor.applied)
            editor.apply()
            verify(editor.applied)
            editor.qp = 0.612
            verify(!editor.applied)
            editor.load()
            verify(editor.applied)
        }
    }
}

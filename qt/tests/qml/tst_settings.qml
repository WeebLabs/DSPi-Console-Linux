import QtQuick 2.15
import QtTest 1.15
import "../../qml/settings/pages"

// Settings pages against a stand-in bridge
Item {
    id: root
    width: 640
    height: 1100

    readonly property var baseHardware: ({
        rp2350: true, outputTypes: [0, 0, 0, 0], outputPins: [6, 7, 8, 9], i2sClockMode: 0, inputSource: 0, inputRate: 1,
        bckPin: 14, bckPinSlave: 26, clockPinMode: 0, mckEnabled: true, mckPin: 13, mckMultiplier: 1,
        ctrlSupported: true, uartEnabled: true, uartLive: true, uartTx: 16, uartRx: 17, uartNotify: false, uartBaud: 115200,
        i2cEnabled: true, i2cLive: true, i2cSda: 18, i2cScl: 19, i2cAddress: 0x42 })
    function withHardware(changes) {
        var h = {}, k
        for (k in baseHardware) h[k] = baseHardware[k]
        for (k in changes) h[k] = changes[k]
        bridge.hardware = h
    }

    QtObject {
        id: bridge
        property bool connected: true
        property bool onWifi: false
        property string deviceLink: "usb"
        property bool isRemote: false
        property string selectedSerial: "A"
        property int runningRate: 48000
        property var hardware: root.baseHardware
        property var pinMap: ({ avail: {} })
        property var applied: []
        signal ctrlIfaceApplied(int which, int status)
        property var lock: ({})
        function refreshRunningRate() {}
        function fetchInputLock(which, done) { done(lock) }
        function setMckEnabled() { return 2 }
        function pinOwner() { return "" }
        function refreshCtrlIfaces() {}
        function pinStartWarning() { return "" }
        function pinChoices() { return [] }
        function pinConflict() { return "" }
        function watchPinMap() {}
        function applyUartConfig() { applied = applied.concat([["uart"].concat(Array.prototype.slice.call(arguments))]) }
        function applyI2cConfig() { applied = applied.concat([["i2c"].concat(Array.prototype.slice.call(arguments))]) }
    }
    QtObject { id: wifi; function refusedOverWifi() { return false } }

    I2SPage { id: i2s; width: 640; height: 520 }
    ControlInterfacesPage { id: control; y: 540; width: 640; height: 560 }

    // The Settings row with this title
    function row(item, title) {
        for (var i = 0; i < item.children.length; i++) {
            var c = item.children[i]
            if (c.title === title && c.detail !== undefined) return c
            var found = row(c, title)
            if (found) return found
        }
        return null
    }

    TestCase {
        name: "Settings"
        when: windowShown
        function init() {
            bridge.runningRate = 48000
            root.withHardware({})
            bridge.selectedSerial = "A"
            control.loadUart(); control.loadI2c()
            control.uartResult = ""
        }

        // The device refused the change: the switch shows what it holds
        function test_a_refused_switch_goes_back() {
            root.withHardware({ mckEnabled: false })
            var mck = root.row(i2s, "Master Clock (MCK)")
            var toggle = find(mck, function (c) { return c.toggled !== undefined && c.mini === true })
            mouseClick(toggle)
            verify(i2s.statusError)
            verify(!toggle.checked)
            root.withHardware({ mckEnabled: true })
            verify(toggle.checked, "still follows the device")
        }
        function find(item, is) {
            for (var i = 0; i < item.children.length; i++) {
                if (is(item.children[i])) return item.children[i]
                var f = find(item.children[i], is)
                if (f) return f
            }
            return null
        }

        // Settings > Control Interfaces: a comparison, not a flag
        function test_a_draft_put_back_is_no_change() {
            control.uartBaud = 9600
            verify(control.uartEdited)
            root.withHardware({ uartNotify: true })
            compare(control.uartBaud, 9600, "an edit outlives a change from elsewhere")
            control.uartBaud = 115200
            control.uartNotify = true
            verify(!control.uartEdited)
            root.withHardware({ uartBaud: 9600, uartNotify: true })
            compare(control.uartBaud, 9600)
        }
        function test_revert_drops_the_old_result() {
            control.uartResult = "A pin is out of range."; control.uartResultError = true
            control.uartBaud = 9600
            find(control, function (c) { return c.text === "Revert" && c.visible }).clicked()
            compare(control.uartResult, "")
            verify(!control.uartEdited && !control.uartResultError)
        }

        function test_slave_rate_says_what_it_detects() {
            var rate = root.row(i2s, "Sample Rate")
            bridge.lock = { state: 3, detectedRate: 44100 }
            root.withHardware({ i2sClockMode: 1, inputSource: 2 })
            tryVerify(function () { return rate.detail.indexOf("(detected: 44.1 kHz)") > 0 }, 5000)
        }

        // 256x is refused at the rate the device runs at, not the stored one
        function test_mck_multiplier_follows_the_running_rate() {
            var mult = root.row(i2s, "MCK Multiplier")
            verify(mult.enabled)
            bridge.runningRate = 96000
            verify(!mult.enabled)
            compare(mult.detail, "Locked to 128x at 96 kHz.")
            bridge.runningRate = 48000
            root.withHardware({ inputRate: 2 })
            verify(mult.enabled)
        }

        // Slave mode only takes the clocks while I2S is the input
        function test_slave_mode_needs_the_i2s_input() {
            var mck = root.row(i2s, "Master Clock (MCK)")
            root.withHardware({ i2sClockMode: 1, inputSource: 0 })
            verify(mck.enabled)
            verify(mck.checked)
            root.withHardware({ i2sClockMode: 1, inputSource: 2 })
            verify(!mck.enabled)
            verify(!mck.checked)
        }

        function test_i2c_address_data() {
            return [
                { tag: "hex", text: "0x42", address: 0x42 }, { tag: "bare is hex too", text: "42", address: 0x42 },
                { tag: "letters", text: "5a", address: 0x5a }, { tag: "low", text: "0x01", address: 0x08 },
                { tag: "high", text: "7f", address: 0x77 }, { tag: "not hex", text: "zz", address: -1 },
                { tag: "too long", text: "0x142", address: -1 }, { tag: "empty", text: "", address: -1 }
            ]
        }
        function test_i2c_address(data) { compare(control.parseAddress(data.text), data.address) }
        function test_i2c_address_shows_as_hex() { compare(control.addressText(8), "0x08"); compare(control.addressText(0x5a), "0x5A") }

        // Edits made for one board must not be there to apply to the next
        function test_drafts_go_with_their_board() {
            control.uartTx = 0
            control.i2cAddress = 0x10
            // The same board again keeps them
            bridge.selectedSerial = ""
            bridge.selectedSerial = "A"
            compare(control.uartTx, 0)
            bridge.selectedSerial = "B"
            compare(control.uartTx, 16)
            compare(control.i2cAddress, 0x42)
            verify(!control.uartEdited && !control.i2cEdited)
        }
    }
}

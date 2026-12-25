import QtQuick 2.15
import QtTest 1.15
import "../../qml/settings/cs/channels.js" as Channels

// Which channels each function takes, what survives a change of function,
// and the title a display page draws on its own (macOS
// ControlSurfaceChannelsTests, ChannelLinksTests)
TestCase {
    id: tc
    name: "CsChannels"

    readonly property var big: ({ inputs: 8, outputs: 8, links: [], limiterGroups: [] })
    readonly property var small: ({ inputs: 2, outputs: 4, links: [], limiterGroups: [] })
    readonly property var linkedLayout: ({ inputs: 8, outputs: 8, limiterGroups: [0, 0, 2, 2, 0, 0, 0, 0],
        links: [{ channels: 0x0300, settings: 1 | 4, eqBands: 1, name: "Woofers" }] })
    function nd(kind, count) { return { targetKind: kind, targetCount: count } }
    readonly property var input: nd(1, 8)
    readonly property var output: nd(2, 8)
    readonly property var dsp: nd(3, 16)
    readonly property var band: nd(4, 16)
    readonly property var aux: nd(5, 16)
    readonly property var plain: nd(0, 0)
    readonly property int master: 1
    readonly property int preamp: 16
    readonly property int gain: 17
    readonly property int mute: 18
    readonly property int freq: 20
    readonly property int q: 22
    readonly property int bypass: 24
    readonly property int level: 28

    function upTo(a, b) { var l = []; for (var i = a; i < b; i++) l.push(i); return l }

    function test_choices() {
        compare(Channels.choices(big, input, preamp, 0), upTo(0, 8))
        compare(Channels.choices(big, output, gain, 0), upTo(0, 8))
        compare(Channels.choices(big, dsp, level, 0), upTo(0, 16))
        compare(Channels.choices(big, plain, master, 0), [])
        compare(Channels.choices(small, nd(2, 4), gain, 0), upTo(0, 4))
        compare(Channels.choices(small, nd(3, 6), level, 0), upTo(0, 6))
        // The descriptor's own count still limits the list
        compare(Channels.choices(big, nd(2, 3), gain, 0), [0, 1, 2])
        compare(Channels.choices(big, band, freq, 9), upTo(0, 16))
        compare(Channels.choices(big, band, freq, 20), upTo(8, 16))
        compare(Channels.choices(big, band, bypass, 23), upTo(8, 16))
        compare(Channels.choices(big, band, q, 20), [], "only frequency and bypass")
        compare(Channels.choices(big, band, freq, 12), [])
        compare(Channels.choices(small, nd(4, 6), freq, 21), [2, 3, 4, 5])
    }

    function test_bands_fit_every_selected_channel() {
        var peq = upTo(0, 10), all = peq.concat([20, 21, 22, 23])
        compare(Channels.bands(big, band, freq, 0x0300), all)
        compare(Channels.bands(big, band, freq, 0x0301), peq)
        compare(Channels.bands(big, band, q, 0x0300), peq)
        compare(Channels.bands(big, band, freq, 0), all)
        compare(Channels.bands(big, output, gain, 1), [])
    }

    function test_problems() {
        compare(Channels.problem(big, plain, master, 0, 0), "")
        compare(Channels.problem(big, output, gain, 0, 0xFF), "")
        compare(Channels.problem(big, output, gain, 0, 0), "Choose at least one channel")
        compare(Channels.problem(big, output, gain, 0, 0x0100), "A selected channel does not fit this function")
        compare(Channels.problem(big, band, freq, 20, 0x0101), "A selected channel does not fit this function")
        compare(Channels.problem(big, aux, 68, 0, 0x10), "")
        compare(Channels.problem(big, aux, 68, 0, 0x11), "Choose a single auxiliary output")
        compare(Channels.problem(big, aux, 68, 0, 0), "Choose an auxiliary output")
    }

    function test_function_change_data() {
        return [
            { tag: "same space", mask: 10, from: output, to: output, noun: mute, targets: 10, dropped: [] },
            { tag: "outputs to combined", mask: 3, from: output, to: dsp, noun: level, targets: 0x0300, dropped: [] },
            { tag: "inputs to combined", mask: 3, from: input, to: dsp, noun: level, targets: 3, dropped: [] },
            { tag: "combined to outputs", mask: 0x0303, from: dsp, to: output, noun: gain, targets: 3, dropped: [0, 1] },
            { tag: "combined to inputs", mask: 0x0303, from: dsp, to: input, noun: preamp, targets: 3, dropped: [8, 9] },
            // Input 1 is not output 1: nothing carries over, and nothing is guessed
            { tag: "input to output", mask: 1, from: input, to: output, noun: gain, targets: 0, dropped: [0] },
            { tag: "from no channels", mask: 0, from: plain, to: output, noun: gain, targets: 1, dropped: [] },
            { tag: "new record", mask: 0, from: null, to: output, noun: gain, targets: 1, dropped: [] },
            { tag: "to no channels", mask: 7, from: output, to: plain, noun: master, targets: 0, dropped: [] },
            // An aux slot number is never a channel number
            { tag: "aux to output", mask: 4, from: aux, to: output, noun: gain, targets: 0, dropped: [2] },
            { tag: "aux to aux", mask: 4, from: aux, to: aux, noun: 69, targets: 4, dropped: [] }
        ]
    }
    function test_function_change(d) {
        var r = Channels.retarget(big, d.mask, 0, d.from, d.to, d.noun)
        compare(r.targets, d.targets)
        compare(r.dropped, d.dropped)
    }
    function test_function_change_moves_a_band() {
        compare(Channels.retarget(big, 0x0300, 21, band, band, bypass).band, 21)
        var r = Channels.retarget(big, 0x0300, 21, band, band, q)
        compare([r.targets, r.band, r.dropped], [0x0300, 0, []])
    }

    function test_summary() {
        function name(i) { return "C" + i }
        function s(mask, n) { return Channels.summary(big, n, 0, 0, mask, name) }
        compare(s(0, output), "No Channels")
        compare(s(4, output), "C2")
        compare(s(7, output), "C0, C1, C2")
        compare(s(15, output), "4 Channels")
        compare(s(0xFF, output), "All Outputs")
        compare(s(0xFF, input), "All Inputs")
        compare(s(0xFF, dsp), "All Inputs")
        compare(s(0xFF00, dsp), "All Outputs")
        compare(s(0xFFFF, dsp), "All Channels")
        compare(s(0, aux), "No Auxiliary Output")
    }
    // A count stands in for a list too long to read, and the names stay available
    function test_long_names_collapse() {
        function name(i) { return "Subwoofer Front " + i }
        compare(Channels.summary(big, output, 0, 0, 1, name), "Subwoofer Front 0")
        compare(Channels.summary(big, output, 0, 0, 3, name), "2 Channels")
        compare(Channels.collapsedNames(big, output, 0, 0, 3, name), "Subwoofer Front 0, Subwoofer Front 1")
        compare(Channels.collapsedNames(big, output, 0, 0, 1, name), "")
        compare(Channels.collapsedNames(big, output, 0, 0, 0xFF, name), "", "All Outputs says it already")
        compare(Channels.collapsedNames(big, output, 0, 0, 0, name), "")
    }
    function test_crossover_note() {
        verify(Channels.inputsHideCrossover(big, band, freq, 0x0101))
        verify(!Channels.inputsHideCrossover(big, band, freq, 0x0100))
        verify(!Channels.inputsHideCrossover(big, band, q, 1))
        verify(!Channels.inputsHideCrossover(big, dsp, level, 1))
    }

    // ── Links ──
    function test_linked() {
        function l(n, noun, b) { return Channels.linked(linkedLayout, n, noun, b) }
        compare(l(output, gain, 0), [{ targets: 3, name: "Woofers" }])
        compare(l(output, mute, 0), [])
        compare(l(band, freq, 0), [{ targets: 0x0300, name: "Woofers" }])
        compare(l(band, freq, 1), [], "band 2 is not linked")
        compare(l(band, freq, 20), [], "the crossover is not linked")
        compare(l(output, 75, 0), [{ targets: 12, name: "Limiter Group 2" }])
        compare(l(output, 77, 0), [])
    }
    function test_linked_text() {
        function name(i) { return "Out " + (i + 1) }
        function s(mask) { return Channels.summary(linkedLayout, output, gain, 0, mask, name) }
        compare(s(3), "Woofers")
        compare(s(1), "Woofers", "one member moves them both")
        compare(s(7), "Woofers, Out 3")
        compare(s(0xFF), "All Outputs")
        compare(Channels.collapsedNames(linkedLayout, output, gain, 0, 3, name), "Out 1, Out 2")
        compare(Channels.collapsedNames(linkedLayout, output, gain, 0, 4, name), "")
        verify(Channels.isOneLink(linkedLayout, output, gain, 0, 3))
        verify(!Channels.isOneLink(linkedLayout, output, gain, 0, 7))
        // A new control starts on the whole link
        compare(Channels.retarget(linkedLayout, 0, 0, null, output, gain).targets, 3)
        var unnamed = JSON.parse(JSON.stringify(linkedLayout))
        unnamed.links[0].name = ""
        compare(Channels.summary(unnamed, output, gain, 0, 3, name), "Out 1, Out 2")
    }
    // A pair to a row, a link as one row where its first channel would be
    function test_rows() {
        var s = Channels.sections(linkedLayout, dsp, gain, 0)
        compare(s.map(function (x) { return x.title }), ["Inputs", "Outputs"])
        compare(s[0].rows.map(function (r) { return r.channels }), [[0, 1], [2, 3], [4, 5], [6, 7]])
        compare(s[1].rows[0].link.name, "Woofers")
        compare(s[1].rows[1].channels, [10, 11])
        compare(Channels.sections(big, band, freq, 20).length, 1, "no inputs with a crossover band")
    }

    // ── Page labels ──
    function title(noun, targets, n, base, index, columns, auxName) {
        return Channels.pageLabel(big, n, { noun: noun, targets: targets, index: index || 0 }, base, columns || 21,
                                  function () { return auxName || "" })
    }
    function test_automatic_labels() {
        compare(title(gain, 4, output, "Gain"), "Out3 Gain")
        compare(title(gain, 15, output, "Gain"), "Out1-4 Gain")
        compare(title(mute, 3, output, "Mute"), "Out1,2 Mute")
        compare(title(preamp, 5, input, "Preamp"), "In1,3 Preamp")
        compare(title(gain, 0xFF, output, "Gain"), "All Out Gain")
        compare(title(level, 0xFFFF, dsp, "Level"), "All Ch Level")
        compare(title(freq, 0x0300, band, "Freq", 3), "Out1,2 B4 Freq")
        compare(title(freq, 0x3F00, band, "Freq", 20), "Out1-6 X1 Freq")
        compare(title(freq, 4, band, "Freq", 3), "In3 B4 Freq")
        compare(title(level, 0x00FF, dsp, "Level"), "All In Level")
        compare(title(level, 0xFF00, dsp, "Level"), "All Out Level")
        compare(title(level, 0x0101, dsp, "Level"), "2 ch Level")
        compare(title(master, 0, plain, "Max Volume"), "Max Volume")
        compare(title(gain, 0, output, "Gain"), "Gain")
        compare(title(gain, 0x57, output, "Gain"), "Out1,2,3,5,7 Gain")
        compare(title(gain, 0x57, output, "Gain", 0, 16), "5 ch Gain")
        compare(title(freq, 0x5700, band, "Freq", 3, 16), "5 ch B4 Freq")
        compare([1, 2, 6].map(Channels.displayColumns), [16, 20, 21])
        compare(title(68, 8, aux, "Aux"), "Aux 4")
        compare(title(69, 8, aux, "Aux"), "Aux 4 Level")
        compare(title(69, 8, aux, "Aux", 0, 21, "Lamp"), "Lamp Level")
        compare([92, 93, 94, 17].map(Channels.drawsTitle), [false, false, false, true])
    }
}

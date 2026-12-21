import QtQuick 2.15

// Asks for a hub's pairing PIN (macOS PairingPrompt / PairingSheet): one
// prompt at a time from dspiLink.pairingPrompts, oldest first. Pair sends the
// digits typed; Cancel, Esc or a click outside answers with no PIN, and the
// core goes back to the device it was on. The next prompt opens 0.3 s after
// the last one closes, as the macOS sheet waits for the closing one.
Item {
    id: root
    property var current: null          // the prompt on screen
    property var answeredIds: []         // answered, until the core drops them

    function next() {
        if (current !== null || dialog.opened) return
        var prompts = dspiLink.pairingPrompts
        for (var i = 0; i < prompts.length; i++) {
            if (answeredIds.indexOf(prompts[i].id) >= 0) continue
            current = prompts[i]
            dialog.title = "Pair with " + current.hub_name
            dialog.message = current.instructions
            dialog.inputText = ""
            dialog.open()
            return
        }
    }

    Connections {
        target: dspiLink
        function onPairingPromptsChanged() {
            // Forget answered ids the core no longer lists
            var live = dspiLink.pairingPrompts.map(function (p) { return p.id })
            root.answeredIds = root.answeredIds.filter(function (id) { return live.indexOf(id) >= 0 })
            // A prompt withdrawn while on screen (the hub went away)
            if (root.current !== null && live.indexOf(root.current.id) < 0) {
                root.current = null
                dialog.answered = true
                dialog.close()
            }
            if (!gap.running) root.next()
        }
    }

    Timer {
        id: gap
        interval: 300
        onTriggered: root.next()
    }

    AppDialog {
        id: dialog
        icon: "lock"
        width: Math.min(340, parent ? parent.width - 48 : 340)
        hasInput: true
        maxLength: 6
        placeholder: "000000"
        inputValidator: RegularExpressionValidator { regularExpression: /[0-9]{0,6}/ }
        primaryEnabled: inputText !== ""
        buttons: [{ key: "cancel", text: "Cancel" }, { key: "pair", text: "Pair", role: "primary" }]
        onChosen: {
            var p = root.current
            root.current = null
            if (p === null) return
            root.answeredIds = root.answeredIds.concat([p.id])
            dspiLink.answerPairing(p.id, key === "pair" ? inputText : "")
            gap.restart()
        }
    }
}

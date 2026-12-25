# Update requirements

Two updates are recorded here. **Beta 4 is current**; the Beta 3 section below
it is kept as history, and its UI rules still apply.

# Beta 4 update (2026-12-25)

## Goal, in the owner's words

"Pull DSPi, DSPi Console Mac and DSPi Link repos. Evaluate them and write a
phased plan to bring this Linux console fully up to parity. The macOS client is
a fully working reference, so you will work and test until this console is fully
up to date and working. You will follow the existing Linux console UI design.
Any broken functions or generic Linux elements are a failure."

- Target: firmware **v1.1.7-beta4** (`DSPi` branch `release/v1.1.7`, 309cfdc,
  wire format V42), macOS Console `release/v1.1.7` (eab86e7), DSPi Link `main`
  (2f3b7af).
- macOS is the behavioural and visual reference. Read its code before writing
  ours, port its tests where they cover logic, and compare again afterwards.
- UI follows the "UI design language" section of `CLAUDE.md`: shared
  components, palette, type, spacing and scale. No stock Qt Quick Controls.
  Every new or changed screen is rendered offscreen and looked at.

## Limits for this update

- **The attached Pico 2 W may be used freely** (owner, 2026-12-25: "dspi pico
  2w is now attached. do with it as you need. don't worry about backup or
  restoring"): flash it, rewrite its presets, settings and pins. This covers
  the board attached over USB, not other DSPis on the network. One user of the
  board at a time: an agent uses it only when its brief says it holds it.
- Test first with unit tests, vendored fixtures, the fake devices and offscreen
  renders, then on the board.
- **Do not commit or push in the owner's checkout.** Never touch
  `channel_editor.png`.
- **Keep commands fast.** Split slow work (test suites, builds) into
  independent parts run at the same time, without skipping any check and
  without overloading the machine. Scripts that check or measure something
  should finish in about a minute.
- Before deleting anything you did not create, look at what it holds.

---

# Beta 3 update (2026-12-20, finished)

These are the owner's requirements for this update, stated on 2026-12-20. They
are binding on the orchestrator and on every agent. Every agent brief must tell
the agent to read this file first. Nothing here may be dropped or weakened
because a conversation was compacted.

## Goal

1. Bring the Linux Console to **complete feature parity with the v1.1.7 Beta 3
   Consoles for Windows and macOS** (target is 1.1.7 beta 3, not the 1.1.6 line).
2. Fix the bug where **the spectrum analyser's dB scale does not match or follow
   that of the response graph**.

## References

- Pull and use up-to-date copies of the **DSPi Link**, **DSPi Console for
  Windows** and **DSPi Console for macOS** repos (`WeebLabs/DSPi-Link`,
  `WeebLabs/DSPi-Console-Windows`, `WeebLabs/DSPi-Console`), plus the firmware
  (`WeebLabs/DSPi`), at `v1.1.7-beta3`.
- **The macOS version is the reference and works well.** There is no excuse for
  new bugs or broken functionality when a working implementation is there for
  comparative analysis. Agents must know this and must compare against the
  macOS code before and after writing their own, not invent behaviour.

## Process

- Find **all** gaps between the current state and Beta 3, then devise a **phase
  plan** that reaches complete parity.
- The orchestrator runs the update with **Opus agents**. After **each phase** it
  checks the agents' work, directs them to make any required fixes, and then
  **commits**.
- Each phase is completed **autonomously**, using best judgement. Permission is
  given to use all necessary system resources and take any system action the
  work requires.
- **Under no circumstances generate a user prompt.** The owner is unavailable
  until completion. Do not ask questions, do not wait for approval; decide,
  record the decision, and carry on.
- Make **as much progress as possible**. Real-world testing is left to the very
  end. Features that need verification with other instances (DSPi Link and the
  like) are built and tested as far as possible without them; that verification
  is not done in this run.

## Test hardware (added by the owner, 2026-12-20)

- **An RP2350 DSPi is connected and may be used for testing.**
- It may be **flashed and re-flashed as many times as desired** (1.1.6 and
  1.1.7 firmware, in either direction).
- **No configuration needs to be backed up or restored.** Presets, settings and
  pin assignments on the board are disposable.
- This replaces the earlier "do not drive the app against the connected DSPi"
  rule for this update: agents may run the core's tests, command-line probes
  and the app itself against the board, and should do so to verify their work
  against real firmware rather than leaving it untested.
- One user of the board at a time. An agent must not use the board unless its
  brief says it holds it for that phase, and must leave it running 1.1.7-beta3
  firmware and reachable over USB when it finishes.
- The connected RP2350 has no radio. RP2040 behaviour and a second machine for
  DSPi Link remain for the owner's final testing.
- **A DSPi on Wi-Fi may also be used (added by the owner, 2026-12-21):** serial
  `0887653443F4D55C`, at 192.168.1.36 when last seen, open mode. The owner:
  "you may use the DSPi that's on WiFi" and "don't worry about backing it up
  or restoring settings". Its presets and settings are disposable, like the
  RP2350's. It is not connected over USB, so its wireless settings cannot be
  changed and it cannot be flashed.

## UI

- **UI design must follow the existing conventions within the application.**
- Generic unstyled Linux widgets, controls, dropdowns, text or other elements
  that do not match the current design language are a **failure** and will be
  fixed until correct.
- In practice: follow the "UI design language" section of `CLAUDE.md` exactly
  (shared components in `qt/qml/components/`, palette, type, spacing, scale;
  no stock Qt Quick Controls `Menu`, `Dialog`, `ComboBox`, `Switch`, `Slider`
  or bare `TextField`), mirror the macOS layout of the screen being ported, and
  check an offscreen render against the existing windows before calling UI done.

## Standing project rules (from `CLAUDE.md`, still in force)

- Build, lint, render offscreen and run unit tests for every change. Hardware
  use follows "Test hardware" above.
- Never redraw anything unnecessarily; no `stateChanged` per mouse move or frame.
- Change only what the phase asks for; no app-wide restyling as a side effect.
- Never commit `channel_editor.png`. Work on `main`. Do not push.

## Where things are

- Phase plan and status: `Documentation/parity-plan.md`.
- This file: `Documentation/update-requirements.md`.

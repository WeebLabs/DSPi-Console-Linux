# DSPi Console Linux — Parity Plan

## Update to v1.1.7 Beta 4 (started 2026-12-25)

Goal: full parity with the macOS Console at `release/v1.1.7` (eab86e7) on
firmware **v1.1.7-beta4** (wire format V42, `DSPi` 309cfdc), with DSPi Link
2f3b7af. Requirements: `update-requirements.md`, binding. Gap analyses with
file and line on both sides are in `gaps-1.1.7-beta4/`: `A-protocol-link.md`,
`B-saving-presets-outputs.md`, `C-tone-links-automations.md`, `D-wireless.md`,
`E-residual-ui.md`.

Where Linux stood: it matched beta 3 (V38). Beta 4 renumbered and removed
commands, reordered the bulk format and moved saving into the device, so the
beta 3 build cannot complete its first read of a beta 4 board.

| Phase | Scope | Depends on | State |
|---|---|---|---|
| 1 | **Core on V42.** Registry, bulk format, notifications 0x15-0x18, commands, preset directory, preset files, Control Surfaces records (caps v30) and nouns 94-115, backup and Link on the new ids; core API for tone, links, output count, saving, preset options and undo, erase, LED, source masks; the hub refuses a control client's bulk write that rewires the board; repeated writes coalesced; compatibility banners | - | Done; board tests pass |
| 2 | **Saving, presets, outputs.** Settings save themselves (save bar, Keep / Discard, Undo, Save Now), Preset Options, Undo Save / Clear, Save Preset, Reset Sound, Erase Device, output count and switch, pin planner, number fields send only what was typed | 1 | Done; tried on the board |
| 3 | **Tone and channel links.** Tone window (Standard, Quad 33, Quad 34), loudness bass-only, link pop-up on the channel page, moving one channel of a link alone, sidebar tint | 1 | Done; tried on the board |
| 4 | **Control Surfaces and automations.** Channel checklist in place of groups, display page labels, new nouns; the Macros page becomes Automations with triggers, conditions, actions and the pause switch | 1, 3 | Done; tried on the board, without real buttons, remote or display |
| 5 | **Wireless inputs.** Wi-Fi Inputs section (AirPlay, VBAN with stream name, Auto Switch), source masks in the picker, wireless statistics, codec names | 1 | Done; tried on the board except playing over AirPlay, VBAN or Bluetooth |
| 6 | **Links to the board.** Bluetooth LE control over BlueZ; USB over Wi-Fi over Bluetooth; losing USB is a disconnect; the awaited board; auto-connect when idle; per-link timeouts and poll limits | 1, 5 | Done against a fake device and a stand-in for BlueZ; never on a real Bluetooth radio |
| 7 | **Backup.** macOS `.dspibackup` schema 2 written, both formats read; preset options, own wiring, automations, wireless sources; a stopped restore puts things back | 2, 3, 4, 5 | Done; tried on the board, not with a file from a real macOS Console |
| 8 | **Older gaps and look.** Everything in `E-residual-ui.md` | 2-6 | Done; tried on the board |
| 9 | **Finish.** Independent review against macOS, renders of every changed screen, board sweep, What's New, README, packaging metadata | all | Done; the list below still needs hands or hardware |

Released as v1.1.7 on 2026-12-27 with the final firmware (`DSPi` b532a33). It
keeps wire format V42 and the command registry of beta 4.

### Decisions

- **Bluetooth LE** gets a real Linux transport (BlueZ over D-Bus, using the
  `zbus` dependency the core already has), not only recognition in Link.
- **USB to Wi-Fi failover is removed**, as macOS did: a board that drops off USB
  has lost power.
- **Backups** use the macOS schema so files move between the two Consoles. The
  existing choice of which sections to restore stays: it is an addition, not a
  difference in behaviour, and everything is ticked by default.
- **aptX streams are named as aptX** in Statistics (macOS too, since b7bec47).
- **BLE control during Wi-Fi audio** follows the firmware (849b339, it stays
  on), not the older sentence in the Link specification.
- **New Token** leaves Wi-Fi control off when only Bluetooth control is on (macOS
  too, since 721c7a7).
- The board LED mode and the AAC / aptX switches have no UI on macOS, so none
  here; the core can set the LED.

### Awaiting owner testing (beta 4)

- Bluetooth: control over a real radio, and playing over it.
- Playing over AirPlay and VBAN; Wi-Fi control of a real board.
- A physical display, IR remote, buttons and knobs.
- An RP2040 board, and a board still on 1.1.6.
- Backup files exchanged with a real macOS Console.
- On a real desktop: drags and animations with the GPU renderer, the tray, the
  system keyring, sleep and wake.
- DSPi Link between two machines.
- The AppImage (built up to the packing step offline); the `.deb` and `.rpm`
  build, install and start in their containers.

---

## Update to v1.1.7 Beta 3 (started 2026-12-20)

Goal: complete feature parity with the macOS and Windows Consoles at
**v1.1.7-beta3**, on firmware v1.1.7-beta3 (paged vendor protocol, wire V38).
The owner's requirements are in `update-requirements.md` and are binding. The
gap analyses this plan is built from are in `gaps-1.1.7/`:
`A-protocol.md` (wire protocol and core), `B-features.md` (app features),
`C-link.md` (DSPi Link), `D-wifi.md` (Wi-Fi and Bluetooth).

Each phase is done by an Opus agent, checked by the orchestrator (build, tests,
offscreen renders, an independent review against the macOS code, and the
connected RP2350 where it applies), fixed, then committed.

| Phase | Scope | Depends on | State |
|---|---|---|---|
| 0 | Analyser dB scale follows the response graph's dB axis | - | Done: one dB of spectrum is one dB on the graph, at every zoom and pan (the first version, 915b839, followed the axis at about 2:1) |
| 1 | **Core protocol port.** Command registry and generated constants; `Transport` trait with USB behind it; STALL / `SYS.LAST_RESULT` refusals, busy retries, write ordering; probe and gate, page capability cache; legacy 1.1.6 boards identified but never written to; V38 model (16 channels, PDM gone, new sections round-trip); every call site on paged commands; band writer; notifications (new events, echo filtering); RTA, siggen, CS, stats on the new commands; preset files on V38; updater handshake for 1.1.6 and 1.1.7, bundled 1.1.7-beta3 UF2s, app version; refusals over the C ABI; bridge channel map and PDM removed from the UI. Opt-in hardware sweep against the RP2350 | - | Done; verified on the RP2350 (1.1.6 and 1.1.7), reviewed against macOS |
| 2 | **Notices and device basics.** Refused-write notice in the status row; legacy-board banner; output latency (Global Parameters, save-bar draft); device name (edit, picker); input source names (Inputs page, sidebar rename); Stats: ring health, fill against the ring, PDM out, late writes, active-source names; small fixes since beta4 (DAC mute 5 ms, ADAT out on GPIO 0, filter import headers, crossfeed caption, I2S unused pairs) | 1 | Done, verified on the RP2350 |
| 3 | **Pins and I/O.** Pin availability from the board (pickers with held pins named, Overview "Stored, Not in Use", ordered pin moves, refusals naming the holder, "Pins changed on load"); input blocks (Enable S/PDIF / I2S / ADAT, source picker filtered); PWM outputs (type, pin pair, quality, latency caption) | 2 | Done; verified on the RP2350 |
| 4 | **Processing.** AC-3 / DTS decoding (Inputs section, Stats BITSTREAM, decoded input labels); Upmixer v2 (profiles, layout cards, clickable room, matrix UPMIX badge, v1 preset migration); Stereo Spatializer window (Ctrl+Shift+R). Each with preset-file and unsaved-changes coverage | 1 | Done; verified on the RP2350 (no encoded AC-3/DTS source was available, so decoding itself is untested) |
| 5 | **Control Surfaces v21-v24 and Bluetooth input.** Nouns 79-93, Device and Bluetooth families, band picker, page table, Text Scroll Speed, separate SDA/SCL; Bluetooth section on Inputs (Apply/Revert, Auto Switch, Forget Pairings), source 7, notifications 0x12-0x14, gated on `RADIO.PRESENCE` | 2, 3 | Done. Control Surfaces verified on the RP2350; Bluetooth gated off on it (no radio), untested on radio hardware |
| 6 | **Application.** Software Update (GitHub checker, beta toggle, Settings page, menu item; in-place install for the AppImage, notify-only for deb/rpm/AUR); What's New for 1.1.6-beta5 to 1.1.7-beta3; device backup and restore (`.dspibackup`, as on Windows) | 1 | Done. Software Update with signed AppImage install (Install then Relaunch not clicked through; no published release is signed yet). Device backup and restore verified on the RP2350 and, over Wi-Fi, on a real radio board |
| 7 | **DSPi Link hub.** L0 vendored spec, frames, messages, policy with fixture tests; L2a hub core (registry, router, polls, relay, snapshots, auth, locks); L2b local UI through the hub as session 1; L3 server (HTTP, bundled web UI, WebSocket, origin and peer gate); L4 sharing service, mDNS (Avahi over D-Bus, `mdns-sd` fallback), keep-awake, Networking page hub half | 1 | Done; tested on the RP2350 with an independent WebSocket peer and two Console instances on one machine. No TLS (`wss`) hubs. Awaits a second machine, phone and ESP32 bridge. The hub also shares a board reached over Wi-Fi (checked on a real Wi-Fi board); USB to Wi-Fi failover while sharing is unit-tested only |
| 8 | **DSPi Link client.** L5 client, network transport, composite device list, hub browser, token store; L6 Other Hubs, Add by Address, picker routes, pairing sheet, no firmware over a hub; L7 analyser sharing (driving / following, Take control) | 7 | Done; tested on the RP2350 with an independent WebSocket peer and two Console instances on one machine. No TLS (`wss`) hubs. Awaits a second machine, phone and ESP32 bridge |
| 9 | **Wi-Fi devices.** W1 wire codec and fake device (firmware `ctrl_wire.c` compiled into tests); W2 UDP engine and device link; W3 telemetry push, disposable display reads; W4 radio decoders, USB adoption, token store, presence gate; W6 discovery and USB/Wi-Fi failover; W7-W9 bridge, Wireless page, join sheet, picker, Take Control, wired-only gating | 1, 5, 7 | Done against a fake device built from the firmware's packet code (two app instances: discovery, control, telemetry, Take Control, link loss). Also checked against a real Wi-Fi DSPi (discovery, control, telemetry, Take Control, link loss, backup and restore). Not run on hardware: joining a network, provisioning, Bluetooth, USB/Wi-Fi failover |
| 10 | **Service mode.** Tray icon, close to tray, start hidden, XDG autostart, single instance | 7 | Done: tray icon, close to tray, start in tray, open at login, single instance, clean shutdown on SIGTERM (clients get 4003). Not run: the unsaved-changes prompt while hidden, and the updater relaunch |
| 11 | **Release prep.** README, metainfo, PKGBUILD, packaging (QtDBus in the AppImage, Avahi recommended in deb/rpm/AUR), full regression sweep on the RP2350, list of what awaits the owner's real-world testing | all | Done: docs, metainfo, PKGBUILD and packages for 1.1.7-beta3 built (AppImage, tar.gz, deb, rpm; AppImage starts); no RP2350 sweep in this step, `_commit` set at tagging |

Decisions taken without the owner (no prompts in this run):

- **Analyser scale (phase 0).** macOS and Windows give the spectrum a fixed
  floor-to-ceiling scale that ignores the graph's dB axis. The owner reported
  that as a bug, so on Linux the overlay is locked to the graph's grid: same
  picture at the default view, and it scales and pans with the dB axis.
- **Software Update on Linux.** In-place install only for the AppImage; package
  installs are told an update exists.
- **Link hub follows the Windows hub** where Linux shares its constraint (usbfs
  caps a control transfer at one page, so single-shot bulk is served chunked),
  always tunnels to vendor interface 2, and does not record a writer for
  commands that never notify.
- **Radio features are gated on `RADIO.PRESENCE`** as on Windows, since every
  1.1.7 board carries the RADIO page.
- **AirPlay** is not exposed by either Console and is out of scope.

### Awaiting owner testing

- An RP2040 board.
- A second machine, a phone browser and an ESP32 bridge against the Linux hub.
- A macOS or Windows hub from Linux.
- On a radio board: joining a Wi-Fi network, provisioning and token setup over
  USB.
- Bluetooth input.
- USB to Wi-Fi failover with a physical unplug (and back).
- A real AC-3 / DTS stream.
- Sleep and wake.
- AppImage Install, then Relaunch, from a signed published release.
- The tray on GNOME without an indicator extension.
- The unsaved-changes prompt while hidden in the tray.
- The analyser spectrum over Wi-Fi with audio playing.
- On-graph PEQ drag and wheel by hand.

### Known limits

- No TLS (`wss`) hubs: the client and the hub speak plain `ws` only.

---

## Earlier work: parity with 1.1.6 (wire V32)

Goal: bring the Linux Console up to the macOS Console (the reference) and the
Windows Console, against firmware **1.1.6 (wire format V32)**.

References (cloned for comparison):
- macOS: `WeebLabs/DSPi-Console`, branch `release/v1.1.6` (1.1.6-beta4). The README
  is the behavioural spec; the code breaks ties.
- Windows: `WeebLabs/DSPi-Console-Windows` (`docs/macos-parity-plan.md` lists the
  same phases with notes on firmware quirks).
- Firmware: `WeebLabs/DSPi`, branch `release/v1.1.6` (`firmware/DSPi/bulk_params.h`,
  `config.h`, `vendor_commands.c`).

## Status

| Phase | Scope | State |
|---|---|---|
| 0 | Core protocol V32: new USB VID 0x2E8B, 17-channel unified model, chunked bulk get/set, 7-byte platform reply, 41-byte status, 5-bit EQ band wValue, all PEQ types (0-13) incl. Linkwitz Transform, crossover types (32-63) and their response math, band bypass, per-input preamp, master/user volume, output-config and master-volume modes, deferred preset load/save/delete, firmware compatibility check. Bridge maps app ids to wire channels; sidebar/matrix show active inputs; filter rows offer all PEQ types and band bypass | Done, untested on hardware |
| 1 | Channel pages: input header (Link n/n+1 with keep-which dialog, per-device links, preamp, Clear PEQ), output card (routing preview for inputs 1-2, gain, delay, mute, limiter button + settings popup with gain-reduction indicator), band list (bypass dots, per-band colours, Enable/Bypass All, Clear All, PEQ/XO tabs, crossover rows), type menu with slope submenus, Linkwitz Transform editor (outputs only), User/Master volume in the sidebar, Copy/Paste Parameters (sidebar right-click, Ctrl+C/V), Ctrl+scroll value stepping | Done, untested on hardware |
| UI | Sidebar to the macOS layout (meters, pills toggle curves, quick-access icons, Preset/Source/Volume), matrix mixer rebuilt to the macOS layout, client-side titlebar with menu button, KDE shadow (focused only) and sidebar blur via KWindowEffects, graph legend pills removed | Done |
| 2 | Device notifications (bulk IN EP 0x83, protocol v2): listener thread in the core, PARAM_CHANGED patched into the state by bulk offset (own HOST_SET echoes ignored), BULK_INVALIDATED / sequence gap / overflow re-read everything, PRESET_LOADED updates the active slot, INPUT_FORMAT re-polls status. The bridge applies a batch at most every 30 ms with one stateChanged, recomputing only the curves of channels whose bands changed. Siggen, ADAT, I2S-slave, IR-learn and aux events are left for the phases that add those features | Done; verified on hardware (OS volume → UAC1 user volume, own-write echoes, reconnect after reflash) |
| 3 | Tool windows: volume leveller, loudness/crossfeed output masks, psychoacoustic bass, subharmonic synth, tube modeller, stereo upmixer, output limiter | Leveller, Psychoacoustic Bass, Crossfeed (with output pairs), Loudness (ISO 226 curve, output mask), Subharmonic Synthesizer (bands graph, headroom cost, selectivity, ceiling, LF boost, sub meters, solo latch cleared on close, link pairs), Tube Modeller (Basic: tube shelf and showcase with output-peak glow; Advanced: transfer curve with 2nd/3rd harmonic readout, character, rectifier, output stage) and Stereo Upmixer (RP2350: live status gauges, Sinner/Logician engines; matrix shows the derived C/Ls/Rs rows) windows on the shared ToolHeader / ParamRow / ChannelChips / SegmentedControl components. The output limiter is the per-output popup from phase 1 | Done, untested on hardware |
| 4 | Signal generator, statistics (buffer stats), interrupt monitor | Signal Generator window (core `siggen.rs`: caps and type descriptors, config read back after each start since the device ACKs refusals, status polled every 300 ms while playing and refreshed on NOTIFY 0x07; 15 signal tiles, outputs that cycle on / inverted / off with the walked output outlined, level, parameters, timing, RAW with a tweeter warning, decorrelate, walk; live edits re-applied 350 ms after the last change; Ctrl+Shift+G), Identify on sidebar output rows and matrix output headers. System Statistics rebuilt to the macOS three columns (core `stats.rs`: status counters, buffer stats with Reset Watermarks, S/PDIF receiver and channel status): system figures, output and PDM over/underruns, S/PDIF DMA starvation with timers, buffer fill rows with 15 s traces, S/PDIF input, LG Sound Sync, ADAT output, I2S slave clock; polled only while open. Interrupt Monitor (core `monitor.rs`: every notification logged, last 2000, decoded with field names by bulk offset; Pause, Clear, Copy; Ctrl+Shift+I). Untested on hardware |
| 5 | Spectrum analyser (RTA): engine, graph overlay, bar strip | Core `rta.rs` (protocol V3): caps and band-centre probe, a worker thread polling every 60 ms off the GUI thread (config push with read-back verify and give-up after 3, GET_BANDS_ALL / GET_BANDS, single-channel bins with torn-read retry, status every 500 ms, STOP 300 ms after the last view leaves), stale frames silenced, bins averaged in power and 1/6-octave smoothed, populated-band mask from the firmware geometry; a bus lock keeps polls out of chunked bulk sessions. `RtaController` merges view subscriptions (newest picks the tap). Graph overlay (fill, line, peak contour, bins blended above the bass bank), RTA bar strip on the dashboard and channel pages (1-4 columns, drag height, gear), graph gear popover (Inputs/Outputs, channel chips, FFT Graph / RTA Bars per dashboard and channel pages, Graph Setup page: scale, grid and labels with grid opacity, curves; Pop Out Graph), pop-out Filter Response window (follows the main window's channels or keeps its own via legend pills), spectrum drawn between the grid and the curves with a blurred glow, views paused while their window is minimised, Spectrum Analyser window (Curves / Bars / Both, per-window hiding, status bar; Ctrl+Shift+A), Spectrum Analyser settings page. Untested on hardware |
| 6 | On-graph editing; phase graphing (core already computes phase curves) | `PeqEditorItem` over the graph edits the open channel: lobes, combined curve, band dots; drag (Shift fine, Alt one axis, Ctrl Q), click/Ctrl/Shift selection, marquee, Alt-click bypass, double-click adds a bell in the first free band, wheel Q (Ctrl gain), arrows/Tab/Delete/Ctrl+A/Esc, right-click menu (slope, bypass, invert, delete, select all), HUD with editable frequency/gain/Q and a shape page, Ctrl-click shape card for a new band, dragging a new band out of the curve, pointer frequency/level readouts. The band list shares the graph selection: selected rows tinted with a band-colour bar, rows hovered on the graph lit, a row under the pointer lights its dot and lobe, clicking a band number selects it (Ctrl toggles, Shift takes a run of rows), and the list scrolls to a band selected on the graph or rested on for 250 ms. Hover and chip follow macOS: hovering a dot or a fill lights the band and its row, the chip stays on the selection (else follows the hovered dot), the chip's band stays lit, lobe outlines fade with the dots, bypassed bands keep a trace of their colour, and the wheel and Alt-click act on the selection only when the band is in it. Live writes at most every 30 ms, one commit on release. Dotted phase trace with a degree axis; Graphing settings for phase, unwrap and readouts. Done, untested on hardware |
| 7 | Settings: inputs (S/PDIF ×4, I2S multichannel, ADAT, clock modes), outputs (types, I2S/MCK, ADAT out), DAC hardware mute, LG Sound Sync, UART/I2C control | Pages Overview (GPIO map by role), Inputs (S/PDIF count/pins + LG Sound Sync, I2S input clock mode with confirm/lock status/channels/data pins, ADAT input with free-running warning and lock status), Outputs (slot type + pin, ADAT output with state), I2S Configuration (BCK, unified/split, slave BCK, MCK on/pin/multiplier, input rate), Global Parameters gains External Mute Control (staged, read back, test pulse), Control Interfaces (UART/I2C drafts with Apply, live/inactive pills). Pin pickers list only free pins (`pinOwners`). Hardware edits in independent mode raise the save bar (Save = Save Output Config). Done, untested on hardware |
| 8 | Control Surfaces + IR remote; presets "Copy to…", "Save as default", preset files | Done, untested on hardware: preset right-click menu; File menu Import/Export Device Configuration (`.dspipreset`, shared with macOS/Windows; volume and hardware options) and Import/Export Filters (REW/AutoEQ text, channel picker); Control Surfaces (core `cs.rs`, `CsController`): Control Surfaces page (controls, IR remote with learn flow, display with dashboard pages), Channel Groups, Macros (run/stop), Auxiliary Outputs (live switch and level); Save/Revert on the Settings save bar; live CS pins in the pin map |
| 9 | Firmware updater (bootloader + UF2 install), onboarding, What's New | Done, untested on hardware: Firmware Update window (bundled 1.1.6-beta4 UF2s; restart into BOOTSEL, udisks mount of the RPI-RP2/RP2350 drive, chunked synced write, version check on return), version-mismatch banner, Getting Started wizard (first launch for new users; Help), What's New (once after an update; Help), Help menu. The macOS basics tour and first-open hints are switched off in its 1.1.6 build, so they are not ported |
| 10 | AutoEQ, and the gaps a README audit found | AutoEQ done (untested on hardware): browser (Ctrl+Shift+B), favourites in the menu, apply to inputs 1-2, Update Database (rebuild from GitHub, import, reset); app menu regrouped as Device / File / AutoEQ / Effects / Tools / Help submenus (Save Master Volume and Save Output Config always listed, as on macOS). Unsaved changes done (core `presetdiff.rs` baseline and diff, macOS wording; a save icon by the preset name where macOS shows `*`; Save/Discard/Cancel before a preset switch, Copy to and closing the window); Commit / Revert / Factory Reset confirm and report as on macOS; empty preset slots selectable, failed loads reported. Device switching done in the existing footer status (layout kept): a menu of DSPis when several are attached, right-click to rescan and reconnect, the last connection error in the tooltip, "No Devices" in red; switching asks about unsaved Settings and preset changes. Dashboard: fixed output pairs, delays, dashes for unused bands, and the layout gear (Auto or 1-3 cards per row, remembered); cards refresh in place instead of being rebuilt. Window-opening shortcuts work from any window (Ctrl+Shift+M closes the Matrix from its own window); Ctrl+Q quits, and closing the main window quits, after the unsaved-changes prompt. On-graph PEQ editing is off while the XO tab is open. Not done by choice: separate C0/C1 CPU bars (the footer layout stays as it is). |

## Notes

- **Channel ids.** The core uses firmware wire indices
  (`[inputs 0..n_in-1][outputs n_in..]`). The Qt bridge exposes stable app ids
  like the Windows Console: 0-1 inputs 1-2, 2-10 outputs 1-9, 11-16 inputs 3-8.
- **Unmodeled sections round-trip.** `DspState.bulk_raw` keeps the last bulk
  image, and `encode_bulk` patches modeled fields into it, so SET_ALL never
  zeroes a section the core does not understand yet.
- **Old firmware.** Devices on the old VID 0x2E8A, or reporting a wire format
  other than V32, connect but show a banner and are not written to.
- **Delay limits** are 42 ms (RP2350) and 21 ms (RP2040).
- **Input delay:** the firmware has a per-input delay, but neither the macOS nor the
  Windows Console exposes it, so Linux doesn't either.
- **Logging:** Fedora's Qt logs to the systemd journal when stderr is not a terminal.
  Run with `QT_FORCE_STDERR_LOGGING=1` to see QML warnings in a log file.
- **KDE effects on Wayland** need `kwayland-integration` (KF5 KWindowSystem Wayland
  plugin). KWin reports effects asynchronously, so blur is enabled by polling after
  startup.
- **Notifications vs. local edits.** Setters change the state, not `bulk_raw`, so a
  notification is applied to `encode_bulk(state)`, never to the stale raw image
  (`encode_coverage` test guards that every decoded field is encoded). Echoes of our
  own writes (source HOST_SET) are ignored, which also ignores another host's EP0
  writes, as the Windows Console does.
- **DAC mute and bulk SET.** A bulk SET re-applies (and saves) the DAC mute section, so the
  core keeps `bulk_raw` and the state in step after every 0xEA read-back.
- **System volume on Linux** reaches the DSPi only with the DSPi PipeWire card
  profile (DSPi repo `tools/linux-pipewire-card-profile`, PR 59). Without it PipeWire
  may pick the IEC958 profile with software volume and the DSPi never sees a change.
  Firmware before the `audio_set_volume()` return fix applied UAC1 volume without
  notifying it.
- `Documentation/core_spec.md` describes the pre-V32 core API and is out of date.

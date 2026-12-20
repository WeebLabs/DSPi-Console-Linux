# B. User-facing features and UI: Linux Console vs macOS / Windows Console 1.1.7-beta3

Scope: every user-facing feature and UI change in the macOS Console between `v1.1.6-beta4` and `v1.1.7-beta3`
(168 commits), plus Windows-only extras worth taking. DSPi Link (hub, client, networking settings, web UI,
analyser sharing between consoles) and Wi-Fi/UDP device transport are other analysts' areas: they get one line each
in section 25.

Sources read:
- macOS `/tmp/claude-1000/s/665247727845/scratchpad/refs/DSPi-Console` (tag `v1.1.7-beta3`): all commit messages
  (non-Link ones dumped in `/tmp/claude-1000/s/665247727845/scratchpad/gaps/mac-commits.txt`), the README diff,
  `Onboarding/WhatsNew.json`, and the sources named per feature below.
- Windows `/tmp/claude-1000/s/665247727845/scratchpad/refs/DSPi-Console-Windows` (tag `v1.1.7-beta3`):
  `docs/macos-1.1.7-parity-plan.md` (the best single checklist of 1.1.7; its P2-P10 map onto this report), CHANGELOG,
  README, commits `3b5f31d`, `6576def`, `7d623b0`, `6bf98b7`.
- Firmware `/tmp/claude-1000/s/665247727845/scratchpad/refs/DSPi` (tag `v1.1.7-beta3`): spec names in
  `Documentation/Features/` cited per feature.
- Linux `/home/weeblabs/DSPi-Console-Linux` (HEAD `4683a2c`), checked by grep per feature.

## 0. Baseline: why almost everything is "missing"

- Linux is at macOS **1.1.6-beta4** parity on firmware **1.1.6-beta4, wire V32, the old 8-bit vendor opcodes**
  (`core/src/protocol.rs`, `qt/src/main.cpp:242` `setApplicationVersion("1.1.6-beta4")`, bundled
  `qt/firmware/DSPi-RP20x0-v1.1.6-beta4.uf2`, `qt/whatsnew.json` has only `1.1.6-beta4`).
- Firmware **1.1.7 is a breaking protocol release**: a paged command registry (`(page<<8)|cmd`, `wIndex=(page<<8)|2`),
  no 1.1.6 opcodes, `SYS.PROTOCOL_INFO` probe gate, bulk `STORE.ALL_PARAMS`/`ALL_PARAMS_CHUNK`, wire **V38 / 5920 B**,
  **PDM removed** (RP2350 8 outputs, RP2040 4; 16 wire channels), status split into `MEAS.LEVELS`,
  `SYS.SYSTEM_STATUS`, `PIPELINE_STATS`, `INPUT.STATUS`..., refusals reported via STALL + `SYS.LAST_RESULT`,
  `SYS.PAGE_COMMANDS` replaces probe-by-STALL feature gates. A 1.1.6-era Linux Console cannot even list a 1.1.7 board.
  (macOS `afbdce7`, `8be2b74`, `a9e9882`, `e0e2259`, `7bbbf01`, `8cf940c`, `6c24be2`; Windows plan P0-P4; firmware
  `Documentation/Features/vendor_protocol_client_update.md`, `vendor_protocol_migration_guide.md`.)
- That port is **not in this report's scope** (protocol/transport analyst), but **every feature below that touches the
  device depends on it**. Where a feature needs core (Rust) work, it is new commands/decoders on top of the paged API,
  plus new state fields, FFI and bridge properties.
- grep of Linux `core/src qt/src qt/qml` for `latency`, `device_name`, `source_name`, `ring_health`, `spatial`,
  `pwm` (outputs), `bluetooth`, `ac3|bitstream|decode`, `AppUpdate|api.github`, `includeBeta`, `pin_avail`,
  `paged|protocol_info` finds **nothing** relevant. Linux has: v1 upmixer, PDM sub everywhere, local pin-owner rules,
  S/PDIF count (no block switch), caps-v20 CS nouns.

Legend: **missing** / **partial** / **present**. "Core" = Rust work in `core/` (+ cbindgen header, bridge);
"QML" = `qt/qml` (+ `DSPiBridge` glue).

## 1. Summary table

| # | Feature | macOS ver | Linux | Core | QML |
|---|---|---|---|---|---|
| 1 | Output latency setting (Global Parameters > Latency) | 1.1.6 | missing | yes | yes |
| 2 | Stats: Output Ring Health, 512-frame ring fill, precise fill, PDM removed, BITSTREAM, PWM late writes, ADAT/BT source names | 1.1.6-beta5..1.1.7-beta3 | missing / partial | yes | yes |
| 3 | Device name (board's own name, device picker) | 1.1.6 | missing | yes | yes |
| 4 | Input source names (Settings + sidebar right-click rename + names everywhere) | 1.1.6 | missing | yes | yes |
| 5 | Control Surfaces caps v21-v24, Device family, band picker, page table, SDA/SCL pickers, Text Scroll Speed | 1.1.6..1.1.7-beta3 | partial (v20 done) | yes | yes |
| 6 | Software Update (checker, installer, beta opt-out, Settings page, menu item) | 1.1.6-beta5, 1.1.7-beta1 | missing | no (C++/Qt network) | yes |
| 7 | Analyser: BANDS_ALL per-channel fallback, render thread, 256 B bins | 1.1.6..1.1.7-beta1 | partial | yes | no |
| 8 | Small fixes since beta4 (AutoEQ preamp, I2S parked pins, starvation timer, tall window, ADAT GPIO 0, DAC-mute 5 ms, ADAT "no pin") | various | mostly present | some | some |
| 9 | Input blocks: S/PDIF / I2S / ADAT switches and counts, source picker filtering | 1.1.7-beta1 | partial | yes | yes |
| 10 | Pin availability from the board (owner-labelled pickers, Overview stored pins, PinIOApply, "Pins changed on load") | 1.1.7-beta1 | missing (local rules) | yes (big) | yes |
| 11 | Upmixer v2 (2 profiles, routes, layouts, clickable room, matrix UPMIX badge) | 1.1.7-beta1 | missing (v1 present) | yes | yes (rewrite) |
| 12 | Stereo Spatializer window (Ctrl+Shift+R) | 1.1.7-beta1 | missing | yes | yes (new) |
| 13 | AC-3 / DTS bitstream decoding (Inputs section, Stats, decoded channel labels) | 1.1.7-beta2 | missing | yes | yes |
| 14 | PWM output slots; PDM subwoofer removed everywhere | 1.1.7-beta3 | missing / PDM still present | yes | yes |
| 15 | Bluetooth input (Inputs section, source 7, Auto Switch, Forget Pairings) | 1.1.7-beta3 | missing | yes | yes |
| 16 | Refused-write reporting and lock naming in the status row | 1.1.7-beta1 | missing | yes | yes |
| 17 | Firmware update for 1.1.7 + legacy 1.1.6 boards + bundled beta3 UF2s | 1.1.7-beta1..3 | missing | yes | yes |
| 18 | What's New content 1.1.6-beta5, 1.1.6, 1.1.7-beta1..3 | - | missing | no | data |
| 19 | Preset files / unsaved-changes coverage of new blocks | 1.1.7 | missing | yes | small |
| 20 | Matrix mixer: PDM gone, slot-type names incl. PWM, UPMIX badge, no derived rows | 1.1.7 | missing | small | yes |
| 21 | Settings registry: Software Update page; Inputs page visible on radio builds | - | missing | no | yes |
| 22 | Menu items and shortcuts (Stereo Spatializer, Check for Updates) | - | missing | no | yes |
| 23 | Windows extras: `.dspibackup` device backup/restore; PWM quality in type menu; settings regroup | Windows only | missing | (backup: yes) | yes |
| 24 | Onboarding cards (upmixer reworded, spatializer) | 1.1.7-beta1 | N/A (hints still off on macOS) | - | - |
| 25 | Out of scope (Link, Wi-Fi, Wireless page, menu-bar mode, Mac-only) | - | - | - | - |

## 2. Feature detail

### F1. Output latency setting — missing (core + QML)

macOS `de62f0e`, `070cd01`; `DSPi_ConsoleApp.swift` `GlobalSettingsTab` "Latency" section (~1932-1950),
`latencyDraftBinding`, `latencyOptionLabel`, `latencyCaption` (2040-2079); `DSPViewModel.swift:77-150`
(`OutputLatencyStatus` 12 B, `OutputLatencyOption` 8 B, `formatLatencyMs`); `Commands.swift:641-680`
(`fetchOutputLatency`, set + wait for `pending` to clear). Firmware `low_latency_overhead_plan.md`; commands
`OUTPUT.LATENCY` (SET 1 B option id), `OUTPUT.LATENCY_STATUS` (12 B), `OUTPUT.LATENCY_OPTIONS` (8 B x count).

Behaviour:
- Settings > Global Parameters gains a **Latency** section (icon timer), gated on support and a non-empty option table.
  "Target" picker built from the device's option table (0.67, 1, 2, 3, 4 (default), ... 8 ms). Labels:
  `formatLatencyMs` ("0.67 ms", "4 ms"), "(default)" on the default id, "(unavailable with PWM)" on NOT_PWM options
  while any slot is PWM; picking such an option is ignored. Unknown stored id shows "-".
- Caption (built dynamically): "Lower values reduce the delay from input to output. Higher values may benefit sources
  exhibiting high jitter in the event of audio stutters." + "At the current sample rate the output buffer is smaller
  than this, so it runs as X." (when option.effective != nominal) + " Values less than 2ms have no effect upon USB
  Audio." + PWM sentences + "While an AC-3 or DTS stream decodes, values below 4 ms run as 4 ms."
- It is a **staged draft** on the Settings save bar like the other device-wide globals (`GlobalSettingsDraft`
  gains `outputLatencyId`); Save sends `OUTPUT.LATENCY` and waits for `pending` to clear. Refreshes when a slot
  becomes PWM (`onChange(of: anySlotIsPWM)`), on source/rate change.
- Firmware notes (Windows plan): options 1, 2 **and 3** carry NOT_PWM in code.

Linux today: nothing (`GlobalParametersPage.qml` has Startup Preset, Master Volume, Hardware Configuration,
External Mute Control). Gap: core status/options decode + set-and-wait; bridge draft field on the existing settings
draft/save bar; one `SettingsSection` with a `SettingsChoiceRow`/`StyledComboBox`.

### F2. Statistics changes — missing/partial (core + QML)

macOS `de62f0e`, `770f30a`, `e6fce83`, `9726bf2`, `589e136`, `ff1180d`; `StatsView.swift` (`RingHealth` 198-223,
`ringHealthSection` 1050-1081, `bufferFillSection` 1135-1180, `spdifInputSection` BITSTREAM 946-959,
`preciseFillPct`, `SLOT_FILL_SCALE_FRAMES = 768`, `OUTPUT_RING_FRAMES = 512`,
`BufferFillThresholds.ringTarget(targetFrames:batchFrames:)`).

Behaviour (column order: Device, System, Audio Output, Output Ring Health, starvation, buffer fill; then S/PDIF input,
LG, ADAT, I2S slave):
- **PDM (SUBWOOFER)** section removed; PDM traces/colours gone; BUFFER_STATS PDM bytes reserved.
- **OUTPUT RING HEALTH** (shown only when the latency status read succeeds): Fill Target "N frames (X ms)",
  Underrun Episodes (red if > 0), Refused Blocks (orange), Lowest Fill ("N frames" or "-"), Worst Input Gap,
  Worst USB Gap (`formatGapUs`: µs below 10 ms, else "x.y ms"), Over-Budget Steps (orange), and **PWM Late Writes**
  (shown when > 0 or any slot is PWM; "Reset Watermarks does not clear it"). Each row has the tooltip text in the code.
- **Buffer fill** rows titled "Out 1/2 (SPDIF|I2S|PWM)", shown against the 512-frame ring (rescaled from the firmware's
  768-frame percent scale), using the precise 0.01 % field when non-zero (fallback to whole percent), with fill colour
  thresholds following the live latency target (`ringTarget`), so a healthy ring reads green at any setting.
- **S/PDIF INPUT > BITSTREAM** subsection (once a burst is seen): Format (badge "AC-3 5.1", "DTS (muted)"...),
  Data Type, Burst Period "N frames", Bursts, Pc Error, and while decoding Decode Load %, Late Blocks ("255+").
- Active Source names **ADAT** (was falling through to USB) and **Bluetooth**.
- 1.1.7 status sources: `SYS.SYSTEM_STATUS` (core mV u16, temp i16), `PIPELINE_STATS` (+20 PWM late writes),
  `INPUT.STATUS`; USB error stats 0xB2/0xB3 retired (Windows plan P2).
- `e6fce83` (time-since-last-starvation keeps ticking): Linux **present** (`StatsWindow.qml:32-38` 1 s Timer
  independent of the poll).

Linux today: `StatsWindow.qml` has PDM (SUBWOOFER) (line 259), whole-percent fill (`core/src/stats.rs` `fill_pct: u8`),
no ring health, no bitstream. Linux-only rows "Core 0 Load", "Core 1 Load", "Core 1 Mode" (`["Idle","PDM","EQ Worker"]`,
line 247-249) are not on macOS; "PDM" mode no longer exists on 1.1.7: re-check against `SYS.SYSTEM_STATUS` or drop.

### F3. Device name — missing (core + QML)

macOS `f60848b`, `09981fa`; `GlobalSettingsTab` "Device Name" section (1740-1765), `DraftNameField` (8027-8085),
`DSPViewModel.sanitizeInputSourceName`, `SettingsSaveCoordinator.deviceNameBinding/pendingDeviceName`. Firmware
`device_name_spec.md`, command `SYS.DEVICE_NAME` (0x0124).

Behaviour:
- First section of Global Parameters (when `deviceNameSupported`): row "Name" with "Serial XXXXXXXX" under it, a
  filled name field (190 px, placeholder "Add a name", clear button "Remove the name", orange dot "Not saved yet"
  while drafted). Footer: "Stored on the device, so it keeps this name on any computer or DSPi Link hub. Shown in
  the device picker and on the front panel."
- Draft joins the Settings save bar; saved after source names. Name filtered as typed: printable ASCII, gaps from
  dropped characters closed, ends trimmed, max 31 bytes.
- The device picker shows each local board's name once read (was "DSPi" + last 8 serial chars).

Linux today: footer picker text is `"DSPi " + s.slice(-8)` (`qt/qml/components/CpuSection.qml:138`). Gap: core
get/set + notify handling; bridge `deviceName` per serial; Global page section with `ValueField`-style field; footer
label.

### F4. Input source names — missing (core + QML)

macOS `9dfcd22`, `9bd6b63`, `9a42965`; `InputSourceNameRow` (8087-8146), Inputs page "Source Names" section
(9481-9497), `ContentView.swift` source picker right-click (`Rename "<name>"…`, `Use Built-in Name`, "Rename Source"
sheet with "Leave empty to use "<built-in>"."), `vm.inputSourceTitle/builtInInputSourceTitle`. Firmware
`input_source_names_spec.md`; notification `NOTIFY_EVT_INPUT_SOURCE_NAME` (0x0F).

Behaviour:
- Settings > Inputs, last section **Source Names**: one row per source (USB, S/PDIF 1-4, I2S, ADAT, Bluetooth): icon,
  built-in label, detail ("Audio from the computer", "Receiver on GPIO n", "External I2S device", "Lightpipe on GPIO n"
  / "Lightpipe, no pin assigned" (beta2 fix for 0xFF), "From paired devices"), draft name field with clear
  ("Use the built-in name") and orange unsaved dot. Footer: "Shown in the sidebar, on the front panel and on every
  connected computer. An empty name uses the built-in one."
- Drafts join the Settings save bar (Save writes each changed name, Revert drops drafts, counted in the device-switch
  warning). A sidebar rename replaces any draft for that source.
- Names shown wherever a source is named: sidebar Source picker, CS value text, unsaved-changes list.

Linux today: `DSPiBridge::inputSources()` (`qt/src/DSPiBridge.cpp:1367`) hardcodes "USB", "S/PDIF n", "I2S", "ADAT".
Gap: core names array + get/set + notify; bridge exposes name/built-in title; Inputs page section; `Sidebar.qml`
source `SidebarPicker` right-click `ActionMenu` + small rename `AppDialog`/popup; CS value labels
(`CsHelper.qml:343` "S/PDIF n").

### F5. Control Surfaces caps v21-v24 and editor changes — partial (core + QML)

macOS `d9f971b` (v20, v21), `364b54a` (band picker, page table), `070cd01` (v22), `48ad8b9` (Device family),
`891880c` (v24 now-playing, Text Scroll Speed); `ControlSurfaceCatalog.swift` (new: categories 26-88, names 186-235);
`DSPi_ConsoleApp.swift` display section (`Text Scroll Speed` 6998, "Shows" / "Large" / "Bar" column titles,
`csDisplayPinRow` SDA and SCL). Windows plan P8 (caps v23/v24, `CS_NDF_DISPLAY`, text kind).

| Item | Linux |
|---|---|
| v20 limiter nouns 74-78, `CS_UNIT_MS_LOG` | **present** (`CsHelper.qml` 60, 249-250, family "Output Limiter") |
| v21 noun 79 PRESET_SAVE "Save Preset" | missing |
| v22 noun 80 OUTPUT_LATENCY "Target Latency" (enum; labels from the device's latency option table, value = option id - 1, fixed 0.67-8 ms fallback) | missing (needs F1 table) |
| Family "Input & Presets" renamed **Device**: Preset, Reload Preset, Save Preset, Input Source, LG Sound Sync, Target Latency | missing (`CsHelper.qml` "Input & Presets") |
| v23 nouns 81-86 Bluetooth triggers (Play, Pause, Stop, Next Track, Previous Track, Play/Pause) | missing |
| v24 nouns 87-93 Title, Artist, Album (text, display-only), Playing State (bool RO; renamed from "Bluetooth Playing"), Track Progress (% RO), Now Playing (text 2 lines, bar plots progress), Track (text 2 lines); new kind TEXT, flag `CS_NDF_DISPLAY`; trigger-only nouns hidden from the page picker; bar only on items that support it | missing |
| "Bluetooth" family with strip "Bluetooth" | missing |
| INPUT_SOURCE noun reaches 7 (Bluetooth) | missing |
| Display pages for filter params get a **Band** picker beside the channel (re-clamped on channel/group change; summary names the band); parameter menu uses the category submenus; family on/off item reads "Enabled" on a page | missing (`CsDisplaySection.qml` has no band) |
| Page table: one line per page; Large and Bar as bare checkboxes under column titles; current page marked in the number column; long rows wrap channel/band under the parameter; "Frequency" shortened to "Freq" | partial (Linux has "Large value" checkbox per row) |
| **Text Scroll Speed** picker in the display section (`CS.DISPLAY_CONFIG` byte 10; writes keep bytes they don't own; zero below caps 24) | missing |
| Display bus: separate **SDA Pin** and **SCL Pin** pickers from pin availability (a pick on another bus moves its partner) | missing (Linux one "SDA/SCL Pins" pair picker, `CsDisplaySection.qml:109`) — depends on F10 |
| CS card text "Wire push buttons..." intro paragraph | check wording only |

### F6. Software update — missing (Qt/C++ + QML; decide Linux scope)

macOS `04d06b2`, `86c0bc6`, `1029605`; `AppUpdateChecker.swift` (releases URL
`https://api.github.com/repos/WeebLabs/DSPi-Console/releases?per_page=30`, keys `checkForUpdatesAutomatically`,
`updateIncludeBetas`, `updateCheckSkippedTag`, `updateCheckLastChecked`, 24 h interval, `newestUpdate(in:over:includeBetas:)`
judged from the tag because betas aren't flagged pre-release, `includeBetasChanged()` re-judges the cached list with
no network call), `AppUpdateInstaller.swift` (Ed25519 detached signature, unpack, validate, helper swaps bundle and
relaunches; non-replaceable location falls back to release page), `SoftwareUpdateSettingsTab` (1073-1170).
Windows: keeps a skip of unnumbered early-beta tags (plan P10) — adopt it.

macOS behaviour:
- Settings > Application > **Software Update** (between About and Advanced; icon arrow.down.circle, tint #5d6a7a).
  Status section: big icon (green check / accent down-arrow / orange warning), title ("Checking for updates...",
  "DSPi Console X is available", "DSPi Console is up to date", "Not checked yet", "Downloading update...",
  "Verifying update...", "Update ready", "The update couldn't be installed"), detail "Version X - last checked <relative>",
  progress bar; buttons **Release Notes**, **Install and Relaunch** (default), **Cancel** (while downloading),
  **Check Now**. Second section: toggles **Check for updates automatically** (default on) and **Include beta
  releases** (default on). Footer: "DSPi Console checks GitHub for new releases at launch and once a day. Each release
  includes matching DSPi firmware, which the app offers to install when your device is connected. Betas bring new
  features first and may have rough edges." (non-replaceable: "can't update itself from where it is running...").
- App menu **Check for Updates...**. Checks at launch and daily.
- Beta rule: include betas on → newest of either kind; off → finals only, also for a user on a beta.

Linux applicability (recommendation):
- **Checker: yes** for every install type, against `WeebLabs/DSPi-Console-Linux` releases (tags `v<version>`,
  versions like `1.1.7-beta3`; reuse `firmware.compareVersions`). QNetworkAccessManager already used by
  `AutoEqLibrary.cpp`. Settings page, menu item, launch+daily check, beta toggle, skip-tag, last-checked in QSettings.
- **In-place install: AppImage only.** Detect `$APPIMAGE` (set by the AppImage runtime): download the release's
  `DSPi-Console-<ver>-x86_64.AppImage`, verify (needs a signature scheme added to `packaging/linux/build-release.sh`:
  detached Ed25519 or minisign; without one, refuse in-place install and fall back to the page), write next to the
  target, `chmod +x`, atomic rename over `$APPIMAGE` if writable (the `install.sh` path `~/.local/bin` is), relaunch.
- **deb / rpm / AUR / source builds: notify only.** Show "Install and Relaunch" disabled/hidden; footer explains the
  package manager owns the install ("Update with your package manager: `sudo apt install ./...deb`, `sudo dnf ...`,
  or your AUR helper") and Release Notes opens the release page. Detect package installs by the binary living under
  `/usr` (or a CMake-defined install-type string baked at build time: AppImage / deb / rpm / arch / source — more
  reliable; set from `build-release.sh` and the PKGBUILD).

### F7. Analyser changes — partial (core)

- `9064f8e` (1.1.7-beta1): a failed `MEAS.RTA_BANDS_ALL` falls back to one `MEAS.RTA_BANDS` per channel in the same
  tick, not retried until the device changes (a bridge answers BANDS_ALL USB-only). Linux `core/src/rta.rs:850-866`
  already falls back per channel on `Pipe` (STALL) every tick: **present in spirit**; when porting to paged commands
  keep the fallback for any refusal code, and latch (macOS) or after 3 failures (Windows, plan section 1: "better").
- 1.1.7 `MEAS.RTA_BINS` capped at 256 B per request: read offsets 0/256/512 and check the frame counter (protocol port).
- `98d6f9b` render thread: Mac/Metal-specific. Linux draws in QQuickItems on the scene-graph thread; check only
  that a busy GUI thread (e.g. opening Settings) doesn't freeze the spectrum (macOS `b1e2a45` also moved Hardware
  page device reads off the main thread — on Linux confirm Settings pages read core state, not blocking USB).
- `5e43c0e`, `6542682`, `b5fdeac` analyser sharing between consoles, "Following another console" / Take control:
  DSPi Link area (one line in 25) — but the RTA_CONFIG notification (0x0D) handling is useful even without Link.
- User-reported bug "analyser dB scale doesn't follow the response graph's": not a macOS change in this range; other
  analyst.

### F8. Small behavioural fixes since beta4

| Fix (macOS commit) | Linux | Note |
|---|---|---|
| AutoEQ trims only master inputs 1-2 (`00da131`) | **present** | `AutoEqLibrary.cpp:241-243` sets preamp on inputs 0-1 only. Also check the band-clear loop with >10 filters. |
| I2S input: parked data pins of unused pairs reserve nothing; "Unused pairs" disclosure listing their pins; defaults GPIO 1,2,3,4 (`67547f3`) | **partial** | `pinOwners()` already reserves only active pairs (`DSPiBridge.cpp:1635`); no "Unused pairs" rows (`InputsPage.qml:180-188` shows active pairs only); check defaults. Superseded by F10 on 1.1.7. |
| Stats starvation timer keeps ticking (`e6fce83`) | **present** | `StatsWindow.qml:32-38` |
| Main window fills a tall window (`cd1b90d`, removed 900 pt cap) | **present** | no max-height cap in `main.qml`; verify by resizing |
| Settings page scrolled under a translucent title bar (`2ca4c71`) | N/A | Mac-native titlebar |
| ADAT output may take GPIO 0; only 0xFF = default (`dcd911d`) | to check in port | Linux `setAdatOutPin` passes pin through; ensure no 0→0xFF mapping in core/presetfile |
| Enabling DAC mute with hold 0 sends 5 ms (`da30dca`) | missing | GlobalParametersPage External Mute |
| Source Names "Lightpipe, no pin assigned" instead of GPIO 255 (`9726bf2`) | N/A until F4 | include in F4 |
| Band-number Cmd/Shift-click, chip placement, Add Band card wording, etc. (README `9dbb07a`, behaviour already from beta4) | present per Linux phase 6 | `git diff v1.1.6-beta4..v1.1.7-beta3 -- README.md` in the macOS checkout (on-graph editing hunks); re-verify: list click doesn't scroll list; Shift-click skips Off rows; Off row number click does nothing; "All N bands in use" shown even with Frequency Readout off; Cmd-drag Q on a selection; Ctrl-scale ignored when grabbed gain within 0.25 dB; chip side rule (above >=0 dB else below, then right/left); plain scroll over chip value edits only that value; Cmd-scroll on chip = gain; 6 dB shelves/180° AP ignore Q scroll; slope page skipped when firmware supports one slope; right-click on unselected dot selects it first; slope menu gives all bands the clicked band's shape; Invert Gain only when clicked band has gain. |
| Filter file import maps "I2S n L/R" and "PWM n L/R" headers, "PDM" maps to nothing (`589e136`, FilterFile.swift) | missing | `core/src/filterfile.rs` |
| Crossfeed caption drops "The mono sub is never crossfed." | missing | CrossfeedWindow.qml |

### F9. Input blocks — partial (core + QML)

macOS `e5c0a62`; `DSPi_ConsoleApp.swift` Inputs page 8973-9135 (`setSpdifBlockEnabled`, `setSpdifInputCount`,
`setI2SBlockEnabled`, `setI2SChannelCount`), PinIOApply ordering. Firmware `input_switching_spec.md`,
`input_enable_plan.md`; wire V34 (+11 S/PDIF count, +14 input switch mask); commands `INPUT.SPDIF_RX_COUNT`,
`INPUT.SPDIF_RX_ENABLE` (unaddressed), `INPUT.I2S_RX_ENABLE`, `SPDIF_RX_CONFIG` 7 B; per-input enable 0x0323 retired.

Behaviour:
- S/PDIF Input section: **Enable S/PDIF Input** switch first ("While on, every input below holds its GPIO, so
  switching between sources never fails on a pin clash. Turn off to free the pins for other functions."), refused
  while an S/PDIF input is the source; **Instances** segmented 1..N ("N selectable inputs sharing one receiver",
  usable while off, changed in one SET); one pin row per counted input; LG Sound Sync; status row.
- I2S Input section: **Enable I2S Input** ("While on, the bit clock pair and the data pins below are reserved for the
  I2S input, so it can be selected without a pin clash. The clocks start only when I2S is the input source."), Clock
  Mode (with the I2S-output warning alert), Lock Status, Channels, data-pin rows per active pair, **Unused pairs**
  disclosure.
- ADAT already has its switch.
- Source picker (sidebar) offers only inputs that are switched on (plus Bluetooth when on).
- Messages (Windows plan P6): "S/PDIF inputs set to N", "Can't enable X: ...", "Switch the input source away from
  <source> first", "GPIO n is set on both S/PDIF a and b", "<The I2S input> stayed on because it is the input source".
- Preset documents: additive `spdifInputEnabled`, `spdifInputCount`, `i2sInputEnabled` with the firmware's migration
  for older files; audio-only imports report a source whose input is off.

Linux today: `InputsPage.qml:108-135` has an "Inputs" 1-4 segmented count (old per-input enable mask model) and pins,
no block switches; `inputSources()` filters by the old enable mask. Gap: core V34 fields/commands; switches; picker
filtering; messages; presetfile fields + migration.

### F10. Pin availability from the board — missing (core heavy + QML)

macOS `da30dca`; new `PinAvailability.swift` (decoders), `PinMap.swift` (per-connection store, sweep only while a pin
view watches, refresh on PIN_MAP_CHANGED 0x11 / bulk invalidation / resync), `PinPicker.swift` (`PinPopUpButton`),
`PinOwnership.swift` (owner names, holder messages, "Pins changed on load"), `PinIOApply.swift` + `PinIOApplyDevice.swift`
(ordered multi-pin applies), Overview "Stored, Not in Use" section (`PinOverviewTab` ~829-840). Firmware
`pin_availability_query_spec.md`. Commands: `OUTPUT.PIN_AVAIL` 0x0412, `OUTPUT.PWM_PIN_AVAIL` 0x0414,
`OUTPUT.ADAT_TX_PIN_AVAIL`, `OUTPUT.DAC_MUTE_PIN_AVAIL`, `INPUT.SPDIF_RX_PIN_AVAIL`, `INPUT.I2S_RX_PIN_AVAIL`,
`INPUT.ADAT_RX_PIN_AVAIL`, `CLOCK.I2S_BCK_PIN_AVAIL`, `CLOCK.MCK_PIN_AVAIL`, `XPORT.UART_PIN_AVAIL`,
`XPORT.I2C_PIN_AVAIL`, `CS.BINDING_PIN_AVAIL` (CS_SLOT_TYPE address), `SYS.PIN_STATE`, `SYS.PIN_CLAIMS` (table with
sizes in the Windows plan P6).

Behaviour:
- Every pin picker is built from the board's mask: for a function that is on, held pins are listed **disabled with the
  owner** ("Output 2", "Output 3 PWM R", "I2S BCK", "I2S Slave LRCLK", "I2S MCK", "ADAT Output/Input", "S/PDIF 2 RX",
  "I2S RX 3", "DAC Mute", "UART Control", "I2C Control", "Control Surface 4", "GPIO n+1: owner", "I2C bus in use");
  for a function that is off, held pins stay selectable marked "held by <owner>"; a current pin outside the mask shows
  "not valid here". When the board can't answer, pickers are read-only with tooltip "Update the firmware to change
  pins" / "Pin changes need an admin session on this DSPi Link hub" / "The device did not report its pins; reconnect
  to try again".
- Overview lists claims from `SYS.PIN_CLAIMS`, active first, plus a **Stored, Not in Use** section ("Pins kept for
  functions that are switched off. They hold nothing until the function is switched on.").
- Refused starts name the holder: "Can't <what>: GPIO n is held by X" (output type/source to I2S, clock mode, MCK,
  ADAT, S/PDIF, DAC mute, control interfaces).
- PinIOApply orders multi-pin applies (release, store, move, start), waits for queued type/source/clock switches,
  breaks swap cycles through a free pin; used by configuration import, Settings Revert, Reset Pins.
- After connect / non-RESYNC bulk invalidation / a restore: read `SYS.PIN_STATE` byte 6 and show "Pins changed on load:
  <functions>" (detail "The device replaced these functions' pins, or switched them off, because a stored pin was
  taken or invalid. Check them in Settings.") in the refusal slot (F16).
- Local rule engines removed (validPins, pinAssignment, I2C %2 rules, ADC pin lists).

Linux today: `DSPiBridge::pinOwners()` (1611-1653) and `bridge.validPins`, `SettingsPinRow` lists free pins only;
CS display "SDA/SCL Pins" pair picker; `i2cSdaCandidates` local rule. Gap: everything above; `SettingsPinRow` and CS
pin pickers need disabled-with-owner rows (ChoiceMenu supports `enabled` per item).

### F11. Upmixer v2 — missing; v1 present (core + QML rewrite)

macOS `718ea45`, `d6883b3`; `UpmixerView.swift` (whole file; `UpmixGen` 87-117, `UpmixTemplate` layouts 124-219,
header 290-330, profile tabs, `inputSection` "Runs on N ch input", engine tabs, `warnings` 703-728, `LayoutIcon`,
`UpmixRoomPane`, `RoomSpeaker`, `UpmixRouteEditor` 1117-1210, idle reasons 1035-1040); `ToolParameters.swift`
(`UpmixParameters`, `UpmixProfile`, `UpmixRoute`); `MatrixMixerView.swift` `UpmixClaimBadge`; `PresetDocument.swift`
`UpmixBlock` v1/v2 + `additionalProfiles`; `PresetSnapshot.upmixCountsText`. Firmware `upmixer_v2_spec.md` (V35);
commands `FX.UPMIX_CONFIG` 44 B + `CONFIG_EXT` 36 B per profile (wValue 0/1), `UPMIX_ROUTE` (profile<<8|gen),
`UPMIX_STATUS` 32 B, per-field 0x0890-0x08A1. No screenshot (`Images/stereo-upmixer.png` is the v1 window).

Behaviour:
- Two **profiles** (tabs "Profile 1/2" with an on switch each; help "Two complete setups share the engine... The
  lowest enabled profile that serves the active input runs."). Each: sources A and B (any two inputs, named with
  `inputChannelName`), **Runs on** chips 2/4/6/8 "ch input" (`activeCounts` bitmask), centre mode Off/Sinner/Logician,
  surround mode, tuning (Strength, Centre Width, Presence; STEERING Threshold, Attack, Detector HPF, Release; ambience
  Delay, Decorrelation, Back Offset; BAND LIMIT High-pass, Low-pass), and **7 generated channels** A', B', C, SA, SB,
  BA, BB, each with a **route**: output mask, trim (-40..+6 dB in 0.5 dB), polarity.
- Window: header (icon, "Stereo Upmixer", "Turns a stereo pair into centre and surround speakers. Pick a layout, then
  click any speaker to choose its outputs."), left column **Layouts** cards with mini room icons (3.0, 5.0, 7.0,
  5.1 to 7.1, Centre Fill, Dialogue, Vocal Cut; "Custom" when none matches; "Unassign every speaker" action), and the
  **room** (listener, 7 speaker positions at ITU angles -30/30/0/-100/100/-145/145, colour per gen, "Ø" polarity mark,
  click a speaker → route editor popover: PLAYS ON output chips, Trim, Invert polarity, explanatory note). Right
  column (380 px): source/activation, **Centre / Ambience** engine tabs (remembered across launches), warnings.
  Window fits content height, no scroll, min width 960; mode switches never rebuild or resize.
- Status: running profile, over flags, 7 generated peaks, idle reasons ("Idle: both profiles are off", "Idle: no
  profile serves N-channel input", "Idle: sample rate above 48 kHz", "Idle: a source channel is not in the input",
  "Fading out", "Idle: no speaker is assigned"). Polled only while the window is visible.
- Warnings: same source twice; no channel count selected; both profiles serve <counts> input ("profile 1 wins
  there"); routed gens silent while their engine is off; target outputs disabled in the Matrix Mixer.
- Unsupported text: "Requires an RP2350 device with firmware wire format V35 or newer." / "The upmixer runs at 48 kHz
  or below."
- **Matrix rows are no longer borrowed**: remove derived C/Ls/Rs rows; claimed crosspoints get a purple **UPMIX** capsule
  with tooltip "Taken by the Upmixer: while it runs, this output carries <gens> in place of this input. The crosspoint
  stays as the mix used when the upmixer is idle."
- Presets carry both profiles; v1 blocks migrated from the document's matrix (spec 8.1); Windows notes the migration
  should skip disabled outputs (macOS has the bug) and a firmware notify bug (`fx_upmix_ext_set` notifies `addr>>8`).
- CS nouns 35-40 still exist (they act on the running profile).

Linux today: `UpmixerWindow.qml` + `SoundstageIllustration.qml` v1 (single config, Sinner/Logician gauges); matrix
shows derived rows (`MatrixMixerWindow.qml`); core `upmix` v1 in state/commands/presetfile/presetdiff. Gap: full core
model (2 profiles, routes, status) and window rewrite; matrix badge; preset v2 + migration; snapshot diff.

### F12. Stereo Spatializer — missing (core + new window)

macOS `718ea45`; `SpatializerView.swift` (1019 lines), `ToolParameters.swift:427-470` `SpatialConfig` (32 B: enabled,
mode, pairMask, then floats width, bassWidth, shelfHz, spanDeg, attenDB, midPct, trimDB at 4+4i), presets/snapshots.
Firmware `stereo_spatializer_spec.md` (V36); `FX.SPATIAL_CONFIG` 0x08B0, per-field 0x08B1-0x08BA. Both chips.

Behaviour:
- Tools menu **Stereo Spatializer...** Cmd+Shift+R (Linux Ctrl+Shift+R, free). Window ~820x600, min 780x400,
  fits content. Header switch, "Stereo Spatializer" / "Widen the stereo image, or cancel speaker crosstalk".
- Two **mode cards** with stage drawings: **Width** (Width %, Bass Width %, Shelf Corner Hz) and **Crosstalk
  Cancellation** (Speaker Angle °, Attenuation dB, Mid Amount %); Trim dB common. Live graph/stage per parameter key.
- **Starting Points**: Width — Subtle (115/135), Wide (default 125/150), Extra wide (170/190), Narrow (70/80);
  XTC — Desktop pair (10°, 3 dB, 100 %), Close pair (5°), Stereo triangle (30°, 4 dB, 50 %).
- **Output pairs**: chips per pair (tooltip names the pair's output names, "(crossfed: headphones)"), "Presets" menu
  (All, Pair 1 only...). Caption "Runs on the stereo pairs selected, after the matrix and before crossfeed."; none
  selected → "No output pair is selected, so nothing is processed."
- Warnings: "Can boost by up to +x dB" / "No boost above the input level"; an unlinked output limiter breaks
  cancellation; crossfeed also active on pair N.
- Gate: "Requires firmware with wire format V36 or newer." / "Update the DSPi firmware to use the Stereo Spatializer."
- Presets and unsaved-changes snapshot include it.

Linux today: nothing. Gap: core config + per-field live sends (Throttle) + notify offsets; `SpatializerWindow.qml`
on `ToolHeader`/`ParamRow`/`ChannelChips`/`SegmentedControl` with Canvas stage drawings; menu + shortcut; icon.

### F13. AC-3 / DTS bitstream decoding — missing (core + QML)

macOS `9726bf2`, `a6c8ce1`; `BitstreamDecode.swift` (formats, layout strings, `badge`, `muteReason`,
`DECODED_CHANNEL_LABELS`), `DSPi_ConsoleApp.swift` `bitstreamDecodeSection` (9760-9885) and
`bitstreamStatusDetail` (9887-9903), `DSPViewModel.inputChannelName` (2312-2330). Firmware `ac3_decoding_spec.md`
(V37); `INPUT.DECODE_CONFIG` 0x0360 (4 B), `SPDIF_RX_BITSTREAM_STATUS` 0x0328 (16 B), notification 0x0E SPDIF_FORMAT.

Behaviour:
- Settings > Inputs, section **AC-3 / DTS Decoding** after S/PDIF Input: **Stream** row with dot (green decoding,
  orange muted, grey) + badge, detail "Decoding AC-3 5.1 into inputs 1-6. Dialogue normalisation: -N dB." / mute
  reason / "The S/PDIF input is switched off." / "No encoded stream on the S/PDIF input." RP2350 only: **Decode AC-3
  and DTS** switch, **Dynamic Range Control** Off/Half/Full (AC-3 only), **Dialogue Normalisation** Ignore/Apply
  (both disabled while decode is off; Windows reworded the dialnorm caption, D8). Footer RP2350 "Decoding adds a delay
  inherent to each format: 32 ms for AC-3 and 16 ms for DTS. Output latency below 4 ms runs as 4 ms while decoding.";
  RP2040 "This device detects AC-3 and DTS on the S/PDIF input and mutes them so they never play as noise. Decoding
  needs an RP2350 device."
- Edits follow `output_config_mode` like the limiter: mark the output config dirty (save bar).
- While decoding, firmware default S/PDIF input names on inputs 1-6 relabel to "SPDIF L/R/C/LFE/Ls/Rs" (user names kept)
  — everywhere `inputChannelName` is used (sidebar, matrix, upmixer sources).
- Stats BITSTREAM (F2); latency caption sentence (F1); preset/snapshot `decode` block; import checkbox text
  "Hardware I/O (..., AC-3/DTS decoding)".

Linux today: nothing.

### F14. PWM output slots; PDM subwoofer removed — missing (core + QML)

macOS `589e136`; Outputs page (`outputsView` 9505-9520 footer, `outputRow` 9653-9676, `pwmLevelMenu` 9678-9705,
`setPwmLeftPin` 9716-9757), `Stats`, `MatrixMixerView`, `ChannelPalette`, `DashboardView`, tool windows. Firmware
`pwm_output_plan.md`; `OUTPUT.TYPE` 2 = PWM, `OUTPUT.PIN_R` 0x0413 (0xFF = partner), `OUTPUT.PWM_LEVEL` 0x0415
(Low/Medium/High, default High), `OUTPUT.PWM_PIN_AVAIL`, PIN_CLAIMS function 13; wire V38 `pins_r[4]`, `pwm_levels[4]`.

Behaviour:
- Outputs page slot rows "OUT n/n+1": type picker **S/PDIF / I2S / PWM**; a PWM slot stays one row; the pin picker lists
  **pairs** "GPIO n/n^1" (left/right; tooltip "Left channel pin / right channel pin."); quality is a compact borderless
  menu "<Low|Medium|High> Quality" beside the type (help "PWM quality. Higher levels lower in-band noise and distortion
  at more CPU cost."). Footer note only when a slot is PWM (text in code: "A PWM output uses two GPIO pins that sit
  next to each other... PWM needs an output latency of 3 ms or more. Low quality suits subwoofers. Medium and High...").
- Messages: "<Out> PWM pins set to GPIO a/b", "Can't move <Out> to GPIO n: <holder> | its PWM pair is in use",
  "GPIO n has no free PWM partner for <Out>", "... PWM Quality set to X"; latency refusal "...set the output latency
  to 3 ms or more..." (Windows).
- Device-driven changes honoured: PARAM_CHANGED moving the right pin or reverting the type.
- **PDM removed**: RP2350 8 outputs / RP2040 4. Remove from: sidebar output list, palette purple, dashboard mono strip,
  matrix PDM column + Enable/Disable PDM prompts + orange conflict rings + "and disable the PDM sub" in Direct 1:1 help,
  Stats PDM section and Core 1 "PDM" mode, Outputs page "Subwoofer" row, Overview "Subwoofer" owner
  (`DSPiBridge.cpp:1620`), psybass "Exclude sub (recommended)", subharm "Sub only (Recommended)"
  (`SubharmonicSynthWindow.qml:514`), tube "Exclude sub", crossfeed caption, limiter link-group "out < pdmOutputIndex"
  rule, filter import "PDM" header, preset documents (presets that used PDM still load, without it).
- Matrix output names follow slot type: "SPDIF 1 L", "I2S 2 R", "PWM 3 L".
- Windows variant (`6576def`): quality chosen in the type menu ("PWM (Low)", "PWM (Med)", "PWM (High)") because a
  third picker left the GPIO picker too narrow for "GPIO 10/11". Linux should follow macOS (menu beside the type) unless
  the 2-digit pair doesn't fit the row at Linux scale; then take the Windows layout.

Linux today: PDM in `core/src/{state,types,commands,stats,filterfile,presetfile}.rs`, `DSPiBridge`, `Theme.qml`,
`MatrixMixerWindow.qml`, `DashboardView.qml`, `OutputsPage.qml`, `StatsWindow.qml`, tool windows. No PWM type.

### F15. Bluetooth input — missing (core + QML)

macOS `73767e5`, `ff1180d`, `5b3fab0` (forget pairings part), `891880c` (Auto Switch); `WiFi/BluetoothInputSection.swift`
(whole file), shared model `WirelessSwitches` / `WiFiAdoption` (in `WiFi/`, Wi-Fi area), `SettingsCategory.isAvailable`
(`.spdifInput` stays for radio builds). Firmware `wifi_bluetooth/`, `RADIO.BT_CONFIG` 0x0D55 (GET 4 B / SET 1 B),
`RADIO.BT_AUDIO_STATUS` 0x0D54, `RADIO.WIFI_FORGET` scope 2, `RADIO.PRESENCE` 0x0D14 (byte 0 == 1 = no radio),
notifications 0x12 RADIO, 0x13 BT_STATE, 0x14 BT_NOW_PLAYING; input source 7.

Behaviour:
- Settings > Inputs, section **Bluetooth Input** after ADAT, before Source Names (gate: `RADIO.BT_CONFIG` implemented;
  Windows recommends also `RADIO.PRESENCE` byte 0 != 1, since every 1.1.7 image carries the RADIO page):
  **Enable Bluetooth Input** ("Lets Bluetooth devices play audio to this DSPi. Turn it on, then choose Bluetooth as the
  input source."; orange "Bluetooth is the input source. Choose another source before turning this input off." when
  held); **Status** row (Playing green "Input source, 44.1 kHz" / Waiting yellow "Input source, no audio yet" / Active /
  Inactive with orange "Inactive while the current input source or AirPlay needs its memory..."); **Discoverable**,
  **Connectable**, **Auto Switch** (caps-gated; long caption in code); **Paired Devices** "N devices paired, one
  connected now" with **Forget Bluetooth Pairings...** (confirmed; then "Pairings forgotten. On each device, forget this
  DSPi before pairing it again."); Revert / Apply row with "Unapplied changes" and "Saved to the device"; footer
  "Devices pair with this DSPi as a Bluetooth speaker. These settings change only over USB." Unapplied edits survive a
  refresh.
- Bluetooth as source 7: in the sidebar source picker only while the input is on (stereo), Source Names, Stats, preset
  apply (a preset asking for Bluetooth where unavailable skips it and says why); "Bluetooth input is off. Turn it on in
  Settings > Inputs." on a refused select.
- Now-playing transport UI is not on macOS (only CS display items, F5).
- The Wireless page (Wi-Fi network, Wi-Fi control, Reset Wireless Settings) is the Wi-Fi analyst's; Bluetooth shares its
  reset. If Wi-Fi is not ported, Bluetooth can still be done standalone over USB.

Linux today: nothing. Hardware to test: Pico W / Pico 2 W + phone (end of project).

### F16. Refused-write reporting and lock naming — missing (core + QML)

macOS `7bbbf01`, `6c24be2`, `82adb81`, `709cecc`; `Link/DeviceTransport.swift:300-370` (`DeviceRefusalNotice`,
reason wording table), `DeviceLockNotice`; shown in the main window status row beside the lock notice.

Behaviour:
- Every write asks for the device's verdict. A reportable refusal shows for 5 s in the status row: orange triangle +
  "Device refused a change: <reason>", tooltip "<COMMAND> (wValue n): <reason>"; the view model re-reads the device so
  the control springs back. Reasons: value out of range / not allowed in the current state / not supported on this board
  / no such channel, output or slot / not supported by this firmware / malformed request / available over USB only /
  that pin cannot be used for this / that pin is already in use / the device stayed busy / no answer in time; it may not
  have been applied / damaged in transit / unknown codes in hex. BUSY only logged; lost link and LOCKED not reported.
- Same slot, 8 s: "Revert could not restore everything", "Pins changed on load: ...", "Can't <what>: GPIO n is held by X".
- Locks: a preset save to the active slot is "Saving to flash", other slots "Saving preset" (Link-relevant).
- UART/I2C: refused config maps to the existing PIN_CONFIG_* text; `XPORT.STATUS` read only after an accepted config.

Linux today: per-page status lines (`SettingsStatusLine.qml`), siggen/rta refusal handling, no global notice. Gap: core
outcome-returning sets + refusal events through FFI; a status-row notice in `main.qml`/`CpuSection` footer; resync.
Overlaps with the protocol analyst's refusal plumbing — UI side belongs here.

### F17. Firmware update changes — missing (core + QML)

macOS `13b3f5b`, `f82d702`, `e5c9bbe`, `45ff09f`, `ce5048a`, `a6c8ce1`, `4b28188`; `FirmwareUpdateView.swift`,
`FirmwareInstaller.swift`, `FirmwareVersion.swift`, `Onboarding/GettingStartedView.swift`.

Behaviour:
- Bundles **DSPi-RP2040/RP2350-v1.1.7-beta3.uf2** (the refreshed d66f9be images, ~1.39 MB / 1.72 MB; copy from
  macOS `DSPi Console/Firmware/`). App version 1.1.7-beta3 in the same change (never bump one without the other).
- **Legacy (1.1.6) boards**: probe STALL + old 0x7F GET_PLATFORM answers → legacy: never attached/connected, version
  published; mismatch banner "This device runs firmware 1.1.6; DSPi Console expects 1.1.7-beta3" with Update/Hide;
  `canEnterBootloader` = connected or local legacy board; bootloader via `SYS.ENTER_BOOTLOADER` (0x0130) for paged, old
  `0xF0` (`C1 F0 00 00 02 00 01 00`) for legacy (1.1.6 may STALL and still reboot ~10 s later: treat as sent); verifier
  accepts a legacy board's probed version (downgrade to 1.1.6 verifies). Export Configuration still needs a connected
  board.
- Board on a Link hub / over Wi-Fi: "Update over USB" card, start disabled (Link/Wi-Fi analysts; Linux only needs it if
  those land).
- Getting Started wizard: same legacy handling; "Update over USB" card for remote.
- Install-lock release on wizard close / verified / failed (Link lock).
- What's New note: update the Console before the firmware (a 1.1.6 Console can't see a 1.1.7 board).
- Windows found: firmware downgrade 1.1.7→1.1.6 wipes the preset directory (warn).

Linux today: `qt/src/FirmwareUpdater.cpp:271` calls `bridge->enterBootloader()` only when connected
(`core/src/commands.rs:1125` sends 0xF0); bundled beta4 images; mismatch banner for connected boards only.

### F18. What's New content — missing (data)

macOS `Onboarding/WhatsNew.json` entries 1.1.7-beta3 (18 items), 1.1.7-beta2 (9), 1.1.7-beta1 (22), 1.1.6 (11),
1.1.6-beta5 (14) — full text in the JSON. Linux `qt/whatsnew.json` has only 1.1.6-beta4; `WhatsNewWindow.qml` shows
entries newer than the last shown, up to the running version.
Adapt for Linux: Settings paths are the same page names; "Mac" → "computer"; Cmd → Ctrl (Shift-Command-R →
Ctrl+Shift+R); drop or reword items for features not ported (DSPi Link, Wi-Fi control, menu-bar mode,
"Console updates itself" → Linux wording per F6). Keep items about firmware behaviour (RP2040 meters 6 dB hot fix,
bypassed band after factory reset, mixed S/PDIF+I2S silence, slave mode tracking, 4-ch 24-bit USB on RP2350, OS
volume followed). Windows ported beta1/beta2 and wrote beta3 itself (`WhatsNewFileTests`: no em-dashes, newest entry =
project version) — same house style here.

### F19. Preset files and unsaved-changes coverage — missing (core)

`PresetDocument.swift` adds: `spatial` block, `decode` block, upmix v2 (`sourceA/B`, `activeCounts`, `backOffsetMs`,
`routes[] {outputMask, trimDb, invert}`, `additionalProfiles`), hardware `outputPinsR`, `pwmLevels`, slot type 2,
`spdifInputEnabled`, `spdifInputCount`, `i2sInputEnabled`; `PresetChannelRef.output` 0..7. Import must accept old files
(PDM output dropped, v1 upmix migrated, block fields migrated). `PresetSnapshot.swift` (unsaved changes) covers spatial,
upmix profiles, decode, latency, PWM, block switches; device and source names are Settings drafts.
Linux `core/src/presetfile.rs` and `presetdiff.rs` need all of these. (`.dspipreset` stays shared with macOS/Windows.)

### F20. Matrix mixer — missing (QML + small core)

See F11 (UPMIX badge, no derived rows) and F14 (no PDM column/prompts, slot-type names). Input row names use
`inputChannelName` (decoded relabel F13, source names don't apply to channels). Linux `MatrixMixerWindow.qml`.

### F21. Settings registry and page changes

macOS `SettingsCategory` (`DSPi_ConsoleApp.swift:345-470`): Application = About, **Software Update**, Advanced,
Networking; Display = Graphing, Spectrum Analyser; System = Overview, Inputs, Outputs, I2S Configuration, Global
Parameters; Control = Control Surfaces, Control Interfaces, **Wireless**, Channel Groups, Macros, Auxiliary Outputs.
Inputs page shown when `inputSourceSupported || BluetoothInputSection.isSupported`. Linux `SettingsWindow.qml:48-84`
lacks Software Update (F6) (and Networking/Wireless: other analysts). Page content changes: Global Parameters (F1, F3,
DAC mute 5 ms), Inputs (F4, F9, F13, F15), Outputs (F14), Overview (F10), Control Surfaces display (F5).
Windows regrouped pages (`7d623b0`: Connectivity group etc.) — Windows-only, Linux follows macOS.

### F22. Menus and shortcuts

macOS adds Tools > **Stereo Spatializer...** (Cmd+Shift+R), app menu **Check for Updates...**, Window > Minimise to Menu
Bar (Cmd+Option+M; Link gateway, Mac-only). Linux `components/AppMenu.qml`: add Spatializer to Effects (beside Stereo
Upmixer, Ctrl+Shift+R, with a new `Icon.qml` shape) and "Check for Updates…" (Help or top level); README shortcut table.

### F23. Windows-only extras

- **Device backup and restore (`.dspibackup`)** (`3b5f31d`): Export > Device Backup saves every stored preset (loads
  each occupied slot, waits for its notification and re-read), the preset directory (names, startup, active slot,
  master-volume and IO modes, saved independent master volume), unsaved live changes, device and source names, output
  latency, Control Surfaces (by meaning, re-encoded for the target caps), UART/I2C, readable wireless settings; Import
  restores through the gated preset-import setters, saving each slot; skips/list what the firmware lacks; holds the
  device lock, makes other windows inert, blocks quit. Not on macOS. Optional for Linux: large (needs F1, F3-F5, F10,
  F19 first); recommend as a final optional phase, file format compatible with Windows.
- **PWM quality in the type menu** (`6576def`): see F14.
- **Settings regroup** (`7d623b0`): not adopted (macOS is the reference).
- Windows "follow the firmware, not the Mac" notes worth copying: gate radio UI on `RADIO.PRESENCE`; NOT_PWM covers
  options 1-3; upmix v1 migration skips disabled outputs; keep the updater's early-beta-tag skip; ship matching UF2s.

### F24. Onboarding

macOS rewrote the upmixer just-in-time card and added a spatializer card (`OnboardingCatalogue.swift`, `introducedIn
1.1.7-beta1`), but `OnboardingCoordinator.postSetupOnboardingEnabled = false` still: hints stay off, so **N/A** for
Linux (as in parity-plan phase 9). Getting Started changes are in F17.

### F25. Out of scope here (one line each)

- DSPi Link 1.1-1.3 hub/client/web UI, Networking settings page, pairing, roles, analyser sharing ("Following another
  console", Take control), device lock around long operations, `device.rename` — DSPi Link analyst.
- Wi-Fi device support (UDP control, discovery, adoption, failover, one controller at a time, Take Control, telemetry,
  wired-only gating, Settings > Wireless with Reset Wireless Settings) — Wi-Fi analyst.
- Menu-bar gateway mode, start at login, Local Network permission, Metal render thread, SwiftUI Settings fixes — Mac-only.
- Live command sweep tests (`078b60e`..`a37dd6f`) — test tooling, not user-facing.
- Analyser dB scale not following the response graph — bug analyst.

### F26. Version and packaging bumps (release hygiene)

`qt/src/main.cpp` `setApplicationVersion("1.1.7-beta3")` with the UF2s (`qt/resources.qrc`, `FirmwareUpdater.cpp:76`
comment), `packaging/linux/io.github.weeblabs.DSPiConsole.metainfo.xml` `<release>`, `packaging/arch/PKGBUILD`
`pkgver`/`_commit` + `.SRCINFO`, README (features, shortcuts incl. Ctrl+Shift+R, protocol/version note "update Console
before firmware"), `Documentation/parity-plan.md` (now 1.1.7). Package versions use `~`: `1.1.7~beta3`.

## 3. Recommended implementation phases (ordered by dependency)

P-0 (other analysts, prerequisite): paged protocol + probe gate + registry, V38 bulk model, 16-channel model with PDM
removed in core, status splits, refusal/outcome plumbing in core, band writer, notifications 0x0E/0x0F/0x11-0x14.
Nothing below can be tested against a 1.1.7 board before it.

1. **Firmware update + version (F17, F26 partial).** Bundle the 1.1.7-beta3 UF2s, bump the app version, legacy-board
   recognition (banner, 0xF0 entry, verify after downgrade), Getting Started legacy path. First so a 1.1.6 board can be
   moved to 1.1.7 for the user's final testing. Core + C++ + small QML.
2. **Refusal notice and PDM removal UI (F16, F14 PDM half, F20 PDM half, F8 filter-file/crossfeed).** Status-row notice
   with springback; remove PDM from sidebar, palette, dashboard, matrix (prompts, column), stats, Outputs, Overview,
   tool-window sub buttons, limiter rule, filter import. QML-heavy; small core.
3. **Device-wide 1.1.6 settings (F1, F3, F4, F2 ring health/precise fill).** Latency section + option table, device
   name, source names (settings, sidebar rename, everywhere), save-bar drafts; Stats ring health, 512-frame fill with
   precise field and live thresholds, PWM-late-writes row (hidden until PWM), ADAT active-source name, Core-1-mode row
   review. Core + QML.
4. **Pin availability (F10).** PinMap store + decoders, owner-labelled pickers in `SettingsPinRow` and CS pickers,
   Overview active + "Stored, Not in Use", holder-naming refusals, PinIOApply for import/revert/reset, "Pins changed on
   load", DAC mute 5 ms. Core-heavy; one sitting is tight — split 4a (store, pickers, Overview) / 4b (PinIOApply,
   messages) if needed.
5. **Input blocks (F9).** S/PDIF and I2S enable switches, count in one SET, Unused pairs, source picker filtering,
   messages, preset fields + migration. Needs 4.
6. **PWM outputs (F14 PWM half, F1 PWM interplay).** Type PWM, pair picker from `PWM_PIN_AVAIL`, quality menu, footer
   note, messages, NOT_PWM latency labels/caption, matrix/stat slot-type names, preset `outputPinsR`/`pwmLevels`.
   Needs 3, 4.
7. **AC-3 / DTS decoding (F13, F2 BITSTREAM).** Inputs section, status + notification 0x0E, decoded channel relabel,
   Stats BITSTREAM, latency caption, presets/snapshot. Needs 5.
8. **Upmixer v2 (F11, F20 badge).** Core 2-profile model, routes, status; window rewrite (layouts, room, route
   popover, engine tabs, warnings); matrix UPMIX badge and removal of derived rows; presets v2 + v1 migration; snapshot.
   Largest QML item; may take two sittings (8a core+matrix+presets, 8b window).
9. **Stereo Spatializer (F12, F22 menu).** Core config + live params; new window with stage drawings, starting
   points, pairs, warnings; Effects menu + Ctrl+Shift+R; presets/snapshot. Independent of 8 after P-0.
10. **Control Surfaces v21-v24 (F5).** Nouns 79-93, Device and Bluetooth families, text kind / NDF_DISPLAY, band
    picker, one-line page table, Text Scroll Speed, separate SDA/SCL pickers (needs 4), latency labels (needs 3).
11. **Bluetooth input (F15).** RADIO presence gate, BT_CONFIG/BT_AUDIO_STATUS, Inputs section with Apply/Revert,
    Forget Pairings, source 7 everywhere, preset skip reasons, 0x13 events. Needs 5 (source picker), 4 (sources).
    Coordinate with the Wi-Fi analyst if `Wireless` lands (shared reset/model).
12. **Software Update + What's New + docs (F6, F18, F21, F22, F26).** GitHub checker with beta toggle and early-beta
    skip, Settings > Software Update page, "Check for Updates…", AppImage in-place install (needs a release-signature
    step in `build-release.sh`) and notify-only for deb/rpm/AUR; What's New entries 1.1.6-beta5 → 1.1.7-beta3 in Linux
    wording; README, metainfo, PKGBUILD. Independent of the device; can run in parallel with any phase, notes last.
13. **Optional: Windows-style device backup/restore (F23).** After 3-11 and F19 are complete.

F19 (preset/snapshot coverage) is not a phase of its own: each of phases 5-11 adds its block to `presetfile.rs` and
`presetdiff.rs`, with round-trip tests against a macOS 1.1.7 `.dspipreset`.

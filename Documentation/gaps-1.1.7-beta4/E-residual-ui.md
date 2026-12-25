# E. Residual gaps and UI that breaks the design language

Scope: everything the four beta4 audits (A to D) do not cover, i.e. gaps that already existed at v1.1.7-beta3.

How it was checked:

- By reading both sides. A script cross-checked every bridge/controller member used from QML. All 25 README images were looked at.
- The app was not built or run and no board was used. One small offscreen render showed what the stock Fusion button, text field and scroll bar look like; its palette was approximate.
- macOS line numbers are **beta3** unless marked HEAD. Findings marked † were re-checked at HEAD and still hold there; for the others, find the HEAD line before porting.

Paths: `Q/` = `qt/qml/`, `C/` = `qt/qml/components/`, `P/` = `qt/qml/settings/pages/`, `S/` = `qt/src/`, `App` = `DSPi_ConsoleApp.swift`.

## Status (phase 8, branch `ui`)

**Fixed:** H1-H4, M1-M22, L1-L8, L10-L20, L22-L26.

| Finding | Outcome |
|---|---|
| M23 and the three items under "Superseded by beta4's saving model" | Superseded by beta 4; not touched here |
| L9 | Struck: macOS redid the Outputs page at HEAD (audit B) |
| L21 | Doc corrected: the save icon stands in for macOS's `*` |
| L26 | The four files and the members with no caller are gone. Kept: members with C++ callers, and lockNotice, renameClient, refreshHubs, forgetHub, canUpdateFirmware and checkError, which may point at missing features (networking phase) |

Unconfirmed list, after checking:

- Confirmed and fixed: pop-out legend, graph option captions, missing tooltips, tube and preset menus, rectifier help, Linkwitz popup placement, long dashboard names, click areas without hover.
- Struck: a click on the linked partner opens its page on macOS HEAD too.
- Left to the core branch: Interrupt Monitor field labels, already renamed there for beta 4.
- `S/RtaViews.cpp` past line 330 matches macOS; the fade layer ignored the display's scale factor (fixed).
- **Still not audited:** `AppUpdater` internals and backup/restore. The tube artwork was only looked at in a render.

Found while rendering, not in the audit: the combined curve was filled down to its chord (a coloured wedge on any channel graph with bands). `S/PeqEditorItem.cpp` left the last lobe's brush set; fixed.

## High

**H1. Band gain is rounded to 0.1 dB** †
- Linux: `core/src/commands.rs:292-294` calls `quantize_gain` (`core/src/dsp_math.rs:347`) for every type but Linkwitz. Filter-file import (`core/src/filterfile.rs:388`) and AutoEQ (`S/AutoEqLibrary.cpp:248`) lose precision the same way. Editing any field of a band also rounds a gain set by another client. The list and chip show one decimal (`C/FilterRow.qml:208`, `C/PeqBandHud.qml`).
- macOS: 0.001 dB (`Commands.swift:343-361`; HEAD 344, 360). The list shows up to 3 decimals (`Components.swift:2240`), the chip 2 (`PeqBandHUD.swift:590`).
- Fix: a 0.001 grid for bands only; keep 0.1 for output gain, preamp and matrix. Show up to 3 decimals in the list, 2 in the chip.

**H2. Bypass Master EQ leaves the input curves unchanged** †
- Linux: `S/DSPiBridge.cpp:1092-1095` (`setBypass` emits only `stateChanged`); `computeCurve` (966-982) and `getPhaseCurve` (~993) ignore bypass.
- macOS: `Commands.swift:704-711` recomputes both curves, `DSPViewModel.swift:2990-2999` returns flat (HEAD `Commands.swift:678-685`).
- Fix: flat magnitude and phase for inputs 1-2 while bypassed; mark them dirty and emit `magnitudesChanged`.

**H3. A bare number typed in the chip's Freq field on a band at or above 1 kHz is taken as kHz**
- Linux: `C/PeqBandHud.qml:261-267` appends "k" to values under 1000, so "440" becomes 440 kHz and clamps to the maximum.
- macOS: pre-fills "2.50k" and reads a bare number as Hz (`PeqBandHUD.swift:589`, `PeqGraphModel.swift:257-267`).
- Fix: pre-fill with the "k" and read bare numbers as Hz.

**H4. Changing a band's type in the list resets Q to 0.707, and gain to 0 when coming from Off** †
- Linux: `C/FilterRow.qml:46-55`.
- macOS: `retyped(to:)` (`DSPMath.swift:468-482`, used at `Components.swift:2498` and `PeqGraphEditor.swift:771`) keeps frequency, Q and gain; only Linkwitz is special.
- Fix: port `retyped` and use it for the list and the graph.

## Medium: generic or off-style UI

**M1. The Linkwitz editor uses stock Fusion buttons**
- Linux: `C/LinkwitzEditor.qml:97-98`, two plain `Button`s. The popup also has no shadow or transition (11-15), uses `#ff9800` (91), steps Q0/Qp by 0.1 (75, 81) and caps f0/fp at 500 Hz (74, 80).
- macOS: 0.01 steps and no 500 Hz cap (`Components.swift:2375-2387`).
- Fix: `AppButton`, the menu card look, `#ff9f0a`, macOS steps and limits.

**M2. The sidebar channel rename is a stock `TextField`**: `C/ChannelRow.qml:76-89`. Fix: the `TextEntry` look.

**M3. The matrix header rename is a stock `TextField`, and losing focus discards the edit**
- Linux: `Q/MatrixMixerWindow.qml:163-173` (discard at 171).
- macOS: commits on focus loss, on an outside click, or when another rename starts (`MatrixMixerView.swift:78-113`).
- Fix: `TextEntry` look, commit on focus loss, Esc cancels.

**M4. Every scroll bar is the stock Fusion one**
- Linux: `ScrollBar {}` in AutoEqBrowserWindow:113, SubharmonicSynthWindow:134, VolumeLevellerWindow:63, FilterListView:297, StatsWindow:244, TubeModellerWindow:203, InterruptMonitorWindow:107, GettingStartedView:195, WhatsNewWindow:46, PsychoacousticBassWindow:87, MatrixMixerWindow:104-105, CrossfeedWindow:61, SignalGeneratorWindow:245 and 404, LoudnessWindow:88, `settings/SettingsPage`:18, `components/AppDialog`:175 and 316. `Q/style/` holds only `ToolTip.qml`.
- Fusion draws the handle in the palette's `mid` colour. In the offscreen render it was almost invisible on a dark window.
- Fix: one `Q/style/ScrollBar.qml` (thin, rounded, translucent white, brighter on hover) plus its qrc entry.

**M5. Text glyphs used as icons**
- `✕` `Q/SettingsWindow.qml:262`; `⚙` `C/FilterRow.qml:174`; `✓` `C/ChoiceMenu.qml:316`, `C/FilterTypeMenu.qml:153`, `C/StyledComboBox.qml:116`.
- Fix: `Icon` (close, gear, check).

**M6. Clickable items without a hover state**
- Graph legend pills (`C/GraphLegend.qml:103`), sidebar channel pill (`C/ChannelRow.qml:138`), band number (`C/FilterRow.qml:101`), route name and INV on output pages (`Q/ChannelSettingsView.qml:171, 205`), matrix INV, power and mute (`Q/MatrixMixerWindow.qml:326, 365, 436`), Upmixer "Invert polarity" (`Q/UpmixerWindow.qml:1207`), search-clear buttons (`Q/AutoEqBrowserWindow.qml:97`, `Q/SettingsWindow.qml:264`), dialog check rows (`C/AppDialog.qml:347`).
- Fix: `hoverEnabled` plus the standard hover fill or a brighter tint.

## Medium: behaviour

| # | Gap | Linux | macOS | Fix |
|---|---|---|---|---|
| M7 | Direct 1:1, Clear and input trims are hidden in the matrix when 2 inputs are active on an 8-input board | `Q/MatrixMixerWindow.qml:29-30, 119, 240` | `supports8chInput`: `DSPViewModel.swift:2006-2010`, `MatrixMixerView.swift:66, 324, 349` | Gate on `bridge.numInputChannels > 2` |
| M8 † | Disabling the output whose page is open leaves the page open | `Q/main.qml:319-322` | `ContentView.swift:966-972` (HEAD 820) | Return to the Dashboard |
| M9 † | Enabling or disabling an output does not show or hide its dashboard curve | `S/DSPiBridge.cpp:1261-1266` | `Commands.swift:1782-1786` (HEAD 1788) | Set visibility with the enable |
| M10 | Only inputs 1-2 show on the graph by default with 4, 6 or 8 inputs live; a USB format change does not reset visibility | `S/DSPiBridge.cpp:51-53, 1640-1644, 2368-2380` | `DSPViewModel.swift:2613-2636, 2964-2978` | Default to the live inputs; reset on a format change |
| M11 † | Popping the graph out leaves a second copy in the main window, with no collapse button | `Q/main.qml:513-516`, `Q/GraphWindow.qml` | `ContentView.swift:812-842` (HEAD 669-697), README "Pop-Out Graph Window" | Hide the main graph while popped out; add collapse |
| M12 | Other visible channels are not dashed, and identical curves are not merged, so overlapping channels hide each other | `S/BodePlotItem.cpp:250-298` | `GraphView.swift:211-248, 334-372` | Dash 6/4 for channels not being edited; draw equal curves as one gradient line |
| M13 | dB-axis zoom takes 10% per wheel event whatever the delta, and a zero delta zooms out, so touchpads jump | `Q/FilterResponseView.qml:145-155` | `PeqGraphEditor.swift:1283-1288` | Scale by the delta; ignore zero |
| M14 | Dashboard rows show gain and Q for every type (cuts read "0.0 dB", a Linkwitz fp reads as dB) | `C/DashboardCard.qml:229-260, 297-316` | `DashboardView.swift:397-417` (HEAD 412) | Gain only where the type uses it, Q only for peaking |
| M15 † | The Spectrum Analyser has no "switched off" state when FFT Graph and RTA Bars are both off | `Q/SpectrumAnalyserWindow.qml:33, 150-154` | `SpectrumAnalyserView.swift:1677-1708, 1782, 1903` | Add the state |
| M16 | I2S page: MCK, its multiplier and the input sample rate lock whenever the stored clock mode is Slave, even when I2S is not the source | `P/I2SPage.qml:126-129, 145, 158-159` use `slaveMode` | `App:8845, 8916, 8965`; HEAD `DSPViewModel.swift:1514` | Use `slaveActive` (already at `P/I2SPage.qml:20`) |
| M17 † | The 256x MCK lock tests the stored input rate, not the running rate | `P/I2SPage.qml:144-145` | `App:8204-8206, 8916-8922` (HEAD 7218) | Test the running rate, >= 96 kHz |
| M18 | UART and I2C drafts survive a device switch. If the switch does not pass through "disconnected", Apply can write one board's settings to another | `P/ControlInterfacesPage.qml:55`; not in `hasPendingChanges` (`Q/SettingsWindow.qml:181`) | `App:2652-2661` | Drop drafts and results when the selected serial changes |
| M19 | I2C Target Address misreads hex: "0x40" becomes 0x08, "42" becomes 0x2A | `P/ControlInterfacesPage.qml:279-288`, `C/ValueField.qml:94-103` | `App:2744-2757` (0x42 with a stepper) | Show and parse hex |
| M20 | The reason a control or aux apply was refused never shows, because the row needs `!dirty` and the refused draft stays dirty. macOS has the same condition (`App:5857`), but README line 1537 promises the reason | `Q/settings/cs/CsApplyRow.qml:31`, `CsControlsView.qml:199-202` | README 1537 | Show it while dirty; clear on the next edit or Apply |
| M21 | "Wrap Around" is missing for Browse/Adjust. The descriptor says enum and the firmware honours the flag | `Q/settings/cs/CsRecordEditor.qml:26, 357-365` forces kind 255 | `App:5768-5789, 6406-6411`; firmware `control_surfaces_nouns.c:410`, `control_surfaces.c:819, 857` | Test the descriptor's kind for this row only |
| M22 | Unplugging moves the user from device pages to About, which then becomes the remembered page. The "No Device Connected" text at `P/OverviewPage.qml:61-69` cannot be reached | `Q/SettingsWindow.qml:115, 146-148, 163-168` | `App:435-455, 3485-3509` (Overview, Outputs, I2S, Global and Control Surfaces stay, with placeholders) | Keep those pages; never store the fallback as the last page |
| M23 | Linking or unlinking with a page open updates neither the visible curves nor the partner highlight. **Beta4 replaces links: fix with audit C** | `C/InputHeaderCard.qml:116-120`, `Q/Sidebar.qml:121` | `DSPViewModel.swift:2929-2935`; HEAD `ChannelLinks.swift:297, 449` | Refresh both on a link change |

## Low

| # | Gap | Linux | macOS / fix |
|---|---|---|---|
| L1 † | Graph glow defaults to off / 1.5 | `Q/main.qml:51-52` | On / 2.0 (`App:163, 166`; HEAD 186, 189) |
| L2 | Minimum graph height is 250 | `Q/FilterResponseView.qml:40, 299` | 200 (HEAD `GraphView.swift:527`) |
| L3 † | The CPU bar never turns red | `C/CpuSection.qml:99` | Red above 90% (`Components.swift:326`; HEAD 382) |
| L4 | The graph's level readout leaves out the output-gain/preamp offset, so it differs from the gain a new band gets | `S/PeqEditorItem.cpp:1546` vs 1065, 1184 | Subtract `m_offset` |
| L5 | Sidebar right-click on a quick icon does not raise a window that is already open | `Q/Sidebar.qml:199, 206, 213, 220` | Use `root.openToolWindow(...)` |
| L6 | Analyser hidden channels are keyed by number only, so they carry over between Inputs and Outputs | `Q/SpectrumAnalyserWindow.qml:34` | Key by tap and channel (`SpectrumAnalyserView.swift:1656`) |
| L7 | Interrupt Monitor prints raw hex for RtaConfig, SpdifFormat, InputSourceName and DeviceName | `core/src/monitor.rs:188-191` | `InterruptMonitor.swift:205-234` |
| L8 | Interrupt Monitor has no strip for a failed notification reader | no error member in `S/MonitorModel.h` | `InterruptMonitor.swift:803-805, 1156-1165` |
| L9 | Outputs rows lack the "Default" tag and colour dot | `P/OutputsPage.qml:120-157` | `App:9626-9668` |
| L10 | ADAT master lock text reads "Waiting for the external clock." | `P/InputsPage.qml:60-64, 214` | "Waiting for a valid ADAT signal on the data pin." (HEAD `App:8509`) |
| L11 | Baud reads "115.2k" | `P/ControlInterfacesPage.qml:208` | "115200" (HEAD `App:1985`) |
| L12 | Crossfeed cutoff steps 10 Hz with no decimals | `Q/CrossfeedWindow.qml:283` | 0.1 Hz, 1 decimal (`CrossfeedView.swift:239-244`) |
| L13 | FREQ is capped at 20000 | `C/FilterRow.qml:194` | Minimum only (`Components.swift:2234`) |
| L14 | Tube glow freezes when no output is selected; the caption says "in Advanced" while in Advanced | `Q/TubeModellerWindow.qml:104-106, 73-78` | Glow goes to 0 (`TubeIllustration.swift:227-236`) |
| L15 | `ParamRow` help shows only over the label | `C/ParamRow.qml:41-52` | Whole row (`CustomSlider.swift:262`) |
| L16 | No right-click reset in the Leveller, Loudness, Crossfeed and Psychoacoustic Bass windows or on the Signal Generator level (`CLAUDE.md` rule) | those windows; `Q/SignalGeneratorWindow.qml:382-387` | Set `defaultValue` |
| L17 | The matrix has only the UPMIX tooltip | `Q/MatrixMixerWindow.qml:313-315` | `MatrixMixerView.swift:334-336` and others |
| L18 | Limiter popup controls stay live while the limiter is off; the link help omits that on/off, threshold and release are shared | `C/LimiterButton.qml:170-250` | Disabled at 0.4 opacity (`OutputLimiterView.swift:219-225`, help ~312) |
| L19 | INV on an output page can be clicked while the route is disconnected; route level steps and decimals differ | `Q/ChannelSettingsView.qml:185, 205` | Disabled; 0.5 dB steps, 2 decimals (`Components.swift:1245, 1269`) |
| L20 | Select All / Deselect All are never disabled in the graph menu | `Q/FilterResponseView.qml:191-192` | `PeqGraphEditor.swift:1429-1433` |
| L21 | No `*` after a modified preset's name, though `parity-plan.md` phase 10 claims it (a save icon shows instead) | `Q/Sidebar.qml` ~283 | Decide with audit B and correct the doc |
| L22 | `ValueField` accepts "12abc" as 12 | `C/ValueField.qml:95` | README: non-numbers are ignored |
| L23 | AutoEQ favourites are not pruned after an import or reset; a failed `apply()` is silent | `S/AutoEqLibrary.cpp:258-286`, `C/AppMenu.qml:144` | `AutoEQManager.swift:234-242` |
| L24 | Statistics drops the S/PDIF, LG and ADAT sections when one poll fails | `S/StatsController.cpp:244, 289, 296` | Carry over the last values, as line 239 does for ring health |
| L25 | No "About DSPi Console" item in the app menu | `C/AppMenu.qml` Help group | macOS `.appInfo`; open Settings > About |

**L26. Dead code**
- Files used nowhere: `Theme.qml` (old palette), `C/BorderlessComboBox.qml`, `C/CustomSlider.qml`, `C/MatrixPoint.qml`. Remove them with their qmldir and qrc entries.
- Members no QML uses. Check for C++ callers before removing any:
  - bridge properties: numChannels, userMute, clipFlags, upmixParams, core1Mode, bluetoothEnabled
  - bridge methods: channelExists, channelDelayMS, outputPin, magnitudeCurve, setPreamp, sendPreampToDevice, setUserMute, setChannelDelay, clearClips, checkCore1Conflict, scanDevices, refreshBluetoothConfig, disconnectDevice, showNotice, refreshPinMap, setOutputPinR, setSpdifInputEnabled, fetchLgStatus, fetchInputRate, setUpmixParam
  - rta: inputChannels, orderMin, sampleRate, tapOf; siggen: validMask; updater: checkError; dspiLink: lockNotice, renameClient, refreshHubs, forgetHub, canUpdateFirmware

## Superseded by beta4's saving model

True at beta3. Do not fix these in the old form; audit B owns the replacement.

- Hardware edits in Independent mode cannot be reverted: `Q/settings/SettingsContext.qml:109-111, 195-199`.
- Limiter edits never mark hardware settings unsaved, so they are lost at power-off without a warning: `S/DSPiBridge.cpp:1878-1932`.
- The save bar lacks the controls text and busy state: `Q/settings/SettingsSaveBar.qml:20, 54-61`.

## Clean results

- Cross-check: no QML call to a missing method or property, no wrong argument count, no property without NOTIFY or CONSTANT, no declared signal that is never emitted.
- No QML file missing from `resources.qrc`; no dangling qrc or qmldir entry; no missing icon name found.
- Every macOS beta3 menu shortcut has its Ctrl equivalent.

## Not gaps

- Delay limits of 42/21 ms match the firmware (`config.h:75-77`); the macOS README's 85/42 is wrong.
- Animation Speed is stored but was unused on macOS at beta3; Show Debug Information is for developers. Both can stay out.
- `ø`, `•`, `÷` and `→` inside captions are text. The fields in `ValueField`, `AppDialog` and `TextEntry` are fully restyled.

## Not confirmed

- Interrupt Monitor field labels for upmix v2, PWM, tube, spatial and decode (`core/src/monitor.rs:283, 433-464`) may differ from macOS.
- Clicking the linked partner's row opens its page; macOS may return to the Dashboard (`Q/main.qml:275-285`, `ContentView.swift:382-412`).
- The pop-out legend is a single `Row` that may run off a narrow window and may not follow output changes (`C/GraphLegend.qml:18-58`).
- `GraphOptionsPopup` lacks "No active inputs." / "No enabled outputs."; some tooltips are missing (sidebar pill, strip gear, analyser pickers).
- Tube Modeller: tube list not grouped, preset menu without detail text, rectifier help on the first segment only (`Q/TubeModellerWindow.qml:80-85, 516-522, 623`).
- The Linkwitz popup may run off the window on low rows (`C/FilterRow.qml:183`); long dashboard names may overlap the delay text.
- More click areas without `hoverEnabled`, not checked one by one: WiFiJoinSheet:383, BluetoothInputSection:253, CsCard:41, CsRemoteButtons:57, ControlInterfacesPage:132.
- Not fully audited: spectrum drawing in `S/RtaViews.cpp` past line 330, `AppUpdater` internals, tube artwork, backup/restore (skimmed).

## Inventory

"OK" means compared by reading, with no gap found beyond those listed.

| macOS surface | Linux files | State |
|---|---|---|
| App menus, shortcuts | `C/AppMenu.qml`, `Q/main.qml` | OK; L25 |
| Main window, sidebar, volume, CPU | `Q/main.qml`, `Q/Sidebar.qml`, `C/ChannelRow.qml`, `C/CpuSection.qml` | M2, M6, M8-M10, M23, L3, L5, L21 |
| Preset menu | `C/PresetMenu.qml` | OK at beta3 |
| Dashboard | `Q/DashboardView.qml`, `C/DashboardCard.qml` | M14 |
| Channel pages, band list, crossover | `Q/ChannelSettingsView.qml`, `C/FilterRow.qml`, `C/FilterTypeMenu.qml`, `C/CrossoverRow.qml`, `C/InputHeaderCard.qml` | H1, H4, M5, M6, L13, L19 |
| Linkwitz editor | `C/LinkwitzEditor.qml` | M1 |
| Output limiter | `C/LimiterButton.qml` | L18 |
| Graph, options, pop-out | `Q/FilterResponseView.qml`, `Q/GraphWindow.qml`, `C/GraphLegend.qml`, `S/BodePlotItem.cpp` | H2, M6, M11-M13, L1, L2 |
| On-graph editing | `S/PeqEditorItem.cpp`, `C/PeqBandHud.qml` | H3, L4, L20 |
| Matrix Mixer | `Q/MatrixMixerWindow.qml` | M3, M6, M7, L17 |
| Loudness, Leveller, Psychoacoustic Bass | same-named `Q/*Window.qml` | OK; L15, L16 |
| Crossfeed | `Q/CrossfeedWindow.qml` | L12, L16 |
| Subharmonic, Upmixer, Spatializer | same-named `Q/*Window.qml` | OK; M6 (Upmixer), L15 |
| Tube Modeller | `Q/TubeModellerWindow.qml` | L14 |
| Signal Generator | `Q/SignalGeneratorWindow.qml`, `SiggenController` | OK; L16 |
| Spectrum Analyser | `Q/SpectrumAnalyserWindow.qml`, `S/RtaViews.cpp` | M15, L6; drawing partly audited |
| Statistics | `Q/StatsWindow.qml`, `S/StatsController.cpp` | L24 |
| Interrupt Monitor | `Q/InterruptMonitorWindow.qml`, `core/src/monitor.rs` | L7, L8 |
| AutoEQ | `Q/AutoEq*Window.qml`, `S/AutoEqLibrary.cpp` | H1, M6, L23 |
| Import/export | `ConfigFiles`, `filterfile.rs`, `presetfile.rs` | OK; H1 rounds imported gains |
| Backup/restore | `DeviceBackupFlow`, `BackupController` | Present, skimmed |
| Getting Started, Firmware Update, What's New | `GettingStartedView`, `FirmwareUpdateWindow`, `WhatsNewWindow` | OK |
| Software Update | `SoftwareUpdatePage`, `AppUpdater` | Page OK, internals not audited |
| Networking, pairing, tray | `NetworkingPage`, `PairingDialog`, `BackgroundMode.cpp` | OK |
| Settings window, search | `Q/SettingsWindow.qml` | M5, M6, M22 |
| Inputs / Outputs / I2S / Control Interfaces pages | `P/InputsPage`, `P/OutputsPage`, `P/I2SPage`, `P/ControlInterfacesPage` | L10 / L9 / M16, M17 / M18, M19, L11 |
| About, Advanced, Graphing, Spectrum, Overview, Global pages | `P/*` | OK (M22 hides Overview's placeholder) |
| Control Surfaces, IR, display, groups, macros, aux | `Q/settings/cs/*`, `P/ControlSurfacesPage` and related | M20, M21 |
| All scrolling views | `Q/style/` | M4 |

# Gap C: tone, loudness, channel links, Control Surfaces, automations

Beta 3 → firmware v1.1.7-beta4 (309cfdc, wire V42, CS caps 30), macOS Console eab86e7.

Paths: `mac/` = `R/DSPi-Console/DSPi Console/`, `mactest/` = `R/DSPi-Console/DSPi ConsoleTests/`,
`fw/` = `R/DSPi/firmware/DSPi/`, `spec/` = `R/DSPi/Documentation/Features/`, where
R = `/tmp/claude-1000/s/165909874686/scratchpad/ref`. Other paths are in this repo.
Everything was read in source, not run. **[inferred]** marks a conclusion or a proposal, not something read.
Bulk layout, save bar / undo and wireless pages belong to the other gap documents.

## 0. Summary and order

| # | Gap | Linux now | Size |
|---|---|---|---|
| 1 | CS records re-laid at the same length under new command ids; Save, Revert and Groups removed | old layouts: **all of Control Surfaces is broken against beta 4** | L |
| 2 | Channel links live in the firmware | app-side IN pairs only | L |
| 3 | Automations (triggers, conditions, arm) replace Macros | Macros page only | L |
| 4 | Tone controls | none | M |
| 5 | Nouns 94-115, units, categories | to 93 | M |
| 6 | Loudness treble switch | none | S |
| 7 | CS backup: masks, page labels, automations, old-file conversion | groups format | M |
| 8 | Settings sidebar order, Channel Groups page removed | old order | S |

Order **[inferred]**: registry + bulk decode (other doc) → 1 with 5 → 2 (the CS channel picker shows links) → 3 → 7. 4 and 6 only need the bulk work and can run beside the rest.

Already right, no work: delay limit 42/21 ms (`core/src/commands.rs:69-75`); the loudness graph's contour maths.

## 1. Commands

Registry to re-vendor: `core/protocol/dspi_commands.json`; diff in `registry_diff.txt`; address kinds in `core/src/registry.rs:32-52` (drop `CsGroup`, add the link index).

| Id | Name | Get/Set bytes | Rules |
|---|---|---|---|
| 0x0734 | DYN.LOUDNESS_TREBLE | 1/1 | non-zero = on; 0 = bass shelf only |
| 0x0740 | DYN.TONE_ENABLE | 1/1 | glides |
| 0x0741 / 42 / 43 | DYN.TONE_BASS / TREBLE / TILT | 4/4 f32 dB | clamped ±12; non-finite → `VC_ERR_VALUE` |
| 0x0744 | DYN.TONE_MASK | 2/2 u16 | bit n = output n |
| 0x0745 | DYN.TONE_MODE | 1/1 | 0 Standard, 1 Quad 33, 2 Quad 34; else `VC_ERR_VALUE` |
| 0x0E10 | LINK.ENTRY (index 0-11) | 24/24 | channels 0 clears; `VC_ERR_STATE` another link holds a setting; `VC_ERR_VALUE` bad record; `VC_ERR_ADDRESS` index ≥ 12 |
| 0x0E11 | LINK.MATCH (index) | -/1 | u8 source channel; deferred; `VC_ERR_VALUE` not a member; `VC_ERR_BUSY` earlier match still copying |
| 0x0E20 | LINK.CHANNEL_GAIN (wire channel) | 4/4 f32 dB | one channel leaves its link's offset; `VC_ERR_STATE` when the link holds the value identical |
| 0x0E21 | LINK.CHANNEL_DELAY (output) | 4/4 f32 ms | same |
| 0x0A10 | CS.CAPS | 51/- | groups count gone from the tail |
| 0x0A13 | CS.EXT_STATUS | 12/- | was 24 |
| 0x0A23 | CS.BINDING | 24/24 | was 0x0A20 |
| 0x0A34 | CS.IR_CMD | 16/16 | was 0x0A30 |
| 0x0A53 | CS.MACRO | 132/- | was 0x0A50 |
| 0x0A54 | CS.MACRO_STEP | 12/12 | was 0x0A52; address `(step << 8) \| macro` |
| 0x0A74 | CS.DISPLAY_PAGE | 24/24 | was 0x0A72, 4 bytes |
| 0x0A5A | CS.AUTO_TRIGGER (macro) | 54/54 | deferred, tag `0x70\|n`; all zero clears |
| 0x0A5B | CS.AUTO_STATUS | 24/- | |
| 0x0A5C | CS.AUTO_ARM | 1/1 | immediate: 0 off, 1 on, 2 on and clear breaker trips; GET 0/1 |
| removed | CS.SAVE, CS.REVERT, CS.GROUP | | the device stores the CS configuration by itself |

Unchanged: NOUN_DESC 0x11 (12), STATUS 0x12 (41), SLOT_NAME 0x21, BINDING_PIN_AVAIL 0x22 (80), IR_LEARN 0x31-33, MACRO_HEADER 0x51 (36), MACRO_FIRE 0x58, MACRO_CANCEL 0x59, AUX_* 0x60-62, DISPLAY_CONFIG 0x70 (12), DISPLAY_CAPS 0x71, DISPLAY_STATUS 0x73 (8).

DSPi Link policy classes (`mac/Link/policy/commands.json` → `core/src/link/policy.rs`):

| Commands | GET | SET |
|---|---|---|
| LOUDNESS_TREBLE, TONE_*, LINK.ENTRY, LINK.CHANNEL_GAIN / DELAY | read | control |
| LINK.MATCH | - | control |
| CS.AUTO_TRIGGER | read | config |
| CS.AUTO_STATUS | read | - |
| CS.AUTO_ARM | read | control |

LINK.CHANNEL_GAIN / DELAY coalesce like other drag commands on the hub (`mac/Link/CommandRouter.swift:133`).

Notifications: `0x17` CS_AUTOMATION, 8 bytes: automation @4, reason @5 (1 started, 2 tripped, 3 conditionFalse, 4 eventEnded, 5 manualRefused), event term @6 (0xFF none). `0x16` INPUT_SOURCES and `0x18` SAVE_STATE: other docs. Param source 12 = "AUTOMATION" (11 "BLE" is already in `core/src/monitor.rs:82`).
- `core/src/notify.rs` (aux/learn at :291-306): add 0x17 → new flag; the handler re-reads AUTO_STATUS and EXT_STATUS only (`mac/DSPViewModel.swift`, `onCsAutomation`).
- `core/src/monitor.rs:~195`: `v2.Automation  automation=<n+1> <reason name|reason N>[ event=<k+1>]`; malformed `v2.Automation (malformed: N bytes)`. Reason names are the enum names above.

## 2. Tone

### 2.1 Wire
Bulk offset 5456, 16 bytes; part of the preset. Each SET notifies at its field.

| Off | Type | Field | Default |
|---|---|---|---|
| 0 | u8 | enabled | **1** |
| 1 | u8 | mode (unknown → Standard) | 0 |
| 2 | u16 | output mask | 0xFFFF |
| 4 / 8 / 12 | f32 | bass / treble / tilt dB | 0 |

### 2.2 Modes (`mac/ToneResponse.swift:5-35`)

| | Standard | Quad 33 | Quad 34 |
|---|---|---|---|
| Bass | ±12 | ±12 | ±9, 7 positions |
| Treble | ±12 | ±12 | unused (range stays ±12) |
| Tilt | ±12 | unused | ±3 |

Unused knobs keep their device values. Setters clamp ±12; the UI shows the value clamped to the mode's range.
Quad 34 bass positions (value, short, name): -9 `300` `Step 300 Hz`; -6 `170` `Step 170 Hz`; -3 `100` `Step 100 Hz`; 0 `Off` `Off`; 3 `+3` `Lift +3 dB`; 6 `+6` `Lift +6 dB`; 9 `+9` `Lift +9 dB`. A position matches within 0.05. Between two: `Lift +3 dB to Lift +6 dB`, and no segment is selected.

### 2.3 Response maths (port `mac/ToneResponse.swift`, 157 lines, to a new `core/src/tone_response.rs`)

Each end (bass, treble) is a second-order section with coefficients n0, n1, d0, d1 (natural logs in the Quad tables).

**Bass x = (w/w0)², treble x = (w0/w)²**, with `w = tan(π·hz/fs)`, `w0 = tan(π·shelfHz/fs)`.
`power(w) = ((n0 - x)² + n1²·x) / ((d0 - x)² + d1²·x)`

| | Bass end | Treble end |
|---|---|---|
| shelfHz | 105 | 3500 |
| corners hz | 36.5, 246.5 | fs<46000: 1654, 8969; fs<72000: 1627, 8913; else 1611, 10038 |
| weights | 0.594, 0.544 | 0.560, 0.434; 0.549, 0.456; 0.540, 0.549 |
| product m0..m6 | -1.1513, 0.2680, 2.2405, -0.5671, 0.1362, 0.4654, 0.0235 | -0.8826, 0.1623, 2.4518, -0.3320, 0.0548, 0.2788, 0.1214 |
| sum m0..m6 | -1.0895, 0.9324, 0.9394, -0.0288, 0.1905, 0.2337, -0.5033 | -1.0095, 0.9913, 1.0921, -0.1449, 0.1809, 0.2788, -0.5647 |

Standard mode; b = the knob, t = **-tilt for bass, +tilt for treble**:

```
gain(db) = 10^(db/40)
c1,c2 = corner warp ratios: treble w0/warp(hz), bass warp(hz)/w0
r1,r2 = gain(t·weight1), gain(t·weight2)
sq = b² + t²;  u = b²/sq;  w = b·t/sq        (both 0 when sq = 0)
blend(m, s) = exp( w·( m0 + u·m1 + w·m2 + s·((m3 + u·m5)·b + (m4 + u·m6)·t)/12 ) )
product = (c1·c2)^(1-u)
sum     = (√2 / (c1 + c2))^u
n0 = product · gain(b) · r1·r2           · blend(productTable, +1)
d0 = product / (gain(b) · r1·r2)         · blend(productTable, -1)
n1 = sum · gain(b/2) · (c1·r1 + c2·r2)   · blend(sumTable, +1)
d1 = sum / gain(b/2) · (c1/r1 + c2/r2)   · blend(sumTable, -1)
```

Check the port against the Swift source, not only this transcription.

Quad modes: `mac/ToneTables.swift` (generated from `fw/tone.c`): two i16 tables, 49 rows × 8 = 7 bass × 7 other knob × (bass n0,n1,d0,d1, treble n0,n1,d0,d1), natural logs in Q11. Copy verbatim to `core/src/tone_tables.rs`.
Coordinates: a = 3 + bass/4, b = 3 + treble/4 (Quad 33); a = 3 + bass/3, b = 3 + tilt (Quad 34). Bilinear on the logs / 2048, then exp. Same w0.

Level (the cut that puts the peak at 0 dB):
```
points: hz = 20·1000^(i/19), i = 0..19 (Quad modes start at i = -2)
y[i] = total power at the point, x[i] = tan²
top = argmax y
if top is not an end:
  z = [ y[top-1], P(√(x[top-1]·x[top])), y[top], P(√(x[top]·x[top+1])), y[top+1] ]
  m = argmax of z[1..3]; slope = z[m-1] - z[m+1]; bend = 2z[m] - z[m-1] - z[m+1]
  peak = z[m] + (bend > 0 ? slope²/(8·bend) : 0)
levelDB = peak > 1 ? -10·log10(peak) : 0
db(hz) = 10·log10(bassPower · treblePower) + levelDB
```
fs = the telemetry sample rate, 48000 when ≤ 0.

Graph (`mac/ToneView.swift:383-503`): 121 log points 20 Hz-20 kHz; top +3 dB; bottom `min(-18, minDb - 3)`; horizontal grid from 0 down every 5 dB (10 when the bottom is below -30); vertical 100 / 1k / 10k; accent line 2 px; badge top right `Level %.1f dB`; `Disabled` centred over a faint curve when off. Follows the live slider values.

### 2.4 Window

`mac/ToneView.swift:49-378`. 780×600 there. Linux: new `qt/qml/ToneWindow.qml` on the pattern of `qt/qml/LoudnessWindow.qml` (`AppWindow`, `ToolHeader`, two columns, `ParamRow`, `ChannelChips`), sized for the seven-segment control; `Canvas` or the Loudness graph's drawing.

| Element | Text |
|---|---|
| Header | `Tone Controls`, `Bass, treble and tilt`, switch |
| Left | `TONE CURVE` |
| Right | `PARAMETERS`, divider, `OUTPUTS` |
| Intro | `Turning a control up cuts everything else instead of boosting, so the sound gets quieter and cannot clip. Double-click a slider to reset it.` Linux resets by right-click: `Right-click a slider to reset it.` |
| `Mode` (`SegmentedControl`) | `Standard` / `Quad 33` / `Quad 34`, with the description below |
| Standard | `Steep Bass and Treble shelves that leave the midrange alone, and a straight Tilt.` |
| Quad 33 | `The broad Bass and Treble curves of the Quad 33 preamplifier.` |
| Quad 34 | `The Bass switch and Tilt control of the Quad 34 preamplifier.` |
| Bass, Standard | `The low end, below about 250 Hz.` |
| Treble, Standard | `The high end, above about 1.5 kHz.` |
| Tilt, Standard | `Leans the whole range. Up is brighter, down is warmer.` |
| Bass, Quad 33 | `The level at 40 Hz. Larger settings reach further up into the midrange.` |
| Treble, Quad 33 | `The level at 10 kHz. Larger settings reach further down into the midrange.` |
| Bass, Quad 34 | 7 segments, position name at the right; under it `Step, Hz` left, `Lift, dB` right; `Step takes about 5 dB off the bass, from around the marked frequency down. Lift raises the deepest bass, which makes everything else 12 to 14 dB quieter.` |
| Tilt, Quad 34 | `Leans the range around 850 Hz. Up is brighter, down is warmer.` |
| Outputs | `Keep outputs that share a crossover (woofer + tweeter, mains + sub) together so the drivers stay level with each other.` |
| Presets menu | `All outputs` 0xFFFF, `Slot 1 only (Headphones)` 0x0003, `None` 0. Existing Linux tool windows say `All Outputs`, `Outputs 1–2 Only (Headphones)`, `None`: follow those |

Rows: 1 decimal, dB, wheel step 0.5, reset to 0. Drag: `Throttle` + `sendOnly`, one commit on release.
Hidden for lack of support: `Requires firmware with wire format V40 or newer.` / `Update the DSPi firmware to use the tone controls.` Not needed on Linux: it opens only its own wire version (`core/src/protocol.rs:384`). The same holds for macOS's other fallbacks for older firmware in this document.

Entry points:
- Sidebar button: `mac/ContentView.swift:403-409`, icon dial, tooltip `Tone Controls`, click toggles, right-click opens the window, between Loudness and Volume Leveller → `qt/qml/Sidebar.qml:201-207`. Check that a ninth button fits the row's width **[inferred]**.
- Menu + shortcut Cmd+Shift+E → `AppMenu.qml:85` list and `qt/qml/main.qml:1306-1321`: `Ctrl+Shift+E` is free (`Ctrl+E` is Export Filters).
- Onboarding card `tone`, introduced in 1.1.7 beta 4, title `Tone Controls`: `Bass, treble and one tilt across the whole range, for adjusting the balance by ear. Turning a control up cuts everything else instead of boosting, so the sound gets quieter and can never clip. Raise the volume afterwards if you want the loudness back.`

### 2.5 Work list

| Where | Change |
|---|---|
| `core/src/state.rs`, `protocol.rs` | tone block, decode/encode, defaults (**enabled = 1**) |
| `core/src/commands.rs`, `lib.rs` | six setters, response + level FFI |
| `core/src/monitor.rs:~233` | `tone.enabled`, `.mode`, `.output_mask`, `.bass_db`, `.treble_db`, `.tilt_db` |
| `core/src/presetdiff.rs` | `Tone: enabled` / `disabled`; `Tone mode: Standard → Quad 34`; `Tone outputs: 0xFFFF → 0x0003`; `Tone bass: 0.0 dB → 3.0 dB`, treble, tilt. When both sides are Quad 34: `Tone bass: Off → Step 170 Hz` |
| `core/src/presetfile.rs` | block `tone {enabled, mode, bassDb, trebleDb, tiltDb, outputMask}`. Absent: import leaves tone alone, a whole-device restore resets it to defaults. Apply order: mode, bass, treble, tilt, mask, enable. Skips: `Tone mode <name> (not supported by this firmware)`, `Tone controls (not supported by this firmware)` |
| `qt/src/DSPiBridge.{h,cpp}` | properties, setters with `sendOnly`, curve + level invokable that takes live values |
| QML | `ToneWindow.qml` (+ qrc, qmldir), Sidebar, AppMenu, main. `dial` is already in `Icon.qml:98` |

macOS refs: `mac/Commands.swift:743-779` setters, `:3715` bulk; `mac/PresetSnapshot.swift:43,194`; `mac/PresetDocument.swift:266-285`; `mac/PresetDocumentTransfer.swift:755-768`.

Tests: `mactest/ToneTests.swift`. Copy the 19 golden rows of `testMatchesTheFirmware` (:18-43, tolerance 0.005). Also shapes, straight tilt, nothing above 0 dB, mode ranges, bass positions, `level(12,0,-12) = -23.336`, bulk section, clamping, preset capture, Quad 34 names in the diff.

## 3. Loudness

- **The firmware's curve changed, the graph's did not.** Firmware now (`fw/loudness.c`): low shelf 120 Hz Q 0.4 at 1.15 × the ISO 226 correction at 31.5 Hz; high shelf 10 kHz Q 1.0 from the correction at 12.5 kHz, at most +12 dB, 0 with treble off.
- macOS plots ISO 226 contour differences at a fixed -40 dB volume, not those shelves. Its only change: with treble off every point above 1000 Hz is 0 dB (`mac/LoudnessView.swift:415-420`).
- Linux draws the same contours in `qt/qml/LoudnessWindow.qml:55-70` (`curve(ref, intensity)`). **`core/src/dsp_math.rs` has no loudness code and does not change.**

| Bulk | Field |
|---|---|
| 20 | u8 enabled |
| 21 | u8 **treble enabled** (default 1) |
| 22 | u16 mask |
| 24 / 28 | f32 reference SPL / intensity |

| Where | Change |
|---|---|
| `core/src/state.rs:56-61,294`; `protocol.rs:400-403,614-617` | field and new offsets |
| `core/src/commands.rs:443-465`; `lib.rs:524-546`; `monitor.rs:233-236` | setter, FFI, name |
| `core/src/presetdiff.rs:150-159` | `Loudness treble: On → Off` |
| `core/src/presetfile.rs:236-238,457-461` | `loudness.trebleEnabled`, default true |
| `qt/src/DSPiBridge.h:68-72,211-214,346-349` | property, setter |
| `LoudnessWindow.qml` | after Intensity: divider, on/off `Treble`, caption `Turn off to compensate the bass only and leave the treble untouched.`; graph flag |

## 4. Channel links

### 4.1 Record: 12 × 24 bytes, bulk 5168, in the preset

| Off | Type | Field |
|---|---|---|
| 0 | u16 | channels, wire numbering (inputs first) |
| 2 | u8 | settings: EQ 0x01, crossover 0x02, gain 0x04, mute 0x08, delay 0x10 |
| 3 | u8 | keep differences: gain and delay bits only, a subset of settings |
| 4 | u16 | EQ bands, 0x0FFF = all 12; non-zero only with EQ |
| 6 | u16 | 0 |
| 8 | char[16] | name, ≤ 15 bytes UTF-8 + NUL |

- ≥ 2 channels, all inputs or all outputs. Inputs share EQ and gain only.
- A setting (or one EQ band) of a channel belongs to one link.
- New preset, or an older preset whose IN1 and IN2 match: link 0 = channels 0x0003, EQ + gain, keep gain, all bands.
- Example bytes for a record's tail are in `testWireRoundTrip`.

**Resolve** (device and app must agree): same value → every member = v. Keep differences → delta clamped to every member's room in [lo, hi]; a member already past a limit may come back but goes no further; the source takes v exactly when nothing clamps. Limits: input trim -60..+24, gain -60..+12, delay 0..42 (RP2350) / 21 (RP2040). Linux's RP2040 preamp maximum is +18 (`state.preamp_range`): keep the UI limit, use +24 in the resolver **[inferred]**.

### 4.2 Behaviour (`mac/ChannelLinks.swift`, `Commands.swift:285-495, 1804-1850`)

| Action | What goes out |
|---|---|
| Gain, preamp or delay drag | one ordinary command; the device moves the partners. All members' local values update at once |
| Same drag with Option held at grab, where the link keeps differences | LINK.CHANNEL_GAIN (wire channel) / LINK.CHANNEL_DELAY (output) |
| Filter, bypass, crossover, mute | sent once, all members updated locally |
| Edit the table (`:292`) | copy locally; wait ≤ 1 s for the band writer; write changed entries in an order that never clashes (records giving settings up first; if several claim, clear those active first); then MATCH. On failure re-read the device |
| Paste, AutoEQ, file import onto a linked channel | send once |

- **Partner values return as notifications from source INTERNAL (6).** macOS gathers them for 0.1 s and holds gains and delays until the drag ends, or 5 s after its last send (`holdLinkedChange`, `:405`). Linux patches each into the state and sets `NOTIFY_STATE` (`core/src/notify.rs`): without a hold, every drag step emits `stateChanged` and stale values can overwrite newer ones. Put the hold in the core, with drag begin/end from the bridge **[inferred]**.
- After release the slider shows the resolved value.
- Mismatch (`:262`): gain > 0.05 dB, delay > 0.005 ms, bands compared as quantised; not evaluated during a drag.
- The editor shows 10 bands; the two hidden ones are linked only while all ten are.
- Migration (`:539`): the old per-device pair mask is moved into the current preset once after the first bulk read, skipping pairs that have drifted. Linux equivalent: `m_links` settings in `DSPiBridge.cpp:1690-1770`.
- Solo drag modifier: **Alt** **[inferred]**. Some window managers take Alt+drag on a window; check on Plasma and GNOME. Tooltip then reads `Alt-drag`.

### 4.3 UI (`mac/ChannelLinkView.swift`)

**Control** (:5-55), left above the response graph on channel pages, replacing the title there; the overview keeps it. Height 22, radius 5, link icon, `Link` / `Linked`, small chevron; grey, accent when linked, orange when mismatched. Tooltips `Link this channel with others so they share settings`; `Linked with <list>`, plus `. Some shared settings don't match.` Linux has no row there (`FilterResponseView`: 6 px gap, then the plot): add one.

**Popover** (:57-505), 260 wide, padding 12, gap 12:

| Part | Content |
|---|---|
| New link | `Link <channel>`; `Channels` checklist, 2 columns, own channel locked, stereo partner pre-ticked; `Back` (only when adding another), `Link` (≥ 2) |
| Nothing to link | `There is no other active input to link.` / `There is no other enabled output to link.` |
| Name | placeholder = the channel list; tooltip `The link's name, up to 15 characters. Leave it empty to use the channel names.` |
| Several links | menu, `This channel is in N links. Choose which one to show.`; `+`: `Add another link for this channel` / `All 12 links are in use` |
| Mismatch | `The channels have different <list>.` + `Match…` |
| `Channels` | the checklist |
| `Shared settings` | 26 px rows with a small switch: `EQ`, `Crossover`, `Preamp` (inputs) or `Gain`, `Mute`, `Delay`, `Limiter` |
| EQ detail | `All bands` / `Band n` / `n of 10 bands` → 10 chips, 290 wide; `Choose which bands are shared`, `Band n is shared`, `Band n is separate on each channel` |
| Gain / Delay detail | `Keep differences` (`The channels move together. Option-drag a slider to move one channel alone.`) / `Same value` (`Every channel has the same value.`) |
| Limiter detail | group name or `No free group`; `All four limiter groups are in use` / `The outputs share gain reduction. A device setting, not part of the preset.` Writes the device's limiter group |
| Footer | `Unlink` (destructive, `Every channel keeps its current settings`), `Done` |

New links start with (`starting`): outputs EQ, crossover, gain, mute; inputs EQ, gain; gain keeps differences; minus settings already taken. Turning a setting on defaults to keep differences / all bands.

Questions:

| Title | Text | Buttons |
|---|---|---|
| `Already linked` | `<List> is/are shared in <links>. A setting can follow only one link at a time.` | `Cancel`, `Move to This Link` |
| `Which channel should they match?` | `The channels have different <list>. The one you pick is copied to the other(s).` + ` Gain differences stay as they are.` when kept | `Keep <channel>` each, `Cancel` |
| `Remove this link?` | `A link needs at least two channels.` or `A link needs at least one shared setting.` + ` Every channel keeps its current settings.` | `Cancel`, `Unlink` |
| `Copy band n to the linked channels?` / `Move band n to this link?` | `This band is already shared in X and will leave it.` / `<channels> have different settings. Linking copies the band from <ch> to the others.` | `Copy and Link` or `Move Band`, `Cancel` |

Band list right-click: `Link This Band` / `Unlink This Band`.

| Elsewhere | macOS | Linux |
|---|---|---|
| Sidebar | open row 0.09, linked rows 0.045 with no hover change | `Sidebar.qml:120-121`, `ChannelRow.qml:10-11,23,71` (0.05 for the pair) → all partners, both sides |
| Response graph | linked channels' curves dashed, 0.6 opacity | none |
| Input header | Link button gone; `Clear PEQ` always; tooltip when linked `Reset the PEQ bands of this input and of the channels linked with it` | `InputHeaderCard.qml:15-135,182,195-216`: remove button, dialog and `Clear 1/2 PEQ` |
| Matrix | delay maximum per platform, link-aware sends, solo drag | `MatrixMixerWindow.qml`: link-aware state only |

### 4.4 Files and other places

- Preset file `global.links`: `[{name, inputs[], outputs[] (0-based per side), eq, eqBands[], crossover, gain, mute, delay, keepGainDifferences, keepDelayDifferences}]`. Still write `inputPairLinked`, true when an EQ link is exactly that pair. Without `links`: pairs only; an import keeps current output links, a restore does not. Clashing blocks are dropped, channels remapped to the platform's counts.
- Apply: clear all links and wait → write the channels → set the file's links and wait. Otherwise the device mirrors half-written channels.
- Diff line: `Channel links changed`. Monitor: `links[i]` `channels [...] settings 0x..` / `empty`.

Work list:

| Where | Change |
|---|---|
| new `core/src/links.rs` | record, table operations, resolve, mismatch, write order; unit tested |
| `core/src/state.rs`, `protocol.rs`, `commands.rs`, `bandwriter.rs` (has `wait_idle`) | table in state, link-aware setters, solo setters, table write |
| `core/src/presetfile.rs:181-234,362-368,452,835-856` (`links: u8`) | table form above |
| `core/src/backup/plan.rs:94-180`, `service.rs:36,292,750`, `backup_ffi.rs:159-170`, `tests_engine.rs:363-373` | the app no longer passes a pair mask |
| `qt/src/DSPiBridge.cpp:1080-1089,1121-1130,1163-1176,1690-1770` | delete app-side mirroring (a second write per step would fight the device) |
| QML | `ChannelLinkControl.qml`, `ChannelLinkPopup.qml`, band menu, removals above. `link` is in `Icon.qml:49` |

Tests: `mactest/ChannelLinksTests.swift`: record round trip, name cut, hidden bands, tidy, placing, band clashes, starting, `testWriteOrderNeverClashes`, resolve limits and beyond-limit, gain sends once, solo, partners, mismatch, match + device writes, drag hold, delay stops, pair adoption, moving between platforms, old documents, links cleared before a file is applied.

## 5. Control Surfaces: records

All verified in `fw/control_surfaces.h`. `targets` is a u16 mask in the noun's own space.

| Off | Binding 24 | IR command 16 | Macro step 12 | Display page 24 |
|---|---|---|---|---|
| 0 | type | noun | noun | noun |
| 1 | noun | action | action | index |
| 2 | action | flags | flags (WRAP) | targets u16 |
| 3 | flags | index | index | |
| 4 | gpio[2] | targets u16 | targets u16 | flags |
| 5 | | | | label[19] (≤ 18 bytes + NUL) |
| 6 | targets u16 | value i16 | value i16 | |
| 8 | event | step i16 | step i16 | |
| 9 | index | | | |
| 10 | base_bright | protocol | pre_delay u16 (10 ms) | |
| 11 | extras | 0 | | |
| 12 | value i16 | code u32 | | |
| 14 | step i16 | | | |
| 16 / 18 | range min / max i16 | | | |
| 20 / 22 | on / off delay u16 (0.1 s) | | | |

| Record | Layout |
|---|---|
| Caps 51 | version, max bindings, type count, noun count; 11 × {actions u16, pins, pin class}; max IR, max macros, max steps. `core/src/cs.rs:515-522` reads a fourth tail byte for groups: drop |
| Ext status 12 | max macros, max steps, running (0xFF idle), step, macro status[8]. Linux reads running @3, statuses @16: move |
| Macro 132 | name[32], count, 0[3], steps[8]. Steps first, header last |

- Flags: INVERT 1, REVERSE 2, WRAP 4, ACCEL 8, REPEAT 0x10, **MATCH_ABS 0x40** (Adjust), **REQUIRE_ALL 0x80** (Indicate, Indicate above); the last two need ≥ 2 targets. Group flag 0x20 gone. Page flags ACTIVE 1, LARGE 4, BAR 8; 2 gone.
- Result tags: slot n; IR `0x80|n`; display config 0x50, page `0x50|n`; macro `0x60|n`; automation `0x70|n`. Group 0x40 and save 0xFF gone.
- A targeted SET with no channels is refused. One can exist after migration: stored but idle.
- Enabling `BT_ENABLE` / `AIRPLAY_ENABLE` by control, fired macro or trigger can only be set up over USB (`VC_ERR_BLOCKED`).

### 5.1 Core and controller

| Where | Change |
|---|---|
| `core/src/cs.rs:75-230` | the four layouts, `targets`, page label |
| `cs.rs:27-32, 322, 495, 604, 762, 810, 830` | drop groups, save, revert, `clean` / `dirty`; pages as structs |
| `cs.rs:425` `cs_set` | map refusals: busy → 0x1B, blocked → 0xFE, else 0xFF. Keep "never poll after a refusal" |
| `cs.rs:849` macroFire | state → 0x28, blocked → 0xFE, busy → 0x1B, value → 0x20 (today everything but busy gives 0x20) |
| `qt/src/CsController.{h,cpp}` | drop `hasGroups`, `unsaved`, `save()`, `revert()`; a display-page read-back must not undo a newer queued edit |
| `core/src/hwtest.rs`, `pinmap.rs`, `lib.rs` | old layouts and group mentions |

Status texts, against `qt/src/CsController.cpp:300-332`:

| Code | Text |
|---|---|
| 0x20 | `The automation or its number of actions isn't valid` |
| 0x21 | `An action of the automation isn't valid` |
| 0x27 (new) | `A trigger or condition isn't valid on this device` |
| 0x28 (new) | `Not run: its conditions are not met right now` |
| 0xFE | `One of its actions can only be used over USB. Connect the DSPi by USB and try again` |
| default | `Failed to apply the change` |
| 0x1C, 0x1F | gone |

Slot idle reason for 0x17: `Not running: a selected channel is not available on this device. Choose other channels, then apply.`

### 5.2 Nouns 94-115

Kinds confirmed in the firmware noun table. "RO" nouns are for indicators, displays and automation terms.

| Id | Constant | Name | Display label | Kind | Category |
|---|---|---|---|---|---|
| 94 | WIFI_STATUS | Wi-Fi Status | Wi-Fi | text, 2 lines, no title | Wi-Fi |
| 95 | WIFI_IP | Wi-Fi IP Address | IP Address | text | Wi-Fi |
| 96 | WIFI_RSSI | Wi-Fi Signal | Wi-Fi Signal | RO -100..-20 dBm (unit dB) | Wi-Fi |
| 97 | WIFI_CONNECTED | Wi-Fi Connected | Wi-Fi Link | RO bool `Connected` / `Offline` | Wi-Fi |
| 98 | WIFI_ENABLE | Wi-Fi | Wi-Fi Enable | bool, no Hold | Wi-Fi (switch) |
| 99 | BT_ENABLE | Bluetooth | Bluetooth | bool, no Hold, USB only | Bluetooth (switch) |
| 100 | AIRPLAY_ENABLE | AirPlay | AirPlay | bool, no Hold, USB only | AirPlay (switch) |
| 101 | BT_STREAM | Bluetooth Stream | Bluetooth | text | Bluetooth |
| 102 | BT_BITRATE | Bluetooth Bitrate | BT Bitrate | RO 0..1000 kbps | Bluetooth |
| 103 | BT_SIGNAL | Bluetooth Signal | BT Signal | RO -100..-20 dBm | Bluetooth |
| 104 | BT_BUFFER | Bluetooth Buffer | BT Buffer | RO 1..500 ms (log) | Bluetooth |
| 105 | AIRPLAY_STREAM | AirPlay Stream | AirPlay | text | AirPlay |
| 106 | AIRPLAY_BITRATE | AirPlay Bitrate | AirPlay Bitrate | RO 0..2000 kbps | AirPlay |
| 107 | SPDIF_FORMAT | S/PDIF Format | SPDIF Format | RO enum `PCM`, `AC-3`, `DTS`, `Other Bitstream`; else `Format n` | Status |
| 108 | BT_CONNECTED | Bluetooth Connected | BT Link | RO bool `Connected` / `Not connected` | Bluetooth |
| 109 | PRESET_PREVIOUS | Previous Preset | Previous | trigger | Device |
| 110 | AUTOMATION_ARM | Automatic Runs | Automations | bool | Tools |
| 111 | TONE | Tone | Tone | bool | Tone (switch) |
| 112 | TONE_BASS | Tone Bass | Bass | ±12 dB | Tone |
| 113 | TONE_TREBLE | Tone Treble | Treble | ±12 dB | Tone |
| 114 | TONE_TILT | Tone Tilt | Tilt | ±12 dB | Tone |
| 115 | TONE_MODE | Tone Mode | Tone Mode | enum `Standard`, `Quad 33`, `Quad 34`; else `Mode n` | Tone |

Noun 52 MACRO is now `Run Automation`, as an indicator `Running Automation`.
Unit 7 kbps: plain integer (step 8.8), `kbps`, `%.0f kbps`, wheel step 10, no decimals. `CsHelper.qml:486-526` has no case for it.

Category order (`mac/ControlSurfaceCatalog.swift:23-101`): Volume & Mute; Loudness; **Tone** [111, 115, 112-114]; Crossfeed; Volume Leveller; Psychoacoustic Bass; Subharmonic Synth; Tube Modeller; Upmixer; Output Limiter; Device [PRESET, PRESET_PREVIOUS, PRESET_RELOAD, PRESET_SAVE, INPUT_SOURCE, LG_SYNC, OUTPUT_LATENCY]; Bluetooth [99, 86, 81-85, 108, 90-93, 87-89, 101-104]; **AirPlay** [100, 105, 106]; **Wi-Fi** [98, 94-97]; Channels; Filters; Tools [MACRO, 110, SIGGEN, DAC_MUTE_TEST, CLIP]; Display; Auxiliary Outputs; Status [CPU_LOAD, CLIP_CH, LEVEL, INPUT_LEVEL_MAX, SPDIF_LOCK, 107, SAMPLE_RATE, USB_STREAMING, ADAT_ACTIVE, LG_PRESENT, LG_MUTED]; Other.

`core/src/cs/catalog.rs`: constants, `COUNT` 94 → 116, families, names, labels; the 81..=93 Bluetooth range used by the radio gate becomes a list. Regenerate `core/src/testdata/cs_nouns/*.txt` with `gen.sh` against beta 4 (its stand-in headers may need additions **[inferred]**).

### 5.3 Channels instead of groups

`mac/ControlSurfaceChannels.swift` (295 lines) → a core module, or `CsHelper.qml:343-476` replaced **[inferred: core, so its tests port]**.

| Function | Rule |
|---|---|
| Bands (:51-76) | PEQ 0-9 on any channel; crossover 20-23 on outputs only, for Filter Frequency and Filter Bypass only; offered only if valid on every selected channel |
| Problems (:79-86) | `Choose an auxiliary output`, `Choose at least one channel`, `Choose a single auxiliary output`, `A selected channel does not fit this function`; block Apply |
| Linked (:100-133) | channels linked for the function's setting are one choice; limiter nouns use groups `Limiter Group n` |
| Change of function (:140-170) | keep what fits, report what was dropped; a control new to channels starts on the first channel with its link |
| Summary (:177-222) | `No Channels`, `All Inputs`, `All Outputs`, `All Channels`, `No Auxiliary Output`; names when ≤ 3 items and ≤ 28 characters; else `N Channels` |
| Automatic label (:240-295) | mirrors firmware `disp_format_label`: `Out1,2 B3 Freq`, `All Out …`, `In1-4 …`, `All Ch …`, `3 ch …`; aux name, + ` Level`. Columns 16 / 20 / 21 by panel |

**Picker** (`mac/ControlSurfaceChannelPicker.swift`): closed, the summary (≤ 220 px) with a chevron, tooltip = the names or `Choose channels`. Open, a popup that stays open: buttons `All`, `Inputs`, `Outputs` (`Select only the inputs` / `Select only the outputs`), `None`; sections `Inputs`, `Outputs`; a stereo pair per row; a link as one row (name, link icon, members below, tooltip `Linked: …`), ticked if any member is, ticking stores all. Note with a crossover band: `Inputs have no crossover bands. Choose Band 1 to 10 to include them.` Linux: new `CsChannelPicker.qml` from `CsPicker` and `CsCheck`.

**Editor rows** (`mac/DSPi_ConsoleApp.swift:2921-3050, 4842-4905`; Linux `CsRecordEditor.qml`):

| Row | Text |
|---|---|
| `Channels` / `Auxiliary Output` | the names when collapsed, else `Which channels this control affects.` / `Which auxiliary output <subject> <verb>.` |
| `Band` | `Which filter band <subject> <verb>.`, `…, on every selected channel.`, `Crossover bands appear when only outputs are selected.` |
| After a change | `<names> removed. <Function> does not apply there.` |
| Stored with none | `No channels are selected, so this does nothing. It used a channel group that was empty or did not fit.` |
| `Match Channels Exactly` | `Drive every channel to the same value. Off keeps the offsets between them, moving their average to the knob.` Adjust, continuous, ≥ 2 channels; hidden for exactly one link unless already on |
| `Require Every Channel` | `Light only when every channel matches. Off lights when any one does.` |

Also `CsControlsView.qml:321-347`: driver checks use `target` and the group flag, and say "macro".

**Display pages** (`mac/DSPi_ConsoleApp.swift:6135-6465`; Linux `CsDisplaySection.qml:55-75,336-446`): columns `Shows`, `Label` (150), `Large` (40, graphic panels), `Bar` (40), remove. Label tooltip `The title the display shows for this page, up to 18 characters. Leave it empty for the automatic one.`, placeholder = the automatic label, commits after 300 ms or on leaving; hidden for nouns whose text fills the title row (92, 93, 94; constants BT_NOW_PLAYING, BT_TRACK, WIFI_STATUS). A page with no channel stays a local draft.

Page help: `… This wiring is a board-level setting: it is stored on the device and stays the same whichever preset is loaded. Changes take effect at once and the device stores them by itself. Undo at the foot of the window takes back the last one.` (full text in `DSPi_ConsoleApp.swift`). Adding a control applies at once if its pin has been checked, else `Check the pin, then Apply`.

## 6. Automations

### 6.1 Records (`mac/Automations.swift`; `spec/automations_spec.md`)

Term, 8 bytes: noun, op, flags (REQUIRE_ALL 0x80, ≥ 2 channels), index (band), targets u16, value i16. Ops: 0 none, 1 EQ, 2 NE (bool, enum), 3 GE, 4 LT (continuous). Empty term: all zero.

Trigger, 54 bytes: flags u8 (ENABLED 1, GATE_MANUAL 2, FIRE_AT_BOOT 4, ALL_EVENTS 8), 0, hold-off u16 (10 ms), release u16 (10 ms; 0 = 2 s), events[3] @6, conditions[3] @30.

Status, 24 bytes: 0 max events, 1 max conditions, 2 state (bit 0 armed, bit 1 boot window), 3 running (0xFF none), 4 pending mask, 5 tripped mask, 6 last fired, 7 last event, 8 status[8], 16 run count[8] (stops at 255).

Device rules: ENABLED needs an event. Terms read nouns with an indicator action, except MACRO, PAGE_VALUE, text and trigger nouns. Breaker: 8 runs, one back every 3 minutes. Boot window 10 s. A manual run cancels the running one; automatic ones queue. Refused by conditions → `VC_ERR_STATE`. Triggers belong to the device, not the preset. AUTO_ARM from a host is stored; from a control it lasts until restart.

### 6.2 Editing rules (`:52-127`) and writes (`:181-274`, `mac/Commands.swift:3050-3110`)

| Event | Effect |
|---|---|
| First trigger | sets ENABLED and FIRE_AT_BOOT, hold-off 0.5 s |
| Condition with no trigger | sets GATE_MANUAL |
| Remove | closes the gap; clears ALL_EVENTS below 2 events; with none clears ENABLED, BOOT, times; no conditions clears GATE_MANUAL |
| Reset After | shows 0 as 2 s and writes 2 s as 0; else at least 1 unit |

`setCsAutomation`: actions unchanged → write the trigger only. Else: read the old trigger; if enabled write it with ENABLED off (if refused for other than busy, pending, USB only or 0xFF, write an empty one); write the macro; write the trigger. On refusal restore the old macro, then the old trigger. Cancel a run of that macro first. Never leave new actions under old triggers.

### 6.3 Page (`mac/DSPi_ConsoleApp.swift:3056-4037`)

Replaces `qt/qml/settings/pages/MacrosPage.qml` (287 lines). Title `Automations`, icon bolt (**not in `Icon.qml`; add shape and SVG**), tint `#9e528d`.

| Part | Text and behaviour |
|---|---|
| Arm, shown when off or any trigger exists | `Automatic Runs`; `Automations start by themselves when they are triggered.` / `Paused. Automations run only from a button, a remote key or Run.` Applied at once (2 / 0); `The device did not accept the change. Try again.` |
| Empty | `No Automations Configured`; `Have the DSPi act by itself: load a preset when a DTS signal arrives, or switch input when Bluetooth connects.` |
| Add | `Add Automation`; `All 8 automation slots are in use.`; new name `Automation n` |
| Card header | chevron; icon play (green, running), bolt (accent; grey when paused) or numbered list; name ≤ 31 bytes; summary ≤ 3 lines; warning icon; `Run this automation now` / `Stop this automation`; delete |
| Tripped, while armed | `Stopped after running too often. Something may be starting it over and over.` `Resume` (`Let stopped automations start by themselves again`, sends 2) |
| `Triggers` | `Optional. Runs when any of these become true.` / `Optional. Runs when all of these are true together.` |
| `Start On` (> 1) | `Whether one trigger is enough.` `Any trigger` / `All triggers together` |
| `Must Last` | `How long a trigger has to stay true before it counts.` s, step 0.1, 2 decimals |
| `Reset After` | `How long a trigger has to be over before it can count again.` min 0.01 |
| `Run at Power-On` | `Also start if a trigger is already true when the DSPi powers on.` |
| `Start by Itself` | `Turn off to keep these triggers without acting on them.` |
| `Conditions` | `Optional. Runs only if all of these are also true.` |
| `Check for Manual Runs Too` | `Also refuse a button, remote key or Run when these are not true.` |
| Unused conditions | `Nothing checks these. Add a trigger, or turn on Check for Manual Runs Too.` |
| `Actions` | `Run in order.` / `Run in order. Other automations wait <t>.` (waits > 10 s, enabled) |
| Add tooltips | `Add Trigger`, `Add Condition`, `Add Action`; `An automation holds up to 3 triggers` / `conditions`; `An automation holds up to 8 actions` |
| Footer | `Revert`, `Apply`; a refusal may end `. It will not start by itself until it is applied again` |

Term rows (number, summary, `Remove this trigger` / `Remove this condition`):

| Row | Text |
|---|---|
| `Watch` / `Check` | `What this trigger waits for.` / `What this condition reads.` Category menu with Status, Device, Bluetooth, Wi-Fi, AirPlay, Volume & Mute first |
| Channels, band | subject `this trigger` / `this condition`, verb `reads` |
| `State` (bool) | `The state that counts.` |
| `Selection` (enum) | `The selection that counts.`, `is` / `is not` |
| `Threshold` | `From X to Y.`, `at least` / `below` + value |
| `Require Every Channel` | `Off, one matching channel is enough.` |

New term: bool EQ on; enum EQ 0; continuous GE at minimum + a quarter of the range.

Action rows: `Function` (`What this action controls.`), `Operation` (`What it does to the function.`), `Value` (`The value to set (X to Y).` / `The value to set.`), `Step Size` (`How far each run moves it, in octaves.` / `How far each run moves it.`), `Wrap Around`, `Wait Before` (`Delay after the previous action before this one runs.`).

Summaries:
- Term: `S/PDIF Format is DTS`, `Input Signal Level is below -45.0 dB`, `Bluetooth is connected` (a name ending in its state word drops it).
- Card: `When A or B, if C and D: 2 actions` (`and` with All triggers); `Only if …: `; ` Waiting to run.`; ` Ran once|N times|at least 255 times by itself since power-on.`; `Running - action n of m.`; `No actions yet.`; `n actions, 1.5 s total`.
- Problems block Apply: `Trigger 2: choose at least one channel.`, `Condition 1: …`, `Action 2: …`.

Help: `An automation runs a short list of actions for you. Triggers start it: a DTS signal arriving, Bluetooth connecting, a level falling. Conditions are checked at that moment, and if one is not true it does not run. With or without triggers, a button, switch or remote key set to "Run Automation" can start it too.` ¶ `One automation runs at a time. One that starts by itself waits its turn, and one you start by hand takes over from whatever is running. A setting that an automation changes does not start another one, but what follows from it can, such as a signal locking.` ¶ `The device stores automations by itself, together with the controls.`

Polling: only while the page is open and a trigger is enabled, AUTO_STATUS + EXT_STATUS once a second; after Run every 250 ms, at most 120 times.

### 6.4 Work list

| Where | Change |
|---|---|
| `core/src/cs.rs` | triggers and status in state; operations `automation` (6.2 as one operation), `autoArm`, `autoStatus` |
| `qt/src/CsController` | live status as its own property, apart from `model`, so a poll does not rebuild the cards; poll timer bound to page visibility |
| QML | `AutomationsPage.qml`, `CsTermRow.qml`; `CsHelper.qml:347` fallback name `Automation n`, :1018 step text; every "macro" in user text |
| Onboarding `macros` | `Automations`: `Several changes at once, from one button press. With firmware 1.1.7 or later an automation can also start by itself: choose what triggers it, what must also be true, and the actions to run, such as loading a preset when a DTS signal arrives.` |
| Onboarding `control-surfaces`, `aux-outputs` | reworded, `mac/Onboarding/OnboardingCatalogue.swift:246-255` |

Tests: `mactest/AutomationsTests.swift` (all 23; the write-order ones matter most: steps change with the events off, a refused edit restores the old automation, a refused command is not read as the last success), `ControlSurfaceChannelsTests`, `ControlSurfaceCatalogTests`, `ControlSurfacesWireTests` (`testRecordOffsets`, `testCapsHeaderV27Tail`), `DisplayPageQueueTests`.

## 7. Settings sidebar

`qt/qml/SettingsWindow.qml:48-104`. Control group becomes: **Automations, Wireless, Control Surfaces, Control Interfaces, Auxiliary Outputs**. Remove `groups` (:84, :103) and `ChannelGroupsPage.qml` from qrc and qmldir; a remembered `groups` page must fall back. Other groups are unchanged in my area: Application [About, Software Update, Advanced, Networking], Display [Graphing, Spectrum Analyser], System [Overview, Inputs, Outputs, I2S Configuration, Global Parameters].
Control Surfaces' own Save / Revert bar goes; the shared undo bar is the persistence document's.

## 8. Backups

The two formats differ. macOS stores record bytes as hex (`mac/DeviceBackup.swift:235-280`): `{capsVersion, bindings, names, irCommands, groups? (old files), macros, automations, automationsArmed?, displayConfig, displayPages}`. Linux stores values by meaning, after the Windows Console (`core/src/backup/document.rs:205-380`, `cs_plan.rs`, `cs_wire.rs`).

| Item | Linux change |
|---|---|
| `BackupCsAction.target` + group flag | add `targets` (channel list or mask); keep reading `target` / group |
| Pages (`grouped`, `target`) | `targets`, `label` |
| New | `automations[]` by meaning (noun, op, value in its unit, targets), `automationsArmed` |
| Old Linux files | resolve each group to its channels while planning; page label = `<group name> <noun label>`, ≤ 18 bytes. macOS does this in `mac/ControlSurfaceSavedRecords.swift:80-` for caps < 27 |
| Field names for the new parts | the Windows Console's, once it has them; until then ours **[inferred]** |
| `cs_wire.rs:142,242,289` | status texts, `NOUN_NAMES` to 116, enum labels |
| `sections.rs:86-118,429-527,594-703` | new ids and lengths, no groups, **no SAVE / REVERT** (the rollback at :527 needs another way: write the old records back) |

Restore order (`mac/Saving/ControlsConfig.swift`): pause Automatic Runs if anything it touches differs → clear slots whose type or pins change → containers → automations → other bindings → names → IR → display config → pages → restore Automatic Runs (`Automatic Runs was left off|on (the device refused the change)`).
A trigger with any term that does not fit is left out whole. Channels are remapped by the saved input count.

Skip lines (`mac/DeviceRestorePlan.swift:125-370`, `DeviceBackupTransfer.swift:1005-1027`): `Control surfaces (not supported by this firmware)`; `its channel group was empty or did not suit the function`; `it has no channels selected`; `In 3, Out 9 not available on this device`; `Automation n "name"` with `this device has N automations`, `actions after N (this device allows N)`, `an automation cannot run another automation`, `action s was left empty (…)`; `Triggers and conditions of automation n, trigger k` with `a function it reads is not available on this device`, `a value it compares with is not available on this device`; `Triggers and conditions of automations (not supported by this firmware)`; `Display page n (its value is not available on this device)`; `the automation it runs is not available on this device`; `a trigger or condition is not valid here`; `one of its actions can only be set up over USB`; `the device stayed busy`; `no answer from the device`.

Tests: `mactest/DeviceBackupTests.swift` (`testOldIrCommandsMacrosAndPagesConvert`, `testMacrosAreTruncatedToTheDeviceStepLimit`), `testRestoreLeavesNoEventsOnARefusedHalf`; plus a beta-3 Linux backup with groups as a new fixture.

What phases 3 and 4 left ready for it:

- `cs_snapshot()` holds `triggers[8]` beside `macros[8]` (same index), `runs.armed`, and pages with `label`. The
  records have JSON both ways: `cs::automation::{Trigger, Term}::json/from_json`, `Macro::json/from_json`.
- Write an automation with `cs_apply({op: "automation", index, macro, trigger})` (`CsIo::cs_write_automation`): it
  pauses the old trigger, writes the actions, then the trigger, and puts the old pair back if either is refused.
  Automatic Runs is `{op: "autoArm", mode: 0 | 2}`. A restore must read `runs.armed` first, and leave a refused half
  without events rather than on its old trigger with new actions.
- Which channels and bands a function takes, and what a change drops, is `qt/qml/settings/cs/channels.js` for the
  pages. The core has no copy: the restore plan needs its own (targets by kind and count, crossover bands on outputs only).
- Presets carry tone, `loudness.trebleEnabled` and the links already, so a backup gets them through its presets.
  Restoring a live state with links active still has to clear the links first.
- `core/src/backup/cs_wire.rs` still has its own noun names and enum labels; `cs/catalog.rs` has the full set.

## 9. Where each feature shows up

| | Preset | Preset file | Device backup | Preset diff | Monitor | Control Surfaces |
|---|---|---|---|---|---|---|
| Tone | yes | `tone` | through presets | yes | `tone.*` | 111-115 |
| Loudness treble | yes | `loudness.trebleEnabled` | through presets | yes | field name | none |
| Channel links | yes | `global.links` | through presets | `Channel links changed` | `links[i]` | shape the picker; move with the channel |
| Bindings, IR, pages | no | no | yes | no | - | - |
| Automations | no | no | yes | no | `v2.Automation` | 52, 110 |

## 10. Risks

| Risk | Guard |
|---|---|
| New ids with old layouts are accepted and move the wrong channel or pin | change layouts and registry in one commit; offset tests first |
| Partner notifications during a drag: repaint per step, stale values | hold in the core (4.2) |
| App-side pair mirroring left in place beside device links | delete with 4, not after |
| A file applied with links active copies channels onto each other | clear links first and wait |
| Restore relied on CS.REVERT to roll back | write the old records back |
| Alt+drag taken by the window manager | try on Plasma and GNOME; pick another modifier if so |

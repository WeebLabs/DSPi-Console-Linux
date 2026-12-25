# Gap B: saving, presets, settings, output count, backup (v1.1.7-beta3 → v1.1.7-beta4)

Audit by reading only: nothing was built, run or checked on a device.

- macOS paths are relative to `DSPi-Console/DSPi Console/`; tests to `DSPi-Console/DSPi ConsoleTests/`. App = `DSPi_ConsoleApp.swift`.
- Linux paths are relative to the repo root. "Bridge" = `qt/src/DSPiBridge.cpp/.h`.
- **[I]** marks something inferred, not read. Suggested Linux names and API shapes are proposals, not read from anywhere.
- Quoted strings are the exact macOS wording; `N`, `T`, `P`, `R` are placeholders (`R` = refusal reason, §2.6).
- CS record layouts, automations, tone, channel links, radio pages and per-channel UI belong to other areas; they appear here only where saving, undo or backup depends on them.

## 0. What changes, in one table

| Subject | beta3 (Linux now) | beta4 |
|---|---|---|
| Device settings | Draft in Settings, "Save"; or "Save Output Config" / "Save Master Volume" | Every edit applies at once; **the device stores it by itself** (after a delay, or when audio stops) |
| Unsaved preset | Console diffs state against a baseline | Device flag `soundChanged` in `SAVE_STATE`; the diff only words the list |
| Going back | Revert button drops the draft | Undo (settings history, console side); preset undo (device side, one step) |
| Wiring | Global or per preset by `output_config_mode` | Device's, unless the preset has "own wiring" (`PRESET_RECALL` bit 8) |
| Master volume | Mode + saved value | `STARTUP_VOLUME` {last used / fixed}; preset recall bit 4 |
| Factory Reset | One command | "Reset Sound" (RAM only) and "Erase Device…" (choose parts, USB only) |
| Outputs | All slots always run | `SLOT_COUNT` 1..slots, `ENABLE` (RP2350 only) |
| Backup file | Linux/Windows `schemaVersion` 1 | macOS `schema` 2: a **different, incompatible** format (§9) |

## 1. Protocol

### 1.1 New commands

| Command | ID | Direction | Payload |
|---|---|---|---|
| STORE.PRESET_UNDO | 0x217 | GET 2 / SET 0 | kind (0 none, 1 save, 2 delete), slot. SET with nothing to undo: `VC_ERR_STATE` |
| STORE.PRESET_RECALL | 0x218 | GET/SET 1 | bits 1 input, 2 listening volume, 4 master volume, 8 own wiring |
| STORE.SAVE_POLICY | 0x220 | GET/SET 2 | mode (0 delay, 1 silent), seconds 1–60 (default 3) |
| STORE.SAVE_STATE | 0x221 | GET 16 | u16 flags, u8 last result, u8 seconds (0xFF = waits for silence), u32 saves since boot, u32 pending records (byte 8 bit 0x02 = preset list pending), 4 reserved |
| STORE.SAVE_NOW | 0x222 | SET 0 | `VC_ERR_STATE` during a hold |
| STORE.SAVE_HOLD | 0x223 | SET 1 | 0 save, 1 hold, 2 discard. Repeat the hold: the device discards after 10 s without one |
| STORE.TEMPORARY | 0x224 | GET 4 / SET 1 | GET: u16 limiter outputs, u8 bits (1 latency, 2 LG, 4 automation arm), u8 1 = by an automation. SET: 1 keep, 2 undo |
| STORE.RESET_SOUND | 0x230 | SET 0 | replaces FACTORY_RESET |
| STORE.ERASE | 0x231 | SET 5, USB only | bits 1 presets, 2 device, 4 wireless; then `53 41 52 45` |
| ROUTE.STARTUP_VOLUME | 0x551 | GET/SET 5 | mode (0 last used, 1 fixed), f32 dB |
| OUTPUT.SLOT_COUNT | 0x416 | GET/SET 1 | 1..slots, both platforms |
| OUTPUT.ENABLE | 0x417 | GET/SET 1 | RP2350 only |
| INPUT.SOURCES | 0x313 | GET 4 | valid mask, selectable mask |

`SAVE_STATE` flags: 0x0001 soundChanged, 0x0002 devicePending, 0x0004 valuePending, 0x0008 waitsForSilence, 0x0010 held, 0x0020 writeFailed, 0x0040 rolledBack, 0x0080 listRebuilt, 0x0100 temporary, 0x0200 soundAutomatic, 0x0400 presetWiring.

Event **0x18** `NOTIFY_EVT_SAVE_STATE`: b[0]=2 version, b[1]=0x18, flags at 4–5, seconds 6, last result 7. New param source **12 = automation**.

### 1.2 Removed or changed

| Item | Now |
|---|---|
| STORE.OUTPUT_CONFIG_MODE, OUTPUT_CONFIG_SAVE, FACTORY_RESET; ROUTE.MASTER_VOLUME_MODE, _SAVE, _SAVED; CS.SAVE, CS.REVERT, CS groups | gone |
| STORE.DIRECTORY | 5 bytes: u16 occupied, startup mode, default slot, last active (was 7). `preset.rs:181` asks with a minimum of 5, so the read survives; `types.rs:401-415` must drop the two mode fields |
| ALL_PARAMS | 5692 bytes (was 5920), wire V42 |
| Bulk SET | carries the sound only, unless header flags bit 0 is set (apply device sections). A bulk write no longer moves limiter, decode, wiring, etc. |
| WiringRecord | 44 bytes; last byte `output_block`: bits 2:0 count, bit 7 off. Count 0 or too large → all slots; RP2040 clears bit 7 |
| Names, startup, latency | no longer write flash directly |
| RADIO.WIFI_COUNTRY | GET only |
| CS IDs | moved (BINDING 0xa23, IR_CMD 0xa34, MACRO 0xa53, MACRO_STEP 0xa54, DISPLAY_PAGE 0xa74): see the CS area |

### 1.3 Device rules the console relies on

- Default startup on a new device = last active preset.
- Loading a preset never changes limiter, decode, LG Sound Sync, latency, DAC mute, control transports or CS.
- Volume and limiter changes always wait for silence.
- `PRESET_LOAD` of a damaged preset → `VC_ERR_STATE`, nothing changed.
- `SLOT_COUNT` / `ENABLE` are deferred: a GET reports the live state. **Poll before using freed pins.** Refusals: VALUE, PIN_IN_USE, PIN_INVALID, STATE. An accepted SET sends PARAM_CHANGED at the bulk offset of the block byte.
- Clearing the own-wiring bit restores the device's wiring at once; setting it copies the current wiring. Both are stored by Save Preset.
- Preset undo: one step, survives a power cycle, covers save and delete. Undoing the save into an empty active slot leaves the sound playing, unsaved.

### 1.4 Linux work

| File | Change |
|---|---|
| `core/protocol/dspi_commands.json`, `legacy_map.json`, `third_party/dspi-link/policy/**` | replace from the target references (registry_diff.txt) |
| `core/src/notify.rs:35-52, 217-280` | add `EVT_SAVE_STATE`, a `NOTIFY_SAVE_STATE` bit, source 12; collect automation source offsets (§5.2); handle the output block byte (§6.1); remove rebaseline on `SRC_FACTORY` (:54, :280) in favour of the device flag |
| `core/src/types.rs`, `state.rs:52,102,291,320` | drop the mode fields; add `SaveState`, `SavePolicy`, `StartupVolume`, `PresetRecall`, `TemporaryChanges`, `OutputBlock` |
| `core/src/protocol.rs` decode :438/:555, encode :649/:753 | V42 layout; header flag bit 0 |
| `include/dspi_core.h` | regenerates |

---

## 2. Device settings save themselves (`Saving/DeviceSaving.swift`)

### 2.1 Status (:149-191), highest priority first

| Status | When | Title | Detail | Icon (macOS → Linux) | Save Now |
|---|---|---|---|---|---|
| failed | writeFailed | "The last save did not work" | "Your changes are active but not stored yet. The device tries again after the next change." | triangle, orange → `warning` #ff9f0a | "Try Again" |
| held | held | "Applying changes" | "The device saves everything at once when this has finished." | → `arrow-down-circle` | no |
| saved | not pending | "All changes saved" | "Everything on this page is stored on the device." | → `check-circle` | no |
| atSilence(volumeOnly) | seconds = 0xFF | volumeOnly: "Volume saves when the audio stops"; else "Saves when the audio stops" | "Changes are active now. Saving mutes the audio for a moment, so the device waits until nothing is playing." | → `clock` | yes |
| saving(s) | otherwise | "Saving in N s", or "Saving" | "Changes are active now. Further changes start the wait again." | → `arrow-down-circle` | yes |

`isPending` = devicePending or valuePending (:10-53). `volumeOnly` = not devicePending.

### 2.2 Model (:196-307)

| Rule | Detail |
|---|---|
| Fetch | on connect: SAVE_STATE, SAVE_POLICY, STARTUP_VOLUME; clear on disconnect |
| Updates | event 0x18. A tick reads SAVE_STATE every 0.5 s **only** while pending and seconds ≠ 0xFF. No other polling |
| TEMPORARY | read when the flag is set |
| On connect, rolledBack | notice "The last settings change was undone because the device stopped working right after it" (20 s, 2 lines) |
| else listRebuilt | notice "The device rebuilt its preset list. Check the preset names and the startup preset." (20 s) |
| Policy, startup volume | optimistic, revert on refusal |
| `deviceWaitsForSilence` | status is atSilence(volumeOnly: false) |

Policy range 1–60 s (:56-69). Startup volume default −20 dB (:72-86). Preset recall usual = input + listening volume, all = 0x0F (:90-99).

`TemporaryChanges.subject` (:103-144): more than 3 outputs → "N limiters"; else "limiter of A" / "limiters of A and B"; "output latency"; "LG Sound Sync"; "Automatic Runs"; joined into one sentence, first letter capital.

### 2.3 Hold (:313-385)

Used by restore and backup. Send 1, repeat every 3 s, end once (serialised).

- `save()`: send 0, poll 0.1 s up to 8 s until not pending; fails on writeFailed unless it was already set.
- `discard()`: send 2, wait until not held.
- Bound to the transport generation.
- Unsupported: "This version of DSPi Console needs newer firmware on the device. Update the firmware first." Otherwise: "The device could not be prepared (R). Nothing was changed."

### 2.4 Save bar at the foot of Settings (`Saving/DeviceSaveViews.swift:5-85`)

Replaces `SettingsSaveBar.qml`. Shown only on device pages (`SettingsCategory`, App:476-487) while a device is ready. Not on About, Software Update, Graphing, Spectrum, Advanced, Networking.

Layout, top to bottom, hairline on top:

1. **PresetWiringRow** (only on Inputs, Outputs, I2S, and only while wiring is the preset's): h-padding 16, v-padding 8, divider below. See §4.3.
2. **TemporaryChangesRow** (when temporary changes exist): same padding, divider below.
3. **Status row**: min height 20, h-padding 16, v-padding 8, spacing 8. Icon 12 px in a 16 px column, title 11–12 px (secondary grey when saved; tooltip = detail; when failed the detail also shows under it), stretch, small `Spinner` while undoing, "Undo", "Save Now" / "Try Again".

| Element | Rule | Tooltip |
|---|---|---|
| "Undo" | only if the history has entries and the page offers undo (not Control Interfaces, Wireless); disabled unless `canUndo` | "Put back the last change to the \<subject>" |
| "Save Now" / "Try Again" | statuses above | "Save without waiting. Audio is muted for a moment." |
| Title with own wiring and saved | "Device settings saved" | none |
| No SAVE_STATE support | orange warning "Update the firmware to have the device save its settings" | |

**TemporaryChangesRow** (:117-150): bolt icon (automation) or `dial`; title "\<Subject> changed by an automation" / "… a control" (without subject: "Changed by …"); second line "Lasts until the device restarts, unless you keep it."; buttons "Discard" (tooltip "Go back to the stored settings") and "Keep" ("Store these settings on the device"). `Icon.qml` has no bolt: add a stroke shape and SVG.

Also at the bottom of the limiter popup when that output's limiter is temporary (`OutputLimiterView.swift:217-221`; subject hidden if it is the only temporary thing). Linux: end of the content `Column` in `LimiterButton.qml:295`; keep the popup 270 px wide.

### 2.5 Reminder in the main window header (:154-204; ContentView:689)

At the right, before the connection indicator. Linux place: `main.qml` titlebar right side beside the notice item (:745-804) and `wifiLine` (:674).

| Shown | When | Icon |
|---|---|---|
| "Not saved" | failed | `warning`, orange |
| "Temporary change" | temporary | bolt or dial |
| "Not saved yet" | `deviceWaitsForSilence` only (volume alone stays quiet) | `clock` |

Tooltip "Show details". Click: popover 340 wide, padding 14: status title + detail + Save Now / Try Again; divider; TemporaryChangesRow. Linux: `PopoverWindow`.

### 2.6 Notices and refusal reasons

`DeviceRefusalNotice` (`Link/DeviceTransport.swift:344-382`): message, detail, seconds (default 8), lines 1 or 2. Plain refusal: "Device refused a change: R", 5 s. Linux `showNotice` (Bridge :349-378) is equivalent, but its tint is always orange unless the icon is "swap": successes ("Saved …", "Erased. …") need a neutral or green style.

Reasons (:318-339): value "value out of range"; state "not allowed in the current state"; unsupported "not supported on this board"; address "no such channel, output or slot"; unknown "not supported by this firmware"; length/direction "malformed request"; blocked "available over USB only"; pin invalid "that pin cannot be used for this"; pin in use "that pin is already in use"; busy "the device stayed busy"; rate limited "the hub was overloaded"; denied "not permitted for this console"; timeout "no answer in time; it may not have been applied"; crc/frame "damaged in transit"; else "reason unknown".

### 2.7 Linux work

| Layer | Change |
|---|---|
| core | new `saving.rs`: state decode from reply and event, status as a pure function, policy, startup volume, temporary, `SaveHold`; FFI getters and setters |
| bridge | a separate QObject (`deviceSaving`) with its own signals. **The countdown must not emit `stateChanged`**; notify only when title, detail or buttons change |
| QML | new `settings/DeviceSaveBar.qml`, `components/TemporaryChangesRow.qml`, `components/DeviceSaveReminder.qml` (qrc + qmldir) |

---

## 3. Settings history: Undo (`Saving/SettingsHistory.swift`)

| Kind | Holds | Subject | Put back by |
|---|---|---|---|
| wiring | PinIOConfig + DecodeConfig | "inputs, outputs and pins" | applyPinIO(current, target) with input source nil, then decode |
| controls | ControlsConfig (§3.1) | "controls" | writeControls |
| device | startup mode, default slot, save policy, startup volume, DAC mute, latency, LG Sound Sync, name, source names | "device settings" | writes only the fields that differ |

Rules:

1. Record the state just **before** an edit (`willEditWiring/Device/Controls`). Limit 50.
2. Same kind within 1 s = one step. Not recorded if equal to the last entry, or while undoing.
3. 2 s later, entries equal to the current state are dropped (a refused edit leaves no step).
4. Cleared when the device serial changes and by restore or erase (`forget()`).
5. Wiring entries are dropped when the wiring's owner changes (presetWiring flag or active slot).
6. `canUndo` = entries, not undoing, not `csBusy`, connected. `csBusy` counts deferred controls operations.
7. The generation is checked before each write. Failure: "Undo could not put everything back", with details.

Call sites on macOS: App:7120, 7307, 7451, 7522, 7552, 7682, 7818–8054, 8145 (LG, device), 8221–8620, 8743–9237 (wiring), 4110, 6130, 6464 (controls); ContentView:161, 587 (device: source rename, Set as Default); PresetDocumentTransfer:468-469 (import: device and wiring).

Linux: keep the history in the core (the state lives there); record inside the bridge setters now wrapped by `hardwareEdited()` (Bridge :2445, :2584-2674) plus device and CS setters, so QML needs no per-control call. Undo runs off the UI thread like `CsController::pump` (`CsController.cpp:211`).

### 3.1 Controls writer (`Saving/ControlsConfig.swift`)

Fields: bindings, names, IR commands, macros, triggers, armed?, display config?, display pages. Order: pause automations (if macros, triggers or bindings change while armed) → clear slots that give up pins ("Clearing control surface slot N") → containers (IR, display, aux out/pwm) → automations → other bindings ("Control surface slot N") → names → "IR remote command N" → "Display settings" → "Display page N" → re-arm ("Automatic Runs was left off/on (the device refused the change)"). Stops on a generation change. The same writer serves restore (§9): build it once. **Depends on the CS area's V42 records.**

---

## 4. Presets

### 4.1 Menus

| Place | macOS now | Linux now |
|---|---|---|
| Tools / app menu (App:11021-11043) | "Save Preset", "Undo Save of Preset N…" / "Undo Clear of Preset N…" (only when offered), "Revert to Saved...", "Reset Sound...", "Erase Device..." | `AppMenu.qml:61-70`: "Commit Parameters" (Ctrl+S), "Revert to Saved", "Save Master Volume", "Save Output Config", "Firmware Update…", "Factory Reset…" |
| File menu | "Restore Device from Backup...", "Back Up Device..." | `AppMenu.qml:71-82`: "Import Device Backup…", "Export Device Backup…" |
| Preset right-click (ContentView:1296-1324) | Save, Undo…, —, "Preset Options…", "Rename…", "Set as Default" (disabled if it is), "Copy to…" ▸, —, Clear "N: name"…, —, "Clear All Slots…" | `PresetMenu.qml`: Save, Rename…, Set as Default, Copy to…, Clear, Clear All Slots |
| Beside the sidebar "Preset" label | "…" button opening Preset Options | `Sidebar.qml:245-321`: only the animated floppy (tooltip "Save changes to preset N") |

Linux menus use "…" where macOS writes "...". Keep Ctrl+S on "Save Preset" (`main.qml:1304`). macOS shows "*" on the active slot's title when unsaved and blocks switching while a switch is running.

### 4.2 Actions (`Saving/PresetActions.swift`, `Commands.swift:3966-4263, 4655-4692`)

| Action | macOS | Linux now → change |
|---|---|---|
| **Save** | No confirmation. If an automation changed the sound: "Save \"T\"?" + text [Save, Cancel]. Success notice "Saved \"T\"" 3 s. Failure "Save Failed": "The preset could not be saved (R)." + aborting text. Waits up to 5 s (20 ms polls) for the saves counter to change with the list not pending, or a new last result. An unnamed active slot gets a name | `preset.rs:46-53` waits for occupied + active within 1.5 s: replace with the SAVE_STATE counter |
| **Load** | `VC_ERR_STATE` → "Load Failed": "The preset is damaged. Nothing was changed."; else "The preset could not be loaded (R)." Waits for the active slot, then for the flags to clear | `preset.rs:72` sleeps 100 ms: replace |
| **Copy** | Save to the destination, mute, **reload the source**, put input and volumes back | `preset.rs:111-130` saves the destination and then **saves the source again**. It must stop: that overwrites the source's undo step and its stored sound |
| Copy, occupied destination | "Replace \"D\"?" / "Preset N becomes a copy of \"S\" and keeps its name." [Replace, Cancel]. Unsaved or automatic changes ask first (aborting "Nothing was copied."). An empty name becomes "Preset N" | `PresetMenu.qml` has other wording |
| Copy failures | "Copy Failed": "The preset could not be copied (R)."; "Preset N Is Now Active": "The copy was made, but \"S\" could not be loaded again (R)." | new |
| **Undo save** | "Undo the last save of \"T\"?" / "The preset goes back to what it was before that save, or to empty if that was its first. The version saved then is lost." [Undo Save, Cancel] | new |
| **Undo clear** | "Bring back preset N?" / "The preset comes back with its name, as it was before you cleared it." [Bring Back, Cancel] | new |
| Undo, active slot | adds " An earlier version is loaded at once, so your unsaved changes are lost too." or " An earlier version is loaded at once." | new |
| Undo failures | "Nothing Was Undone": "Another preset was saved or cleared in the meantime. Open the menu again to undo that instead."; "Undo Failed": "The device did not bring the earlier version back." PRESET_UNDO is re-read just before sending | new |
| **Clear** | "Clear Preset?": "Clear \"L\" and return it to the default sound? You can bring it back with Undo until you save or clear another preset." [Clear, Cancel]; "Clear Failed": "Failed to clear preset (error N)." | "Clear “L” and restore factory defaults? This cannot be undone." is now wrong |
| **Clear all** | "Clear All Presets?": "This clears every preset and its name. Only the last one can be brought back with Undo." [Clear All, Cancel] | reword |
| **Revert** (App:10318) | "Go back to the preset as it was last saved?" + "Changes to the sound and to this preset's own wiring since then will be lost. Other device settings stay as they are." (own wiring) or "Changes to the sound since then will be lost. Device settings stay as they are." [Revert, Cancel]. Results: "Preset reverted successfully"; "No saved preset was found.\n\nThe device is using its default sound."; "Saved data is corrupted"; "Failed to load the preset" | `main.qml:1252-1293` |
| **Reset Sound** (App:10349) | "Reset filters, mixer and effects to their defaults?\n\nYour saved presets stay as they are until you use Save Preset. Pins, controls and other device settings are not changed." [Reset, Cancel]; "The sound was reset" / "Failed to reset the sound" | replaces factoryReset (`main.qml`, `commands.rs:1804`, `DSPiBridge.cpp:1103-1108`) |

Lock reasons: "Saving to flash", "Saving preset", "Copying preset", "Undoing a preset change". Names: decode as UTF-8, trim to 31 bytes on a character boundary.

### 4.3 Preset Options (`Saving/PresetOptionsView.swift`)

Popover 320 wide, padding 14. Linux: `PopoverWindow`, padding 12, compact check rows as in `AppDialog.checks`.

- Title "Preset Options"; text "What \"T\" brings back besides its sound. Whatever is off stays as it is when you load it."
- Checks: "Input", "Listening volume", "Master volume", "Wiring".
- Wiring caption, on: "Changes to pins, output types and inputs belong to this preset. Turning this off goes back to the device's wiring at once." Off: "Pins, output types and inputs. The preset starts with a copy of what is in use now."
- If unsaved: divider, "Stored when you save the preset.", button "Save Preset".
- "…" button tooltip: "Choose what this preset brings back besides its sound".
- Writes go through a serial queue, revert on refusal; if the wiring bit changed, re-read the device 0.6 s later (`DSPViewModel.swift:3047-3149`).

**PresetWiringRow** (foot of Inputs, Outputs, I2S): `cable` icon, "\"T\" uses its own wiring", "Pin, output and input changes are saved with the preset.", button "Save Preset" when unsaved.

### 4.4 Erase Device (`Saving/EraseDevice.swift`)

- Not connected: "Not Connected" / "Connect a DSPi first."
- "Erase Device": "Choose what goes back to its defaults. The device restarts afterwards. This cannot be undone, so make a backup first if you may want something back (File > Back Up Device)."
- Checks: "Presets"; "Device settings, with pins and controls"; "Wireless settings, with networks and paired devices" (only with wireless support).
- Buttons: "Erase" (destructive, disabled until something is checked, never the Enter default) and Cancel. Menu item disabled over Wi-Fi or Link.
- Generation changed: "Nothing Was Erased" / "The device was disconnected or replaced while this dialog was open."
- Success: forget the history, notice "Erased. The device is restarting." 6 s. Failure: "Erase Failed" / "Nothing was erased (R)."
- Linux: `AppDialog` with `checks`, `primaryEnabled`, `enterChoosesPrimary: false`. All exist.

---

## 5. Unsaved changes

### 5.1 State machine (`DSPViewModel.swift:3047-3149`)

| Event | Effect |
|---|---|
| any time | `hasUnsavedChanges` = device flag soundChanged |
| full read | set the baseline if there is none, it is stale, or nothing is unsaved |
| first state seen has soundChanged | changes **predate** the app: they cannot be listed |
| flag goes from set to clear | new baseline; clear predates and the automation groups |
| preset load | baseline marked stale |
| PARAM_CHANGED from source 12 | record the group by bulk offset |

Linux: `updatePresetDirty` (Bridge :1408) and `dspi_preset_dirty` compute dirtiness by diff. Replace the test with the flag; keep `presetdiff::diff` for the list. `capture_baseline` (`presetdiff.rs:441`) stays and follows the table.

### 5.2 Text (`PresetActions.swift`)

- "The current preset has unsaved changes:\n\n\<summary>"; add "There are also changes from before this app connected." when they predate.
- Nothing to list: "The current preset has unsaved changes from before this app connected." or "The current preset has unsaved changes."
- Automation: "An automation changed X. Saving keeps that in the preset too." X = the groups, or "the sound".
- Ends "Save before continuing?". Title "Unsaved Changes", [Save, Discard, Cancel].
- Aborting texts: "The preset was not switched.", "The device was not switched.", "Nothing was copied."
- Groups (:62-75): EQ bypass, loudness, crossfeed, the mixer, output levels, delays, input levels, filters, crossovers, channel names, the volume leveller, psychoacoustic bass, the subharmonic synthesizer, the tube preamp, the spatializer, the upmixer, channel links, tone.

Linux: `withUnsaved` (`main.qml:1045`) and `unsavedDialog` (:1144) have the right shape (details list, 15 lines).

### 5.3 Diff (`PresetSnapshot.swift`, `core/src/presetdiff.rs`)

| Change | Where |
|---|---|
| Delete the device-scope lines: master volume, limiter, decode, hardware, LG Sound Sync | `presetdiff.rs:142-145, 253-281, 369-426, 433-435`, tests :479-488, 533-542 |
| Input source line only if the new recall contains input | :428-432 |
| Add "Channel links changed"; "Preset options changed"; "Inputs, outputs and pins of this preset changed" | |
| Add tone: "Tone: enabled", "Tone mode: a → b", "Tone outputs: 0x… → …", "Tone bass\|treble\|tilt: …" | needs the tone fields |
| Output delay listed once; at most 15 lines, then "...and N more change(s)" | |

### 5.4 Quitting (App:10638-10698)

1. Unsaved preset → dialog above. Save fails → "The preset could not be saved (R). Quit anyway?" [Quit, Cancel].
2. Then, if `deviceWaitsForSilence`: "Some settings are not saved yet" / "The device saves them by itself when the audio stops, as long as it stays switched on.\n\nSave Now mutes the audio for a moment." [Quit, Save Now and Quit, Cancel].

Linux: `quitApp` / `onClosing` / `quitAnyway` (`main.qml:1173-1202`). The settings-draft question goes away; step 2 is new.

---

## 6. Output count and switch

### 6.1 State (`OutputBlock.swift`)

`OutputBlock{on, count}`; raw byte decode :23; `eventual` = pending or live; `outputSlotInUse`, `outputSlotStopped` (slot > 0). `awaitOutputBlock` polls every 30 ms up to 3 s, then refreshes the pin map. The notification at the block's bulk offset updates it. Linux has nothing: add to `state.rs`, `protocol.rs`, `notify.rs`, `commands.rs`, and `hardware()` (Bridge :2595-2649) as e.g. `outputsOn`, `outputCount`, `outputPending`, `hasOutputSwitch`.

**Rules on output types count only slots in use** (`DSPViewModel.swift:2307-2310`). Linux places that count all:

| File | Use |
|---|---|
| Bridge :516-518 | `anySlotPwm` |
| `commands.rs:976, 1372` | any PWM |
| `pinio.rs:406` | `any_i2s_slot` |
| `I2SPage.qml:14-18`, `InputsPage.qml:23-27` | `anyI2sOutput` |
| `StatsWindow.qml:428-434` | output rows. macOS: stopped slots drawn as stopped and left out of the history; slot 0 titled "no pin" while the switch is off (`StatsView.swift:601, 1266, 1277`) |

### 6.2 Texts

Start problems (:150-220): "GPIO P is held by W"; "GPIO P is also set on Output N"; "I2S clock pin GPIO P is held by W" / "… is also set on Output N"; "GPIO L and GPIO R are not a PWM pair"; "GPIO L/R use the same PWM hardware as Output N" / "… as \<owner> on GPIO P"; "PWM needs an output latency of 3 ms or more".

Refusals (:233-250): "Can't enable the main outputs" / "Can't use N outputs", followed by ". Output N: …; …", or ": a pin it needs is in use", ": the pins of an output are invalid", ": a PWM output needs an output latency of 3 ms or more, at a sample rate PWM supports", ": the device refused the change". Also "Main outputs not changed: the device did not answer" and "This device doesn't support that number of outputs".

Nothing plays (:256-267):

| Case | Text | Level |
|---|---|---|
| both off | "The main outputs and ADAT are both off, so nothing plays." | warning |
| main off, board without ADAT | "The main outputs are off, so nothing plays." | warning |
| ADAT only, rate above 48 kHz | "Only ADAT is on, and it pauses above 48 kHz, so nothing plays at X kHz." | warning |
| ADAT only | "Only ADAT is on. It pauses above 48 kHz, so nothing plays at 88.2 or 96 kHz." | info |

### 6.3 Outputs page, "Main Outputs" section (App:7285-7460, 8657-9286)

Replaces the "Slots" section of `OutputsPage.qml` (both the Linux and the `isMacOS` branch, :217-379). Order:

1. `SettingsSwitchRow` "Enable Main Outputs", hidden without OUTPUT.ENABLE. Detail: "While on, the outputs below run and hold their GPIO pins. Turn off to stop them all and free the pins for ADAT or other functions. Each output keeps its settings." `Spinner` while pending. Below it: the nothing-plays notice, then "Can't start: …".
2. `SettingsSegmentedRow` "Outputs", 1..M (plain text if M = 1). Detail "N of M stereo outputs in use, sample-aligned", or "… in use once enabled" while off. Below it "Can't raise to N: …".
3. One row per used slot: "Channels a-b", or "Starting" / "Stopping" / "Not running" / "Not running. GPIO P is held by W" / "Not running, pin(s) free". Controls: PWM "X Quality" menu, type menu, pin picker 112 wide (existing `SlotPinPicker`, `PwmLevelMenu`).
4. Disclosure "Unused outputs" with the remaining slots, collapsed.
5. Footer: "Wire each output to the GPIO shown. The mixer, filters and meters keep working on every channel, whether or not its output is in use." plus, when any slot is PWM (App:8724): "A PWM output uses two GPIO pins that sit next to each other, one for each channel. The pin menu lists them as left / right, so \"GPIO 8/9\" puts the left channel on GPIO 8 and the right channel on GPIO 9. PWM needs an output latency of 3 ms or more. Low quality suits subwoofers. Medium and High give lower noise and distortion and use more CPU."

Status lines: "Main outputs enabled" / "Main outputs disabled", "Main outputs set to N", "The device accepted the change but has not made it yet". Reset Pins: "All pins reset to defaults" / "Could not reset every pin: …". ADAT, clock, input and type-change strings: App:7540-7665, 9059-9184, 9236-9285.

Remove the page's "Storage" section (:197-212).

### 6.4 Pin plan (`PinIOApply.swift`, `PinIOApplyDevice.swift:96-138`; Linux `core/src/pinio.rs`)

| Item | macOS | Linux |
|---|---|---|
| Config | `outputsOn`, `outputCount`, nil = leave alone; `outputsOn` only with the switch | `PinIoConfig` :53 lacks both |
| Ops | `.outputsEnable`, `.outputCount`, both deferred, wait on the block | `PinIoOp` :90, `is_deferred` :325 |
| Release | switch off or lower the count first | `release` :471 |
| Store | type then pin for slots not in use, before raising the count | `store` :552 has no such writes |
| Start | after types and levels: count, then switch on last | `start` :759 |
| Source nil | keep the playing source's block on | check :759 |
| Wait timed out | re-read slot type, source, clock mode | |
| Names | "Main outputs", "Main output count" | `name` :241 |
| Reasons | "a PWM output needs an output latency of 3 ms or more at a rate PWM supports"; "an output that would start has invalid pins" | `describe` :272 |

Linux has 6 tests here, macOS 32. **Port the suite before changing the planner.**

---

## 7. Settings pages

### 7.1 The draft model goes

The Settings-wide draft (`SettingsContext` + `SettingsSaveBar`) has no macOS counterpart any more. **Forms with their own Revert / Apply stay**, because a half-set pin group must not go out: control interfaces and control surface slots (App:1955-1984 "Unapplied changes", "Revert", "Apply"; :4973), automations (:3284), Bluetooth (`WiFi/BluetoothInputSection.swift:242-264`). Applied values are then stored by the device itself. On Linux:

| File:line | Action |
|---|---|
| `qt/qml/settings/SettingsSaveBar.qml` | delete (also qrc, qmldir) |
| `settings/SettingsContext.qml:12-167, 196-210` | remove the device-settings, preset-startup and source-name drafts; keep app, window, navigate, `ownerOf`, `optionIndex`, `statusText`, and `btDraft` / `btStored` (or move them into the Bluetooth section) |
| `SettingsWindow.qml:9, 75, 180-191, 352, 362-379` | comment; keywords; `hasPendingChanges`, `discardPending`, `dropSourceNameEdit`; save bar and its Return shortcut |
| `main.qml:1081-1143` | `switchDevice`, `takeWifiControl`, `settingsDiscard` ("Unsaved Settings Changes"): remove the settings part, keep the preset question |
| `components/NameField.qml` | drop the "Not saved yet" dot and pending state; commit at once |
| `settings/pages/GlobalParametersPage.qml` | rebuild (§7.2) |
| `settings/pages/InputsPage.qml:505-516` | source names commit at once; :269 "Saved with the active preset." is no longer true for LG Sound Sync; :276 comment about the mode |
| `settings/BluetoothInputSection.qml:25-70, 258` | **keep** the draft with Revert / Apply, as macOS; only its tie to the window-wide save bar goes |
| `settings/pages/ControlInterfacesPage.qml:7-12` | subtitle "survives a factory reset" and the comment "saves the result to flash" are obsolete. Keep `ApplyRow` (:108, :219, :290) |
| `settings/pages/ControlSurfacesPage.qml:23`, `CsController.cpp:39-40, 163-168, 260-271`, `CsController.h:40-41, 73, 90-93, 115` | CS save, revert, dirty: remove; `reloaded()` must also fire after an undo (macOS `controlsRestored`) |

### 7.2 Global Parameters page (`Saving/GlobalSettingsTab.swift`)

| Section | Rows | Footer |
|---|---|---|
| **Device Name** (if supported) | "Name", detail "Serial X", name field 190 wide, placeholder "Add a name", clear tooltip "Remove the name" | "Stored on the device, so it keeps this name on any computer or DSPi Link hub. Shown in the device picker and on the front panel." |
| **Power On** (`power`) | "Preset" [Always the Same \| Last Used]; if the same: "Startup Preset" combo, "N: name" / "N: Empty"; "Master Volume" [Always the Same \| Last Used]; if fixed: "Startup Volume" dB, −127…0, step 0.5 (switching to fixed starts from the current master volume if above −128) | "What the device starts with." |
| **Saving** (if policy) | "Save Settings" [After a Delay \| When the Audio Stops]; "Delay" s, 1–60, only with After a Delay | "Changes work at once, and the device then stores them by itself. Storing mutes the audio for a moment, so volume and limiter changes always wait until the audio stops. The sound itself is stored with Save Preset." |
| **External Mute Control** (if supported) | warning "Adjust only with audio stopped" / "Changing these settings while audio is playing can send a loud pop or full-level transient to your amplifier and speakers. Stop playback before making changes."; "Mute Pin" (claim mode if enabled, else store); "Polarity" [Active Low \| Active High]; "Enable Automatic Mute"; if on: "Hold Time" 5/10/20/50/100 ms, "Release Time" 0/5/10/20/50/100 ms, "Test" with "Start" | |
| **Latency** | "Target" combo; suffixes "(unavailable with PWM)", "(default)" | captions below |

- Enable detail: "Briefly mute an external DAC or amplifier to suppress loud pops during system state changes." Without a pin: disabled, tooltip "Choose the mute pin first." A hold below the minimum becomes 5.
- Tooltips: "Mute-attack wait before clock-stop"; "Wait after un-mute before audio resumes"; "Begins one-second test." Test detail: "Toggle automatic mute for one second to confirm hardware configuration."
- DAC mute failures: "DAC mute kept its old pin" / "DAC mute was not enabled", detail "GPIO P could not be claimed" (Linux Bridge :2700 already does this).
- Latency captions (:367-385): "Values below 3 ms are unavailable while an output in use is set to PWM."; " The selected value is kept but runs as X until no output in use is PWM."; " While an AC-3 or DTS stream decodes, values below 4 ms run as 4 ms." Linux says "any output slot": change it.
- Remove the Linux "Master Volume (Storage)" and "Hardware Configuration (Storage)" sections (:141-249).

### 7.3 Number and name fields (c164c98)

| Rule | Linux |
|---|---|
| Send only if the text differs from what was **shown** when editing began | `ValueField.qml:87-103` compares with the *current* value: if it changes elsewhere while the field has focus, untouched text is sent back. Remember the shown text. Test: `testAChangeFromElsewhereIsKept` |
| Not a number → restore | not re-checked |
| Click outside or Return ends the edit | done: `TextFocusReleaser` |
| Text entries commit only on change | done: `TextEntry.qml:51-58` |
| A rename to the same name sends nothing | done in `ChannelRow.qml:44`; missing in `PresetMenu.qml:121` and `MatrixMixerWindow.qml:170` |
| Display config sent only if it changed | check (controls area) |

### 7.4 Radio pins (44f29b3)

`core/src/pinmap.rs`: add function 14 `RADIO` to `ALL` (:50); name "Wireless Radio" (:760-779); family "the wireless radio" (:861-873); group stays "other"; fixed, no pin command. The test at :1132 expects "Function 14": change it. Pico W pins 23, 24, 25, 29.

---

## 8. Preset file (`.dspipreset`; `PresetDocument*.swift`, `core/src/presetfile.rs`)

| Change | Linux |
|---|---|
| Remove `meta.masterVolumeMode`, `meta.outputConfigMode` | :228 |
| Add `tone` {enabled, mode, bassDb, trebleDb, tiltDb, outputMask}; `loudness.trebleEnabled` | export :222-, import :456- |
| Add `global.links` [{name, inputs, outputs, eq, eqBands, crossover, gain, mute, delay, keepGainDifferences, keepDelayDifferences}]; keep writing `inputPairLinked`. Old file: keep the device's output links, make pair links from `inputPairLinked` | :234, :452 |
| Add `global.recall` (only a restore uses it) | |
| Add `io.outputsEnabled` (absent without the switch), `io.outputSlotCount` (absent → the device's stays; clamp 1..slots) | :287 |
| Master volume is **never** applied from a file. "Volume levels" = listening volume only | :442-451, test :1184; `main.qml:946-956` option text "Master and listening volume" |
| Hardware option = wiring + limiters + decode + LG Sound Sync. LG currently applies always | :441, :815-832 |
| `hardware_written = old.output_config_mode == 0` and `markHardwareUnsaved` go | :832; `ConfigFiles.cpp:105` |
| Import records one undo step (device + wiring) | `ConfigFiles.cpp:94` |
| Clear links before channel writes, set the file's links last | |
| Bulk SET no longer carries device sections: limiter and decode need their own commands or header flag bit 0 | :413- |
| Restore mode fills absent blocks, channels and crosspoints with factory values (replaces "factory reset, then import") | new |

New skip lines: "LG Sound Sync (not supported by this firmware)"; "Loudness bass only (not supported by this firmware)"; "Tone mode X (not supported by this firmware)"; "Tone controls (not supported by this firmware)"; "Input source N (its input is switched off on this device; apply Hardware I/O too, or turn it on in Settings)" (restoring: "turn it on in Settings > Inputs, select it and save the preset"); "Input source N (the N input is off; turn it on in Settings > Inputs)"; "Input source N (this device has no N input)"; "Main outputs off (this device can't switch them off)".

---

## 9. Device backup (`.dspibackup`)

### 9.1 The formats do not match

| | Linux (`core/src/backup/document.rs`, from Windows) | macOS (`DeviceBackup.swift`) |
|---|---|---|
| Version | `schemaVersion` 1; newer refused (:615) | `schema` 2; newer accepted with a note |
| Device settings | `directory`, `deviceSettings`, `live` | `device{name, inputSourceNames, startupMode, defaultSlot, activeSlot, masterVolumeDb, startupVolume, savePolicy, lgSoundSyncEnabled, savedMasterVolumeDb (read only), outputLatencyId, dacHwMute, outputConfig{io, limiters, decode}}` |
| Controls | by meaning | hex records + `capsVersion`; names, macros, automations, `automationsArmed`, display |
| Interfaces, wireless | by meaning | `uart`/`i2c` hex; `bluetoothConfig`, `sources`, `vbanStreamName` |

Effect today: a macOS file opened on Linux defaults to schemaVersion 1, restores only the presets and **silently ignores** the rest. A Linux file on macOS is refused: "Not a valid DSPi backup file: no backup data found."

**Recommendation:** write macOS `schema` 2 (pretty, sorted keys), read both, converting old Linux/Windows files on load. The Windows Console's beta4 format was not checked. macOS's mapping of its own older files is at `DeviceBackup.swift:159-217`.

### 9.2 Backing up (`DeviceBackupTransfer.swift:1-380`, `DeviceBackupActions.swift`)

| Step or check | Text |
|---|---|
| Not connected / not identified | "No device connected." / "Still identifying the device. Try again in a moment." |
| Unsaved sound, automatic changes, or active slot empty while others are used | "The current sound is not saved to a preset. Save or revert it first, then back up again." Linux backs up the live state instead |
| Temporary changes | "Some settings were changed by a control or an automation and last only until the device restarts. Choose Keep or Discard for them at the foot of the Settings window, then back up again." |
| Controls of older firmware this build cannot read (`DeviceBackupActions.swift:44-47`) | "Back Up Without Control Surfaces?" [Continue, Cancel] |
| More than one preset | "Each of the N stored presets is loaded in turn to read it, then the current preset is loaded again. The outputs are muted meanwhile." [Continue, Cancel] |
| File name | "\<name or DSPi> Backup YYYY-MM-DD.dspibackup" (Linux: "DSPi Backup \<name> …") |
| Progress | "Reading device settings...", "Reading preset N...", "Reloading the original preset..." |
| Failures | "The device changed during the backup."; "Preset slot N could not be loaded (R)."; "The original preset slot N could not be reloaded."; "The device's own wiring could not be read (R)."; "The input or volume could not be put back" |
| Success | "Saved N preset(s) and the device settings.\n\nWi-Fi network details and DSPi Link pairing are not part of a backup." |
| Not made | "The backup was not made: \<lock>." / "The backup was not made. \<reason>" / "Failed to write file: …" |

Runs under the console lock ("Backing up the device") and a **save hold**, so loading presets does not store anything. The device's own wiring is read only while a preset without own wiring is loaded; otherwise the wiring bit is cleared for the moment.

### 9.3 Restoring

Engine (:470-1028): lock → save hold → remember slot and input → mute → steps → wrap up. Abort: `hold.discard()` and reload the earlier slot ("The earlier device settings could not all be put back"). Success: `hold.save()`, or "The device settings are active but could not be stored. Use Save Now in Settings to try again". Then read everything again, release, `history.forget()`.

Step order (`DeviceRestorePlan.swift:53-70`): "Releasing pins" → "Device settings" → "Wireless inputs" → "Inputs and outputs" → "Master volume" → presets, active last ("Preset \"X\" (slot N)") → "Startup preset" → "DAC hardware mute" → "Control surfaces" → "Control interfaces" → "Output latency"; then "Saving...", "Reading the device back...".

- Release first: automations disarmed, bindings cleared, UART, I2C and DAC mute off.
- Wiring: clear the own-wiring bit first; move the input to USB if presets follow.
- Preset: name set **before** the save (put back on failure), recall set, master volume only if recall has it, then save.
- Controls plan :133-319 fits records to the board and reports what it drops.

Confirm: "Backed up from P, firmware F, date, with N presets."; "Restoring overwrites the preset slots in the backup, the hardware I/O, control surfaces and device settings. Audio is interrupted while it runs. Preset slots the backup does not contain are left as they are."; "Unsaved changes to the current sound are lost."; "The connected device runs P with different firmware. Settings it does not support are skipped and listed when the restore finishes."; "This backup was made by a newer DSPi Console. Anything this version does not understand is skipped." [Restore, Cancel].

Result: "The restore stopped early. …"; "Restored N presets: …" / "No presets were restored."; "Also restored: …"; "Skipped:\n- …" (25 lines, then "- and N more"); "Wi-Fi network details and DSPi Link pairing are not part of a backup and were left as they are." Labels and skip strings: :667-1028; CS status table :1008-1027.

### 9.4 Linux code

| File | Action |
|---|---|
| `backup/document.rs` | new schema + reader for the old one |
| `backup/plan.rs` | delete the StepKinds OutputConfigMode, MasterVolumeMode, IndependentOutputConfig, SavedMasterVolume, IndependentMasterVolume, SaveOutputConfig (:290-320), mode fields (:241-287), `master_volume_skip` :563, `dormant_value_warnings` :577 |
| `backup/service.rs` | capture :109-289 and restore :366-694 around the hold; `restore_preset` :632 no longer deletes and factory resets |
| `backup/devio.rs` | remove :182-186, :384-, :514-; rework `save_settled` :457 and `load_settled` :340 on SAVE_STATE; `import` :173 stays |
| `backup/sections.rs`, `cs_plan.rs`, `cs_wire.rs` | groups, `cs_save` :522, `cs_revert` :526 go; use the §3.1 writer |
| `backup/fake.rs`, `tests*.rs`, `testdata/windows.dspibackup` | fake device needs SAVE_STATE, hold, recall; keep the fixture as the old-format test |
| `BackupController`, `DeviceBackupFlow.qml` | keep the threading, progress dialog and app gating; new texts and checks |

Linux offers a section checklist when restoring; macOS restores everything. **Decision for the coordinator:** drop it for parity or keep it as a Linux extra. Suggestion: drop "remove presets" (macOS leaves other slots alone) and the rest with it.

---

## 10. Every reference to what is removed

| File | Lines |
|---|---|
| `core/protocol/dspi_commands.json` | 38-40, 105-107 |
| `core/protocol/legacy_map.json` | 53-55, 97-99, 318-320, 388-389, 445-448 |
| `third_party/dspi-link/policy/commands.json` | 27, 33-36, 88-90 |
| `third_party/dspi-link/policy/firmware/*` | as in `core/protocol` |
| `third_party/dspi-link/spec/dspi_link_protocol_spec.md` | 326, 454, 632 |
| `core/src/commands.rs` | 402-409, 1719-1734, 1781, 1794, 1804-1806 |
| `core/src/lib.rs` | 493-500, 732-739, 829-841 |
| `core/src/cs.rs` | 5-10, 36, 347-369, 551-554, 612, 679, 830-852, test 958-969 |
| `core/src/hwtest.rs` | 525, 1356, 1503 (last two from an earlier note) |
| `core/src/notify.rs` | 54, 280 |
| `core/src/preset.rs` | 188-201 |
| `core/src/presetdiff.rs` | 142, 254, 271-273, 370, 479-488, 533-542 |
| `core/src/presetfile.rs` | 52, 228, 445, 832, 975-976, 1186 |
| `core/src/state.rs` | 52, 102, 291, 320 |
| `core/src/transport.rs` | 1173-1176 (test) |
| `core/src/types.rs` | 401-415 |
| `core/src/backup/*` | §9.4 |
| `core/src/testdata/macos_1.1.7.dspipreset` | 12-13 (keep: an old file must still load) |
| `include/dspi_core.h` | 1794, 1844, 2079-2083, 2790-2795, 2915-2920, 2959-2966 (generated) |
| `qt/src/DSPiBridge.cpp` | 774, 810, 1103-1108, 1298-1310, 1363-1392, 1585, 1765-1769, 2332-2334, 2445-2454 |
| `qt/src/DSPiBridge.h` | 64, 94, 125-126, 207, 232, 334-335, 366-367, 389-391, 461, 538, 599, 709 |
| `qt/src/ConfigFiles.cpp` | 105 |
| `qt/src/CsController.cpp` / `.h` | 39-40, 163-168, 260-271 / 40-41, 73, 90-93, 115 |
| `qt/qml/main.qml` | 331-361, 870-872, 1081-1143, 1252-1293, 1304 |
| `qt/qml/components/AppMenu.qml` | 24-26, 62-69, 146-150 |
| `qt/qml/Sidebar.qml` | 21 |
| `qt/qml/settings/*` | §7.1; `OutputsPage.qml:197-212`; `GlobalParametersPage.qml:10-249` |

`hardwareEdited()` (Bridge :2445) wraps every wiring setter: keep it as the place that records undo and refreshes, without the "unsaved" part.

---

## 11. Tests to port

| macOS file | Tests | Linux home |
|---|---|---|
| SaveCoordinationTests | testTheDeviceDecidesWhatIsUnsaved, testAChangeRightAfterAnUnseenLoadStartsFromTheNewPreset, testChangesFromBeforeTheAppConnectedAreSaidToBeUnlisted, testCrossoverAndNamesAreListed, testDeviceSettingsAreNotListed, testUnsavedChangesInWords, testPresetUndoReply, testEraseIsGuarded, testSaveStateDecodesReplyAndNotification, testCountdownFollowsTheDevice, testStatusShowsTheMostImportantThingFirst, testSettingsRoundTripTheWire, testTemporaryChangesReadAsOneSentence, testQuickEditsAreOneUndoStepAndKindsStayApart, testCsBusyCountsClaimsSoOneOwnerCannotClearAnother | core |
| PresetSnapshotTests | 6 | `presetdiff.rs` |
| OutputBlockTests | 17 | core |
| PinIOApplyTests | 32 (new: testOutputsStartAfterAdatLeavesTheirPin, testRaiseStoresTheNewSlotsFirst, testCountBeforeSwitchingOn, testTargetWithoutTheSettingsKeepsThem, testClockPinsMoveUnderAStoppedI2SOutput, testLowerCountFreesPinsFirst, testAdatTakesAMainOutputPin, testRefusedStartIsReported, testQueuedSwitchThatNeverLandsIsReported) | `pinio.rs` |
| DeviceBackupTests | about 35 | `backup/` |
| LinkLockUsageTests | testCopyPresetSavesOnlyTheDestinationAndPutsEverythingElseBack, testBackupPutsTheInputAndVolumesBackBeforeTheDeviceSaves, testRestoreNamesAPresetBeforeSavingIt, testStoredNamesAreUTF8, testSavePresetWaitsForTheDeviceAndReportsItsResult, testUndoRunsOnlyWhileTheDeviceStillOffersTheSameOne, testSaveHoldTakesSavesAndReportsStored, testSaveHoldRefusedByTheDeviceIsNoHold, testPresetSaveNamesAFlashSaveByItsOwnReason | core, mock transport |
| NumberFieldTests | 5 | QML harness |
| PresetDocumentTests, WireLayoutTests, PinMapLiveTests | changed cases | `presetfile.rs`, `protocol.rs`, `pinmap.rs` |
| SavingSnapshotTests, OutputBlockSnapshotTests | bar states, own wiring, options, Global page, reminder, limiter popup; RP2350, off, refusal, RP2040, stats rows, I2S reference | offscreen renders with a stub bridge |
| PresetLiveTests | testSaveUndoClearAndOwnWiring | `hwtest.rs`, opt-in |

---

## 12. Suggested order

| # | Phase | Needs | Why there |
|---|---|---|---|
| 1 | Registry, V42 layout, 5-byte directory, removals in core | — | a V38 console cannot use beta4 firmware |
| 2 | SAVE_STATE, event 0x18, policy, startup volume; unsaved flag; save, load, copy, undo, reset, erase in core | 1 | everything else waits on the saves counter |
| 3 | Output block and the pin planner, with the 32 tests | 1 | undo, import and restore all use the planner |
| 4 | Drafts out; save bar, reminder, Global page, Outputs page, menus, dialogs, Preset Options | 2, 3 | one step: half-removed drafts leave settings that never apply |
| 5 | Preset file | 3, tone, links | |
| 6 | Settings undo | 3, V42 controls records | wiring and device kinds can land before controls |
| 7 | Backup format and engine | 2, 3, 5, controls writer, wireless | last: it uses all of them |

Risks:

- **Copy preset:** re-saving the source is harmful under beta4; fix it in phase 2 at the latest.
- **Bulk SET** now silently leaves device sections alone. Any Linux path that writes limiter, decode or wiring by bulk would look successful and do nothing.
- **Freed pins:** acting before the output block has landed gives PIN_IN_USE.
- **Repaints:** the countdown must stay out of `stateChanged`.
- **Lost work:** with drafts gone, a change waiting for silence is lost if power is cut. The reminder and the quit question are the only warnings, so they belong in the same phase.

## 13. Not checked

- The Windows Console's beta4 backup format.
- The Linux display config "unchanged" guard, and what `ValueField` does with text that is not a number.
- The remaining strings in App:7540-7665, 9059-9184, 9236-9285 and `DeviceBackupTransfer.swift:667-1028` are referenced, not copied.

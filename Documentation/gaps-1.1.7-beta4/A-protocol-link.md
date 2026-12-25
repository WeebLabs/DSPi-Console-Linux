# Gap A: core protocol and DSPi Link, 1.1.7-beta3 (V38) to 1.1.7-beta4 (V42)

Audit only; nothing was built, run or sent to a device. References read: firmware
309cfdc (tag v1.1.7-beta4), macOS eab86e7, DSPi-Link 2f3b7af. Paths: `FW/` =
`DSPi/firmware/DSPi/`, `MAC/` = `DSPi-Console/DSPi Console/`, `MACT/` =
`DSPi-Console/DSPi ConsoleTests/`, `LINK/` = `DSPi-Link/`. Linux paths are under
`core/src/` unless they start with `core/`, `qt/` or `third_party/`. Command ids are
`page<<8 | number`. **[inf]** marks an inference, everything else was read. Line
numbers of Linux files are of commit 4655139. The whole registry diff is in
`registry_diff.txt`.

## 0. Things to know first

1. **V42 is a new layout, not an append.** Only `header`, `crossfeed` and `eq` keep their offsets.
   Every `OFF_*`, the notification decoder and the Interrupt Monitor move together.
2. **A bulk SET now changes only the sound** unless header flag bit 0 is set. Linux code that relied on
   the bulk to carry the listening volume or LG Sound Sync silently stops doing so (section 4.3).
3. **Traps that would not fail loudly:**
   - `STORE.DIRECTORY` is now 5 bytes. `preset.rs:188` defaults a missing byte 5 to 1, so an unported
     core believes "output config is stored with presets".
   - Id 0x0220 was OUTPUT_CONFIG_MODE and is now SAVE_POLICY; 0x0221 was OUTPUT_CONFIG_SAVE and is now
     SAVE_STATE (GET only); 0x0230 was FACTORY_RESET and is RESET_SOUND; 0x0551 was MASTER_VOLUME_MODE and
     is STARTUP_VOLUME. Same numbers, other meaning and length.
   - The crossover row is an **output**, no longer a channel.
   - AC-3 bytes are plain. Decoding them as plus-one turns "on, full, apply" into "off, off, ignore".
   - `save_preset_unlocked` (`preset.rs:54`) treats "slot occupied and active" as done. Saving over the active slot
     satisfies that at once, so it returns before the write. macOS waits on the SAVE_STATE save count.
4. **The firmware links inputs 1 and 2 by default** (FW/channel_links.c:46, gain differences kept). The Linux
   app-side pair mirror (`qt/src/DSPiBridge.cpp:1691-1807`, `m_links`) would then mirror a second time. The
   two must be swapped in the same phase.
5. **macOS HEAD still calls itself 1.1.7-beta3** (project.pbxproj:384) and bundles beta 3 UF2s, although it only
   accepts V42. Do not copy its version or firmware files; the beta 4 firmware tag is v1.1.7-beta4.
6. **Spec against firmware:** the Link spec 9.1.3 says BLE control stops during an AirPlay/VBAN stream. Firmware
   849b339, which is newer and in beta 4, keeps it on. That is also the only difference between the firmware's
   `dspi_commands.json` and the copy in macOS and DSPi-Link (the `BLE_STATUS` doc string). Follow the firmware.

## 1. Order of work

| # | Step | Needs |
|---|---|---|
| 1 | Registry files, `build.rs`, `AddrKind` (2.1) | - |
| 2 | V42 constants, `DspState`, `decode_bulk`, `encode_bulk`, V42 test image (section 3) | 1 |
| 3 | `notify.rs`, `monitor.rs`, new events (section 6) | 2 |
| 4 | Call sites of removed and resized commands (section 5) | 1, 2 |
| 5 | Preset flows on SAVE_STATE; the baseline and `presetdiff.rs` (4.4, 5.3) | 3, 4 |
| 6 | `.dspipreset` (section 4) | 2, 5; channel links and tone setters |
| 7 | Link: vendored files, policy, coalescing, web page (section 7) | 1, 2 |
| 8 | Link over BLE; no failover from USB (7.6) | 7 and the wireless area's work |

Steps 1 to 4 do not compile apart from each other: removing a registry row removes its `vc::` constant. Plan them
as one phase or stub the callers. Step 7's vendored-file part can be done alongside 1.

## 2. Registry

### 2.1 Files

| File | Now | Change |
|---|---|---|
| `core/protocol/dspi_commands.json` | beta 3, 307 commands | copy `DSPi/Documentation/protocol/dspi_commands.json` (347) |
| `core/protocol/legacy_map.json` | beta 3 | copy; commands retired in it have `target` null, `retired: true`, `kind: custom` |
| `core/protocol/README.md` | tag beta3, d66f9be | new tag and commit |
| `core/build.rs:130`, `registry.rs:47`, `hwtest.rs:1575` | `CS_GROUP` / `CsGroup` | remove; no new address kind was added |
| `core/build.rs` | asserts `set_max <= 255` | holds (largest is 64) |
| `registry.rs:222` test | ALL_PARAMS 5920 | 5692 |

### 2.2 Page revisions (protocol stays 1.0)

| | SYS | STORE | INPUT | OUTPUT | ROUTE | FILTER | DYN | FX | MEAS | CS | XPORT | CLOCK | RADIO | LINK | DIAG |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| beta 3 | 2 | 1 | 2 | 1 | 1 | 1 | 1 | 3 | 1 | 1 | 1 | 1 | 1 | - | 1 |
| beta 4 | 3 | 3 | 3 | 2 | 2 | 1 | 4 | 3 | 1 | 4 | 1 | 1 | 4 | 1 | 1 |

**macOS gates nothing on a page revision.** The number is only generated data. It gates on
`SYS.PAGE_COMMANDS` (`transport.implements(cmd, set:)`, MAC/DeviceProtocol.swift:56-92) and on the wire version
(MAC/DSPViewModel.swift:2079-2184). Linux has the same tool: `Transport::implements` (`transport.rs:636`). The Link
spec section 10 rule 8 says the STORE page at revision 3 means the new saving rules, which is a hint for third-party
clients; Linux does not need it because it accepts V42 only.

## 3. Bulk block, V42

FW/bulk_params.h:300-329, asserted in FW/bulk_params.c:26-34. Size **5692**. Arrays have the RP2350 size on both
platforms, zero padded.

### 3.1 Header (16 bytes)

| Off | Type | Field |
|---|---|---|
| 0 | u8 | format_version = 42 |
| 1 | u8 | platform_id, 0 RP2040, 1 RP2350 |
| 2 | u8 | num_channels, 6 / 16 |
| 3 | u8 | num_output_channels, 4 / 8 |
| 4 | u8 | num_input_channels, 2 / 8 |
| 5 | u8 | max_bands, 12 |
| 6 | u16 | payload_length = 5692 |
| 8, 10 | u16, u16 | fw_major, fw_minor |
| 12 | u32 | **flags** (was reserved). `WIRE_FLAG_DEVICE` = 1. A GET always reports 0 |

A SET is refused by `bulk_params_check` for another platform (-2), channel counts (-3), or version or size (-4).

### 3.2 Offsets

| Section | V42 | Size | V38 (Linux constant) | Note |
|---|---|---|---|---|
| header | 0 | 16 | 0 | flags are new |
| bypass (u8, 3 rsvd) | 16 | 4 | 20 (`OFF_GLOBAL`+4) | |
| loudness | 20 | 12 | 21, 22, 24, 28 | enabled u8, **treble u8 (new)**, output_mask u16, ref_spl f32, intensity_pct f32 |
| crossfeed | 32 | 16 | 32 | unchanged |
| crosspoints [8 in][8 out] x 8 | 48 | 512 | 128 | |
| outputs [8] x 12 | 560 | 96 | 640 | enabled, mute, 2 rsvd, gain f32 @4, delay f32 @8 |
| delays f32 [16] | 656 | 64 | 64 | output rows repeat `outputs[].delay_ms`, which wins on SET |
| preamp f32 [8] | 720 | 32 | 4372 | the only input trim; `preamp_gain_db` is gone |
| eq [16][12] x 16 | 752 | 3072 | 752 | unchanged |
| crossovers [**8 outputs**][4] x 16 | 3824 | 512 | 4484 (16 channels) | row = output |
| channel_names [16][32] | 4336 | 512 | 3824 | |
| leveller | 4848 | 20 | 4352 | |
| psybass | 4868 | 24 | 5516 | |
| subharm | 4892 | 36 | 5584 | |
| tube | 4928 | 48 | 5620 | |
| spatial | 4976 | 32 | 5880 | |
| upmix [2] x 80 | 5008 | 160 | 5540 (44) + 5764 (116) | each profile is the 44-byte base then the 36-byte ext |
| **links** [12] x 24 | 5168 | 288 | - | 3.4 |
| **tone** | 5456 | 16 | - | enabled u8, mode u8 (0 Standard, 1 Quad 33, 2 Quad 34), output_mask u16, bass f32, treble f32, tilt f32; ±12 dB; default on, mask 0xFFFF, all 0 |
| **preset options** | 5472 | 4 | - | recall u8, 3 rsvd |
| **wiring record** | 5476 | 44 | 736, 4336, 4420, 5508 | 3.3 |
| input source (u8, 3 rsvd) | 5520 | 4 | 4420 | |
| master_volume (f32, 12 rsvd) | 5524 | 16 | 4404 | |
| user_volume (f32, mute u8, 11 rsvd) | 5540 | 16 | 4452 | |
| lg_sound_sync (enabled, present, volume, muted, 12 rsvd) | 5556 | 16 | 4436 | |
| dac_hw_mute | 5572 | 16 | 4468 | enabled, active_low, pin, rsvd, hold u16 @4, release u16 @6 |
| limiter [8] x 12 | 5588 | 96 | 5668 | 3.5 |
| ac3 (enabled, drc_mode, dialnorm_mode, 5 rsvd) | 5684 | 8 | 5912 | **plain values** |
| end | 5692 | | 5920 | |

- **Sound** is 16..5471: what every preset stores and what a SET always applies.
- **Preset options and device** are 5472..5691: applied only with the flag. Order: wiring (judged as one unit with
  the input source and the DAC mute), recall, LG `enabled`, master volume, user volume and mute, limiter, ac3.
  With recall bit 0x08 the wiring becomes the preset's own, else the device's.

Removed: `global.preamp_gain_db`, the legacy gain/mute block (V38 48..63), the `num_pin_outputs` byte (derive
`num_output_channels / 2`), `input_enable_p1`, the S/PDIF count byte, `clock_pin_mode_p1`, and every "0 = absent"
rule except those listed in 3.3.

`recall` bits (FW/preset_store.h:14-18): 0x01 input, 0x02 listening volume, 0x04 master volume, 0x08 wiring.
macOS's "usual" is input + listening. The captured fixture reports 0.

### 3.3 WiringRecord, 44 bytes (FW/wiring_record.h:14-41)

Same on both platforms. A pin of 0 means unset unless noted.

| Rec | Abs | Field | Rec | Abs | Field |
|---|---|---|---|---|---|
| 0 | 5476 | output_pins[8] (only the first 4 / 2 used) | 26 | 5502 | spdif_rx_pin_ext[2] (inputs 2, 3) |
| 8 | 5484 | output_types[4]: 0 S/PDIF, 1 I2S, 2 PWM | 28 | 5504 | i2s_clock_mode: 0 master, 1 slave |
| 12 | 5488 | i2s_bck_pin (LRCLK is the next GPIO) | 29 | 5505 | i2s_clock_pin_mode: 0 unified, 1 split |
| 13 | 5489 | i2s_mck_pin | 30 | 5506 | i2s_bck_pin_slave |
| 14 | 5490 | i2s_mck_enabled | 31 | 5507 | adat_input_pin (**0xFF** unset) |
| 15 | 5491 | i2s_mck_multiplier: 0 = 128x, 1 = 256x | 32 | 5508 | adat_input_enabled |
| 16 | 5492 | spdif_rx_pin (input 1) | 33 | 5509 | adat_input_clock_mode |
| 17 | 5493 | i2s_rx_pin (pair 0) | 34 | 5510 | spdif_rx_pin4 (input 4) |
| 18 | 5494 | i2s_input_rate_p1: enum (0 44.1, 1 48, 2 96) **+1** | 35 | 5511 | output_pins_r[4] (PWM right) |
| 19 | 5495 | i2s_input_channels: 2/4/6/8 | 39 | 5515 | output_pwm_levels[4]: 0 low, 1 medium, 2 high |
| 20 | 5496 | i2s_rx_pin_ext[3] | 43 | 5519 | output_block |
| 23 | 5499 | adat_enabled | | | |
| 24 | 5500 | adat_pin (0 on RP2040) | | | |
| 25 | 5501 | input_blocks | | | |

- `input_blocks`: bits 1:0 S/PDIF count - 1, bit 2 S/PDIF on, bit 3 I2S on. **ADAT input has its own byte (32)**,
  so Linux's `INPUT_ENABLE_ADAT` bit no longer comes from the mask.
- `output_block`: bits 2:0 slots in use 1..4, bit 7 = main outputs **off**. A count of 0 or too many means all.
  RP2040 has no switch and is always on.

### 3.4 ChannelLink, 24 bytes (FW/channel_links.h)

| Off | Type | Field |
|---|---|---|
| 0 | u16 | channels, bit = channel, inputs first; 0 = empty entry |
| 2 | u8 | settings: EQ 0x01, XOVER 0x02 (outputs), GAIN 0x04, MUTE 0x08 (outputs), DELAY 0x10 (outputs) |
| 3 | u8 | keep: GAIN, DELAY only; the channels move together and keep their differences |
| 4 | u16 | eq_bands, bit = band, **12** bands |
| 6 | u16 | reserved, 0 |
| 8 | char[16] | name, NUL terminated; empty = the host names it |

At most 12. An entry is all inputs or all outputs. A setting of a channel belongs to one link; a clash answers
`VC_ERR_STATE`. A bulk SET loads the table with `links_load`: invalid or clashing entries are dropped, the first claim
wins, and **no value is carried to a partner**. Linux shows 10 of the 12 bands; macOS makes the two hidden bands
follow the shown ones (MACT/ChannelLinksTests `testTheTwoHiddenBandsFollowTheShownOnes`).

### 3.5 LimiterOutputConfig, 12 bytes (FW/limiter.h, unchanged)

0 enabled u8, 1 link_group u8 (0 none, 1..4), 2 reserved[2], 4 threshold_db f32 (-30..0, default -1),
8 release_ms f32 (10..1000, default 100). It is now always a device setting, never a preset's.

### 3.6 Linux changes

| Where | Change |
|---|---|
| `protocol.rs:240-300` | `WIRE_FORMAT_VERSION` 42, `BULK_PARAMS_SIZE` 5692, all `OFF_*`. Drop `OFF_LEGACY`, `OFF_PINS`, `OFF_I2S`, `OFF_INPUT_CONFIG`, `OFF_ADAT`, `OFF_UPMIX2`. Split `OFF_GLOBAL` into bypass and loudness. Add `OFF_LINKS`, `OFF_TONE`, `OFF_PRESET_RECALL`, `OFF_WIRING` (and one constant per field), `OFF_INPUT_SOURCE`. `UPMIX2_SIZE` goes. |
| `protocol.rs:284-298` | `INPUT_SOURCE_MAX` 7 to 9: AirPlay 8, VBAN 9. Neither has a stored source name. |
| `protocol.rs:390-598` decode | New layout. Crossover row `o` goes to `xover[num_input_channels + o]` (8 or 2); clear the input rows. `num_pin_outputs = num_output_channels / 2`. Rate `p1 - 1`. |
| `protocol.rs:604-797` encode | Same, reversed. Write header flags explicitly, 0 by default. Keep starting from `bulk_raw` so reserved bytes and bands 11, 12 survive. |
| `state.rs` | Remove `preamp_db` (42, 287), `master_volume_mode` (52, 291), `output_config_mode` (102, 320). Replace `decode_config_p1` (178, 358, 443) with three plain fields, and `upmix_v2` (165, 353) with the two 80-byte profiles. Add `loudness_treble`, `tone_*`, `links[12]`, `preset_recall`, `outputs_on`, `output_slot_count`. |
| `state.rs:468-482` | `derive_input_flags`: count and two switches from `input_blocks`, ADAT from its byte. |
| `upmix.rs:4,232-254` | Reads `upmix_v2` as ext0 + base1 + ext1; the profiles are contiguous now. |
| `commands.rs:252` `apply_all_params` | Sound only from now on. Give it an explicit "with device settings" variant only if a caller needs it. None does today: import and restore use single commands. |
| other users | `preamp_db`: `commands.rs:354,378`, `presetfile.rs:436`, `monitor.rs:324`. `decode_config_p1`: `commands.rs:1582,1598`, `presetfile.rs:279,821`, `presetdiff.rs:254-280`, `backup/fake.rs:348,351`. `num_pin_outputs`: `commands.rs:976`, `pinmap.rs:536,1185`, `pinio.rs:998`, `presetfile.rs:286`. `input_enable_mask` / `spdif_rx_count`: `commands.rs:1476-1561`, `pinio.rs:1013-1024`, `presetfile.rs:298-307`, `backup/service.rs:724,805`, `backup/fake.rs:61,62`. |
| `lib.rs`, `include/dspi_core.h` | The C ABI struct changes; `qt/src/DSPiBridge.cpp` reads `master_volume_mode` (`masterVolumeMode()`). |

Test image: `testdata/v38_rp2350.bin` is used by `protocol.rs:1133`, `presetfile.rs:949`, `presetdiff.rs:499,535`,
`backup/fake.rs:26` and `wifi/fake/listener.rs:40`. A real V42 capture exists: `LINK/fixtures/device/bulk_v42.bin`
(5692 bytes, RP2350, all defaults but master volume -20). It has no filters or features set, so tests that need
non-default sections must patch it in code. `protocol::tests::v38_image()` is also used by `notify.rs:414`,
`commands.rs:2033` and `lib.rs:2170`. The too-short test at `protocol.rs:1042` slices `img[..5900]`, which would panic on a 5692-byte image.

Tests to port: MACT/WireLayoutTests (all four; the first is the offset table above as a chain),
UpmixerWireTests, BitstreamDecodeWireTests `testBulkSection`, LimiterWireTests, PwmWireTests, SpdifInputWireTests,
OutputBlockTests `testByteDecodesAndEncodes`, `testByteFallbacks`, `testBulkImage`, ChannelLinksTests `testWireRoundTrip`.

## 4. `.dspipreset`

`schemaVersion` stays **1**. Every change is additive or a field that is no longer written. Older files load.

### 4.1 Schema changes (MAC/PresetDocument.swift)

| Block | Field | Change |
|---|---|---|
| meta | `masterVolumeMode`, `outputConfigMode` | no longer written or read |
| global | `links` | new, array; absent = file from before linking |
| global | `recall` | new, int, recall bits; used only when a whole device is restored |
| global | `inputPairLinked` | still written, for older apps: pair p is true when the EQ link of channel 2p is exactly {2p, 2p+1} |
| global | `masterVolumeDb` | still written, **never applied** |
| loudness | `trebleEnabled` | new, default true |
| `tone` | `enabled` (true), `mode` (0), `bassDb`, `trebleDb`, `tiltDb`, `outputMask` (0xFFFF) | new block; absent leaves tone alone |
| io | `outputsEnabled` | new, optional; written only where the board has the switch (RP2350) |
| io | `outputSlotCount` | new, optional, 1..4 |

One entry of `links`: `name`, `inputs` [int], `outputs` [int] (indices within their side, one of the two filled),
`eq`, `eqBands` [int, 0-based], `crossover`, `gain`, `mute`, `delay`, `keepGainDifferences`,
`keepDelayDifferences`. Storing indices per side is what lets a file move between RP2040 and RP2350.

Reading links (`linkTable`): with `links` present, build each, mask to the device's channels, drop those with fewer
than two channels or that clash with an earlier one. Without it, keep the device's **output** links and make a
default input link for every `inputPairLinked` pair.

### 4.2 Import order on macOS (MAC/PresetDocumentTransfer.swift)

1. Clear all links, wait. 2. Output enables. 3. Channels: EQ, crossover, names, trims. 4. The document's links, wait.
5. Matrix. 6. Features: parameters before each enable; loudness treble; tone (mode, bass, treble, tilt, mask, enable).
7. With "volumes": the **listening** volume only. 8. With "hardware I/O": pins, limiters, decode, then LG Sound Sync.

Linux applies the sound in one bulk SET (`presetfile.rs:413-640`), which is better here: `links_load` moves no
values, so the links can go in the same image and steps 1 and 4 are not needed.

### 4.3 Linux gaps

| Linux (`presetfile.rs`) | Change |
|---|---|
| export 228: writes both modes | remove |
| export 230-236: `links` parameter is the app's pair mask | write `links`, `inputPairLinked` and `recall` from the state; drop the parameter through `lib.rs:1813-1818`, `qt/src/ConfigFiles.cpp:58`, `qt/src/BackupController.cpp:87` |
| export loudness, io | `trebleEnabled`; `outputsEnabled`, `outputSlotCount`; add the `tone` block |
| export 278-282: decode plus-one | plain |
| import 443-452: volumes go in the bulk image | **does nothing on V42.** Send `ROUTE.USER_VOLUME` (`commands.rs:413`). Remove the master volume and its "independent master-volume mode" line |
| import 442: LG Sound Sync goes in the bulk image, always | **does nothing on V42.** Send it with `set_lg_sound_sync` (`commands.rs:1078`), and only with hardware I/O. Skip text: "LG Sound Sync (not supported by this firmware)" |
| import 453: returns `links` for the app to store | write the table to the image; remove `ImportReport.links` and `restoreInputLinks` |
| import: no tone, no loudness treble | add |
| import 383: `bluetooth_source_skip` | becomes Bluetooth, AirPlay and VBAN. Texts: "Input source X (the X input is off; turn it on in Settings > Inputs)" when the board has it, else "Input source X (this device has no X input)". "Has it" is the `valid` mask of INPUT.SOURCES |
| import 700-712: source refused | suffix is now "apply Hardware I/O too, or turn it on in Settings"; in a restore "turn it on in Settings > Inputs, select it and save the preset" |
| import 715-800: hardware | add output switch and count to `PinIoConfig`; count clamped to 1..slots; on a board without the switch, `false` gives "Main outputs off (this device can't switch them off)" |
| 832: `hardware_written = old.output_config_mode == 0` | remove: the device stores these by itself |
| 858: "These changes are live but not yet stored on the device..." | true for the sound only. Match macOS's result dialog when porting it |
| no restore mode | macOS `filledForRestore`: gaps take their factory state, so a slot cannot inherit from the one before. It also has `onlyPresetWiring`. Needed by the backup area |

A failed or unfinished import has a way back on macOS: `SettingsHistory.willEditDevice()` and `willEditWiring()` run
first, because the device now stores the hardware part by itself. That is an undo feature Linux lacks.

Tests: PresetDocumentTests (tone round trip and key list), ChannelLinksTests `testDocumentLinksMoveBetweenPlatforms`,
`testOldDocumentsKeepTheirPairs`, `testAFileFromBeforeLinksAndToneLeavesThemAlone`; OutputBlockTests
`testFileCarriesBothSettings`, `testRP2040FileHasNoSwitch`, `testOlderFileLeavesBothAlone`, `testFileFromAnotherBoard`.
Linux's `master_volume_is_applied_in_with_preset_mode` (1184) goes.

### 4.4 Unsaved changes (`presetdiff.rs` against MAC/PresetSnapshot.swift)

**The device decides whether anything is unsaved**: SAVE_STATE flag 0x1 (sound changed). The app's diff only words it.

| `presetdiff.rs` | Change |
|---|---|
| 142 master volume, 254-268 limiters, 271-280 decode, 370-431 all hardware lines, LG line | remove |
| - | "Channel links changed"; "Loudness treble: On → Off" |
| - | "Tone: enabled"; "Tone mode: A → B"; "Tone outputs: 0x.... → 0x...."; "Tone bass/treble/tilt: a → b" (in Quad 34 mode the bass is named by position) |
| - | "Preset options changed" when recall differs |
| - | "Inputs, outputs and pins of this preset changed" when both sides have their own wiring and it differs |
| input source line | only when the live recall has bit 0x01 |
| input channel delays | macOS skips an output's channel delay when the output's own delay line covers it; Linux already lists inputs only |

Text around it (MAC/Saving/PresetActions.swift:33-76): "The current preset has unsaved changes:" + list; "There are also
changes from before this app connected."; "The current preset has unsaved changes from before this app connected.";
"An automation changed X. Saving keeps that in the preset too."; "Save before continuing?". X comes from the offsets of
AUTOMATION-sourced PARAM_CHANGED events through `group(ofOffset:)` (names in that file).

`capture_baseline` stays for the wording. Whether to ask the user must use the flag. Tests: PresetSnapshotTests
`testInputCountsOnlyWhereThePresetRecallsIt`, `testOptionsAndOwnWiringAreListed`; SaveCoordinationTests (first six).
Linux's `diff_reports_edits_and_respects_modes` and `decode_lines_follow_output_config_mode` go.

## 5. Commands

### 5.1 Removed, with every Linux call site

| Removed | Linux call sites | Replacement |
|---|---|---|
| STORE.FACTORY_RESET 0x230 | `commands.rs:1806`, `transport.rs:1173` (test), `backup/devio.rs:391`, `backup/fake.rs:268`, `backup/service.rs:407,656`, `backup/tests_engine.rs:231` | STORE.RESET_SOUND 0x230: live sound only, stores nothing. To empty the device: STORE.ERASE 0x231, **USB only**, `u8 what` (1 presets, 2 device, 4 wireless) + u32 0x45524153, then it restarts |
| STORE.OUTPUT_CONFIG_MODE 0x220 | `commands.rs:1721`, `backup/service.rs:401`, `backup/fake.rs:297` | none; PRESET_RECALL bit 0x08 gives a preset its own wiring |
| STORE.OUTPUT_CONFIG_SAVE 0x221 | `commands.rs:1734`, `backup/service.rs:405` | none; device settings save themselves |
| ROUTE.MASTER_VOLUME_MODE 0x551 | `commands.rs:404`, `backup/service.rs:402`, `backup/fake.rs:301` | ROUTE.STARTUP_VOLUME 0x551, 5 bytes: u8 mode (0 last used, 1 fixed), f32 dB |
| ROUTE.MASTER_VOLUME_SAVE 0x552 | `commands.rs:409`, `backup/service.rs:403`, `backup/fake.rs:315` | as above |
| ROUTE.MASTER_VOLUME_SAVED 0x553 | `backup/devio.rs:515`, `backup/service.rs:143,404`, `backup/fake.rs:319` | as above |
| CS.SAVE 0xa18, CS.REVERT 0xa19 | `backup/sections.rs:523,527`, `cs.rs:831` | records save themselves; SAVE_HOLD 1, then 0 (save) or 2 (discard) |
| CS.GROUP 0xa40 | `backup/sections.rs:101,456`, `cs.rs:542,767,768` | channel masks inside each record |
| RADIO.BT_CONFIG 0xd55 | `commands.rs:586,587,1025,1972,1981`, `backup/sections.rs:230,239,313,978,1004`, `backup/service.rs:336,788`, `wifi/adoption.rs:451,464,623,670,939`, `wifi/fake/listener.rs:98,99`, `wifi/wire.rs:999`, `hwtest.rs:1538` | RADIO.WL_SOURCES 0xd49; "has Bluetooth" is `implements(RADIO.BT_AUDIO_STATUS)` |
| RADIO.AIRPLAY_CONFIG 0xd43 | `backup/sections.rs:271,310,989,990,1005` | RADIO.WL_SOURCES |

Also gone in Qt: `MasterVolumeMode` / `OutputConfigMode` users at `qt/src/DSPiBridge.cpp:1102,1297,1303,1383`,
`qt/src/DSPiBridge.h:334,366,367,391`, `qt/qml/main.qml:355,872,1281,1289`, `qt/qml/components/AppMenu.qml:26,66,69,149,150`,
`qt/qml/settings/SettingsContext.qml:149,151,157`.

### 5.2 Renumbered or resized

| Command | Beta 3 | Beta 4 | Linux call sites |
|---|---|---|---|
| CS.BINDING | 0xa20 | 0xa23, 24 B | `cs.rs:447,736`, `backup/sections.rs:86,429` |
| CS.IR_CMD | 0xa30 | 0xa34, 16 B | `cs.rs:537,756,757,940,952`, `sections.rs:97,447` |
| CS.MACRO | 0xa50 | 0xa53, GET 132 B | `cs.rs:545,797`, `sections.rs:105` |
| CS.MACRO_STEP | 0xa52 | 0xa54, 12 B | `cs.rs:788`, `sections.rs:477` |
| CS.DISPLAY_PAGE | 0xa72, 4 B | 0xa74, 24 B with a label | `cs.rs:468,816,818`, `sections.rs:118,493` |
| CS.CAPS | 52 B | 51 B | `cs.rs:500`, `sections.rs:67` |
| CS.EXT_STATUS | 24 B | 12 B | `cs.rs:440` |
| STORE.DIRECTORY | 7 B | 5 B: occupied u16, startup mode, startup slot, active slot | `preset.rs:182,272` (test reply), `backup/fake.rs:232` |
| STORE.ALL_PARAMS | 5920 B | 5692 B | `usb.rs:32` (comment), 307, 452, 469; `wifi/transport.rs:526,673,688`; `link/client/network.rs:1055,1070` (by constant) |
| RADIO.AIRPLAY_STATUS | 92 B | 156 B | `wifi/transport.rs:823,831` |
| RADIO.WIFI_COUNTRY | GET, SET | **GET only** | `backup/sections.rs:264,290,987,1010`, `wifi/adoption.rs:260,638` |

The CS record layouts belong to the control-surface audit. The old CS numbers must stay unknown (0x0A20, 30, 40, 50, 52,
72): port MACT/VendorCommandsTests `testControlSurfaceRecordRows`.

### 5.3 What no longer defers, writes flash or restarts

| Command | Flags dropped | Effect on Linux |
|---|---|---|
| SYS.DEVICE_NAME, INPUT.SOURCE_NAME | all | the change shows at once; no output restart, no wait (`commands.rs:986,1017,1041,1069,2001-2023`) |
| STORE.PRESET_NAME, STORE.STARTUP | all | same (`preset.rs:155,219`) |
| STORE.PRESET_LOAD, PRESET_DELETE | FLASH | still deferred |
| OUTPUT.LATENCY, OUTPUT.DAC_MUTE_CONFIG | FLASH | still deferred with a restart (`commands.rs:968,909,914`) |
| XPORT.UART_CONFIG, I2C_CONFIG | FLASH, RESTART | USB-only SET, deferred (`commands.rs:1098,1131`) |
| STORE.PRESET_SAVE | none | still writes flash |

`OK` means **accepted**. Up to 14 preset requests wait in order, the next answers `VC_ERR_BUSY`. While a save waits, a
bulk transfer answers `BULK_LOCKED` or `VC_ERR_BUSY`. How a client learns the outcome:

| Request | Done when |
|---|---|
| PRESET_LOAD | PRESET_LOADED, then BULK_INVALIDATED |
| RESET_SOUND | BULK_INVALIDATED, source FACTORY (4) (FW/preset_store.c:409) |
| PRESET_DELETE, PRESET_UNDO | DIRECTORY or PRESET_UNDO reads back; also BULK_INVALIDATED for the active slot |
| PRESET_SAVE | the save count in SAVE_STATE changes and pending bit 1 clears, or flag 0x20 reports a failed write |

macOS (MAC/Commands.swift ~4030-4210): read SAVE_STATE, send PRESET_SAVE, poll every 20 ms for at most 5 s. Copy: save
to the destination, mute, load the source again, restore the listening level. Undo: compare PRESET_UNDO with what the
user saw, then SET, then poll until it reads none. Load: `VC_ERR_STATE` means a damaged slot; wait 0.1 s, read the
active slot, then SAVE_STATE.

Linux: `save_preset_unlocked` (`preset.rs:54`), `copy_preset_unlocked` (:120, saves twice, which would now also replace
the undo step) and `load_preset` (:73) change to this. Lock reasons are in 7.5.

### 5.4 SAVE_* and undo, exact layouts

| Command | Layout |
|---|---|
| STORE.PRESET_UNDO 0x217 | GET 2 B: kind (0 none, 1 save, 2 delete), slot. SET zero length. `VC_ERR_STATE` when nothing |
| STORE.PRESET_RECALL 0x218 | u8 bits. Notifies PARAM_CHANGED at 5472 |
| STORE.SAVE_POLICY 0x220 | u8 mode (0 after a delay, 1 at silence), u8 seconds 1..60 |
| STORE.SAVE_STATE 0x221 | 16 B: u16 flags, u8 last result, u8 seconds left (0xFF at silence), u32 saves @4, u32 pending records @8 (bit 1 = preset list), 4 rsvd |
| STORE.SAVE_NOW 0x222 | zero length; `VC_ERR_STATE` during a hold |
| STORE.SAVE_HOLD 0x223 | u8: 1 hold (10 s, repeat every 3 s), 0 end and save, 2 discard. **An abandoned hold is a discard** |
| STORE.TEMPORARY 0x224 | GET 4 B: u16 limiter mask, u8 others (latency, LG, automation arm), u8 automatic. SET 1 keep, 2 undo |

SAVE_STATE flags: 0x001 sound changed, 0x002 device setting pending, 0x004 value pending, 0x008 waits for silence,
0x010 held, 0x020 write failed, 0x040 rolled back after a crash, 0x080 preset list rebuilt, 0x100 temporary change,
0x200 an automation changed the sound, 0x400 wiring goes to the active preset.

### 5.5 New commands in this area

INPUT.SOURCES 0x313 (GET u16 valid, u16 selectable), OUTPUT.SLOT_COUNT 0x416, OUTPUT.ENABLE 0x417 (RP2350),
SYS.LED 0x125, DYN.LOUDNESS_TREBLE 0x734, DYN.TONE_ENABLE 0x740, BASS 0x741, TREBLE 0x742, TILT 0x743, MASK 0x744,
MODE 0x745, and the LINK page:

| LINK command | Payload | Rules (FW/vendor/vc_page_link.c) |
|---|---|---|
| ENTRY 0xe10 | 24 B, index 0..11 | `VC_ERR_STATE` clash, `VC_ERR_VALUE` invalid; channels 0 clears |
| MATCH 0xe11 | u8 source channel | copies the shared settings to the others; `VC_ERR_BUSY` while a match runs |
| CHANNEL_GAIN 0xe20 | channel, f32 | moves one channel without its partners; `VC_ERR_STATE` when the link holds them identical |
| CHANNEL_DELAY 0xe21 | output, f32 | same for delay |

Ordinary writes (ROUTE.PREAMP `commands.rs:362,380`; OUTPUT_GAIN :1195; OUTPUT_MUTE :1203; OUTPUT_DELAY :1216;
CHANNEL_DELAY :439; FILTER.BAND) now move linked partners **on the device**.

**Adopting the app's old pair links** (MAC/ChannelLinks.swift:539-568, `adoptStoredPairLinks`). Once per serial after
the first read: take the stored mask and delete it; an unlinked pair removes an unnamed link of exactly those two
channels, a linked pair gets a link if neither channel has one and **their settings already match**. Linux key:
QSettings `inputLinks/<serial>` (`DSPiBridge.cpp:1800,1806`). macOS skips a serial with no stored value; do the same, or the
firmware's default link is removed for users who never chose. Test: `testAdoptingStoredPairs`.

### 5.6 Other firmware versions

| Firmware | macOS | Linux now | After |
|---|---|---|---|
| 1.1.6 and older | `.legacy`: only 0x7F and the bootloader command | `COMPAT_FIRMWARE_TOO_OLD`, update offered (`commands.rs:106-118`) | keep |
| beta 3 (V38, 5920 B) | not decoded: `fetchAllParams` wants at least 5692 B **and** version 42 (MAC/Commands.swift:3457-3480). Connected, nothing loaded, no read-only mode | beta 3 is what it accepts today | `decode_bulk` gives `UnsupportedVersion(38)`, shown as too old. Nothing to add |
| newer bulk version | as above | `TOO_NEW`, but only if the block is at least as long as ours: `decode_bulk` (`protocol.rs:376`) checks the length first, and `TooShort` is shown as **too old** (`commands.rs:166`). Today's release therefore calls a V42 board (5692 < 5920) too old | check the version byte before the length |
| other vendor protocol major | `.unsupported` | `TOO_NEW` | keep |

Nothing is read-only on either side. Linux's messages (`qt/src/DSPiBridge.cpp:751-767`) are "This DSPi runs firmware X,
which is too old for this Console. Update it to firmware Y." and "...which is newer than this Console understands. Update
the Console." They are clearer than macOS's and need no change. Banner: `qt/qml/main.qml:419-441`.
macOS's version banner (MAC/FirmwareUpdateView.swift:537-546): "This device runs firmware X; DSPi Console expects Y." and
"...which is newer than DSPi Console Y. Some of its features may not be shown."

Trap: a build made between the betas still reports beta 3 but speaks V41 or V42. Decide by the wire version, never
by `fw_beta` (Link spec 10 rule 8).

## 6. Notifications

### 6.1 Events (FW/notify.h, 8 bytes each)

| Id | Event | Payload from byte 4 | Coalesced |
|---|---|---|---|
| 0x15 | BT_AAC | AAC endpoint on, codec (0 SBC, 1 AAC, 0xFF none). Only `DSPI_BT_AAC` builds. macOS does not decode it | - |
| 0x16 | INPUT_SOURCES | u16 valid, u16 selectable. Never sent at boot | yes |
| 0x17 | CS_AUTOMATION | automation, reason (1 started, 2 tripped, 3 condition false, 4 event ended, 5 manual refused), term or 0xFF, 0 | no |
| 0x18 | SAVE_STATE | u16 flags, seconds left, last result | yes |

New source: 12 AUTOMATION, which also marks a wireless source that took the input. None of the four carries a source byte.
Ids 0x01 to 0x14 are unchanged.

### 6.2 PARAM_CHANGED offsets that behave differently

- A linked partner's value arrives with source **6 INTERNAL**, so origin 0, also after our own write. So does the
  written channel itself when a limit changed the value (FW/channel_links_apply.c:29-34).
- A delay is sent twice, at `outputs[o].delay_ms` and `delays.delay_ms[ch]`.
- Wiring fields are sent one byte at a time; a link entry as 24 bytes; the DAC mute as 16.
- After a discarded hold: name events with source INTERNAL, then BULK_INVALIDATED with source BULK_SET.

### 6.3 Linux

`notify.rs` patches the changed bytes into `encode_bulk(state)` and decodes the result, so a new offset table is
most of the work. It depends on encode and decode being exact inverses for **every** section, the new ones included:
a field that is decoded but not encoded would be undone by the next unrelated notification. Test that round trip.

| Where | Change |
|---|---|
| `notify.rs:36-52` | ids 0x15 to 0x18 |
| `notify.rs:60ff` | flags for input sources, automation, save state, AAC (bits 0-17 are used) |
| `notify.rs` `classify` | crossover: `num_input_channels + row`, so it needs the state. Curves: bypass, loudness, crosspoints, outputs, preamp, eq, crossover, **tone**. `OFF_GLOBAL..OFF_CROSSFEED` still covers bypass + loudness if the constant becomes 16 |
| `notify.rs` bounds check | `off < 16` or past 5692 refreshes, as now |
| `notify.rs` SRC_FACTORY rebaseline | RESET_SOUND: the live sound is **not** the preset now. Do not capture the baseline on source 4; read SAVE_STATE [inf] |
| 0x16 | store both masks. An event must beat a read that was already in flight (MACT/InputSourceMasksTests `testEventBeatsAnInFlightRead`) |
| 0x18 | patch flags and seconds; a full read only where the counters are needed |
| `monitor.rs:69-84` | source 12 "AUTOMATION" (10 and 11 are there) |
| `monitor.rs:122-195` | the four events |
| `monitor.rs:225-480` | every offset; new names `bypass.enabled`, `loudness.*`, `wiring.*`, `preset.recall`, `tone.*`, `links[i]`, `upmix.pN.*`, plain `decode.*` |

**Partner values during a drag.** macOS gathers them for 0.1 s, and holds trims, gains, mutes and delays until the local
drag ends, because the drag computes partners from its start values (MAC/ChannelLinks.swift:404-440; the drag mark expires
after 5 s). Linux applies each at once and emits `stateChanged`, which the rendering rules forbid per drag step. Add the
same hold. Tests: `testNotifiedLinkableValuesAreDecoded`, `testPartnerValuesWaitForTheDrag`, `testHoldingASliderStillKeepsTheDrag`.

Attribution needs no change on USB (`attribution_source`, `transport.rs:469`): unknown events give origin 0. A BLE link's
own sources are 11 and 2.

`is_non_notifying_set` (`link/hub/router.rs:131`) lists SETs that never notify, so that they do not claim another session's
event. From the page sources read, these new SETs send no attributed event and should be added [inf, only
vc_page_store/link/route/dyn/output/input were searched]: SAVE_POLICY, SAVE_NOW, SAVE_HOLD, TEMPORARY, STARTUP_VOLUME,
PRESET_SAVE, PRESET_UNDO. macOS has no such list. LINK.MATCH notifies through its partners as INTERNAL, so add it too [inf].

## 7. DSPi Link

### 7.1 Vendored files (`third_party/dspi-link`, 89811cb to 2f3b7af)

Copy `spec/`, `policy/`, `fixtures/`, `LICENSE` unmodified; update VENDORED.md. The spec version stays **1.3**.

| Fixture | Change | Linux code |
|---|---|---|
| `device/bulk_v32.bin` | now `bulk_v42.bin`, 5692 B | `link/fixture_device.rs:17,175`, `link/fixture_tests.rs:254` |
| `device/status_wvalue9.bin` | now `levels.bin`, 39 B | `fixture_device.rs:19`, `fixture_tests.rs:260` |
| `device/platform.bin` | 8 outputs, beta 3 | read through `capture.json` |
| `messages/auth_ok.json` | denied 0x0231, not 0x0230 | `fixture_tests.rs:166` |
| `messages/device_list_ok.json` | wire_version 42 | `fixture_tests.rs:175` |
| frames: platform response, param_changed, poll_status | offset 5524, 39 B | generic |

`capture.json` lost `global_preamp_db` and gained `flags`, `file`, `note`. Tests that hard-code V32/V38 blobs still pass
because they build their own (`link/hub/device.rs:377,575`, `hub/tests.rs:727,905`, `router.rs:953`); update them for clarity.

`core/src/wifi/fake/firmware/` (`ctrl_wire.c`, `ctrl_wire.h`, `radio_ram.h`) also changed in beta 4 (about 110 lines).
Copy, update SOURCE.md, and check `shim.c` against the new operations table.

### 7.2 Policy table

307 to **347** rows; macOS's copy is identical to DSPi-Link's. `link/policy.rs` reads it as is. Classes that matter:

| Command | SET class |
|---|---|
| STORE.RESET_SOUND 0x230 | **control** (FACTORY_RESET was config) |
| STORE.PRESET_UNDO; tone; loudness treble; all of LINK; CS.AUTO_ARM; RADIO.VBAN_STATUS | control |
| STORE.ERASE, PRESET_RECALL, SAVE_POLICY, SAVE_NOW, SAVE_HOLD, TEMPORARY; ROUTE.STARTUP_VOLUME; OUTPUT.SLOT_COUNT, ENABLE; SYS.LED; CS.AUTO_TRIGGER; WL_SOURCES, VBAN_NAME, BT_AAC/APTX_CONFIG | config |

So a **control** session cannot use the save hold, or change preset options, through a hub: the UI must disable them for
that role and expect DENIED.

Test edits: `policy.rs:378` (0x0230 to 0x0231), `:416` (307 to 347). Add from MACT/LinkPolicyTests
`testControlSurfaceRecordsAreConfig` and the four new role assertions.

### 7.3 Bulk SET with the device flag is config (macOS eab86e7) - MISSING

macOS `LinkPolicy.classify(request)` (MAC/Link/LinkPolicy.swift ~132-153), used by `CommandRouter.submit`. Spec 6.3:

- ALL_PARAMS: start 0. ALL_PARAMS_CHUNK: start = wValue.
- When `start <= 12 < start + payload.len()` and `payload[12 - start] & 1`, the SET is **config**.
- Otherwise the class from the table (control). Only bit 0 counts. GETs are unaffected.

Linux checks the id only: `policy.rs:219` `is_allowed`, called at `hub/router.rs:294`. So a control session could rewire a
shared V42 board. **This is a security gap as soon as a V42 board is shared.** The present release looks exposed too, if it shares a
board it cannot decode itself [inf].
Add `Policy::classify_request(&CmdRequest)` and use it in `CommandRouter::submit`. The hub chunks a whole-blob SET itself
after that check (`hub/device.rs:241-262`), so one check on the client's request is enough. `denied_ids` cannot express
this and stays as is. `poll.rs:461` is GET only. Test: LinkHubCoreTests `testBulkWriteWithTheDeviceFlagNeedsAdmin`
(whole, chunked, split header, past the header, 0xFE).

### 7.4 Coalescing repeated writes (macOS b46b922) - PARTIAL

macOS does it once, in the hub's router (MAC/Link/CommandRouter.swift:120-133, 223-275), which every link and session uses.

A write merges when: SET, payload not empty, page ROUTE, FILTER, DYN, FX or CS, or LINK.CHANNEL_GAIN / CHANNEL_DELAY,
and its registry flags have none of BULK, FLASH, RESTART, KEEPALIVE, USB_ONLY, SET_USB_ONLY, WIRED_ONLY. (With the beta 4
registry no SET on those pages has such a flag.) Key: session, command, wValue. Only the newest **waiting** write runs, in
its own place in the queue. A superseded write is answered when the newest finishes, with that status, its own tag and
`attributed_to` 0, and holds its in-flight slot until then.

| Linux path | Coalesces? |
|---|---|
| Filter bands, any link | yes, per band (`bandwriter.rs`) |
| UI drags over USB | the call is synchronous, sliders are throttled to 30 ms: nothing queues |
| Link client | yes, writes waiting for a slot (`link/client/conn.rs:501`), but for **every** SET with a payload. It would merge LINK.ENTRY, CS records or names, where macOS does not. Same key, no page filter |
| UI over Wi-Fi | **no**: `wifi/transport.rs:639` `exec_queued` goes into the engine's plain FIFO (`wifi/engine.rs:223,410`) |
| Hub router, all remote sessions | **no**: `hub/router.rs` `enqueue` |

Change: one shared predicate (say `registry::coalesces_repeats(id, payload)`), used by the router, the Wi-Fi queue and the
Link client. In the Wi-Fi path the superseded write's `done` must get the newest's status, and its writer token must be
rolled back or never recorded, or attribution drifts. `WriteSequence` retries keep working.

LINK.ENTRY order matters: macOS orders table writes so that no intermediate state clashes (`testWriteOrderNeverClashes`),
which is why it must never merge.

Tests: BLEWriteLagTests `WriteCoalescingTests` (four). Linux router tests that send the same write repeatedly to count
executions need distinct addresses, as macOS changed its own (LinkHubCoreTests); check
`repeated_writes_to_one_parameter_merge_as_the_firmware_coalesces` (`router.rs:824`).

### 7.5 Lock reasons (spec 7.7)

Removed "Saving output configuration". New: "Undoing a preset change" 5 s, "Backing up the device" 60 s and "Restoring a
backup" 60 s, both renewed between steps. "Saving to flash" is a PRESET_SAVE to the active slot. A client takes the lock
**before** a save hold and keeps it until the hold ends: a discard puts back every client's unsaved settings.
Test: LinkLockUsageTests.

### 7.6 BLE as a fourth link, and no failover from USB

| Item | macOS | Linux |
|---|---|---|
| `link: "ble"` | device object value; `isWireless` = wifi or ble (MAC/Link/HubDevice.swift:40) | parsed as `Other("ble")` (`messages.rs:99`). At least add `Ble`, so a remote board on BLE is refused `fw.install`, labelled and treated like Wi-Fi: `server/handler.rs:691`, `client/composite.rs:106,133,147,807` |
| Timeouts over BLE | command = resend budget (6 s) + 0.5; bulk 15 s | `RouterConfig` 2 s and 5 s, **also for Wi-Fi**, where macOS uses the resend budget + 0.5 s. Linux's 2 s is under its own ~2.25 s schedule |
| Poll cap | 50 requests/s over Wi-Fi, 8 over BLE | none in `hub/poll.rs`; only the byte budget. Reads may be served from telemetry |
| USB lost | a plain disconnect. "A hub must not fail over in place from USB" (spec 9.1.4) | `wifi/controller.rs:704,726` still fails over within 2 s, as beta 3 did. **Now against the spec**; remove, and port the "waiting for the last board" behaviour (LastBoardWaitTests, WiFiLinkHubTests) |
| Moving in place | allowed between Wi-Fi and BLE, and up to USB | up to USB exists (`back_on_usb`) |
| Attribution | own sources 11 and 2 on BLE | only with a BLE transport |

A control link over Bluetooth LE is a feature of its own and belongs to the wireless audit. The rest of this table does not
need it.

### 7.7 Snapshot, poll scheduler, bridge

- `hub/snapshot.rs` is byte-generic: it patches by offset and reads the size from the header. No change.
- Poll scheduler: only the BLE cap changed upstream.
- `hub/router.rs` `is_bulk` lists ids by hand and stays correct.
- Older boards: on beta 3, 0x0230 is a factory reset, now reachable by a **control** client of the new hub. The spec accepts
  this (section 10 rule 7).

### 7.8 Web page

`core/link-web` equals macOS v1.1.7-beta3. Replace from `MAC/Web`:

| Old | New |
|---|---|
| `assets/index-PaFQXaKP.js` | `assets/index-C-luAfuw.js` |
| `assets/wifi-DeENXRbx.js` | `assets/wifi-U0zp0oOn.js` |
| `assets/index-CUIl9Kty.css` | unchanged |
| `index.html` | new |

Update `link/server/web.rs:13-18` and `ORIGIN.txt` (eab86e7). The old page reads the master volume at the V38 offset and
refuses V42, so volume changes made elsewhere do not show until it is replaced.

## 8. Tests that must change or go

| File | Why |
|---|---|
| `protocol.rs` (offsets, round trip, encode coverage, image), `notify.rs`, `monitor.rs`, `presetfile.rs`, `presetdiff.rs`, `backup/*` | V38 layout |
| `link/policy.rs`, `link/fixture_tests.rs`, `link/fixture_device.rs` | 7.1, 7.2 |
| `hwtest.rs:106-125,319,452-521,1123,1303-1346,1538,1575` | must compile; `v38_rp2350.bin` is generated at :486, so a V42 image can be made there on the board |
| `core/tests-ext/link_peer.py` | not read; check for ids and sizes |

Fixtures still wanted: `testdata/macos_1.1.7.dspipreset` is a beta 3 file and is now the "older file" case. Write a beta 4 one
by hand from 4.1 or from macOS's encoder.

## 9. Not covered here

Control-surface record contents, automations, the backup file, radio adoption and BLE transport, VBAN, AirPlay and all UI.
Not read: `core/tests-ext/link_peer.py`, the ESP32 bridge spec, macOS's live tests (LiveCommandSweepTests, PresetLiveTests).

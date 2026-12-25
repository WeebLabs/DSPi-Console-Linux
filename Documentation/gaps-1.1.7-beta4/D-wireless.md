# D. Wireless: gaps from v1.1.7-beta3 to v1.1.7-beta4

Audit only, 2026-12-25. Nothing was built, run or contacted.

- macOS paths are relative to `DSPi-Console/DSPi Console/`; tests to `DSPi-Console/`. `FW` = DSPi firmware, `LINK` = DSPi-Link.
- Linux line numbers are from commit 4655139 and will drift as phases land.
- **[I]** = inferred, not read in a source. Everything else was read.
- Linux copy replaces "Mac" with "computer" (existing convention, `core/src/wifi/radio.rs`). macOS strings are quoted as they are there; where a Linux wording is needed it is given after "→".

**Status, 2026-12-25 (branch `wireless`):** W1 to W6 are built, except:

- Nothing has run on a real Bluetooth radio (§14, last three rows): the BLE link is tested against a stand-in for BlueZ and the firmware's own `ctrl_wire` code only.
- Backup and restore over Bluetooth say "Wi-Fi" in their messages (`backup/devio.rs` maps Ble to Wifi). For the backup phase.
- `RADIO.BT_AAC_CONFIG`, `BT_APTX_CONFIG` and `SYS.LED` have no UI, as on macOS (§12). Statistics names aptX, which macOS does not.
- "Open Settings" shows where the desktop's own Bluetooth page is known (`WifiController::openBluetoothSettings`), else it is hidden.
- "New Token" leaves the control switches as they are; macOS turns Wi-Fi control on with it.

## 0. Order of work

| Phase | Content | Why here |
|---|---|---|
| W1 | Registry, `BT_CONFIG` → `WL_SOURCES`, country SET removed, backup radio plan (§1, §2) | Broken on beta4 today |
| W2 | `INPUT.SOURCES`, AirPlay and VBAN sources, Wi-Fi Inputs section, Statistics (§3, §4, §6) | Needs W1 only; testable on the Pico 2 W over USB |
| W3 | USB loss is a disconnect, awaited board, sleep, auto-connect, faster discovery (§7, §8) | Rewrites the failover code BLE would otherwise be built on |
| W4 | Write coalescing, per-link timeouts, poll caps, engine tuning (§9) | Linux lacks the Wi-Fi forms too; BLE is unusable without them |
| W5 | Carrier abstraction, re-vendored `ctrl_wire`, BLE transport over BlueZ, mock (§10) | Needs W3 and W4 |
| W6 | Wireless page Bluetooth control, link status UI, slow meters, messages (§5, §11) | The country row and banner can go in W1; the rest needs W5 |

## 1. Firmware and registry changes

`FW vendor/pages/radio.def`: WIFI_COUNTRY :22, BLE_STATUS :68, WL_SOURCES :71, VBAN_STATUS :76, BT_AAC_CONFIG :100, BT_APTX_CONFIG :105. RADIO page rev 1 → 4. Full list: `registry_diff.txt`.

| Command | Id | Change | Shape |
|---|---|---|---|
| `RADIO.AIRPLAY_CONFIG` | 0x0D43 | **removed** | use WL_SOURCES |
| `RADIO.BT_CONFIG` | 0x0D55 | **removed** | use WL_SOURCES row 0 |
| `RADIO.WIFI_COUNTRY` | 0x0D22 | **GET only** | 6 B: char[2] asked, char[2] in use, flags (1 refused, XX in use; 2 write queued), 0 |
| `SYS.LED` | 0x0125 | new GET/SET | 1 B: 0 blink 1 Hz, 1 solid, 2 off |
| `INPUT.SOURCES` | 0x0313 | new GET | u16 valid mask, u16 selectable mask |
| `RADIO.BLE_STATUS` | 0x0D48 | new GET | 52 B, §10.1 |
| `RADIO.WL_SOURCES` | 0x0D49 | new GET 16 / SET 2 | below; SET_USB_ONLY, DEFERRED, FLASH |
| `RADIO.VBAN_STATUS` | 0x0D4A | new GET 134 / SET 1 | SET 1 clears counters; §6.3 |
| `RADIO.VBAN_NAME` | 0x0D4B | new GET 34 / SET 1–16 | flags (1 write queued), 0, char[16] in effect, char[16] stored; SET one NUL = no name; SET_USB_ONLY |
| `RADIO.BT_AAC_STATUS` | 0x0D58 | new GET 48 | byte 1 = configured codec, u32 bit/s @8 |
| `RADIO.BT_AAC_CONFIG` | 0x0D59 | new GET 4 / SET 1 | |
| `RADIO.BT_APTX_CONFIG` | 0x0D5A | new GET 4 / SET 1 | |
| `RADIO.BT_APTX_STATUS` | 0x0D5B | new GET 32 | byte 1 = configured codec, u32 payload bit/s @4 |
| `RADIO.AIRPLAY_STATUS` | | 92 → 156 B | §6.2 |
| `RADIO.CTRL_CONFIG` | | bits: 1 UDP, 2 BLE, 4 open. Flag 16 = BLE live | SET 4 B {bits, 0, u16 port} |
| `RADIO.CTRL_HOLDER` | | flag 16 = holder is on BLE | |
| `RADIO.TELEMETRY` | | allowed for a UDP or BLE holder; interval over BLE clamped to 250–5000 ms | |
| `RADIO.BT_AUDIO_STATUS` | | flag 64 = on while an AirPlay stream plays (AVDTP Start refused); 128 = bond write queued; byte 167 = phone RSSI i8 (0x80 none) | |
| `RADIO.WIFI_FORGET` scope 1 | | no longer touches the country; also erases the BLE address | |

Configured codec values: 0 SBC, 1 AAC, 2 aptX HD, 3 aptX, 255 none.

**WL_SOURCES GET**: byte 0 rows (3), byte 1 row size (4), byte 2 flags (1 = a radio settings write is queued), byte 3 queued bit per row, then rows (0 Bluetooth, 1 AirPlay, 2 VBAN) of:

| Byte | Bits |
|---|---|
| in effect | 1 enabled, 2 discoverable, 4 connectable, 8 auto switch |
| stored | same bits |
| caps | 1 built, 2 auto switch, 4 scan modes, 8 is an input |
| live | 1 is the input, 2 reachable, 4 playing, 8 return armed, 16 session waiting |

SET `[row, bits]`. Errors: UNSUPPORTED = not built; VALUE = bad bits; STATE = turning off the current or pending input. Parse by the row size and count in the reply; accept unknown rows.

**Source ids**: 8 AirPlay, 9 VBAN; both stereo with no name slot. Menu order: USB, S/PDIF 1–4, I2S, ADAT, Bluetooth, AirPlay, VBAN.

**Notify** `NOTIFY_EVT_INPUT_SOURCES` 0x16, 8 B, masks at bytes 4–7; never sent at boot. **Param source** `PARAM_SRC_BLE` = 11.

**Telemetry**: section layout unchanged. Only the BLE floor of 250 ms is new. Largest push 276 B, up to two parts.

**Refused over BLE**: same set as Wi-Fi (`is_refused_over_wifi`, `core/src/wifi/wire.rs:328`): `SYS.ENTER_BOOTLOADER`, USB_ONLY except ALL_PARAMS_CHUNK, SET_USB_ONLY sets, single-shot `STORE.ALL_PARAMS`, `MEAS.RTA_BANDS_ALL`.

### Conflict between the reference documents

`LINK spec/dspi_link_protocol_spec.md` 9.1.3 says BLE control stops while an AirPlay or VBAN stream plays, with BLE_STATUS bit 64. Firmware 849b339 ("BLE control stays on while a Wi-Fi stream plays", later than 7923963) reversed that and bit 64 is gone. **Follow the firmware**: BLE stays on. Treat a 0x13 disconnect as an ordinary drop either way.

## 2. Broken on beta4 firmware now

| What | Linux now | Change |
|---|---|---|
| Bluetooth input on/off, auto switch | `core/src/commands.rs:583` `fetch_bluetooth_config`, gate :1025, tests :1960; `wifi/adoption.rs:450` (bt_config, bt_live, set_bt_config); `wifi/ffi.rs:449`, :657 `dspi_radio_set_bt_config`; `wifi/fake/listener.rs:98`; `hwtest.rs:1538` | Replace with WL_SOURCES (§4). Name-slot gate becomes "BT_AUDIO_STATUS implemented" |
| Device backup, Bluetooth | `backup/service.rs:336`, :788; `backup/sections.rs:230, 239, 313, 978, 1004`; `backup/radio_plan.rs` | Rows from WL_SOURCES plus the VBAN name; an old file's Bluetooth config maps to row 0 |
| Device backup, AirPlay | `backup/sections.rs:268–310`, 989–1005 | Same, row 1 |
| Device backup, country | `backup/sections.rs:1010–1035`, `radio_plan.rs:293–298` | Drop country restore; ignore the field in old files |
| Joining a network with a country | `wifi/adoption.rs:249–260`; `radio.rs:461` `SettingCountry`, :596–693 `InvalidCountry`, :761 `COUNTRY_HELP`, :828, :906 `validate_join`, :940 `country_code`; `ffi.rs:547` `dspi_radio_join(…, country)`; `WifiController.cpp:240–246`, `.h:75`; `WiFiJoinSheet.qml:42, 49, 53, 64, 74, 403–412` | Remove the field, stage, error, argument and strings |
| Reset alert | `radio.rs:756` says it "sets the country back to automatic", no longer true | §5.4 |

macOS backup: `DeviceBackup.swift:301–328`, `DeviceBackupTransfer.swift:189–330, 711–770`. The backup area owns the file format; agree it there.

Older firmware (beta3 and before) has no WL_SOURCES. macOS does not fall back to BT_CONFIG: it shows "Firmware Update Needed" (§4.1). Do the same.

## 3. Input source masks and the source picker

macOS: `InputSourceMasks.swift`; `DSPViewModel.swift` options :1563, order :1572, masks :1580–1605, off messages :1616/:1621/:1626, selectable :1640, fetch :2474–2488, event :2492; refusal `Commands.swift:2372`.

| Layer | Linux now | Change |
|---|---|---|
| state | `state.rs:187–197`, `source_names` :251 | Add `input_sources: Option<{valid, selectable}>` |
| fetch | `commands.rs:87` fetch_all, BT part :189 | Read INPUT.SOURCES when implemented; re-read after any WL_SOURCES write lands |
| selectable | `commands.rs:1549–1565` `input_source_selectable` | Use the masks; without the command use the old capability rules |
| refused select | `commands.rs:558–577` re-reads BT config on VC_STATE | Refresh masks and post the off message for 7, 8 or 9 |
| notify | `notify.rs:35–52` events, :57–102 flags, :250–358 handling | Event 0x16, new flag bit 18, apply masks. An outstanding GET answered after an event is dropped |
| own writes | `transport.rs:466` | Add `PARAM_SRC_BLE` 11; `wifi/transport.rs:54` `OWN_SOURCES` |
| bridge | `DSPiBridge.cpp:420` `builtInSourceTitle`, :1974 `inputSources`, ~:2003 `setInputSource` (notice only for 7) | Titles "AirPlay" and "VBAN"; options = selectable plus the live source, in the order of §1 |
| QML | `Sidebar.qml:328–342` | Hide Rename for ids ≥ 8 (nameable < `INPUT_SOURCE_NAME_SLOTS` = 8) |
| other names | `StatsController.cpp:38` `inputSourceName`, `cs/CsHelper.qml:304`, `InputHeaderCard.qml:35` | Add 8 and 9 |
| preset import | macOS `PresetDocumentTransfer.swift:985` uses `masks.exists` | Same check in the preset importer |

Messages: "Bluetooth input is off. Turn it on in Settings > Inputs." / "AirPlay input is off. Turn it on in Settings > Inputs." / "VBAN input is off. Turn it on in Settings > Inputs."

## 4. Settings > Inputs

### 4.1 Bluetooth Input

macOS `WiFi/BluetoothInputSection.swift`; Linux `qt/qml/settings/BluetoothInputSection.qml`, `radio.rs` `bluetooth` module (AUTO_SWITCH_DETAIL :984, FOOTER :986, `source_skip` ~:1017, `Live` :1067), draft in `SettingsContext.qml:118`.

Keep the draft with Revert/Apply; its source becomes WL_SOURCES row 0. Auto Switch support comes from row caps bit 2, not `capsVersion ≥ 23` (`BluetoothInputSection.qml:36`).

| Element | String |
|---|---|
| No WL_SOURCES, title | "Firmware Update Needed" |
| No WL_SOURCES, detail (:44) | "Update the firmware to change Bluetooth input settings." |
| Toggle | "Enable Bluetooth Input" / "Lets Bluetooth devices play audio to this DSPi. Turn it on, then choose Bluetooth as the input source." |
| Toggle locked (:47) | "Bluetooth is the input source. Choose another source before turning this input off." |
| Status, is the input (:193) | "Input source", or "Switched here automatically" when return armed; then ", no audio yet" (pill Waiting, yellow) or ", 48.0 kHz" (pill Playing, green) |
| Status, reachable with auto switch (:206) | "Reachable while another input is selected" |
| Memory note, orange | "Inactive while the current input source or AirPlay needs its memory. Choosing Bluetooth as the source starts it." |
| Auto Switch detail (:42) | "Reachable while another input is selected. A device that starts playing takes the input, and the previous input comes back when it disconnects." |
| While queued | "Saving to the device..." |

Other strings in the section are unchanged.

### 4.2 Wi-Fi Inputs (new section)

macOS `WiFi/WiFiInputsSection.swift`, `WiFiInputs.swift` (model, pending writes), `WirelessSources.swift` (parser), `VbanStreamName.swift`; switch rows `WirelessSettingsView.swift:17–316`.

Shown only while some row other than Bluetooth is built and is an input. Linux: a new `qt/qml/settings/WiFiInputsSection.qml` (register in `resources.qrc` and `qmldir`), loaded after the Bluetooth Loader at `InputsPage.qml:489–496` under the same condition (`!bridge.isRemote`).

```
[wifi] Wi-Fi Inputs                                   (Spinner while saving)
┌──────────────────────────────────────────────────────────────┐
│ [28px tile]  AirPlay  (• Playing)                    [toggle]│
│              Play from a Mac, iPhone or iPad on this network.│
│              [lock] In use as the input, …                   │
│ ─────────────────────────────────────────────────────────────│
│ [28px tile]  VBAN     (• Listening)                  [toggle]│
│              Play from Voicemeeter and other VBAN senders.   │
│              Stream name  [ TextEntry 160 ][x]               │
└──────────────────────────────────────────────────────────────┘
┌──────────────────────────────────────────────────────────────┐
│ [swap tile]  Auto Switch                             [toggle]│
│              When on, a sender that starts playing …         │
└──────────────────────────────────────────────────────────────┘
Protocols that are on appear in the Source picker. These settings change only over USB.
```

| Part | Build |
|---|---|
| Section, cards | `SettingsSection`; standard card fill and border |
| Tile | 28 px, radius 7; on: accent at 22 %, accent icon; off: white 8 %; unavailable: 4 %. Gap 10 |
| Pill | `RadioPill` plus a new optional 6 px dot |
| Toggle | `ToggleSwitch`; writes at once, no draft. Off while locked, read only or pending |
| Name field | `TextEntry`, 160 wide, printable ASCII, max 16; clear button only when not empty |
| Icons to add | `airplay`, `vban` in `Icon.qml` `shapes` plus SVGs; `swap`, `lock`, `warning`, `wifi` exist |

| Row | Description | Word when reachable |
|---|---|---|
| AirPlay | "Play from a Mac, iPhone or iPad on this network." (a product name: keep "Mac") | "Advertised" |
| VBAN | "Play from Voicemeeter and other VBAN senders." | "Listening" |
| unknown row N | "Wireless source N" / "A network audio input this Console does not know yet." | "Reachable" |

Status, first match wins (`WiFiInputs.swift:106–118`); none while the row is unavailable or off:

| When | Pill | Tint | Detail |
|---|---|---|---|
| session waiting | Switching | pending (yellow) | "A stream is waiting for the input" |
| is the input, playing | Playing | green | "Switched here automatically" if return armed, else none |
| is the input, not playing | Waiting | yellow | "Switched here automatically" if return armed, else "No audio yet" |
| reachable | the word above | green | none |
| auto switch on | Inactive | orange | "Not reachable on the network now" |
| otherwise | Standby | grey | "{word} only while it is the input" |

| Other text | String |
|---|---|
| Locked note, lock icon | "In use as the input", then ", " and the detail |
| Locked tooltip | "{name} is the input source. Choose another source before turning {name} off." |
| Row not built | dimmed, no toggle, trailing "Not in this firmware" or "Not available on this device"; description moves to the tooltip |
| Name label, tooltip, clear tooltip | "Stream name"; "Up to 16 letters, digits or symbols"; "Remove the stream name" |
| Name note | "Auto Switch takes the input only for a stream with this name. Once VBAN is the input, any stream plays." |
| Auto Switch on, no name (orange) | "Auto Switch is on, but with no stream name it never switches to VBAN." |
| Auto Switch card | "Auto Switch" / "When on, a sender that starts playing takes the input until it stops. When off, a protocol is reachable only while it is the input." / "Applies to AirPlay and VBAN." |
| Auto Switch mixed | "On for X, off for Y. Changing it sets them all." |
| Footer | "Protocols that are on appear in the Source picker." + " " + "These settings change only over USB." Under the Auto Switch card, else under the list |
| Refusals, orange with `warning` (:281) | "This firmware does not include {name}." / "This firmware does not accept that {name} setting." / "This firmware does not include VBAN." |

**Write model** (d1f51a9's message mentions the save bar; HEAD writes directly):

1. Each write takes a sequence number and shows its wanted value at once.
2. Only a read queued after the write may settle it.
3. While the reply says queued, re-read every 0.25 s, at most 24 times.
4. A refusal puts the old value back and shows its text under the row.
5. Enable keeps the row's auto-switch bit, masked to what its caps allow.
6. The Auto Switch card writes every built row not already at the wanted value.
7. After a write lands, refresh INPUT.SOURCES.

**Core**: new `core/src/wifi/sources.rs` (parser, set payloads, status rules, strings in the `radio.rs` copy style, pending model) with JSON out. **FFI**: replace `dspi_radio_set_bt_config` with `dspi_radio_set_source(row, bits)` and `dspi_radio_set_vban_name(name)`; the snapshot gains `sources` and `vban_name`. **Bridge**: `WifiController` properties and two invokables; no `stateChanged` on the re-reads, only `WifiController`'s own signal when the JSON changes.

## 5. Settings > Wireless

macOS `WiFi/WirelessSettingsView.swift`; Linux `qt/qml/settings/pages/WirelessPage.qml` (read only :22, banner :118, over-Wi-Fi state :143), copy in `radio.rs:712–806`.

### 5.1 Layout

1. Banner, when not on local USB.
2. **Wi-Fi Network**: Network (SSID, "Choose..." or "Change..."), Address, **Country** (new), Join This Network.
3. **Wireless Control** (stays "Wi-Fi Control" when the firmware has no BLE_STATUS): Enable Wi-Fi Control with pill; **Enable Bluetooth Control** with pill and an optional line about this computer's Bluetooth; open-mode row and Access Token row when either control is on; Port row only when Wi-Fi control is on; errors.
4. "Saved to the device", Reset, footer.

### 5.2 Country (read only, W1)

macOS :598–611, :794–798. A `SettingsRow` with a `flag` icon (new shape and SVG), value on the right: "{Name} (DE)" or "Worldwide (XX)".

| State | Caption |
|---|---|
| normal | "Built into the firmware. Sets the channels the radio may use." |
| refused (flag 1), orange | "The radio refused the firmware's country, so it uses worldwide channels only. Networks on some channels may not be found." |

`Country` decode at `radio.rs:253–270` needs the 6-byte form. The name comes from the region code; Qt 5 has no direct ISO-code lookup, so use a small table in core **[I]**.

### 5.3 Bluetooth control (W6)

| Element | String |
|---|---|
| Row (:700) | "Enable Bluetooth Control" / "Lets this Mac control the device over Bluetooth when USB and Wi-Fi are out of reach." → "Lets this computer control …" |
| Pill | "Active" (flag 16), "Inactive", "Disabled" |
| Wi-Fi control on, not joined | "Inactive until the device joins a network." |
| Host off (:916) | "Bluetooth is off on this Mac." → "… on this computer." |
| Host refused | "Console is not allowed to use Bluetooth on this Mac." → "… on this computer." |
| Host has none | "This Mac has no Bluetooth LE. Console uses USB and Wi-Fi." → "This computer has no Bluetooth LE. …" |
| Link for off and refused | "Open Settings" (owner decision, §14) |
| Unsupported error | "This device's firmware does not offer Bluetooth control." |

Open-mode row (:531, :715); the first form's strings exist on Linux:

| Controls on | Title | Detail | Alert title |
|---|---|---|---|
| Wi-Fi | "Allow Any Console on This Network" | existing | existing |
| Bluetooth | "Allow Any Console Over Bluetooth" | "No access token is needed, so anything in Bluetooth range can control this DSPi." | "Allow any Console over Bluetooth?" |
| both | "Allow Any Console Over Wi-Fi or Bluetooth" | "No access token is needed, so anything on this network or in Bluetooth range can control this DSPi." | "Allow any Console over Wi-Fi or Bluetooth?" |

Alert text: "Any Mac or app in Bluetooth range can then control this DSPi without an access token." or "Any Mac or app on this network or in Bluetooth range can then control this DSPi without an access token." followed by " Only one can control it at a time, and any of them can take control from another.\n\nTurn this off to require the access token again." ("Mac" → "computer").

**Enable flow** (`WiFi/WiFiAdoption.swift:447`, :608–643; port into `wifi/adoption.rs`):

1. Read the snapshot. No BLE_STATUS: the unsupported error.
2. Open mode off and no token here: if another computer set one, ask the existing replace question; else make a token, **store it first**, write CTRL_TOKEN (restore the old copy on failure), wait for the write.
3. Read CTRL_CONFIG, write bits | 2 with the stored port, retrying VC_ERR_BUSY; wait for the write.
4. Poll until flag 16.
5. Record `controlOn` and `openMode` for the serial, and the address from BLE_STATUS (Linux addition, §10.4).

Disable: bits & ~2, wait, update the record. The device drops its central at once. Regenerating a token and enabling Wi-Fi control must keep the BLE and open bits (macOS :660 does).

Snapshot (`radio.rs:520`) gains `ble_supported`, `ble_enabled`, `ble_live`, `ble_address`, `country`. `ControlConfig` (:188) gains `ble_live`.

### 5.4 Banners, reset, footer

| Where | String |
|---|---|
| Banner, over Wi-Fi (exists) | "Connect the device over USB to change wireless settings. Changes made over Wi-Fi could cut off the connection they travel on." |
| Banner, over Bluetooth | "Connect the device over USB to change wireless settings. Changes made over Bluetooth could cut off the connection they travel on." |
| Banner, otherwise not on USB | "Connect the device over USB to change its wireless settings." |
| Reset caption, no BLE | "Removes the network, turns off Wi-Fi control and the Bluetooth input, and forgets every Bluetooth pairing." (already so on Linux, `radio.rs:743`) |
| Reset caption, with BLE | "Removes the network, the access token and every Bluetooth pairing, and turns off Wi-Fi control, Bluetooth control and the Bluetooth input." |
| Reset alert | "Reset wireless settings?" with action "Reset" |
| Alert text, no BLE | "This removes the stored Wi-Fi network, turns off Wi-Fi control and the Bluetooth input, and forgets every Bluetooth pairing.\n\nThis Mac can no longer reach this DSPi over Wi-Fi until Wi-Fi control is turned on again over USB. Each Bluetooth device must also forget this DSPi in its own Bluetooth settings before it can pair again." |
| Alert text, with BLE | "This removes the stored Wi-Fi network, the access token and every Bluetooth pairing, and turns off Wi-Fi control, Bluetooth control and the Bluetooth input.\n\nThis Mac can no longer reach this DSPi over Wi-Fi or Bluetooth until control is turned on again over USB. Once it is, any Console is allowed until the access token is required again. Each device that was paired must also forget this DSPi in its own Bluetooth settings before it can pair again." |
| Footer, with BLE | "Wireless settings change only over USB. Over Wi-Fi or Bluetooth this page is read-only, so a setting can never cut off the link it travels on." |

A full reset also removes the token, the Wi-Fi record and the BLE record as soon as the device accepts it (`WiFiAdoption.swift` `confirmReset`): the reset erases the BLE address.

Settings search keywords (`SettingsWindow.qml:82`): add "ble country region". `readOnly` must cover BLE (`bridge.onWireless`, §11).

## 6. Statistics

macOS `WirelessStats.swift`, `StatsView.swift` (fetch :449, clear :480, sections :880–893, Bluetooth :1059, AirPlay :1080), `VbanStatsSection` `WirelessStats.swift:310`. Linux has none of these sections: `StatsController.cpp` `readSlow` :165–190, `applySlow`, remote path :136; `StatsWindow.qml` components `SectionLabel` :74, `InfoRow` :85, `StateRow` :110, `CounterRow` :126; insert after the I2S slave section (:555–567).

Each section shows only while its source is the input. Read on the slow tick and only while the window is visible. Put the parsers in `core/src/stats.rs`.

### 6.1 BLUETOOTH INPUT

BT_AUDIO_STATUS (256 B) and BT_AAC_STATUS when implemented.

| Row | Source | Format |
|---|---|---|
| Playout, state dot | u8@168; connected b0&8; streaming b0&0x20 | 0 Idle, 1 Filling, 2 Playing, 3 Underrun, 4 Refilling; "No Phone" when not connected. Green 2, orange 1 and 4, red 3, else grey |
| Codec | AAC when a[1]==1, bit/s u32 a@8; else bitpool b[23] (if streaming or b[18]≠0) | "AAC n kbit/s", "SBC, bitpool n" |
| Phone Signal | i8@167, 0x80 none | "n dBm" |
| Buffer | fill u16@180 (0.1 ms), depth u16@178 | "%.1f / %u ms" |
| Lowest Fill | u16@172 | "n frames" |
| Underruns | u32@184, ms u32@188 | "n (m ms)", orange when > 0 |
| Late Frames Dropped, Sequence Gaps, Bad Frames | u32@192, @40, @212 | count |
| Longest Arrival Gap | u32@52 µs | "%.1f ms" |
| Clock Trim | i32@216 / 100 | "%+.2f ppm" |
| Decode CPU | u16@220, 0.1 % | "%.1f%%" |

### 6.2 AIRPLAY INPUT

AIRPLAY_STATUS (156 B; tolerate 92), AIRPLAY_STREAM session 0 (240 B), WIFI_STATUS.

| Row | Source | Format |
|---|---|---|
| Session | status b1 | Idle, Connected, Announced, Set Up, Streaming |
| Sender | status b4..7 | IPv4 |
| Playout | status u8@93 | Idle, Timing, Running, Resyncing, Prefilling |
| Latency | stream u16@6 | "n ms" |
| Buffer | stream ring packets u16@14 × 352/44.1 ms | "%.0f ms" |
| Underruns | stream counters (u32 from @72, count u16@2), index 4 | count, orange when > 0 |
| Missed Audio | counter 3 (packets) × 352/44.1 ms | "%.0f ms", orange when > 0 |
| Resends | index 12 and 13 | "x of y" |
| Longest Arrival Gap, Worst Lateness | status u32@24, @40 µs | "%.1f ms" |
| Sender Clock | stream i32@28 / 100 | "%+.2f ppm" |
| Wi-Fi Signal | joined w[0]==3; i8 w[4] | "n dBm (Good)" ≥ −60, "(Fair)" ≥ −72, "(Weak)" |
| Wi-Fi Channel, Wi-Fi Drops | w[5] ("-" when 0), u16 w@16 | number |

### 6.3 VBAN INPUT

VBAN_STATUS (134 B) and WIFI_STATUS. Unless flag 4 is set only byte 0 is valid.

b0 flags: 1 on, 2 auto, 4 is the input, 8 locked, 16 live, 32 settling. b1 playout, b2 channels, b4..7 IP, u16@8 port, u16@10 samples per packet, 12..27 name, u32@28 rate, u16@32 latency, u16@34 most, u32@36 ring, u32@40 fill, ten u32 from @44 (packets, bytes, lost, late, reordered, duplicates, foreign, refused, bad, past ring), u32@84 longest gap µs, u16[6]@88 histogram, u32@100 underruns, @104 silent frames, @108 resyncs, @112 skipped, i32@116 trim/100, @120 depth error, u16@124 windows, u16@126 streams, u32@128 since (FFFFFFFF none).

| Row | Format | Tooltip |
|---|---|---|
| Stream, state dot | "Not the input", "No Stream", "Settling", "Playing", or the playout state; grey, yellow, green, orange | |
| Stream Name; Sender | text; "ip:port" | |
| Format; Packet Size | "48.0 kHz, 2 ch"; "n frames" | |
| Playout; Latency; Buffer | state; "%d ms, most %d"; ms | |
| Underruns; Lost Packets; Late Packets; Reordered | "n (m ms)"; counts | |
| Ignored Packets | sum | "Duplicates a, other senders b, wrong format c, malformed d" |
| Longest Arrival Gap | ms, or "Settling" | "Measured from 5 s after each stream starts" |
| Resyncs | count | "Times playback was placed in the buffer. Each stream start counts 2." |
| Clock Trim; Wi-Fi Signal, Channel, Drops | as 6.2 | |

Section header button "Clear Counters" (small `AppButton`; SET 1), tooltip "Set every VBAN counter back to zero". When not the input: "Counters show while VBAN is the input source."

## 7. Losing USB is a disconnect; the awaited board

macOS 9e57a71. **The Linux failover from USB to Wi-Fi must go.** An unplugged board disconnects. In-place moves that remain: Wi-Fi ↔ BLE for the same board, and up to USB when the same board appears there.

macOS `Link/LinkHub.swift`: expectReturn :1610, endWait :1617, sleep/wake :1624–1630, reviewUSBWait :1634, usbDeviceReady :1358, upgradeToWiFi :1206; `USBDevice.swift:644` stopWaiting; `WiFi/DeviceLinkStatus.swift:19–21`; `Link/CompositeTransport.swift` selectDevice (endWait on a remote pick), autoSelectRemoteIfIdle :357 (blocked while waiting).

| Rule | Detail |
|---|---|
| Unexpected loss | Switch to another listed USB board, else clear the selection at once |
| Expected loss | `expectReturn` on an ENTER_BOOTLOADER SET from any session, the legacy bootloader request, a firmware install, and system sleep |
| How long | 15 s; for sleep until wake, then 15 s; for an install while it is active |
| While waiting | The board stays listed and selected; nothing is auto-picked over USB, wireless or a hub |
| Ends on | The board's return, a deliberate pick of anything, or the timeout (then as an unexpected loss) |

| Linux now | Change |
|---|---|
| `wifi/controller.rs`: notices :47–49, `usb_changed` :680, `back_on_usb` :713, `start_failover` :730, `failover_worker` :759, `Failover` state, `share_state` :996 | Delete the USB → Wi-Fi failover; keep `back_on_usb`; add awaited-board state |
| `controller.rs` tests :1319–1400, :1461, :1592 | Rewrite to the new rule |
| `link/usb_device.rs` `set_target` :518–595 (`FailingOver` ~:563) | Remove `FailingOver`; a loss goes NO_DEVICE with 60 s offline retention, RESYNC reason 1 on return (`LINK` 9.1.4) |
| `device.rs:394` `poll_changes` | Keeps `selected_serial` for reconnecting; add the "stop waiting" step |
| `DSPiBridge.cpp` hotplug :207–252 (`m_failoverPending`), `dropSelection` :255 | Remove the pending-failover branch; drop at once unless awaited |
| `commands.rs:1817` `enter_bootloader`, `FirmwareUpdater.cpp` | Call `expect_return` first |
| No sleep listener anywhere | Subscribe to logind `Manager.PrepareForSleep` on the system bus; pattern in `link/service.rs:650–690` |

| Notice or message | String |
|---|---|
| Notices | "Wi-Fi lost. Continuing over Bluetooth." / "Back on Wi-Fi." / "Back on USB." |
| Could not connect | "Could not reach the device over Wi-Fi." / "Could not reach the device over Bluetooth." |
| Lost | "Lost contact with the device over Wi-Fi." / "Lost contact with the device over Bluetooth." |
| Taken | "Disconnected from {name} because {who} took control." |
| In use | "{name} is in use by {who}." |
| Take Control tooltip | "Disconnects {holder, or the other controller} and controls this DSPi from this computer." |
| Hub client, `NetworkTransport.swift:442` | "{hub} was disconnected because {who} took control of this DSPi." / "{hub} cannot reach this DSPi: it is in use by {who}." |

## 8. Auto-connect and discovery

macOS c04cbb0: `LinkHub.swift` autoConnectIfIdle :1113, conditions ~:1165; last attached key :194. Linux connects to a Wi-Fi device only when a person picks it.

| Rule | Value |
|---|---|
| Trigger | A DISCOVER answer at most 3 s old, or a BLE sighting |
| Blocked while | Anything is attached or being connected; any USB board is present; a person picked a remote device; a firmware install runs; a board is awaited (unless it is that board) |
| Skipped boards | Held by another controller; refused this computer; open mode, unless it was the last attached |
| Order | Last attached, then adopted, then by serial |
| Failure | Silent; 15 s cooldown for that board. Others wait for the last attached board through its cooldown until it misses 3 times in a row |

Core: persist the last attached serial next to the Wi-Fi records; add `auto_connect_if_idle` to `controller.rs`; have `auto_select_remote_if_idle` (`composite.rs:743`) also check for an awaited board. Wireless and hub auto-select must not race: use the one lock that `autoselecting` uses **[I]**.

| Discovery | macOS | Linux now |
|---|---|---|
| Round interval | 1 s while nothing is attached and no USB board, else 5 s | 5 s (`discovery.rs:361–373`) |
| Listen | ≤ 0.8 s; each reply listed as it arrives | 1 s; reported after the round (:411) |
| New or changed Bonjour advert | Runs a round now; queued if one is running | not a trigger |
| Expiry | Missed rounds and at least 10 s | missed rounds only (:238) |
| Connect window | 2 s | not checked; see tuning at `controller.rs:73–90` |

`WifiController::updateDiscovery` (~:165) runs discovery only when a record exists or hubs are looked for; keep that gate.

## 9. Coalescing, timeouts and poll caps

### 9.1 Write coalescing

macOS `Link/CommandRouter.swift`: coalescesRepeats :124, pages :131 (ROUTE, FILTER, DYN, FX, CS), link commands :133 (LINK.CHANNEL_GAIN, CHANNEL_DELAY), submit :223–253, log :552.

- A queued, unsent SET is replaced by a newer one with the same session, command and wValue.
- Never merged: an empty payload, or flags bulk, flash, restart, keepalive, USB only, SET USB only, wired only.
- Every write is answered once. A superseded one is held and answered with the newest one's status; it is attributed to nobody and still counts against the in-flight cap.
- Log every 5 s on wireless links: writes, superseded, greatest depth, requests, mean and greatest round trip.

Linux has two paths into a wireless device and both need it: the hub's router (`link/hub/router.rs:359`, an mpsc queue) and the local UI, which bypasses the router through `WifiTransport::exec_queued` (`wifi/transport.rs:639`). Coalescing in the engine's `queue` (`wifi/engine.rs:395` `submit`) would cover both; the session must then travel in `Submit` **[I]**. `link/client/conn.rs:501` already does this towards a remote hub and is a model for held completions.

### 9.2 Timeouts and caps

| | macOS | Linux now |
|---|---|---|
| Command timeout USB / Wi-Fi / BLE | 2 s / 2.75 s / 6.5 s | 2 s for all (`router.rs:72–88`) |
| Bulk timeout, else / BLE | 5 s / 15 s | 5 s |
| Hub poll requests per second, Wi-Fi / BLE | 50 / 8 (`PollScheduler.swift:135`) | no cap (`poll.rs:64`) |

Note: `LinkPolicy.classify` also treats a bulk SET with the device flag (header byte 12 bit 0) as a config write; the Link area owns that.

### 9.3 Engine tuning to add (`wifi/engine.rs:29–80`)

| Field | Wi-Fi | BLE | Purpose |
|---|---|---|---|
| single_flight | false | true | Commands and polls share one slot |
| chunk_size | 512 | 256 | `read_bulk`, `write_bulk` |
| poll_floor | none | 0.25 s | Least time between polls |
| poll_hold_after_reliable | none | 0.01 s | Lets the next command go first |
| resend | existing | 1, 2, 3 s, same sequence | |
| poll_deadline | existing | 0.5 s | |
| telemetry_interval | existing | 0.25 s | |
| degraded / offline / reclaim after | existing | 4.5 / 8 / 3.5 s | |
| bye_wait | existing | 0.5 s | |

Also: keepalive HELLO only after a quiet interval (Linux sends one every 3 s whatever the traffic); `write_bulk` restarts on VC_STATE, at most twice, as `read_bulk` does; a bulk read advances by the length received.

## 10. Control over Bluetooth LE

### 10.1 The device side (`FW` ble_control_spec.md)

| Item | Value |
|---|---|
| Default | Off. Turned on over USB with CTRL_CONFIG; advertises about 0.25 s later. Independent of Wi-Fi |
| Service | `dcdd934e-90a2-4b1b-acfe-65cb2a3eb724` |
| Command characteristic | `dcdd934f-90a2-4b1b-acfe-65cb2a3eb724`, Write and Write Without Response |
| Reply characteristic | `dcdd9350-90a2-4b1b-acfe-65cb2a3eb724`, Notify; CCCD `01 00`, needed on every connection |
| GATT caching | No Service Changed, no database hash |
| Advertising | ADV_IND every 152.5 ms (1022.5 ms during A2DP); 21 B: flags 06 and the complete 128-bit UUID. Name (≤ 29 B) only in the scan response |
| Address | Random static; kept until WIFI_FORGET scope 1 |
| Connections | One central; no advertising meanwhile; a second is dropped with 0x13 |
| MTU | Server 247; the device never starts the exchange. A value is ≤ MTU − 3. No long or prepared writes |
| Security | No pairing, bonding or encryption; SMP is refused (0x05). Same 8-byte token as Wi-Fi, in clear. Open mode shared with Wi-Fi |

**Framing.** The payload is the same packet as over UDP. Each fragment has one header byte: 0x80 first, 0x40 last, low 6 bits index modulo 64. Data per fragment ≤ MTU − 4 (243 at 247, 19 at 23). Largest message 276 B (SET payload ≤ 256; a GET reply above 268 is cut without notice). A first fragment discards a partial message; an index gap discards it.

Example, SYS.PLATFORM GET at MTU 247:
`C0 A5 02 01 00 00 00 00 00 00 00 00 00 20 00 00 00 00 01 07 00` → `C0 A5 82 01 00 00 00 07 00 00 01 17 04 01 07 03`.
At MTU 23 a HELLO takes 3 writes and a DISCOVER reply 6 notifications.

**Timing.** One request in flight. Round trip about 60 ms (p99 90). Partial request dropped after 2 s; idle disconnect 30 s; holder lapses after 10 s; a disconnect frees the holder at once. A HELLO with the same client id on another transport takes over without a prompt. A chunked transfer's session lapses after 500 ms, then VC_ERR_STATE: start again. The V42 bulk block (5692 B) takes about 1.4 s.

**BLE_STATUS** (52 B): flags (1 on, 2 host up, 4 advertising, 8 central connected, 16 notifications on, 32 address stored, 64 holder on BLE, 128 advertising halted: turn BLE off and on), steps, message state, packets free, own address[6] (bytes 4–9, MSB first), central address[6], type, buffers, MTU, data length, ACL size, counter count 13, counters.

**Recognising a board**: by its address, or by DISCOVER (packet type 0x10; needs no token and claims nothing): 97 B, serial at 48, holder 64–96, byte 64 bit 2 = the holder is on BLE.

**Not tested by the firmware project**: Linux centrals, RP2350, any MTU but 247, BLE beside A2DP or VBAN. The attached Pico 2 W is an RP2350.

### 10.2 macOS structure to mirror

| File | Role | Linux home |
|---|---|---|
| `BLE/BLEFraming.swift` :14, :42, :59 | UUIDs, fragments, reassembly | `core/src/wifi/ble/framing.rs` |
| `BLE/BLECentral.swift` :19–100 | Radio state, sightings, traits | `ble/central.rs` (traits) |
| `BLECentral.swift` :202–340 | CoreBluetooth connection | `ble/bluez.rs` |
| `BLE/BLECarrier.swift` :14 | Carrier over a connection | `ble/carrier.rs` |
| `BLE/BLEDeviceRecords.swift` :15–84 | Tuning, records | `ble/records.rs`, JSON next to the Wi-Fi records |
| `BLE/BLELinkCoordinator.swift` :15 | Scan rounds, identify, paths | `ble/coordinator.rs` |
| `BLE/BLEDeviceLinks.swift` :22, :43 | DISCOVER over BLE | in `coordinator.rs` |
| `BLE/BluetoothControl.swift` :15 | When Bluetooth runs at all | in `coordinator.rs` |
| `WiFi/ControlCarrier.swift` :24, :37 | `open`, `send`, `sendFinal`, `close` | trait in `wifi/link.rs`; `UdpLink` (:55, `open_with` :84, `rebind` :298) becomes the UDP one |
| `WiFi/UDPControlLink.swift` :336, :384, :491, :501 | Pumps, carrierOpened, carrierLost | `wifi/engine.rs` |

**Connection states**: connect → discover the service by UUID → characteristics → notifications on → ready with the fragment size. Whole sequence 8 s, attempt window 10 s. Events carry an attempt number; late ones are ignored. A lost connection fails every pending request with NO_DEVICE and goes offline at once, without waiting for liveness. A message over 276 B is dropped. BYE: the last fragment goes with response, then disconnect.

**Coordinator**

| Rule | Value |
|---|---|
| Bluetooth is touched only if | some record has `controlOn`; until then there is no scan and no BlueZ call beyond the settings line |
| Scan rounds | 6 s on, 9 s off; none while a BLE path is live |
| Sighting is fresh for | 20 s |
| Unknown advertiser | one at a time, strongest first: connect, DISCOVER, disconnect; retry after 120 s |
| Path exists when | `controlOn`, known address, and a token here or open mode |
| Advertising seen | sets `controlOn` whatever the record said |
| After a USB attach | 1 s later read CTRL_CONFIG; update `controlOn`, `openMode` |

**Choosing a link** (`LinkHub.swift` :1063–1335): USB, then Wi-Fi if it answers, then BLE. BLE → Wi-Fi: when Wi-Fi answers, stop BLE's keepalive first (its HELLO would take the holder back), connect Wi-Fi, then release BLE; on failure stay on BLE for the 15 s auto-connect cooldown. Wi-Fi → BLE: on a drop, connect BLE and show the notice. The slot, session and generation stay.

### 10.3 BlueZ backend

Built in `core/src/ble/bluez.rs`. Checked against BlueZ's own documentation (`doc/org.bluez.*.rst`) and source (`src/adapter.c`, `device.c`, `gatt-client.c`, `main.c`, `error.h`, master); what is still **[I]** says so. No real radio has run it yet.

**D-Bus dependency: none to add.** `zbus = "5"` (tokio) is in `core/Cargo.toml` and used on the system bus in `link/client/dnssd_browse.rs:148–260` (connect with a 3 s timeout, match rules, message streams), `link/dnssd.rs:264–330`, `link/service.rs:650–690` and `wifi/secret.rs:60–110` (name owned or activatable). The Qt side uses no QtDBus; keep it in Rust.

| Step | BlueZ call |
|---|---|
| Presence | `org.bluez` owned (`NameOwnerChanged`; every call carries NO_AUTO_START, so bluetoothd is never started); `ObjectManager.GetManagedObjects` on `/`; an `Adapter1` |
| Radio state | no bus, service or adapter → unsupported; `Powered` false → off; D-Bus AccessDenied → unauthorized |
| Scan | `Adapter1.SetDiscoveryFilter{UUIDs, Transport: "le", RSSI: -127}`, `StartDiscovery`. An `RSSI` filter turns off BlueZ's signal-change threshold. A sighting is a device with our UUID whose `RSSI` was just set (`InterfacesAdded` or `PropertiesChanged`); an object without `RSSI` is only remembered |
| Stop | `StopDiscovery` ends only this client's session; the last one clears every `RSSI`. One session per client: a second `StartDiscovery` is `InProgress` |
| Connect | `Device1.Connect`, answered once the link is up, before the services are read; then wait for `ServicesResolved`. `Disconnect` cancels a pending `Connect` |
| Find | `GattCharacteristic1` objects under the device, by `UUID` |
| Receive | `AcquireNotify` → SOCK_SEQPACKET fd and MTU, one packet per notification, closed on disconnect; fall back to `StartNotify` and `Value` changes |
| Send | `WriteValue` with `type: "command"` (answered when queued; its length is **not** checked, so keep to MTU − 3); the last BYE fragment with `type: "request"` (answered when the device has it) |
| Close | `Device1.Disconnect` |

| Trap | Handling |
|---|---|
| Discovery filters merge across clients | Our UUID is checked on every sighting |
| No connect by address without a `Device1` object; temporary devices go after `TemporaryTimeout` (default 30 s) | Scan until it appears, then connect at once. After a first connection the object stays |
| LE connect failures are all `org.bluez.Error.Failed` with a text (`le-connection-abort-by-local`, `le-connection-timeout`, …) | Tried again every 300 ms until 8 s are up |
| GATT cache is on by default (`[GATT] Cache = always`), also for unpaired devices | Characteristics missing, subscribing refused, or `le-connection-key-missing`: `Adapter1.RemoveDevice`, rescan, one retry. Only for the DSPi being connected to |
| Pairing | Never call `Pair`, never set `Trusted`, register no agent. `Connect` does not pair |
| Adapter off | Never set `Powered`; show the line in §5.3 |
| Connection interval is the central's choice (BlueZ's documentation gives no default; the kernel sets it) | The round trip may exceed 60 ms; measure on hardware before keeping 250 ms telemetry |
| Several adapters | The first powered one; adapters coming and going are followed |
| `WriteValue` per fragment is a D-Bus round trip | Two fragments at most at MTU 247. `AcquireWrite` would make `WriteValue` fail (`NotPermitted`), BYE included |

**Permission**: Linux normally shows no prompt; bluetoothd's D-Bus policy decides **[I]**. A sandboxed package (Flatpak) would need `--system-talk-name=org.bluez`; none is shipped.

### 10.4 Simpler than macOS

macOS cannot see addresses, so it stores a peripheral id and identifies every advertiser with DISCOVER. Linux can store the address from BLE_STATUS while on USB and match advertisements directly. Keep the DISCOVER path for boards first met over the air in open mode, or adopted elsewhere.

### 10.5 Tests without a radio

1. **Fake central** (in memory) behind the `BleCentral` trait: coordinator, link choice and engine tests with a fake clock.
2. **Fake device**: re-vendor `ctrl_wire.c`, `ctrl_wire.h` and `radio_ram.h` into `core/src/wifi/fake/firmware/` (see `SOURCE.md`; `shim.c` is ours; built by `core/build.rs:143–165`). New API: `ctrl_wire_config_ble`, `ctrl_wire_drop_xport`, `ctrl_wire_poll2(w, udp_ops, uctx, ble_ops, bctx)`; ops gain `tx_track(ctx, mark)` returning LOST, BUSY or SENT; address 0:0 means BLE. The shim needs a BLE port that fragments.
3. **Mock BlueZ** (built: `core/src/ble/mock_bluez.rs`, raw method calls rather than an `ObjectServer`; the fake device runs the firmware's own `bt_le.c` and `bt_gatt.c`): start a private `dbus-daemon` with its own config and socket in a temp directory; serve `org.bluez` with a zbus `ObjectServer` (ObjectManager, Adapter1, Device1, GattService1, GattCharacteristic1) backed by the fake device. `bluez.rs` takes the bus address as a parameter; an environment variable such as `DSPI_BLUEZ_BUS` lets the whole app use it. Tests must never open the system bus; skip with a printed reason when `dbus-daemon` is missing.
4. Mock cases: adapter off, no adapter, AccessDenied, device vanishing before Connect, `ServicesResolved` never arriving, missing characteristics once, MTU 23, a drop mid-message, notifications after a disconnect.
5. **Hardware**: `FW tools/radio/ble_ctrl.py` (bleak, which uses BlueZ) is an independent check of the board and adapter before blaming our code. Then the manual list in macOS `Documentation/ble_control_manual_test.md` items 20–33.

### 10.6 Packaging

| File | Change |
|---|---|
| `qt/CMakeLists.txt:165` Debian Recommends | add `bluez` |
| `qt/CMakeLists.txt:178` RPM Recommends | add `bluez` |
| `packaging/arch/PKGBUILD:14` optdepends | `'bluez: control over Bluetooth LE'`; regenerate `.SRCINFO` |
| Descriptions saying "over USB or Wi-Fi": `qt/CMakeLists.txt:150`, `metainfo.xml:16` | "over USB, Wi-Fi or Bluetooth" |
| AppImage | nothing to bundle; uses the host's system bus **[I]** |

No udev or polkit rule should be needed **[I]**.

## 11. Showing the link

macOS `Components.swift`: rune :406, glyph :469, tooltips :482–490; `WiFi/DeviceLinkStatus.swift:60` `isSlowTelemetry`; `DeviceLinkStatusFeeder.swift:79`.

| Element | String or value |
|---|---|
| Icon | `bluetooth` (exists); new `bluetooth-slash` for a lost link. 1.3 stroke, 9 × 12 on macOS; match the Wi-Fi glyph at `CpuSection.qml:177` |
| Tooltip, direct | "Reached over Bluetooth. Meters update 4 times a second." |
| Tooltip, not slow | "Reached over Bluetooth" |
| Tooltip, through a hub | "{hub} reaches this device over Bluetooth" |
| Wi-Fi | "Reached over Wi-Fi ({host})" |
| Slow or fine | "The device is slow to answer over {link}" / "Connected over {link}" |
| Route labels | "via Wi-Fi", "via Bluetooth", "via USB (Direct)" |
| Meter glide | 0.25 s instead of 0.06 s, on direct BLE only: `MeterBar.qml:15–19` |

| Linux site | Change |
|---|---|
| `transport.rs:558` `LinkKind`, `wifi/transport.rs:745` caps | add `Ble` |
| `link/messages.rs` `LinkKind` | add `ble` (`Other(String)` keeps unknown values) |
| `composite.rs:29, 87, 106, 130–147, 478–500, 807` | The route is one "wireless" path whose kind is wifi or ble. The hub picks one; do not list two rows for one board |
| `link/server/handler.rs:358, 691–694` `is_wifi_device` | is-wireless; `fw.install` over BLE answers `unsupported` |
| `backup/devio.rs:125–128` | map `Ble` |
| `DSPiBridge.h:176` `onWifi`, :798 `slowLink`; `.cpp:278, 1523–1531` | Add `onWireless`, `onBluetooth`, `linkName`. Check every `onWifi` use |
| `onWifi` in QML | `FirmwareUpdateWindow.qml:68, 99, 295`; `ControlInterfacesPage.qml:138–139`; `WirelessPage.qml:22, 26`; `main.qml:660–735, 1084–1104`; `CpuSection.qml:55–235` |

`FirmwareUpdateWindow` text "Connect the device over USB to install firmware." suits both links; only its icon changes.

## 12. Codecs and the board LED

| Feature | macOS | Linux |
|---|---|---|
| AAC, aptX, aptX HD on/off (`BT_AAC_CONFIG`, `BT_APTX_CONFIG`) | **No UI**; not used outside the registry | Registry only, for parity |
| Codec status | Reads BT_AAC_STATUS only; an aptX stream shows as SBC | Optional improvement: name the codec from BT_AAC_STATUS byte 1 or BT_APTX_STATUS ("aptX", "aptX HD"). Owner decision |
| `SYS.LED` | Registry only, **no UI** | Registry only |

## 13. macOS tests to port

| macOS test file | Tests | Phase | Linux target |
|---|---|---|---|
| WirelessSourcesTests | 13 | W1 | `wifi/sources.rs` |
| BluetoothSourceTests | 34 (changed ones) | W1 | `radio.rs`, `commands.rs` |
| WiFiAdoptionTests | changed ones | W1, W6 | `wifi/adoption.rs` |
| InputSourceMasksTests | 14 | W2 | `commands.rs`, `notify.rs` |
| WiFiInputsTests | 20 | W2 | `wifi/sources.rs` |
| VbanInputTests | 20 | W2 | `sources.rs`, `stats.rs` |
| WirelessStatsTests | 4 | W2 | `stats.rs` |
| LastBoardWaitTests | 10 | W3 | `controller.rs`, `device.rs` |
| WiFiLinkHubTests (was WiFiFailoverTests) | 18 | W3 | `controller.rs` |
| WiFiHubPass2Tests (auto-connect set) | 37 | W3 | `controller.rs`, `composite.rs` |
| WiFiDiscoveryTests, new ones: a reply is listed before the listen ends; fast rounds (2); missed rounds and the minimum age; a new Bonjour advert is reported | 5 | W3 | `discovery.rs` |
| BLEWriteLagTests | 6 | W4 | `engine.rs`, `router.rs` |
| BLEControlTests: framing at 247 and 23, wrap at 64, gap | 35 in all | W5 | `ble/framing.rs` |
| BLEControlTests: single flight, resend, poll floor, chunks, bulk restart, drop, BYE | | W5 | `engine.rs`, `ble/carrier.rs` |
| BLEControlTests: link order, unplug never goes to BLE, handovers, identify once, open board never auto-connected, nothing starts Bluetooth until a board has it on | | W5 | `ble/coordinator.rs`, `controller.rs` |
| WiFiControlHolderTests, LinkHubCoreTests | changed ones | W5 | `controller.rs`, hub tests |
| WirelessSettingsSnapshotTests, DeviceLinkSnapshotTests | as scenes | W2, W6 | offscreen harness renders |

Screens to render offscreen: Wi-Fi Inputs (all statuses, locked, unavailable, refused, mixed Auto Switch, no stream name); Bluetooth Input (firmware too old, memory note); Wireless (each open-mode form, each Bluetooth line, country refused, read only over BLE); three Statistics sections; sidebar status over BLE, lost and slow.

## 14. Open points

| Point | Suggestion |
|---|---|
| "Open Settings" for Bluetooth: Linux has no common target | Open the desktop's own Bluetooth page where known (GNOME, Plasma), hide the link elsewhere. Owner decides |
| Naming aptX in Statistics goes beyond macOS | Worth it, small. Owner decides |
| BLE on RP2350 and with Linux centrals is untested by the firmware project | Run `ble_ctrl.py` against the attached board at the start of W5; a firmware fault there blocks the phase |
| Real connection interval and round trip with BlueZ | Measure; adjust only BLE tuning |
| §10.3 on a real adapter | Checked against documentation, source and the mock only. Run once with a radio: scan, connect, MTU, a drop, a wrong token, an hour connected |

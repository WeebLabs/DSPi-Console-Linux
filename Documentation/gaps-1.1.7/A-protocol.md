# Gap analysis A — device wire protocol and Rust core (Linux → 1.1.7-beta3)

Scope: the vendor protocol, bulk wire format, notifications, firmware updater
handshake, and the Rust core in `core/src/*.rs`. Read-only analysis; nothing in
the project was changed.

Sources (all cloned under `/tmp/claude-1000/s/665247727845/scratchpad/refs/`):

| Ref | Where | Version |
|---|---|---|
| Firmware | `refs/DSPi/firmware/DSPi/` | tag `v1.1.7-beta3` = commit `d66f9be` (tags v1.1.6-beta1..5, v1.1.6, v1.1.7-beta1..3 present) |
| macOS Console (reference) | `refs/DSPi-Console/` | `Protocol/` registry copied from firmware v1.1.7-beta3 |
| Windows Console | `refs/DSPi-Console-Windows/` | its `docs/macos-1.1.7-parity-plan.md` is a ready-made gap list |
| Linux | `/home/weeblabs/DSPi-Console-Linux/core/src/` | targets 1.1.6-beta4, wire V32 |

Shorthand: "Mac `X.swift` l.N" = `refs/DSPi-Console/DSPi Console/X.swift` line N.
"FW `x.c`" = `refs/DSPi/firmware/DSPi/x.c` (vendor code is in `vendor/`).

Helper dumps made during this analysis (appended at the end of this file as well):

- `/tmp/claude-1000/s/665247727845/scratchpad/gaps/registry_dump.txt` — all 307 commands of `dspi_commands.json` (id, dir, address kind, GET length, SET range, flags, build guard, doc).
- `/tmp/claude-1000/s/665247727845/scratchpad/gaps/legacy_table.txt` — every 1.1.6 opcode → 1.1.7 command(s), from `legacy_map.json`.
- `/tmp/claude-1000/s/665247727845/scratchpad/gaps/mac_vc_app.txt` — every `VC.*` command the Mac app uses outside the generated file.

---

## 0. Headline

1. **Firmware 1.1.7 answers none of the 1.1.6 opcodes.** It is a paged protocol:
   command id = `(page << 8) | cmd`; on USB `bRequest = cmd` and the page travels
   in the **high byte of wIndex** (`wIndex = (page << 8) | 2`). Page 0 has no
   commands, so every request the Linux core sends today (wIndex 0 or 2 ⇒ page 0)
   is STALLed with `VC_ERR_UNKNOWN`. **The current Linux build cannot talk to a
   1.1.7 board at all** (its first request, GET_PLATFORM 0x7F wIndex 0, STALLs and
   `fetch_all` returns Err). The board is not harmed.
2. **1.1.6 ignores the wIndex page byte**, so an unprobed paged request on a 1.1.6
   board executes whatever old opcode has the same `bRequest` — some are
   destructive (`ROUTE.MASTER_VOLUME_SAVED` GET 0x53 = FACTORY_RESET; `FX.UPMIX_*`
   GETs 0x90–0x92 = PRESET_SAVE/LOAD/DELETE slot 0; `FX.PSYBASS_CHARACTER` SET 0x44
   = SET_PREAMP +50 dB). **A per-connection probe + gate is mandatory before any
   paged request.**
3. Bulk wire format **V32 (6136 B) → V38 (5920 B)**: 17-channel model → 16
   (PDM sub removed), outputs 9 → 8, pin outputs 5 → 4, every offset after the
   delays section moves; new sections upmix2, spatial, AC-3/DTS decode; input
   config bytes reinterpreted.
4. Firmware has **one pending EQ-band slot**: a second quick `FILTER.BAND` write
   is refused `VC_ERR_BUSY`. The Mac `BandWriter` (coalesce + retry) is required.
5. The notification endpoint (0x83) is bulk in 1.1.7 (was interrupt); Linux
   already uses `read_bulk`, fine. New events 0x0D–0x14, PARAM_SRC 10/11; the
   bulk-offset patcher must move to V38 offsets.
6. Updater: must restart a **1.1.6 board with the old opcode 0xF0** and a 1.1.7
   board with `SYS.ENTER_BOOTLOADER` (S0); verify via the probe (legacy boards
   report their version through the old GET_PLATFORM). Bundled UF2s →
   `DSPi-RP2040-v1.1.7-beta3.uf2`, `DSPi-RP2350-v1.1.7-beta3.uf2`.

---

## 1. Vendor protocol 1.1.6 → 1.1.7

### 1.1 Request shape

| | 1.1.6 (Linux today) | 1.1.7 |
|---|---|---|
| bmRequestType | 0x41 OUT / 0xC1 IN, recipient interface | same (0x41 SET, 0xC1 GET) |
| bRequest | opcode (u8) | `cmd` (low byte of id) |
| wIndex | 0 (`WINDEX_GLOBAL`) or 2 (`WINDEX_OUTPUT`) — mixed per opcode | `(page << 8) \| 2` always (FW `vc_core.h` `vc_page_of` = `wIndex >> 8`) |
| wValue | address **and/or value** ("write-as-read": SET done as an IN request with the value in wValue, returning a status byte) | **address only** (0 for `NONE` commands — a non-zero wValue on a NONE command is refused `VC_ERR_ADDRESS`); values always in the payload |
| SET payload | loose | must be exactly within `[set_min, set_max]` from the registry, else `VC_ERR_LENGTH`; max 64 B (non-bulk) |
| Actions | IN requests returning 1 status byte | **S0** = zero-length SET (OUT, wLength 0); refusals STALL |
| GET reply | loose | fixed-length commands always answer exactly `get_len` (zero-filled), var ones up to 256 B (`VC_REPLY_MAX`); reply truncated to wLength |
| Failure | status byte or STALL, inconsistent | **always STALL**; reason readable from `SYS.LAST_RESULT` |
| Bad index GETs | returned zeros | STALL `VC_ERR_ADDRESS` |

Linux usbfs notes (verified in kernel source reasoning during this analysis):
vendor-type control requests skip usbfs's recipient/interface check, so the
wIndex high byte passes through unchanged. usbfs caps a control transfer's
wLength at PAGE_SIZE (4096), so single-shot `STORE.ALL_PARAMS` (5920 B) is
impossible on Linux — use `STORE.ALL_PARAMS_CHUNK` (Linux already chunks at
2048). `rusb::Error::Pipe` = STALL; `rusb::Error::Timeout` = timeout.

### 1.2 Probe and gate (per connection)

Reference: Mac `DeviceProtocol.swift` (`DeviceProtocolState`, `ProtocolProbe.run`,
`ProtocolGate.admits/refusal`, `LegacyOpcode`), Mac `USBDevice.swift`
(`probeAfterOpen`, `probeProtocol`, `enterLegacyBootloader`, `performSet`,
`getControlResult`). Windows equivalent: `docs/macos-1.1.7-parity-plan.md` P1.

**Probe** (first thing after claiming interface 2, before publishing "connected"):

1. `SYS.PROTOCOL_INFO` GET id 0x0110 → setup bytes `C1 10 00 00 02 01 10 00`
   (bRequest 0x10, wValue 0, wIndex 0x0102, wLength 16).
   Reply (FW `vc_page_sys.c` `sys_protocol_info_get`):
   `[0..3]="DSPi"`, `[4]` major (=1), `[5]` minor (=0), `[6]` implemented page
   count, `[7]` 0, `[8..9]` u16 max SET payload (64), `[10..11]` u16 max GET reply (256).
   - Magic OK and major == 1 → **paged**. (Wrong major → **unsupported**: "This
     device needs a newer DSPi Console".)
2. If it STALLs (or the magic is wrong): legacy `GET_PLATFORM` 0x7F →
   `C1 7F 00 00 02 00 07 00` (wIndex 2, wLength 7; Linux sends wIndex 0 — both
   are fine on 1.1.6). A valid ≥4-byte reply → **legacy(version)**.
3. STALL on both, or timeouts → **notReady**: retry the whole probe (Mac retries
   at delays 0, 0.1, 0.2, 0.4, 0.8 s; Mac `Commands.swift` l.131
   `waitForDeviceReady` then retries `fetchPlatform` with 0,0.1,0.2,0.4,0.8,1.0 s,
   and `fetchAllParamsRetrying` l.145 retries the bulk read at 0.15/0.3/0.6 s).

**After a paged probe**, read `SYS.PAGE_COMMANDS` (0x0112, wValue = page,
GET 64 B) for every page in the registry: GET bit for cmd n = byte `n>>3` bit
`n&7`; SET bit = byte `32 + (n>>3)` bit `n&7` (FW `sys_page_commands_get`). A
page answered `VC_ERR_ADDRESS`/`UNKNOWN` is absent. **Feature gates use this
command set, not the version number** (Mac `probeProtocol` stores a
`DeviceCommandSet`; `transport.supports(cmd)` is used for gates).
Optional: `SYS.PAGE_LIST` 0x0111 (var, pairs `page, revision`),
`SYS.COMMAND_INFO` 0x0113 (wValue = id; 8 B: u16 flags, u16 get_len, u8 set_min,
u8 set_max, u8 addr_kind, u8 dir bits 1 GET / 2 SET).

**Gate** — enforce in the transport, keyed to a connection generation number:

| State | Admitted requests | Refusal returned locally (Mac `ProtocolGate.refusal`) |
|---|---|---|
| unknown (unprobed) | PROTOCOL_INFO + legacy 0x7F only | `noDevice` |
| legacy(v) | legacy 0x7F and legacy ENTER_BOOTLOADER 0xF0 (`C1 F0 00 00 02 00 01 00`) only | `unsupported` (0x86) |
| paged | every registry command; commands whose bit is clear in PAGE_COMMANDS refused locally `vcUnknown` without a transfer | — |
| unsupported | nothing (ENTER_BOOTLOADER optional) | `unsupported` |

A legacy board is **never "connected"** in the Mac app: only its version is
published (`legacyFirmwareVersion`, DSPViewModel.swift l.2153) so the firmware
update view can offer the update. Linux currently has `COMPAT_FIRMWARE_TOO_OLD`
with a banner — keep that UX, but drive it from the probe (no bulk read, no
other requests on a legacy board). Also keep the existing VID 0x2E8A
(pre-May-2026) path as "legacy".

### 1.3 Result codes and refusal reasons

`SYS.LAST_RESULT` 0x0114 GET 8 B (per transport source; reading it does not
overwrite it — FW `vc_record`): `u16 cmd id, u8 dir (1 GET / 0 SET), u8 code,
u16 wValue, u16 reserved`. Read it **immediately after a STALL inside the same
bus lock**; trust it only if id, dir and wValue match the failed request
(Mac `USBDevice.swift` refusalReason; `VendorLastResult.status`).

VcResult codes (FW `vendor/vc_ctrl.h`):

| Code | Name | Mac LinkStatus | User text (Mac `VendorRefusal` reasons, DeviceTransport.swift) |
|---|---|---|---|
| 0x00 | OK | ok | — |
| 0x10 | UNKNOWN | vcUnknown | not supported by this firmware |
| 0x11 | DIRECTION | vcDirection | malformed request |
| 0x12 | LENGTH | vcLength | malformed request |
| 0x13 | ADDRESS | vcAddress | no such channel, output or slot |
| 0x14 | VALUE | vcValue | value out of range |
| 0x15 | UNSUPPORTED | vcUnsupported | not supported on this board |
| 0x16 | BLOCKED | vcBlocked | available over USB only |
| 0x17 | BUSY | vcBusy | the device stayed busy (retryable) |
| 0x18 | STATE | vcState | not allowed in the current state |
| 0x19 | PIN_INVALID | vcPinInvalid | that pin cannot be used for this |
| 0x1A | PIN_IN_USE | vcPinInUse | that pin is already in use |

Transport (non-VC) statuses Mac uses: 0x01 busy, 0x02 error, 0x03 blocked,
0x04 bulkLocked, 0x05 crcError, 0x06 oversize, 0x07 frameError, 0x80 noDevice,
0x81 denied, 0x82 timeout ("no answer in time; it may not have been applied"),
0x83 tooLarge, 0x84 rateLimited, 0x85 locked, 0x86 unsupported, 0x87 badFrame.
On USB: STALL → read LAST_RESULT → vc code (or `.error` if unreadable/mismatch);
timeout/other → `.timeout` (Mac `USBDevice.status(for:)`).

Refusal UI (Mac `DeviceRefusalNotice`): banner "Device refused a change:
<reason>", detail "`<PAGE.NAME>` (wValue n): <reason>", shown 5 s, then the view
model re-reads the device (`scheduleDeviceResync`). Not reported: ok, noDevice,
locked; BUSY from the band writer only logged.

### 1.4 Retries and write ordering (Mac `Link/DeviceTransport.swift` l.15–614)

- Retryable: busy, bulkLocked, crcError, rateLimited, vcBusy. Resend delays
  **30, 60, 120 ms** (`CommandRetry`).
- `WriteSequence`: a pending retry of a SET gives way (reports ok) if a newer
  write to the same `(command, wValue)` has already gone out.
- Timed-out GET retried once after 150 ms only for Link transports (USB:
  `retriesTimedOutReads = false`).
- Flash-busy windows (FLASH-flagged commands, preset save/load) show as
  timeouts: wait ~150 ms, retry up to ~4 times (documented in the firmware's
  `vendor_protocol_client_update.md`).
- DEFERRED-flag commands: OK means queued for the main loop; confirm by readback
  where it matters (Mac `confirmDacHwMuteConfig` l.576, `setOutputLatency` l.665
  polls LATENCY_STATUS.pending up to 40 × 100 ms).
- Transfer timeout: Mac 1500 ms (`transferTimeoutMs`); Linux uses 1000 ms.
- Local refusal before sending (Mac `localRefusal`): id not in registry →
  vcUnknown; direction missing → vcDirection; payload length outside
  `[set_min, set_max]` → vcLength — **except BULK commands** (`STORE.ALL_PARAMS`,
  `ALL_PARAMS_CHUNK` have set_min = set_max = 0 in the JSON; firmware accepts
  `1..bulk_cap`).
- `legacyAction` (Mac `DeviceProtocol.swift`): wraps `setAndWait` and maps the
  1.1.7 result back to the old 1-byte status the UI expects, using
  `legacy_map.json` `status_families`:
  - **pin** family: ok→0, vcPinInvalid→1, vcPinInUse→2, vcAddress/vcUnknown/vcUnsupported→3, vcState→4, vcValue→5, vcBlocked→0xFE (`PIN_CONFIG_WIRED_ONLY`, console-only), per-call overrides (e.g. `[.vcState: 3]` for DAC_MUTE_TEST, `[.vcValue: 1]` for MCK_MULTIPLIER/OUTPUT.TYPE, `[.vcState: 2]` for ADAT_RX_ENABLE/PIN).
  - **preset** family: ok→0, vcAddress→1, vcState→2.
  - **flash / ack1**: success/failure only.
  This lets the Linux pin/preset UI keep its `PIN_CONFIG_*` status logic.

### 1.5 Band writer (Mac `BandWriter.swift`, used by `setFilter` l.342, `sendFilterToDevice` l.359, `setBandBypass` l.391, crossover l.413–447)

- Address `(ch << 8) | band` (bands 0–9 PEQ, 20–23 crossover of an output channel).
- Record 16 B, same both directions: `u8 type, u8 bypass (exactly 0/1), u16 qp×512
  (LT only; 0 otherwise), f32 freq, f32 Q, f32 gain` (Mac `filterBandRecord`
  l.376). Gain quantised to 0.001 dB before sending (l.349).
- Coalesce: keep the latest record per address; drain serially; `retry:false` on
  the transport. On BUSY resend the newest every 1.5 ms up to 50 ms; then keep it
  pending and retry after 200 ms. Bypass-only writes use `FILTER.BAND_BYPASS`
  0x0611 (1 B) but **merge into a pending record** (byte 1) if one exists.
  Drop pending writes when the connection generation changes.
- There is **no single-field EQ write** in 1.1.7 (old SET_EQ_PARAM 0x42 /
  GET_EQ_PARAM 0x43 are gone): always write the whole band from the host copy.

### 1.6 Registry and code generation

- `Protocol/dspi_commands.json` (Mac) == firmware `Documentation/protocol/dspi_commands.json` (byte-identical, `cmp` confirmed); also `legacy_map.json`.
- Schema: `{"protocol":{"major":1,"minor":0},"pages":[{page, mnemonic, revision, doc, commands:[{cmd, name, id, get, set, addr, get_len (int|"var"), set_min, set_max, flags[], arg, build, doc}]}]}` — 14 pages (SYS 1, STORE 2, INPUT 3, OUTPUT 4, ROUTE 5, FILTER 6, DYN 7, FX 8, MEAS 9, CS 10, XPORT 11, CLOCK 12, RADIO 13, DIAG 240), 307 commands.
- Flags bits (Mac `VendorCommandFlags`): USB_ONLY 1, SET_USB_ONLY 2, BULK 4, DEFERRED 8, FLASH 16, RESTART 32, KEEPALIVE 64, WIRED_ONLY 128.
- Address kinds: NONE, CHANNEL, INPUT, OUTPUT, OUTPUT_ALL (0xFF = all on SET), SLOT, PIN_OUTPUT, PRESET, CH_BAND, IN_OUT, SOURCE, SPDIF_RX, I2S_PAIR, ROLE, CS_SLOT, CS_SLOT_TYPE (`(type<<8)|slot`), CS_SUB, CS_GROUP, CS_MACRO, CS_MACRO_STEP (`(step<<8)|macro`), CS_PAGE, CS_NOUN, PAGE, PAGE_CMD, OFFSET, INDEX.
- Mac generator: `Tools/VendorProtocol/gen-vendor-commands.swift` → `VendorCommands.swift` (1950 lines, `VC.PAGE.NAME` constants carrying id, lengths, flags, addr kind) + a drift test (`VendorCommandsTests`). `Protocol/README.md` documents the release step (refresh JSON from the firmware tag, regenerate).
- **Rust plan:** copy both JSON files into `core/protocol/`; `build.rs` (serde_json as a build-dependency) generates `OUT_DIR/vendor_commands.rs`: a `VendorCommand { id: u16, name: &'static str, get_len: Option<Len>, set_min: u8, set_max: u8, flags: u16, addr: AddrKind }` table and `pub mod vc { pub mod sys { pub const PROTOCOL_INFO: VendorCommand = …; } … }`. Or check a generated file in with a test that regenerates and diffs (Mac's approach; avoids a build-time dep). Note RADIO and DIAG pages: include all; gate by PAGE_COMMANDS at runtime.

### 1.7 How Mac/Windows handle 1.1.6 vs 1.1.7 boards

- Mac: probe → legacy boards are never attached; their version feeds the updater
  (`deviceFirmwareVersion` = legacy version, or SYS.PLATFORM of a connected board;
  `canEnterBootloader` = connected paged board or local legacy board, never a
  remote/Link one). Old opcodes used only: 0x7F GET_PLATFORM and 0xF0
  ENTER_BOOTLOADER. No 1.1.6 parameter support at all.
- Windows (`macos-1.1.7-parity-plan.md` P1/P3): same model; its spike measured
  PROTOCOL_INFO = "DSPi", 1, 0, 14 pages, 64, 256.
- Firmware has **no compatibility shim**: 1.1.6 Consoles cannot drive 1.1.7.

---

## 2. Every Linux opcode → 1.1.7 (port table)

Full mechanical table (246 old opcodes) is Appendix B. Rules from it:

- `direct` with no `wV=` ⇒ wValue carries over unchanged (it is the address).
- `act_addr` ⇒ S0 (zero-length SET) with the given address; old status byte
  reconstructed by `legacyAction` + status family.
- `act_value`/`act_packed` ⇒ SET with a 1-byte payload (`encode` u8/bool/u8_sat),
  address from the old wValue bits given; old status via family.
- `split` ⇒ one old opcode became several commands selected by an old wValue field.
- `custom` ⇒ recipe below.

### 2.1 Reshaped / custom recipes (things Linux does today that change shape)

| Linux today (core/src) | 1.1.7 replacement | Mac reference |
|---|---|---|
| `fetch_platform` REQ_GET_PLATFORM 0x7F (commands.rs l.104) | `SYS.PLATFORM` 0x0120 G 7 B — identical layout: `[0]` platform (0 RP2040, 1 RP2350, 2 STM32H723), `[1]` major, `[2]` packed (minor<<4\|patch), `[3]` output count, `[4]` minor, `[5]` patch, `[6]` beta. Keep `parse_platform` short-reply logic for the legacy probe. | `Commands.swift` l.160 `fetchPlatform`; `FirmwareVersion.swift` l.98 `fromPlatformReply` |
| `fetch_status` REQ_GET_STATUS 0x50 wValue 9 (protocol.rs `parse_status` l.1042; also stats.rs ×4, lib.rs ×1) | split: `MEAS.LEVELS` 0x0910 G var = `u16 peak[numCh]` (/32767), `u8 cpu0, u8 cpu1, u32 clip_flags (unaligned), u8 active_input_channels` — length `numCh*2+7`; `SYS.SYSTEM_STATUS` 0x0140 G 16 = `u32 clk_sys Hz @0, u32 sample rate Hz @4, u16 core mV @8, i16 temp cdeg @10, u8 cpu0 @12, u8 cpu1 @13`; `SYS.SPDIF_TX_STATS` 0x0145 G 24 = `u32 gaps @0, u32 starvations total @4, u32 slot0..3 @8..20`; `SYS.USB_AUDIO_STATUS` 0x0141 G 16 = `u32 packets @0, u32 ring overruns @4, u32 worst gap us @8, u8 alt @12, u8 mounted @13`; `SYS.PIPELINE_STATS` 0x0143 G 24 = `u32 underrun episodes @0, u32 drops @4, u32 min prewrite @8, u32 input gap us @12, u32 bg over budget @16, u32 PWM late writes @20`; `INPUT.STATUS` 0x0311 G 12 = `u8 source @0, u8 active ch @1, u32 S/PDIF rate mHz @4, i32 VCXO trim ppm×100 @8` | `Commands.swift` l.182 `fetchStatus`, l.263 `fetchSampleRate`; `StatsView.swift` l.~417 |
| `clear_clips` REQ_CLEAR_CLIPS 0x83 read-then-clear (l.1131) | `MEAS.CLIP_CLEAR` 0x0912 S0 (flags already come with MEAS.LEVELS); `MEAS.CLIP_FLAGS` 0x0911 G if needed | `Commands.swift` l.281 |
| `set_filter`/`set_crossover` 18-byte packet REQ_SET_EQ_PARAM (protocol.rs `build_set_filter_packet` l.1016) and `fetch_filter` per-param `eq_param_wvalue` (l.995) | `FILTER.BAND` 0x0610 GS 16 B, wValue `(ch<<8)\|band`, via BandWriter (§1.5) | `Commands.swift` l.342–447, `BandWriter.swift` |
| `set_band_bypass` 0xD8 | `FILTER.BAND_BYPASS` 0x0611 GS 1 B, wValue `(ch<<8)\|band`, through BandWriter.writeBypass | l.391 |
| `set_bypass` 0x46 | `FILTER.EQ_BYPASS` 0x0612 1 B | l.704 |
| `set_preamp` REQ_SET_PREAMP 0x44 (all-channel) | **retired**. Use `ROUTE.PREAMP` 0x0540 per input (f32, wValue = input), once per linked partner | l.288 `sendPreampChannelToDevice` |
| `save_params` 0x51 | **retired**: read `STORE.PRESET_ACTIVE` 0x0214 then `STORE.PRESET_SAVE` 0x0210 S0 wValue=slot | presets l.4007–4280 |
| `set_matrix_route` 0x70 packet (protocol.rs l.1030) | `ROUTE.MATRIX_ROUTE` 0x0510 GS 8 B, wValue `(in<<8)\|out`, payload `u8 enabled, u8 invert, u16 0, f32 gain dB` | l.1731 |
| `set_limiter_param`/`fetch_limiter_meter` 0x81 multiplexed (LIMITER_GET_METER 0x80/STATUS 0x81) | `DYN.LIMITER_ENABLE/THRESHOLD/RELEASE/LINK_GROUP` 0x0710–0x0713, wValue = output (0xFF = all, SET only), **f32 payload for all four**; `DYN.LIMITER_METERS` 0x0718 G (u16 per output, /100 = dB GR); `DYN.LIMITER_STATUS` 0x0719 | l.1236–1418 |
| `set_tube_param` 0x3E (param index in wValue) | `FX.TUBE_*` 0x0860–0x086D (index → cmd 0x60+idx), f32 4 B, wValue 0 | l.1097–1230 |
| `set_upmix_param`/`fetch_upmix_status` 0x4C/0x4E | `FX.UPMIX_*` 0x0890+id (id 0–17, see §5.4), f32, **wValue = profile 0/1**; `FX.UPMIX_STATUS` 0x0881 now **32 B** (was 16) | l.1420–1582 |
| psybass/subharm/loudness/crossfeed/leveller/LG/output enable/gain/mute/delay/channel delay/master & user volume/channel names/presets name/startup/input source/UART/I2C/ctrl status | direct 1:1 (Appendix B); payloads unchanged; wValue becomes address only | Commands.swift sections listed in §6 |
| pin write-as-reads (`set_output_pin` 0x7C, `set_output_type` 0xC0, `set_i2s_bck_pin` 0xC2, `set_mck_enabled/pin/multiplier` 0xC4/C6/C8, `set_adat_out_enabled/pin` 0xCA/CC, `set_spdif_rx_pin` 0xE4, `set_i2s_rx_pin` 0xF1, `set_i2s_input_channels` 0xF3, `set_adat_input_*` 0x68/6A/6C, `set_i2s_clock_pin_mode` 0xFE, `test_dac_mute` 0xEC) | SET with 1-byte payload, address in wValue (`OUTPUT.PIN` 0x0411 wValue=slot; `OUTPUT.TYPE` 0x0410 wValue=slot; `CLOCK.I2S_BCK_PIN` 0x0C10 wValue=role; `INPUT.SPDIF_RX_PIN` 0x0322 wValue=input; `INPUT.I2S_RX_PIN` 0x0330 wValue=pair; others wValue 0). Return code via pin family | l.1831–2183 |
| `set_mck_multiplier(mult)` sends `mult` in wValue (l.905) | `CLOCK.MCK_MULTIPLIER` 0x0C22 1 B payload: **0 = 128×, 1 = 256×** (registry doc; Mac l.1992). Check what Linux passes (state stores `mult`) — encode explicitly. | l.1991–2011 |
| `set_adat_out_pin` | `OUTPUT.ADAT_TX_PIN` 0x0431: **0xFF = default; 0 is GPIO 0 now** | l.2066 |
| `set_spdif_input_enabled` 0xE9 (per-input enable) | **retired**: `INPUT.SPDIF_RX_COUNT` 0x0326 (1–4, inputs 1..N in block) + `INPUT.SPDIF_RX_ENABLE` 0x0327 (block switch) | l.2389/2401 |
| `set_input_rate` 0xED (already sends Hz u32, l.966) / `fetch_input_rate` 0xEE | `INPUT.I2S_RX_RATE` 0x0332 GS 4 B Hz (44100/48000/96000); live rate = SYSTEM_STATUS @4 | l.2491–2516 |
| `fetch_core1_mode` 0x7A | `SYS.CORE1_MODE` 0x0123: values 0 idle, 2 EQ worker (**1 retired** — PDM) | — |
| `check_core1_conflict` 0x7B | `ROUTE.OUTPUT_ENABLE_CONFLICT` 0x0524 | — |
| `save_output_config` 0x52 / config mode 0x98 | `STORE.OUTPUT_CONFIG_SAVE` 0x0221 S0 (preset family) / `STORE.OUTPUT_CONFIG_MODE` 0x0220 | l.4289–4319 |
| `save_master_volume` 0xD6 | `ROUTE.MASTER_VOLUME_SAVE` 0x0552 S0 (preset family) | l.697 |
| preset load/save/delete 0x90–0x92 | `STORE.PRESET_LOAD/SAVE/DELETE` 0x0211/0x0210/0x0212 **S0, wValue = slot**, preset family; FLASH flag ⇒ retry on timeout | l.4007–4280 |
| preset dir 0x95, startup 0x96/0x97 | `STORE.DIRECTORY` 0x0215 G 7 = `u16 occupied, u8 startup mode, u8 default slot, u8 last active, u8 IO config mode, u8 master volume mode`; `STORE.STARTUP` 0x0216 GS 2 = `mode, default slot` | — |
| `factory_reset` 0x53 | `STORE.FACTORY_RESET` 0x0230 S0 (flash family) | l.4744 |
| `enter_bootloader` 0xF0 (as IN, l.1125) | paged: `SYS.ENTER_BOOTLOADER` 0x0130 S0 → `41 30 00 00 02 01 00 00`; legacy: keep `C1 F0 00 00 02 00 01 00`. See §4. | `Commands.swift` l.3328 `enterBootloaderForInstall` |
| bulk read `read_bulk_chunked` 0xA2 / write `apply_all_params` 0xA3 (wValue = offset) | `STORE.ALL_PARAMS_CHUNK` 0x0241 GS, wValue = byte offset, ≤4096 per transfer (keep 2048). Offset 0 snapshots / opens the session; chunks must be sequential; **any other vendor request in between tears the session down** (so hold the bus lock for the whole sequence — Linux already does); >3 s idle reaps; out-of-order SET → STALL STATE; past end → ADDRESS/LENGTH; bad header in final SET chunk → VALUE; offset-0 BUSY → retry. `STORE.ALL_PARAMS` 0x0240 single-shot is >4096 → unusable on Linux. | `Commands.swift` l.3494 `fetchAllParams` |
| stats.rs `REQ_GET_BUFFER_STATS` 0xB0 / `RESET_BUFFER_STATS` 0xB1 | `SYS.BUFFER_STATS` 0x0142 G 44 / `SYS.STATS_RESET` 0x014F SET 1 B bitmask | — |
| stats.rs USB error stats 0xB2/0xB3 | **retired** (no replacement) | — |
| stats.rs `GET_SPDIF_RX_STATUS/CH_STATUS/PIN` | `INPUT.SPDIF_RX_STATUS` 0x0320 (16), `SPDIF_RX_CH_STATUS` 0x0321 (24), `SPDIF_RX_PIN` 0x0322 | — |
| `GET_SPDIF_INPUT_CONFIG` 0xEF (unused by Linux) | `INPUT.SPDIF_RX_CONFIG` 0x0324 now **7 B**: count limit, block switch, block count, GPIO ×4 | `fetchSpdifInputConfig` l.2291 |
| rta.rs `RTA_CONTROL` 0x0E (wValue 0/1/2) | `MEAS.RTA_STOP` 0x0929 / `RTA_START` 0x0928 / `RTA_RESET` 0x092A, S0 | `SpectrumAnalyser.swift` l.589 |
| rta.rs `RTA_GET_CAPS` wValue 0 / chunk n | `MEAS.RTA_CAPS` 0x0921 (16 B) / `MEAS.RTA_BAND_CENTRES` 0x0922 **wValue = chunk − 1** (old chunk n → n−1) | l.752–768 |
| rta.rs `RTA_GET_BINS` single read of up to 529 B | `MEAS.RTA_BINS` 0x0924 G var, **wValue = byte offset**, reply ≤256 B per request ⇒ read at offsets 0/256/512 until header length (`16 + nBins + 1`, nBins = u16 @8) is in; frame valid only if header seq byte == last byte; retry once | `SpectrumAnalyser.swift` l.1138 `readBinFrame` |
| rta.rs `RTA_GET_BANDS`/`BANDS_ALL`/`STATUS`/`CONFIG` | `MEAS.RTA_BANDS` 0x0923 (wValue ch, 82 B), `RTA_BANDS_ALL` 0x0926 (USB_ONLY, BULK, var; empty reply = nothing live), `RTA_STATUS` 0x0925 (24), `RTA_CONFIG` 0x0920 (12) | l.886–939 |
| rta.rs calls `read_control`/`write_control` directly (bypasses any gate) | must go through the gated transport | — |
| siggen.rs `SIGGEN_CONTROL` 0xA6 (0 stop / 1 start / 2 stop now) | `MEAS.SIGGEN_STOP` 0x0949 / `SIGGEN_START` 0x0948 / `SIGGEN_STOP_NOW` 0x094A, S0 | `Commands.swift` l.3368–3468 |
| siggen.rs `SIGGEN_GET_CAPS` 0xFFFF / type | `MEAS.SIGGEN_CAPS` 0x0942 / `MEAS.SIGGEN_TYPE_DESC` 0x0943 (wValue = type) | same |
| cs.rs (local REQ_* 0x04–0x2B, 0x84–0x9E) | CS page: `CS.CAPS` 0x0A10 (52) / `CS.NOUN_DESC` 0x0A11 (wValue noun, 12); `CS.STATUS` 0x0A12 (41); `CS.EXT_STATUS` 0x0A13 (24); `CS.BINDING` 0x0A20; `CS.SLOT_NAME` 0x0A21; `CS.IR_CMD` 0x0A30; IR learn → `IR_LEARN_ARM` 0x0A32 / `IR_LEARN_CANCEL` 0x0A33 S0 / `IR_LEARN_STATUS` 0x0A31; `CS.GROUP`; `CS.MACRO_HEADER` (SET) / `CS.MACRO` (GET); `CS.MACRO_STEP`; macro fire → `CS.MACRO_FIRE` (wValue macro) / `CS.MACRO_CANCEL` S0; `CS.SAVE` 0x0A18 / `CS.REVERT` 0x0A19 S0; display: `CS.DISPLAY_CONFIG` 0x0A70 (12 GS), `DISPLAY_CAPS` 0x0A71 (4), `DISPLAY_PAGE` 0x0A72 (4), `DISPLAY_STATUS` 0x0A73 (8); aux: `CS.AUX_STATE`, `CS.AUX_ALL` (old wValue 0xFFFF), `CS.AUX_LEVEL`. Exact ids in Appendix A | `Commands.swift` l.2748–3315 |
| `REQ_SET_CHANNEL_GAIN 0x54 / GET 0x55 / SET_CHANNEL_MUTE 0x56 / 0x57` constants in protocol.rs | Stale names even for 1.1.6 (those opcodes were INPUT_SOURCE_NAME / DEVICE_NAME). Delete. | — |

### 2.2 Changed replies worth noting

- Fixed-length GETs answer exactly `get_len`; e.g. `SYS.SERIAL` 16 B, `SYS.DEVICE_NAME` 32 B NUL-padded, names SET 1–32 B (firmware keeps ≤31).
- `FX.UPMIX_STATUS` 16 → 32 B (§5.4). `INPUT.SPDIF_RX_CONFIG` 7 B. `CS.DISPLAY_CONFIG` 12 B (byte 10 = text scroll step). `SYS.CORE1_MODE` value 1 gone.
- S/PDIF debug fields in the status packets are reserved in 1.1.7.
- Serial number: Linux reads the iSerialNumber descriptor (device.rs) — works on both generations; keep it (Mac does the same, no vendor read needed).

---

## 3. Bulk wire format V32 → V38

Source: FW `bulk_params.h` (V38), Mac `Constants.swift` l.~609–700 (offsets
match), Mac `Commands.swift` l.3494 `fetchAllParams` (version check l.3513),
`applyNotifiedParamChange` l.4371–4720.

Firmware applies only `format_version == 38 && length == 5920`; any other blob
is refused. V33 unused; V34 input blocks; V35 upmix v2; V36 spatializer; V37
AC-3/DTS; V38 PDM removed and pin section 16 B.

Dimensions: `WIRE_MAX_CHANNELS` 17 → **16** (8 in + 8 out), output channels
9 → **8**, pin outputs 5 → **4**, `WIRE_MAX_INPUT_CHANNELS` 8. Live counts in the
header: RP2350 16 ch / 8 out / 8 in; RP2040 6 ch / 4 out / 2 in.
Channel index: 0–7 inputs, 8–15 outputs (V32 had 0–1 inputs 1–2, 2–10 outputs
1–9 incl. PDM, 11–16 inputs 3–8 — Linux's Qt bridge maps app ids from that
17-channel layout; it must change, see §7).

| Section | V32 off | V32 size | **V38 off** | **V38 size** | V38 layout / change |
|---|---|---|---|---|---|
| header | 0 | 16 | 0 | 16 | `u8 format_version(38), platform_id, num_channels, num_output_channels, num_input_channels, max_bands(12), u16 payload_length, u16 fw major, u16 fw minor, u32 reserved` |
| global | 16 | 16 | 16 | 16 | `f32 preamp, u8 bypass, u8 loudness_enabled, u16 loudness_output_mask, f32 ref_spl, f32 intensity` (unchanged) |
| crossfeed | 32 | 16 | 32 | 16 | unchanged (`enabled, preset, itd, output_pair_mask, f32 fc, f32 feed_db, u32`) |
| legacy | 48 | 16 | 48 | 16 | retired, zeros |
| delays | 64 | 68 (17×f32) | 64 | **64** (16×f32) | |
| crosspoints | 132 | 576 (8 in × 9 out × 8) | **128** | **512** (8×8×8) | `{u8 enabled, u8 invert, u8 res[2], f32 gain}` |
| outputs | 708 | 108 (9×12) | **640** | **96** (8×12) | `{u8 enabled, u8 mute, u8 res[2], f32 gain, f32 delay}` |
| pins | 816 | 8 | **736** | **16** | `u8 num_pin_outputs, pins[4] @737, pins_r[4] @741 (PWM right), pwm_levels[4] @745 (0 Low/1 Med/2 High), res[3]` |
| eq | 824 | 3264 (17×12×16) | **752** | **3072** (16×12×16) | band `{u8 type, u8 bypass, u16 qp_x512, f32 freq, f32 q, f32 gain}` |
| channel names | 4088 | 544 | **3824** | **512** | 16 × 32 |
| i2s / output types | 4632 | 16 | **4336** | 16 | `output_types[4]` (0 S/PDIF, 1 I2S, **2 PWM**), `bck_pin, mck_pin, mck_enabled, mck_multiplier, clock_pin_mode_p1 @+8, bck_pin_slave @+9, res[6]` |
| leveller | 4648 | 20 | **4352** | 20 | `enabled, speed, lookahead, res, f32 amount, f32 max_gain, f32 gate, detector_mask @+16, apply_mask @+17, res[2]` |
| preamp | 4668 | 32 | **4372** | 32 | f32[8] per input |
| master volume | 4700 | 16 | **4404** | 16 | f32 + 12 |
| input config | 4716 | 16 | **4420** | 16 | `source, spdif_rx_pin, i2s_rx_pin, i2s_input_rate (enum 0/1/2), i2s_input_channels, i2s_rx_pin_ext[3], spdif_rx_pin_ext[3] @+8..10, **spdif_rx_count @+11** (V34; was spdif_rx_enabled_ext_p1), i2s_clock_mode @+12, adat_input_pin @+13, **input_enable_p1 @+14** (V34: mask+1, bits S/PDIF 1, I2S 2, ADAT 4; was adat_input_enabled_p1), adat_clock_mode_p1 @+15` |
| LG sound sync | 4732 | 16 | **4436** | 16 | unchanged |
| user volume | 4748 | 16 | **4452** | 16 | `f32 + mute + 11` |
| DAC hw mute | 4764 | 16 | **4468** | 16 | `enabled, active_low, pin (0xFF none), res, u16 hold, u16 release, 8` |
| crossovers | 4780 | 1088 (17×4×16) | **4484** | **1024** (16×4×16) | |
| ADAT out | 5868 | 8 | **5508** | 8 | `enabled, pin` (comment says pin 0 = default on apply; live command uses 0xFF) |
| psybass | 5876 | 24 | **5516** | 24 | unchanged |
| upmix (profile 0 base) | 5900 | 44 | **5540** | 44 | `enabled, center_mode 0-2, surround_mode, i8 presence_q1, 10×f32 (strength, center_width, corr_threshold, attack, release, det_hpf, sur_delay, sur_hpf, sur_lpf, decorr)` |
| subharm | 5944 | 36 | **5584** | 36 | unchanged |
| tube | 5980 | 48 | **5620** | 48 | unchanged |
| limiter | 6028 | 108 (9×12) | **5668** | **96** (8×12) | `{enabled, link_group, res[2], f32 threshold, f32 release}` |
| **upmix2** | — | — | **5764** | **116** | p0_ext 36 @+0, p1 base 44 @+36, p1_ext 36 @+80; ext = `u8 src_a, u8 src_b, u8 active_counts (bit k ⇒ 2(k+1) input ch), u8 res, f32 back_offset_ms, routes[7]` (A′, B′, C, SA, SB, BA, BB), route = `u16 out_mask, i8 trim_q1 (0.5 dB, −80..+12), u8 flags (bit0 invert)` |
| **spatial** | — | — | **5880** | **32** | `enabled, mode (0 width / 1 XTC), pair_mask, res, f32 width_pct, bass_width_pct, shelf_hz, span_deg, atten_db, mid_pct, trim_db` |
| **ac3/dts decode** | — | — | **5912** | **8** | `enabled_p1 (1 off / 2 on), drc_mode_p1 (1 off / 2 full / 3 half), dialnorm_mode_p1 (1 ignore / 2 apply), res[5]` (plus-one so all-zero = absent; **the live INPUT.DECODE_CONFIG command is NOT plus-one**) |
| total | | 6136 | | **5920** | |

Linux consequences: `protocol.rs` `WIRE_FORMAT_VERSION 32→38`, `BULK_PARAMS_SIZE
6136→5920`, every `OFF_*` constant from DELAYS on, `decode_bulk` (l.594) and
`encode_bulk` (l.809) loop bounds; `types.rs` `MAX_CHANNELS 17→16`,
`MAX_OUTPUTS 9→8`, `MAX_PHYSICAL_OUTPUTS 5→4`, comments "RP2040 2+5=7,
RP2350 8+9=17" → 2+4=6, 8+8=16. Because `encode_bulk` patches `bulk_raw`, the new
sections round-trip even before they are modelled — but upmix2/spatial/decode
need models for their features. The compat check should become "probe says
paged" + "bulk version == 38" (older paged betas: v1.1.7-beta1/beta2 may have
other versions — treat ≠38 as too old/new as now).

---

## 4. Notifications (EP 0x83, v2)

Header `[0]=0x02 version, [1]=event, [2]=0, [3]=seq`. Unknown events must be
ignored. Event list (FW `notify.h` v1.1.7-beta3):

| Event | Len | Layout | In Linux? |
|---|---|---|---|
| 0x01 MASTER_VOLUME | v1 | legacy | no (ignore) |
| 0x02 PARAM_CHANGED | 12+n | `u16 offset @4, u16 size @6, u8 src @8, 3 res, value @12` | yes (V32 offsets) |
| 0x03 BULK_INVALIDATED | 8 | `src @4` | yes |
| 0x04 PRESET_LOADED | | `slot @4` | yes |
| 0x05 INPUT_FORMAT | | active channel count | yes |
| 0x07 SIGGEN_STATE | | | yes |
| 0x08 ADAT_STATE | | | no |
| 0x09 I2S_SLAVE_STATE | | | no |
| 0x0A CS_IR_LEARN | 12 | | yes |
| 0x0B ADAT_INPUT_STATE | | | no |
| 0x0C CS_AUX | 9 | `slot @4, state @5, u16 level_q8 @6, src @8` | yes |
| 0x0D RTA_CONFIG | 17 | `RtaConfig (12 B) @4, src @16` | **no** (in 1.1.6 final) |
| 0x0E SPDIF_FORMAT | 8 | `format @4 (0 PCM, 1 AC-3, 2 DTS, 3 other), data_type @5, muted @6, bs_flags @7 (1 non-audio, 2 Pc error, 4 decode active)` | **no** (1.1.7) |
| 0x0F INPUT_SOURCE_NAME | 40 | `source_id @4, src @5, name[32] @8` | **no** (1.1.6 final) |
| 0x10 DEVICE_NAME | 40 | same, byte 4 = 0 | **no** (1.1.6 final) |
| 0x11 PIN_MAP_CHANGED | 8 | `u32 generation @4` | **no** (1.1.7) |
| 0x12 RADIO | | `subsystem (0 Wi-Fi), state, reason, 0` | no (radio builds) |
| 0x13 BT_STATE | | `link flags, play state, moved, return input (0xFF none)` | no |
| 0x14 BT_NOW_PLAYING | | `text change count` | no |

PARAM_SRC: 0 unknown, 1 HOST_SET, 2 BULK_SET, 3 PRESET, 4 FACTORY, 5 GPIO,
6 INTERNAL, 7 UAC1, 8 UART, 9 I2C, **10 UDP, 11 BLE** (new). Attribution offsets:
0x02/0x0C @8, 0x03 @4, 0x0D @16, 0x0F/0x10 @5. Mac treats HOST_SET **and
BULK_SET** as "ours" on USB (`USBNotificationReader.swift` l.227
`attributedOrigin`) — Linux `notify.rs` l.226 skips only HOST_SET; add BULK_SET.

Linux `notify.rs` design (patch the bulk image at offset, re-decode) is sound
and carries over; it needs: V38 offsets (`OFF_*`, `MAX_CHANNELS` in `classify`
l.~285), new events (0x0D–0x11 at least; 0x12–0x14 when radio/BT is done), and
the device may push PARAM_CHANGED with src INTERNAL for self-reverted PWM type /
pins. Firmware bug to tolerate: a profile-1 `FX.UPMIX_CONFIG_EXT` SET notifies
the profile-0 offset (`fx_upmix_ext_set` notifies addr>>8). Mac's per-offset
dispatch (`applyNotifiedParamChange` l.4371–4720) is the reference for which
section triggers which re-read.

---

## 5. New 1.1.7 commands the Mac uses that Linux lacks

Ids, lengths, flags: Appendix A. Payloads little-endian.

### 5.1 Protocol / system
`SYS.PROTOCOL_INFO` 0x0110, `PAGE_LIST` 0x0111, `PAGE_COMMANDS` 0x0112,
`COMMAND_INFO` 0x0113, `LAST_RESULT` 0x0114 (§1.2–1.3).
`SYS.DEVICE_NAME` 0x0124 GS (32 / SET 1–32, DEFERRED FLASH RESTART) + notify 0x10;
`INPUT.SOURCE_NAME` 0x0312 GS (wValue = source id 0–7; leading NUL clears) +
notify 0x0F — Mac `Commands.swift` l.2225/2248 (source names), l.2262/2277
(device name). (These were in 1.1.6 final as 0x54–0x57; Linux never had them.)

### 5.2 Pin map and availability (Mac `PinAvailability.swift`, `PinMap.swift`, `PinIOApply*.swift`, `PinOwnership.swift`; FW `vendor/vc_pins.h`, `pin_availability_query_spec.md`)
- `SYS.PIN_STATE` 0x0150 G 24: `u32 generation @0, u8 gpio_count @4, u8 claim_count @5, u16 substituted mask @6 (bit n = pin function n replaced at last restore), u64 GPIO mask @8`.
- `SYS.PIN_CLAIMS` 0x0151 G var: `u32 generation, u8 count, 3 res`, then `count × {u8 gpio, u8 fn, u8 idx, u8 meta}` sorted by GPIO; meta bits 1:0 state (0 active, 1 stored), 3:2 role, 7:4 CS binding type. BUSY while a CS revert is in flight → retry.
- Pin functions: 0 none, 1 OUTPUT (idx slot), 2 retired (PDM), 3 I2S_CLK (idx 0 master/unified, 1 slave; role 1 LRCLK), 4 MCK, 5 ADAT_TX, 6 ADAT_RX, 7 SPDIF_RX (idx input), 8 I2S_RX (idx pair), 9 DAC_MUTE, 10 UART_CTRL (role 0 TX/1 RX), 11 I2C_CTRL (0 SDA/1 SCL), 12 CS (idx binding), 13 PWM_OUT (idx slot; role 0 L/1 R), 14 RADIO (radio builds).
- Availability reply (`pin_avail_serialize`): `u8 status (VcResult or CS status), u8 flags (1 IN_USE, 2 PAIR_PLUS1, 4 UNASSIGNED, 8 START_OK), u8 groups, u8 roles, u32 generation`, then `groups×roles × {u64 valid, u64 free}`. 24 B for one-pin functions, 40 B for PWM (2 roles), CS layout 80 B (4 pairs + u64 shareable @72).
- Commands: `OUTPUT.PIN_AVAIL` 0x0412 (24, wValue slot), `OUTPUT.PWM_PIN_AVAIL` 0x0414 (40), `INPUT.SPDIF_RX_PIN_AVAIL` 0x0325 (24, wValue input), `INPUT.I2S_RX_PIN_AVAIL` 0x0333 (24, wValue pair), `INPUT.ADAT_RX_PIN_AVAIL` 0x0344, `OUTPUT.ADAT_TX_PIN_AVAIL` 0x0433, `OUTPUT.DAC_MUTE_PIN_AVAIL` 0x0442, `CLOCK.I2S_BCK_PIN_AVAIL` 0x0C14 (wValue role), `CLOCK.MCK_PIN_AVAIL` 0x0C23, `XPORT.UART_PIN_AVAIL` 0x0B13 (72), `XPORT.I2C_PIN_AVAIL` 0x0B14 (72), `CS.BINDING_PIN_AVAIL` 0x0A22 (80, wValue `(type<<8)|slot`).
- Notify 0x11 PIN_MAP_CHANGED → re-read state/claims if generation differs (Mac `DSPViewModel.swift` l.2774).
- Mac `reportPinSubstitutions` after connect (Commands.swift l.106).

### 5.3 Input blocks (V34) — Mac `Commands.swift` l.2199–2541; firmware `input_switching_spec.md` (commands.md §8.2 is stale)
`INPUT.SPDIF_RX_COUNT` 0x0326 GS 1 (1–4), `INPUT.SPDIF_RX_ENABLE` 0x0327 GS 1,
`INPUT.I2S_RX_ENABLE` 0x0334 GS 1 (block on holds the clock pair + counted data
pins), `INPUT.ADAT_RX_ENABLE` 0x0340 (pin family, vcState→2). Bulk
`input_enable_p1` @4434 and `spdif_rx_count` @4431. Source ids: 0 USB, 1 S/PDIF,
2 I2S, 3 ADAT, 4–6 S/PDIF 2–4, **7 Bluetooth**. Defaults: S/PDIF RX pins
[5,20,21,22], I2S RX pins [1,2,3,4].

### 5.4 Upmixer v2 (V35, RP2350 only) — Mac `Commands.swift` l.1420–1582; FW `upmix.h`
- Params (f32, wValue = profile 0/1, cmd `0x90 + id` ⇒ id 0x0890+id): 0 ENABLED, 1 CENTER_MODE (0 passive, 1 adaptive, 2 off), 2 SURROUND_MODE (0 off, 1 passive, 2 adaptive), 3 STRENGTH 0–100 %, 4 CENTER_WIDTH 0–100, 5 THRESHOLD 0–95, 6 ATTACK 1–500 ms, 7 RELEASE 5–2000, 8 DET_HPF 20–1000 Hz, 9 SUR_DELAY 0–20 ms, 10 SUR_HPF 20–2000, 11 SUR_LPF 1000–20000, 12 DECORR 0–100, 13 PRESENCE −12..+12 dB (0.5 dB steps), **14 SRC_A, 15 SRC_B, 16 ACTIVE_COUNTS (mask 0x0F), 17 BACK_OFFSET 0–10 ms** (new). Defaults: adaptive/adaptive, 100, 25, 30, 10, 100, 200, 12, 300, 7000, 90, 0, back offset 2, src 0/1, counts 0x01.
- `FX.UPMIX_CONFIG` 0x0880 (44 B base, wValue profile), `FX.UPMIX_CONFIG_EXT` 0x0883 (36 B ext); write ext first then base (Mac `applyUpmixProfile` l.1527).
- `FX.UPMIX_ROUTE` 0x0882 wValue `(profile<<8)|g` (g 0–6), 4 B route; mask to output count.
- `FX.UPMIX_STATUS` 0x0881 32 B: `active, parked_reason (0 active, 1 disabled, 2 no profile serves this input count, 3 rate >48 k, 4 source absent, 5 fading, 6 nothing routed), i16 corr_q14, i16 balance_q14, u16 center_gain_q15, u16 ls_q15, u16 rs_q15, res[4], u8 active_profile @16 (0xFF none), u8 gen_clip @17, u16 gen_peak[7] @18`.
- Linux `fetch_upmix_status` (commands.rs l.503) reads 16 B v1 layout — extend.

### 5.5 Stereo spatializer (V36) — Mac `Commands.swift` l.1584–1658
`FX.SPATIAL_CONFIG` 0x08B0 GS 32 (bulk section layout); `SPATIAL_ENABLE` 0x08B1,
`MODE` 0x08B2, `PAIRS` 0x08B3 (u8; mask to pair count); f32: `WIDTH` 0x08B4
(0–200), `BASS_WIDTH` 0x08B5 (0–200), `SHELF` 0x08B6 (100–1500 Hz), `SPAN` 0x08B7
(5–30°), `ATTEN` 0x08B8 (2.5–20 dB), `MID` 0x08B9 (0–100), `TRIM` 0x08BA (−12–0).
Clamp locally as the firmware does.

### 5.6 AC-3 / DTS decode (V37) — Mac `BitstreamDecode.swift`
`INPUT.DECODE_CONFIG` 0x0360 GS 4: `u8 enable, u8 DRC (0 off, 1 full, 2 half),
u8 dialnorm (0 ignore, 1 apply), u8 0`. `INPUT.SPDIF_RX_BITSTREAM_STATUS` 0x0328
G 16: `format, data_type (0xFF none), muted, flags, u16 burst_length @4, u16
burst_period @6, u32 burst_count @8, u8 decode_cpu_pct @12, u8 dialnorm @13,
u8 acmod_flags @14, u8 late_blocks @15`. Notify 0x0E. Decoded stream fills 6
inputs L R C LFE Ls Rs. Mac re-polls status when the live input count disagrees
(Commands.swift l.247–259). Gate: DECODE_CONFIG answers (or wire ≥ 37).

### 5.7 PWM output and latency (V38) — Mac `Commands.swift` l.639–675, 1831–1926; `DSPViewModel.swift` l.80–150; FW `pwm_output_plan.md`
- `OUTPUT.TYPE` 0x0410 value **2 = PWM**; refused STATE if latency option 1–3 or no rate split, PIN_IN_USE on conflict.
- `OUTPUT.PIN_R` 0x0413 GS 1 (wValue slot; 0xFF restores partner = left ^ 1); `OUTPUT.PWM_LEVEL` 0x0415 GS 1 (0 Low, 1 Medium, 2 High; default High).
- `OUTPUT.LATENCY` 0x0420 GS 1 (option id; DEFERRED FLASH RESTART), `LATENCY_STATUS` 0x0421 G 12 = `requested_id, effective_id, u16 effective_us, u16 target_frames, u16 batch_frames, u8 pending @8, u8 option_count @9, res[2]`; `LATENCY_OPTIONS` 0x0422 G var = `option_count × {id, flags (STREAM_ONLY, NOT_PWM 0x02, WIRE_AVAILABLE), u16 latency_us, u16 batch_us, u16 effective_us}`. Options 1–3 (0.67/1/2 ms) carry NOT_PWM; restoring a PWM config runs option 4 (3 ms). (commands.md §9.2 is stale on this.)
- `SYS.PIPELINE_STATS` bytes 20–23 = PWM late writes; DIAG.CLOCK_DIAG slot type 0/1/2.
- Linux has neither latency nor PWM.

### 5.8 Bluetooth input / radio (radio image ships on **every** 1.1.7 board)
- RADIO page 0x0D exists even on a plain Pico. Presence: `RADIO.PRESENCE` 0x0D14 G 8, byte0 == 1 ⇒ no radio (and `RADIO.STATUS` error = NO_RADIO 17). Mac gates Bluetooth input on `RADIO.BT_CONFIG` answering (`fetchBluetoothInputConfig` l.2110) and Wi-Fi on RADIO.STATUS; Windows plan says follow the firmware (PRESENCE).
- `RADIO.BT_CONFIG` 0x0D55 GET 4 / SET 1 (SET_USB_ONLY, DEFERRED, FLASH): bits 1 audio sink on, 2 discoverable, 4 connectable, 8 auto switch. `BT_AUDIO_STATUS` 0x0D54 (256), `BT_STATUS` 0x0D50 (92), `BT_REMOTE` 0x0D56 (SET u8 action 1 play, 2 pause, 3 stop, 4 next, 5 prev…), `BT_NOW_PLAYING` 0x0D57 (172). Input source 7 = Bluetooth. Notifies 0x13/0x14.
- Wi-Fi (`RADIO.WIFI_*` 0x0D20–0x0D28, `NET_STATUS` 0x0D30, `MDNS` 0x0D31, `CTRL_CONFIG` 0x0D40, `CTRL_TOKEN` 0x0D41, `CTRL_STATUS` 0x0D42, `CTRL_HOLDER` 0x0D46, `TELEMETRY` 0x0D47; `WIFI_FORGET` 0x0D24 scope 0 network / 1 all radio / 2 BT pairings) and the UDP transport (A5 framing, port 43715) are DSPi Link territory (Mac `WiFi/*`, `Link/*`) — out of this report's core scope except that the transport abstraction should be designed so a UDP transport can implement it later (Mac `DeviceTransport` protocol).

### 5.9 Control surfaces v23/v24
CS caps split (§2.1), new nouns 81–93, `CS_KIND_TEXT`, `CS_NDF_DISPLAY`, Text
Scroll Speed = `CS.DISPLAY_CONFIG` byte 10, INPUT_SOURCE noun range to 7. Details
in Windows plan P8 and Mac `Commands.swift` l.2748–3315.

### 5.10 Misc
`SYS.STATS_RESET` 0x014F (bitmask), `SYS.BUILD_INFO` 0x0122 (64: git describe
@0, date @48), `ROUTE.USER_MUTE` 0x0561, `INPUT.LG_SOUND_SYNC_STATUS` 0x0351.
Not used by Mac (can skip): all DIAG.*, DYN.LIMITER_STATUS, INPUT.STATUS,
MEAS.CLIP_FLAGS, MEAS.RTA_RESET, RADIO.AIRPLAY_*, BUS_STATS, FW_VERSION,
MDNS_STATUS, RESTART, WIFI_SCAN*, SYS.COMMAND_INFO, PAGE_LIST.

---

## 6. Firmware updater

Linux: `qt/src/FirmwareUpdater.cpp` (382 lines) + `qt/qml/FirmwareUpdateWindow.qml`;
bundled `qt/firmware/DSPi-RP2040-v1.1.6-beta4.uf2`, `DSPi-RP2350-v1.1.6-beta4.uf2`
(listed in `qt/resources.qrc`, picked by `-RP2040-`/`-RP2350-` token, version
from the `-v` suffix, stale-image check against the app version). Mac:
`FirmwareInstaller.swift` (same design: 30 s verify timeout, reboot-threshold
write ending), `FirmwareVersion.swift`, `Commands.swift` l.3328
`enterBootloaderForInstall`, `DSPViewModel.swift` l.2135–2170.

Changes needed:

1. **Images**: replace with `DSPi-RP2040-v1.1.7-beta3.uf2` and
   `DSPi-RP2350-v1.1.7-beta3.uf2` (Mac `DSPi Console/Firmware/`); update qrc;
   app version 1.1.7-beta3 (packages `1.1.7~beta3`) so the stale check passes.
2. **Restart into bootloader by generation** (bound to the probed state of the
   current connection): paged → `SYS.ENTER_BOOTLOADER` 0x0130 S0 (`41 30 00 00
   02 01 00 00`); legacy (1.1.6, and VID 0x2E8A) → old `C1 F0 00 00 02 00 01 00`.
   1.1.6 STALLs 0xF0 yet still reboots ~10 s later; 1.1.7 reboots after the
   status stage (~11 s observed by Windows). **Treat a STALL/pipe error as sent**.
   Never send it to a board reached through a Link hub.
3. **Verification** reads the version from the probe, not only from a fully
   connected board: Linux `deviceFw()` (FirmwareUpdater.cpp l.104) requires
   `bridge->connected()` and `DspState.fw_*`. A board flashed back to 1.1.6 (or
   still 1.1.6) is legacy and never "connected" — expose the legacy version
   through the FFI (`DspState` or a new `dspi_device_firmware_version`) and use
   it (Mac `deviceFirmwareVersion`). The legacy version must also drive the
   "update available" banner for a 1.1.6 board (the most important upgrade path).
4. Match the reappearing board's **serial** (iSerialNumber) to the one flashed.
5. Downgrade 1.1.7 → 1.1.6 **wipes the preset directory** (1.1.6 cannot read
   directory version 28) — warn. Update the Console before the firmware (old
   Consoles cannot drive 1.1.7).
6. Verify timeout: 30 s on both (Linux `kVerifyTimeoutMs = 30000`,
   FirmwareUpdater.cpp l.38) — enough for the ~11 s restart + enumeration +
   probe retries; keep it.

---

## 7. What is wrong or stale in the Linux core today (checklist)

usb.rs (104 lines)
- 8-bit `request` + caller-chosen wIndex; no page; no probe/gate; `TIMEOUT` 1000 ms (Mac 1500).
- No STALL classification (`rusb::Error::Pipe`) vs timeout; no `LAST_RESULT`; no retry; no write sequencing.
- Bus mutex exists (good: keep it; LAST_RESULT read and chunk sessions must happen under it).

device.rs (287)
- Connect = claim interface 2 + start NotifyListener + `connected_vid`; needs probe before publishing connected, a connection generation counter, protocol state, command set, legacy version.
- Scan of VID 0x2E8B/0x2E8A PID 0xFEAA and serial from the descriptor: keep.

protocol.rs (1283)
- ~200 `REQ_*` u8 opcodes (l.32–456) — all invalid on 1.1.7; replace with generated `vc::*`.
- `WINDEX_GLOBAL`/`WINDEX_OUTPUT` meaningless on 1.1.7.
- Stale `REQ_SET_CHANNEL_GAIN 0x54` … `0x57` names.
- `LIMITER_GET_METER 0x80`, `LIMITER_ALL_OUTPUTS 0xFF` param multiplexing; `TUBE_PARAM_*`/`UPMIX_PARAM_*` indices survive only as cmd offsets.
- V32 constants and offsets (§3); `build_set_filter_packet` 18 B, `eq_param_wvalue`, `build_matrix_route_packet` (check payload = 8 B form), `parse_status`.
- `FW_BETA_EARLY 0xFF` and short platform reply parsing: keep for legacy probe.

commands.rs (1175)
- `fetch_all` (l.60) order: must become probe → (legacy ⇒ TOO_OLD + version, stop) → PAGE_COMMANDS → SYS.PLATFORM → chunked bulk (V38) → tier-1 reads (input source, sample rate, user volume, preset dir/names/active) → tier-2 (LG, DAC mute, latency, ctrl ifaces, CS, siggen, RTA caps, ADAT out/in, BT config, decode config, pin map) — Mac `fetchAll` l.13–117.
- All setters listed in §2.1; retired opcodes: `set_preamp` 0x44, `save_params` 0x51, `clear_clips` 0x83, `set_spdif_input_enabled` 0xE9, USB error stats.
- `set_mck_multiplier` encoding, `set_adat_out_pin` 0 vs 0xFF, `fetch_core1_mode` value 1 gone, `fetch_upmix_status` 16→32 B.
- 203 send/get call sites (plus cs.rs 61, rta.rs 15, stats.rs 11, siggen.rs 6, preset.rs 8, lib.rs 1).

types.rs / state.rs
- `MAX_CHANNELS 17`, `MAX_OUTPUTS 9`, `MAX_PHYSICAL_OUTPUTS 5`, `SystemStatus.peaks[17]`, `UpmixStatus` v1, `PresetDirectory`; COMPAT_* semantics (add "legacy firmware version" and protocol state).

notify.rs (376)
- V32 offsets in `classify`; skip BULK_SET own echoes too; events 0x0D–0x14; PARAM_SRC 10/11.

rta.rs / siggen.rs / stats.rs / cs.rs
- Direct `read_control`/`write_control` in rta.rs bypass any gate; RTA_BINS 256-B chunking by offset; RTA_CONTROL/SIGGEN_CONTROL/caps/IR-learn/macro-fire splits; stats GET_STATUS split and retired 0xB2/0xB3.

Qt side (outside core, but forced by the core change)
- App-id ↔ wire-channel mapping in the bridge assumes the 17-channel V32 layout (parity-plan.md: app ids 0–1 inputs 1–2, 2–10 outputs 1–9, 11–16 inputs 3–8). V38 is 0–7 inputs, 8–15 outputs; the PDM output (output 9) disappears.
- FirmwareUpdater legacy-version verification (§6).
- Old-firmware banner text: a 1.1.6 board now needs a firmware update, not "too old/too new by wire version".

---

## 8. Recommended implementation order for the core (with rough size)

Each step builds and passes `cargo test` on its own; steps 1–4 are the
"talks to a 1.1.7 board at all" milestone, nothing user-visible before step 4.

1. **Registry + generated constants** (S, ~0.5 day). Copy `dspi_commands.json` +
   `legacy_map.json` into `core/protocol/`; generator (build.rs or checked-in
   file + regeneration test, mirroring Mac `gen-vendor-commands.swift` and its
   drift test); `VendorCommand`, `AddrKind`, flags, `Len`. Unit test: ids,
   lengths, a few known rows (PROTOCOL_INFO 0x0110/16, FILTER.BAND 0x0610/16/16,
   ALL_PARAMS_CHUNK BULK).
2. **Transport core** in `usb.rs`/`device.rs` (M, 1.5–2 days). `Transport`
   trait (get/poll/send/set/set_and_wait/legacy_action) with a USB impl:
   u16 id → bRequest/wIndex; STALL vs timeout classification; local refusal
   (registry length/direction, BULK exception); `LAST_RESULT` read under the bus
   lock; `LinkStatus` enum + reason strings; retry delays 30/60/120 ms for
   retryable statuses; `WriteSequence`; 1500 ms timeout; connection generation;
   **probe + gate** (§1.2) before "connected"; PAGE_COMMANDS command set and
   `supports(cmd)`; legacy state publishes the version only. Port rta.rs's direct
   control calls onto it. Tests with a mock bus: probe outcomes (paged, legacy,
   notReady→retry, unsupported major), gate refusals, LAST_RESULT matching,
   retry/giveway.
3. **V38 model** (L, 2–3 days). `types.rs` 16-ch constants; `protocol.rs` offsets,
   `decode_bulk`/`encode_bulk` incl. pins_r/pwm_levels, output type 2, input
   blocks bytes, upmix2/spatial/decode sections (model or raw round-trip);
   chunked bulk read/write on `STORE.ALL_PARAMS_CHUNK`; compat = paged && v38;
   notify.rs offsets + new events + BULK_SET echo filter. Golden tests: a V38
   blob from a real board (ask the user later; meanwhile synthesise from
   `bulk_params.h` offsets) round-trips byte-exact; Mac Constants.swift offsets
   asserted.
4. **Port every existing call site** (L, 3–4 days). commands.rs / preset.rs /
   stats.rs / rta.rs / siggen.rs / cs.rs onto `vc::*` per §2 and Appendix B;
   `legacy_action` status families for pin/preset results; FILTER.BAND +
   **BandWriter** (coalescing thread or GUI-thread drain + 1.5 ms/50 ms/200 ms
   retry); status split (MEAS.LEVELS + SYSTEM_STATUS etc.); retired opcodes
   replaced; RTA_BINS offset chunking; S0 actions; fetch_all tiers (Mac l.13).
   At the end of this step a 1.1.7 board must work exactly as a 1.1.6 board did.
5. **Legacy boards + updater handshake** (S–M, 1 day). FFI for protocol state
   and legacy version; enter bootloader by generation (S0 vs 0xF0, STALL = sent);
   updater verify via probe version + serial; bundle beta3 UF2s; banner text.
6. **Refusal reporting over FFI** (S, 0.5 day). Queue of `(command name, wValue,
   status)` refusals → bridge signal → banner + resync (Mac `DeviceRefusalNotice`).
7. **New features** (each needs QML too; core part only):
   - Device name + source names + notifies 0x0F/0x10 (S, 0.5 d).
   - Output latency (S, 0.5 d).
   - Pin map: PIN_STATE/PIN_CLAIMS/*_PIN_AVAIL decoders, generation, notify 0x11, substitutions (M, 1–2 d).
   - Input blocks (SPDIF count/enable, I2S enable, ADAT enable) (M, 1 d).
   - PWM outputs: type 2, PIN_R, PWM_LEVEL, latency NOT_PWM interplay (M, 1 d).
   - Upmixer v2: 18 params, profiles, routes, ext packet, 32-B status (M, 1–1.5 d).
   - Spatializer (S, 0.5 d). AC-3/DTS decode + bitstream status + notify 0x0E (S, 0.5–1 d).
   - Bluetooth input (BT_CONFIG, source 7, presence gate, BT notifies) (M, 1 d).
   - CS caps v23/v24 (S–M, 0.5–1 d).
8. **DSPi Link / Wi-Fi UDP transport** (XL, last; needs multi-instance testing):
   second `Transport` impl with A5 framing, port 43715, locks, rate limits,
   timed-out-read retry, attribution by session (Mac `Link/*`, `WiFi/*`).

Rough total for steps 1–6: ~9–12 engineer-days; step 7: ~8–10; step 8 separate.

Key rule for implementers: when anything here is ambiguous, the Mac function
named next to it is the working implementation; the firmware `vendor/vc_page_*.c`
handler is the ground truth for payload layout.

---

## Appendix A — registry (all 307 commands)

Columns: id, name, dir (G/S/GS), address kind, GET length, SET length range,
flags, build guard, doc (truncated). Source: Mac `Protocol/dspi_commands.json`.

```
## PAGE 0x01 SYS rev2 — Discovery, identity, device name, last result, bootloader, system and stream telemetry
0x0110 PROTOCOL_INFO            G  addr=NONE       get=16    set=-      fl= build=None | Protocol magic, version, page count and transfer limits
0x0111 PAGE_LIST                G  addr=NONE       get=var   set=-      fl= build=None | Page number and revision of every implemented page
0x0112 PAGE_COMMANDS            G  addr=PAGE       get=64    set=-      fl= build=None | GET then SET bitmaps of the commands a page implements
0x0113 COMMAND_INFO             G  addr=PAGE_CMD   get=8     set=-      fl= build=None | Flags, sizes and address kind of one command
0x0114 LAST_RESULT              G  addr=NONE       get=8     set=-      fl= build=None | Result of the last request on this transport
0x0120 PLATFORM                 G  addr=NONE       get=7     set=-      fl= build=None | Platform ID, packed version, output count, then minor, patch and beta numbers
0x0121 SERIAL                   G  addr=NONE       get=16    set=-      fl= build=None | USB serial number string
0x0122 BUILD_INFO               G  addr=NONE       get=64    set=-      fl= build=None | Git describe and build date
0x0123 CORE1_MODE               G  addr=NONE       get=1     set=-      fl= build=None | Current core 1 mode: 0 idle, 2 EQ worker (1 is retired)
0x0124 DEVICE_NAME              GS addr=NONE       get=32    set=1-32   fl=DEFERRED,FLASH,RESTART build=None | Board name, NUL padded; a SET keeps at most 31 bytes
0x0130 ENTER_BOOTLOADER         S  addr=NONE       get=-     set=0      fl=RESTART,WIRED_ONLY build=None | Reboot into the USB bootloader after the reply has gone out
0x0140 SYSTEM_STATUS            G  addr=NONE       get=16    set=-      fl= build=None | clk_sys Hz, sample rate Hz, core mV, temperature cdeg, CPU loads
0x0141 USB_AUDIO_STATUS         G  addr=NONE       get=16    set=-      fl= build=None | USB audio packets, ring overruns, worst packet gap us, alt, mounted
0x0142 BUFFER_STATS             G  addr=NONE       get=44    set=-      fl= build=None | BufferStatsPacket; each read advances its sequence counter
0x0143 PIPELINE_STATS           G  addr=NONE       get=24    set=-      fl= build=None | Output ring underruns, drops, min prewrite, input gap us, background over budget, PWM late writes
0x0145 SPDIF_TX_STATS           G  addr=NONE       get=24    set=-      fl= build=None | USB audio packet gaps of 2 to 50 ms, total output DMA starvations, starvations of instances 0-3
0x014F STATS_RESET              S  addr=NONE       get=-     set=1      fl= build=None | Bitmask; bit 0 resets buffer watermarks and worst-gap fields
0x0150 PIN_STATE                G  addr=NONE       get=24    set=-      fl= build=None | Pin map generation, GPIO count, claim count, last restore substitutions, GPIO mask
0x0151 PIN_CLAIMS               G  addr=NONE       get=var   set=-      fl= build=None | Generation, entry count, then one 4-byte claim per pin use, sorted by GPIO
## PAGE 0x02 STORE rev1 — Preset slots, directory, startup, IO config persistence, factory reset, bulk parameters
0x0210 PRESET_SAVE              S  addr=PRESET     get=-     set=0      fl=DEFERRED,FLASH,RESTART build=None | Save the live state to a slot and make it active
0x0211 PRESET_LOAD              S  addr=PRESET     get=-     set=0      fl=DEFERRED,FLASH,RESTART build=None | Load a slot; an empty slot loads factory defaults
0x0212 PRESET_DELETE            S  addr=PRESET     get=-     set=0      fl=DEFERRED,FLASH,RESTART build=None | Erase a slot
0x0213 PRESET_NAME              GS addr=PRESET     get=32    set=1-32   fl=DEFERRED,FLASH,RESTART build=None | Slot name, NUL padded; a SET keeps at most 31 bytes
0x0214 PRESET_ACTIVE            G  addr=NONE       get=1     set=-      fl= build=None | Active slot
0x0215 DIRECTORY                G  addr=NONE       get=7     set=-      fl= build=None | Occupied mask u16, startup mode, default slot, last active, IO config mode, master volume mode
0x0216 STARTUP                  GS addr=NONE       get=2     set=2      fl=DEFERRED,FLASH,RESTART build=None | Startup mode and default slot
0x0220 OUTPUT_CONFIG_MODE       GS addr=NONE       get=1     set=1      fl=DEFERRED,FLASH,RESTART build=None | IO config persistence: 0 independent, 1 with preset; other values store 0
0x0221 OUTPUT_CONFIG_SAVE       S  addr=NONE       get=-     set=0      fl=DEFERRED,FLASH,RESTART build=None | Persist the live IO config to the device-wide block
0x0230 FACTORY_RESET            S  addr=NONE       get=-     set=0      fl=DEFERRED,RESTART build=None | Reset the live state to factory defaults; stored presets and radio settings are kept and no flash is written
0x0240 ALL_PARAMS               GS addr=NONE       get=5920  set=0      fl=BULK,DEFERRED,RESTART build=None | WireBulkParams V38; a SET must be the whole struct
0x0241 ALL_PARAMS_CHUNK         GS addr=OFFSET     get=var   set=0      fl=USB_ONLY,BULK,DEFERRED,RESTART build=None | WireBulkParams in pieces at a byte offset; offset 0 opens the session and SET chunks must follow in order
## PAGE 0x03 INPUT rev2 — Source select, S/PDIF RX, I2S RX, ADAT RX, LG Sound Sync, source names, AC-3 and DTS decode
0x0310 SOURCE                   GS addr=NONE       get=1     set=1      fl=DEFERRED,RESTART build=None | Active input source; a SET switches source on the main loop
0x0311 STATUS                   G  addr=NONE       get=12    set=-      fl= build=None | Active source, active channels, measured S/PDIF rate in mHz, VCXO trim in ppm x100
0x0312 SOURCE_NAME              GS addr=SOURCE     get=32    set=1-32   fl=DEFERRED,FLASH,RESTART build=None | User name of one input source; a leading NUL clears it
0x0320 SPDIF_RX_STATUS          G  addr=NONE       get=16    set=-      fl= build=None | S/PDIF receiver status packet
0x0321 SPDIF_RX_CH_STATUS       G  addr=NONE       get=24    set=-      fl= build=None | S/PDIF channel status bytes
0x0322 SPDIF_RX_PIN             GS addr=SPDIF_RX   get=1     set=1      fl=DEFERRED,RESTART build=None | GPIO of one S/PDIF input; 0xFF restores its default
0x0324 SPDIF_RX_CONFIG          G  addr=NONE       get=7     set=-      fl= build=None | Input count limit, block switch, block count, then one GPIO per input
0x0325 SPDIF_RX_PIN_AVAIL       G  addr=SPDIF_RX   get=24    set=-      fl= build=None | Pins one S/PDIF input could take: status, flags, generation, valid and free masks
0x0326 SPDIF_RX_COUNT           GS addr=NONE       get=1     set=1      fl= build=None | S/PDIF inputs in the block, 1 to 4; inputs 1 to N hold their pins while the block is on
0x0327 SPDIF_RX_ENABLE          GS addr=NONE       get=1     set=1      fl= build=None | S/PDIF input block switch, 0 or 1
0x0328 SPDIF_RX_BITSTREAM_STATUS G  addr=NONE       get=16    set=-      fl= build=None | IEC 61937 bitstream status: format, data type, mute, flags, burst fields, decode load and stream info
0x0330 I2S_RX_PIN               GS addr=I2S_PAIR   get=1     set=1      fl=DEFERRED,RESTART build=None | Data GPIO of one I2S RX stereo pair; 0xFF restores its default
0x0331 I2S_RX_CHANNELS          GS addr=NONE       get=1     set=1      fl=DEFERRED,RESTART build=None | I2S input channel count, 2, 4, 6 or 8
0x0332 I2S_RX_RATE              GS addr=NONE       get=4     set=4      fl=DEFERRED,RESTART build=None | Selected I2S and ADAT master rate in Hz: 44100, 48000 or 96000
0x0333 I2S_RX_PIN_AVAIL         G  addr=I2S_PAIR   get=24    set=-      fl= build=None | Pins one I2S RX pair could take: status, flags, generation, valid and free masks
0x0334 I2S_RX_ENABLE            GS addr=NONE       get=1     set=1      fl= build=None | I2S input block switch, 0 or 1; on holds the clock pair and counted data pins
0x0340 ADAT_RX_ENABLE           GS addr=NONE       get=1     set=1      fl= build=PICO_RP2350 | ADAT input enable
0x0341 ADAT_RX_PIN              GS addr=NONE       get=1     set=1      fl=DEFERRED,RESTART build=PICO_RP2350 | ADAT input GPIO; 0xFF clears it while the input is disabled
0x0342 ADAT_RX_CLOCK_MODE       GS addr=NONE       get=1     set=1      fl=DEFERRED,RESTART build=PICO_RP2350 | ADAT input clock mode, 0 master or 1 slave
0x0343 ADAT_RX_STATUS           G  addr=NONE       get=20    set=-      fl= build=PICO_RP2350 | ADAT input status packet
0x0344 ADAT_RX_PIN_AVAIL        G  addr=NONE       get=24    set=-      fl= build=PICO_RP2350 | Pins the ADAT input could take: status, flags, generation, valid and free masks
0x0350 LG_SOUND_SYNC_ENABLE     GS addr=NONE       get=1     set=1      fl= build=None | LG Sound Sync decoding enable
0x0351 LG_SOUND_SYNC_STATUS     G  addr=NONE       get=16    set=-      fl= build=None | LG Sound Sync status packet
0x0360 DECODE_CONFIG            GS addr=NONE       get=4     set=4      fl= build=None | AC-3 and DTS decode: u8 enable, u8 AC-3 DRC mode (0 off, 1 full, 2 half), u8 dialnorm mode (0 ignore, 1 apply)
## PAGE 0x04 OUTPUT rev1 — Output type, pins and PWM level, output latency, ADAT TX, DAC hardware mute
0x0410 TYPE                     GS addr=SLOT       get=1     set=1      fl=DEFERRED,RESTART build=None | Type of one output slot, 0 S/PDIF, 1 I2S or 2 PWM
0x0411 PIN                      GS addr=PIN_OUTPUT get=1     set=1      fl=DEFERRED,RESTART build=None | GPIO of one pin output (PWM: left); 0xFF restores its default; the right pin follows if the pair breaks
0x0412 PIN_AVAIL                G  addr=PIN_OUTPUT get=24    set=-      fl= build=None | Pins one pin output could take: status, flags, generation, valid and free masks
0x0413 PIN_R                    GS addr=PIN_OUTPUT get=1     set=1      fl=DEFERRED,RESTART build=None | PWM right-channel GPIO, the other output of the left pin's slice; 0xFF restores the left pin's partner
0x0414 PWM_PIN_AVAIL            G  addr=PIN_OUTPUT get=40    set=-      fl= build=None | Pins one PWM output could take, roles left and right: status, flags, generation, valid and free masks
0x0415 PWM_LEVEL                GS addr=SLOT       get=1     set=1      fl=DEFERRED,RESTART build=None | PWM quality level of one slot, 0 Low, 1 Medium, 2 High; stored for every type
0x0420 LATENCY                  GS addr=NONE       get=1     set=1      fl=DEFERRED,FLASH,RESTART build=None | Requested output latency option ID; NOT_PWM options are refused while a slot is PWM
0x0421 LATENCY_STATUS           G  addr=NONE       get=12    set=-      fl= build=None | Requested and effective latency, ring target, batch, pending flag, option count
0x0422 LATENCY_OPTIONS          G  addr=NONE       get=var   set=-      fl= build=None | Every latency option, 8 bytes each, with its effective latency now
0x0430 ADAT_TX_ENABLE           GS addr=NONE       get=1     set=1      fl=DEFERRED,RESTART build=PICO_RP2350 | ADAT output enable
0x0431 ADAT_TX_PIN              GS addr=NONE       get=1     set=1      fl=DEFERRED,RESTART build=PICO_RP2350 | ADAT output GPIO; 0xFF restores the default
0x0432 ADAT_TX_STATUS           G  addr=NONE       get=8     set=-      fl= build=PICO_RP2350 | ADAT output status packet
0x0433 ADAT_TX_PIN_AVAIL        G  addr=NONE       get=24    set=-      fl= build=PICO_RP2350 | Pins the ADAT output could take: status, flags, generation, valid and free masks
0x0440 DAC_MUTE_CONFIG          GS addr=NONE       get=16    set=16     fl=DEFERRED,FLASH,RESTART build=None | DAC hardware mute pin, polarity and timing
0x0441 DAC_MUTE_TEST            S  addr=NONE       get=-     set=0      fl=DEFERRED,RESTART build=None | Pulse the DAC hardware mute pin for about one second
0x0442 DAC_MUTE_PIN_AVAIL       G  addr=NONE       get=24    set=-      fl= build=None | Pins the DAC hardware mute could take: status, flags, generation, valid and free masks
## PAGE 0x05 ROUTE rev1 — Matrix, per-output controls, delays, channel names, preamp, master and user volume
0x0510 MATRIX_ROUTE             GS addr=IN_OUT     get=8     set=8      fl= build=None | One crosspoint: u8 enabled, u8 phase invert, u16 reserved, f32 gain dB
0x0520 OUTPUT_ENABLE            GS addr=OUTPUT     get=1     set=1      fl= build=None | Output enable, non-zero enables
0x0521 OUTPUT_GAIN              GS addr=OUTPUT     get=4     set=4      fl= build=None | Output gain, f32 dB
0x0522 OUTPUT_MUTE              GS addr=OUTPUT     get=1     set=1      fl= build=None | Output mute, byte stored as sent
0x0523 OUTPUT_DELAY             GS addr=OUTPUT     get=4     set=4      fl= build=None | Output delay, f32 ms, negative clamps to 0
0x0524 OUTPUT_ENABLE_CONFLICT   G  addr=OUTPUT     get=1     set=-      fl= build=None | 1 when enabling this output would collide with the core 1 mode; no output does, so always 0
0x0530 CHANNEL_DELAY            GS addr=CHANNEL    get=4     set=4      fl= build=None | Channel delay, f32 ms, negative clamps to 0
0x0531 CHANNEL_NAME             GS addr=CHANNEL    get=32    set=1-32   fl= build=None | Channel name, 32 bytes NUL padded; SET stores at most 31
0x0540 PREAMP                   GS addr=INPUT      get=4     set=4      fl= build=None | Input channel preamp, f32 dB, non-finite is VC_ERR_VALUE
0x0550 MASTER_VOLUME            GS addr=NONE       get=4     set=4      fl= build=None | Master volume ceiling, f32 dB, clamped to -128..0 (-128 mutes)
0x0551 MASTER_VOLUME_MODE       GS addr=NONE       get=1     set=1      fl=DEFERRED,FLASH,RESTART build=None | 0 independent, 1 per preset; other values store 0
0x0552 MASTER_VOLUME_SAVE       S  addr=NONE       get=-     set=0      fl=DEFERRED,FLASH,RESTART build=None | Save the live master volume as the independent value
0x0553 MASTER_VOLUME_SAVED      G  addr=NONE       get=4     set=-      fl= build=None | Saved independent master volume, f32 dB
0x0560 USER_VOLUME              GS addr=NONE       get=4     set=4      fl= build=None | User volume, f32 dB, clamped to -60..0, 1/256 dB steps
0x0561 USER_MUTE                GS addr=NONE       get=1     set=1      fl= build=None | User mute, non-zero mutes
## PAGE 0x06 FILTER rev1 — EQ and crossover bands, bypasses
0x0610 BAND                     GS addr=CH_BAND    get=16    set=16     fl=DEFERRED build=None | One PEQ or crossover band: u8 type, u8 bypass, u16 qp_x512, f32 freq, f32 Q, f32 gain dB
0x0611 BAND_BYPASS              GS addr=CH_BAND    get=1     set=1      fl=DEFERRED build=None | Bypass one band, exactly 1 bypasses
0x0612 EQ_BYPASS                GS addr=NONE       get=1     set=1      fl= build=None | Master EQ bypass, non-zero bypasses
## PAGE 0x07 DYN rev1 — Limiter, leveller, loudness
0x0710 LIMITER_ENABLE           GS addr=OUTPUT_ALL get=4     set=4      fl= build=None | Limiter enable as f32 (non-zero enables); linked outputs follow
0x0711 LIMITER_THRESHOLD        GS addr=OUTPUT_ALL get=4     set=4      fl= build=None | Limiter threshold, f32 dB, clamped to -30..0
0x0712 LIMITER_RELEASE          GS addr=OUTPUT_ALL get=4     set=4      fl= build=None | Limiter release, f32 ms, clamped to 10..1000
0x0713 LIMITER_LINK_GROUP       GS addr=OUTPUT_ALL get=4     set=4      fl= build=None | Limiter link group as f32, rounded and clamped to 0..4 (0 unlinked)
0x0718 LIMITER_METERS           G  addr=NONE       get=var   set=-      fl= build=None | Gain reduction per output, u16 in 0.01 dB
0x0719 LIMITER_STATUS           G  addr=NONE       get=4     set=-      fl= build=None | u8 engaged, u8 lookahead samples, u8 block samples, u8 output count
0x0720 LEVELLER_ENABLE          GS addr=NONE       get=1     set=1      fl= build=None | Leveller enable, non-zero enables
0x0721 LEVELLER_AMOUNT          GS addr=NONE       get=4     set=4      fl= build=None | Leveller amount, f32 percent, clamped
0x0722 LEVELLER_SPEED           GS addr=NONE       get=1     set=1      fl= build=None | Leveller speed index; out of range is VC_ERR_VALUE
0x0723 LEVELLER_MAX_GAIN        GS addr=NONE       get=4     set=4      fl= build=None | Leveller maximum gain, f32 dB, clamped
0x0724 LEVELLER_LOOKAHEAD       GS addr=NONE       get=1     set=1      fl= build=None | Leveller lookahead, non-zero enables
0x0725 LEVELLER_GATE            GS addr=NONE       get=4     set=4      fl= build=None | Leveller gate threshold, f32 dB, clamped
0x0726 LEVELLER_MASKS           GS addr=NONE       get=2     set=2      fl= build=None | Leveller u8 detector mask, u8 apply mask
0x0730 LOUDNESS_ENABLE          GS addr=NONE       get=1     set=1      fl= build=None | Loudness compensation enable, non-zero enables
0x0731 LOUDNESS_REF             GS addr=NONE       get=4     set=4      fl= build=None | Loudness reference SPL, f32, clamped
0x0732 LOUDNESS_INTENSITY       GS addr=NONE       get=4     set=4      fl= build=None | Loudness intensity, f32 percent, clamped
0x0733 LOUDNESS_MASK            GS addr=NONE       get=2     set=2      fl= build=None | Loudness output mask, u16
## PAGE 0x08 FX rev3 — Crossfeed, subharmonic synth, psychoacoustic bass, tube, upmixer, spatializer
0x0810 CROSSFEED_ENABLE         GS addr=NONE       get=1     set=1      fl=DEFERRED build=None | Crossfeed on or off (u8 bool)
0x0811 CROSSFEED_PRESET         GS addr=NONE       get=1     set=1      fl=DEFERRED build=None | Crossfeed preset (u8, 0 to CROSSFEED_PRESET_CUSTOM)
0x0812 CROSSFEED_FREQ           GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Custom preset cutoff in Hz (f32, clamped)
0x0813 CROSSFEED_FEED           GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Custom preset feed level in dB (f32, clamped)
0x0814 CROSSFEED_ITD            GS addr=NONE       get=1     set=1      fl=DEFERRED build=None | Interaural time delay on or off (u8 bool)
0x0815 CROSSFEED_OUTPUTS        GS addr=NONE       get=1     set=1      fl= build=None | Output pairs crossfeed applies to (u8 mask, masked to the slot count)
0x0820 SUBHARM_ENABLE           GS addr=NONE       get=1     set=1      fl=DEFERRED build=None | Subharmonic synth on or off (u8 bool)
0x0821 SUBHARM_LOW              GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | 24-36 Hz band level in dB (f32, clamped)
0x0822 SUBHARM_HIGH             GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | 36-56 Hz band level in dB (f32, clamped)
0x0823 SUBHARM_TOP              GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | 56-80 Hz band level in dB (f32, clamped)
0x0824 SUBHARM_BOOST            GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | LF boost in dB (f32, clamped)
0x0825 SUBHARM_MASK             GS addr=NONE       get=2     set=2      fl= build=None | Outputs the synth feeds (u16 mask)
0x0826 SUBHARM_SELECT           GS addr=NONE       get=1     set=1      fl=DEFERRED build=None | Selectivity mode (u8, clamped to SUBHARM_SELECT_MODE_MAX)
0x0827 SUBHARM_DEPTH            GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Selectivity depth in percent (f32, clamped)
0x0828 SUBHARM_HOLD             GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Selectivity hold in ms (f32, clamped)
0x0829 SUBHARM_CEILING          GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Output ceiling in dBFS (f32, clamped)
0x082A SUBHARM_LINK             GS addr=NONE       get=1     set=1      fl= build=None | Link output pairs (u8 bool)
0x082B SUBHARM_SOLO             GS addr=NONE       get=1     set=1      fl= build=None | Monitor the synth alone (u8 bool, never persisted)
0x082E SUBHARM_HEADROOM         G  addr=NONE       get=4     set=-      fl= build=None | Worst-case gain of the current settings in dB (f32)
0x082F SUBHARM_METER            G  addr=NONE       get=var   set=-      fl= build=None | Synth output level per output (u16 each, 0 to 32767)
0x0840 PSYBASS_ENABLE           GS addr=NONE       get=1     set=1      fl=DEFERRED build=None | Psychoacoustic bass on or off (u8 bool)
0x0841 PSYBASS_CUTOFF           GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Cutoff in Hz (f32, clamped)
0x0842 PSYBASS_HARMONICS        GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Harmonic mix level in dB (f32, clamped)
0x0843 PSYBASS_DRIVE            GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Odd-path drive in dB (f32, clamped)
0x0844 PSYBASS_CHARACTER        GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Even to odd character in percent (f32, clamped)
0x0845 PSYBASS_ORIGINAL         GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Original low-band level in dB (f32, clamped)
0x0846 PSYBASS_MASK             GS addr=NONE       get=2     set=2      fl= build=None | Outputs psychoacoustic bass applies to (u16 mask)
0x0860 TUBE_ENABLE              GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Tube preamp on or off (f32)
0x0861 TUBE_OUTPUT_MASK         GS addr=NONE       get=4     set=4      fl= build=None | Outputs the tube applies to (f32, rounded to u16)
0x0862 TUBE_TYPE                GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Tube type (f32, rounded and clamped); a stock type also rewrites its row
0x0863 TUBE_DRIVE               GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Drive in dB (f32, clamped)
0x0864 TUBE_BIAS                GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Bias in percent (f32, clamped)
0x0865 TUBE_ASYM                GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Asymmetry in dB (f32, clamped)
0x0866 TUBE_HARDNESS            GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Hardness in percent (f32, clamped)
0x0867 TUBE_SAG                 GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Sag in percent (f32, clamped)
0x0868 TUBE_RECTIFIER           GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Rectifier type (f32, rounded and clamped)
0x0869 TUBE_XFMR_ENABLE         GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Output transformer on or off (f32)
0x086A TUBE_XFMR_DAMPING        GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Transformer damping (f32, clamped)
0x086B TUBE_XFMR_RES            GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Transformer resonance in Hz (f32, clamped)
0x086C TUBE_MIX                 GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Wet mix in percent (f32, clamped)
0x086D TUBE_TRIM                GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Output trim in dB (f32, clamped)
0x0880 UPMIX_CONFIG             GS addr=INDEX      get=44    set=44     fl=DEFERRED build=PICO_RP2350 | Config of profile wValue, UpmixConfigPacket bytes 0 to 43
0x0881 UPMIX_STATUS             G  addr=NONE       get=32    set=-      fl= build=PICO_RP2350 | Live upmixer telemetry (UpmixStatus)
0x0882 UPMIX_ROUTE              GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Routing of one generated channel, wValue = (profile << 8) | channel (UpmixRoute; trim clamped, reserved flag b
0x0883 UPMIX_CONFIG_EXT         GS addr=INDEX      get=36    set=36     fl=DEFERRED build=PICO_RP2350 | Sources, active counts, back offset and routes of profile wValue, UpmixConfigPacket bytes 44 to 79
0x0890 UPMIX_ENABLE             GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Upmixer on or off (f32)
0x0891 UPMIX_CENTER_MODE        GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Centre mode (f32, rounded and clamped)
0x0892 UPMIX_SURROUND_MODE      GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Surround mode (f32, rounded and clamped to 0-2)
0x0893 UPMIX_STRENGTH           GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Strength in percent (f32)
0x0894 UPMIX_CENTER_WIDTH       GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Centre width in percent (f32)
0x0895 UPMIX_THRESHOLD          GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Correlation threshold in percent (f32)
0x0896 UPMIX_ATTACK             GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Steering attack in ms (f32)
0x0897 UPMIX_RELEASE            GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Steering release in ms (f32)
0x0898 UPMIX_DET_HPF            GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Detector high-pass in Hz (f32)
0x0899 UPMIX_SUR_DELAY          GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Surround delay in ms (f32)
0x089A UPMIX_SUR_HPF            GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Surround high-pass in Hz (f32)
0x089B UPMIX_SUR_LPF            GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Surround low-pass in Hz (f32)
0x089C UPMIX_DECORR             GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Surround decorrelation in percent (f32)
0x089D UPMIX_PRESENCE           GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Centre presence in dB (f32)
0x089E UPMIX_SOURCE_A           GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Source A input channel (f32, rounded; above 7 refused)
0x089F UPMIX_SOURCE_B           GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Source B input channel (f32, rounded; above 7 refused)
0x08A0 UPMIX_ACTIVE_COUNTS      GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Input counts served, bit k = 2(k+1) channels (f32, rounded; bits above 3 refused)
0x08A1 UPMIX_BACK_OFFSET        GS addr=INDEX      get=4     set=4      fl=DEFERRED build=PICO_RP2350 | Back pair arrival after the sides in ms (f32, stored as sent, used clamped to 0-10)
0x08B0 SPATIAL_CONFIG           GS addr=NONE       get=32    set=32     fl=DEFERRED build=None | Whole spatializer config (SpatialConfigPacket); floats clamped, a mode above 1 or a non-finite float refused
0x08B1 SPATIAL_ENABLE           GS addr=NONE       get=1     set=1      fl=DEFERRED build=None | Spatializer on or off (u8 bool)
0x08B2 SPATIAL_MODE             GS addr=NONE       get=1     set=1      fl=DEFERRED build=None | Mode: 0 width, 1 crosstalk cancellation (u8; above 1 refused)
0x08B3 SPATIAL_PAIRS            GS addr=NONE       get=1     set=1      fl= build=None | Output pairs it runs on (u8 mask, masked to the pair count)
0x08B4 SPATIAL_WIDTH            GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Side width above the shelf corner in percent (f32, clamped 0-200)
0x08B5 SPATIAL_BASS_WIDTH       GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Side width below the shelf corner in percent (f32, clamped 0-200)
0x08B6 SPATIAL_SHELF            GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Width shelf corner in Hz (f32, clamped 100-1500)
0x08B7 SPATIAL_SPAN             GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Speaker half-angle for crosstalk cancellation in degrees (f32, clamped 5-30)
0x08B8 SPATIAL_ATTEN            GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Crosstalk cancellation attenuation per pass in dB (f32, clamped 2.5-20)
0x08B9 SPATIAL_MID              GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Crosstalk cancellation mid-path amount in percent (f32, clamped 0-100)
0x08BA SPATIAL_TRIM             GS addr=NONE       get=4     set=4      fl=DEFERRED build=None | Spatializer output trim in dB (f32, clamped -12-0)
## PAGE 0x09 MEAS rev1 — Level meters, clip flags, spectrum analyser, signal generator
0x0910 LEVELS                   G  addr=NONE       get=var   set=-      fl= build=None | Peaks per channel (u16 each), cpu0, cpu1, u32 clip flags, active input count
0x0911 CLIP_FLAGS               G  addr=NONE       get=4     set=-      fl= build=None | Latched clip flags (u32); reading does not clear them
0x0912 CLIP_CLEAR               S  addr=NONE       get=-     set=0      fl= build=None | Clear the latched clip flags
0x0920 RTA_CONFIG               GS addr=NONE       get=12    set=12     fl=DEFERRED build=None | Analyser config (RtaConfig); applied by the main loop
0x0921 RTA_CAPS                 G  addr=NONE       get=16    set=-      fl= build=None | Analyser capabilities (RtaCaps)
0x0922 RTA_BAND_CENTRES         G  addr=INDEX      get=var   set=-      fl= build=None | Band centre table chunk n: up to 32 u16 Hz values
0x0923 RTA_BANDS                G  addr=INDEX      get=82    set=-      fl=KEEPALIVE build=None | Latest band frame for one channel at the tap (RtaBandFrame)
0x0924 RTA_BINS                 G  addr=OFFSET     get=var   set=-      fl=KEEPALIVE build=None | Published bin frame from a byte offset, read in chunks
0x0925 RTA_STATUS               G  addr=NONE       get=24    set=-      fl= build=None | Analyser status (RtaStatus); not a keepalive
0x0926 RTA_BANDS_ALL            G  addr=NONE       get=var   set=-      fl=USB_ONLY,BULK,KEEPALIVE build=None | Band frames of every live channel, back to back
0x0928 RTA_START                S  addr=NONE       get=-     set=0      fl= build=None | Start the analyser
0x0929 RTA_STOP                 S  addr=NONE       get=-     set=0      fl= build=None | Stop the analyser
0x092A RTA_RESET                S  addr=NONE       get=-     set=0      fl= build=None | Clear averages and peaks
0x0940 SIGGEN_CONFIG            GS addr=NONE       get=36    set=36     fl= build=None | Signal generator config (SiggenConfig); restarts a running generator
0x0941 SIGGEN_STATUS            G  addr=NONE       get=16    set=-      fl= build=None | Signal generator status (SiggenStatus)
0x0942 SIGGEN_CAPS              G  addr=NONE       get=8     set=-      fl= build=None | Signal generator capabilities header (SiggenCapsHeader)
0x0943 SIGGEN_TYPE_DESC         G  addr=INDEX      get=62    set=-      fl= build=None | Description of one signal type (SiggenTypeDesc)
0x0948 SIGGEN_START             S  addr=NONE       get=-     set=0      fl= build=None | Start, or restart, with the applied config
0x0949 SIGGEN_STOP              S  addr=NONE       get=-     set=0      fl= build=None | Fade out, then stop
0x094A SIGGEN_STOP_NOW          S  addr=NONE       get=-     set=0      fl= build=None | Stop at once, no fade
## PAGE 0x0A CS rev1 — Control Surfaces
0x0A10 CAPS                     G  addr=NONE       get=52    set=-      fl= build=None | Capability header and component type table
0x0A11 NOUN_DESC                G  addr=CS_NOUN    get=12    set=-      fl= build=None | Descriptor of one noun
0x0A12 STATUS                   G  addr=NONE       get=41    set=-      fl= build=None | Last deferred result, dirty flag, per-slot and IR status
0x0A13 EXT_STATUS               G  addr=NONE       get=24    set=-      fl= build=None | Group and macro limits, validity and the running macro
0x0A18 SAVE                     S  addr=NONE       get=-     set=0      fl=DEFERRED,FLASH,RESTART build=None | Persist the whole live configuration
0x0A19 REVERT                   S  addr=NONE       get=-     set=0      fl=DEFERRED build=None | Discard the live preview and re-apply the stored configuration
0x0A20 BINDING                  GS addr=CS_SLOT    get=24    set=24     fl=DEFERRED build=None | One binding, live preview
0x0A21 SLOT_NAME                GS addr=CS_SLOT    get=32    set=1-32   fl=DEFERRED build=None | Slot name, NUL padded; a single NUL clears it
0x0A22 BINDING_PIN_AVAIL        G  addr=CS_SLOT_TYPE get=80    set=-      fl= build=None | Pins a binding of one type in one slot could take: status, flags, generation, masks, shareable
0x0A30 IR_CMD                   GS addr=CS_SUB     get=16    set=16     fl=DEFERRED build=None | One IR command, live preview
0x0A31 IR_LEARN_STATUS          G  addr=NONE       get=8     set=-      fl= build=None | Learn state, protocol and the last learned code
0x0A32 IR_LEARN_ARM             S  addr=NONE       get=-     set=0      fl= build=None | Arm IR learn on the live receiver
0x0A33 IR_LEARN_CANCEL          S  addr=NONE       get=-     set=0      fl= build=None | Cancel IR learn
0x0A40 GROUP                    GS addr=CS_GROUP   get=40    set=40     fl=DEFERRED build=None | One target group, live preview
0x0A50 MACRO                    G  addr=CS_MACRO   get=132   set=-      fl= build=None | Whole macro: header and every step
0x0A51 MACRO_HEADER             GS addr=CS_MACRO   get=36    set=36     fl=DEFERRED build=None | Macro name and step count
0x0A52 MACRO_STEP               GS addr=CS_MACRO_STEP get=12    set=12     fl=DEFERRED build=None | One macro step, address (step << 8) | macro
0x0A58 MACRO_FIRE               S  addr=CS_MACRO   get=-     set=0      fl=DEFERRED build=None | Run a macro; an empty macro is a no-op
0x0A59 MACRO_CANCEL             S  addr=NONE       get=-     set=0      fl= build=None | Stop the running macro
0x0A60 AUX_STATE                GS addr=CS_SLOT    get=1     set=1      fl= build=None | Aux output on or off
0x0A61 AUX_LEVEL                GS addr=CS_SLOT    get=2     set=2      fl= build=None | Aux PWM level, 8.8 percent, clamped to 100
0x0A62 AUX_ALL                  G  addr=NONE       get=48    set=-      fl= build=None | 16 state bytes then 16 levels; non-aux slots read zero
0x0A70 DISPLAY_CONFIG           GS addr=NONE       get=12    set=12     fl=DEFERRED build=None | Display mode, timing, brightness, flags and text scroll step
0x0A71 DISPLAY_CAPS             G  addr=NONE       get=4     set=-      fl= build=None | Display page count and model count
0x0A72 DISPLAY_PAGE             GS addr=CS_PAGE    get=4     set=4      fl=DEFERRED build=None | One display page; all zero is empty
0x0A73 DISPLAY_STATUS           G  addr=NONE       get=8     set=-      fl= build=None | Link state, shown page, live model and I2C NAK count
## PAGE 0x0B XPORT rev1 — UART and I2C control transports
0x0B10 UART_CONFIG              GS addr=NONE       get=8     set=8      fl=SET_USB_ONLY,DEFERRED,FLASH,RESTART build=None | Stored UART control config; the apply result is in STATUS
0x0B11 I2C_CONFIG               GS addr=NONE       get=8     set=8      fl=SET_USB_ONLY,DEFERRED,FLASH,RESTART build=None | Stored I2C target control config; the apply result is in STATUS
0x0B12 STATUS                   G  addr=NONE       get=8     set=-      fl= build=None | Last apply result and live state of each control transport
0x0B13 UART_PIN_AVAIL           G  addr=NONE       get=72    set=-      fl= build=None | UART TX and RX pins by instance: status, flags, generation, valid and free masks
0x0B14 I2C_PIN_AVAIL            G  addr=NONE       get=72    set=-      fl= build=None | I2C SDA and SCL pins by instance: status, flags, generation, valid and free masks
## PAGE 0x0C CLOCK rev1 — I2S clock pins and modes, MCK
0x0C10 I2S_BCK_PIN              GS addr=ROLE       get=1     set=1      fl=DEFERRED,RESTART build=None | BCK GPIO of role 0 master or unified, 1 slave (LRCLK is BCK + 1); 0xFF restores the default
0x0C11 I2S_CLOCK_PIN_MODE       GS addr=NONE       get=1     set=1      fl=DEFERRED,RESTART build=None | 0 one clock pair for both modes, 1 a separate slave pair
0x0C12 I2S_CLOCK_MODE           GS addr=NONE       get=1     set=1      fl=DEFERRED,RESTART build=None | I2S clock mode, 0 master or 1 slave
0x0C13 I2S_SLAVE_STATUS         G  addr=NONE       get=16    set=-      fl= build=None | I2S slave clock lock state and measured rate
0x0C14 I2S_BCK_PIN_AVAIL        G  addr=ROLE       get=24    set=-      fl= build=None | BCK pins one clock pair could take (LRCLK is BCK + 1): status, flags, generation, valid and free masks
0x0C20 MCK_ENABLE               GS addr=NONE       get=1     set=1      fl= build=None | MCK output enable
0x0C21 MCK_PIN                  GS addr=NONE       get=1     set=1      fl= build=None | MCK GPIO, a clk_gpout pin; 0xFF restores the default
0x0C22 MCK_MULTIPLIER           GS addr=NONE       get=1     set=1      fl= build=None | MCK multiplier, 0 for 128x or 1 for 256x
0x0C23 MCK_PIN_AVAIL            G  addr=NONE       get=24    set=-      fl= build=None | Pins MCK could take: status, flags, generation, valid and free masks
## PAGE 0x0D RADIO rev1 — Wireless radio status, Wi-Fi join and settings, Bluetooth status
0x0D10 STATUS                   G  addr=NONE       get=32    set=-      fl= build=DSPI_RADIO | u8 state, error, failing step, step; u32 boot ms; u16 chip id; u8 rev, flags; u8[6] MAC; u16 boots, ups, failu
0x0D11 FW_VERSION               G  addr=NONE       get=80    set=-      fl= build=DSPI_RADIO | Radio firmware 'ver' string, NUL padded
0x0D12 BUS_STATS                G  addr=NONE       get=52    set=-      fl= build=DSPI_RADIO | u32 x13: transfers, F2 in, F2 out, status errors, credit stalls, worst poll us, worst boot step us, discards, 
0x0D13 RESTART                  S  addr=NONE       get=-     set=0      fl=USB_ONLY,RESTART build=DSPI_RADIO | Power-cycle the radio and boot it again
0x0D14 PRESENCE                 G  addr=NONE       get=8     set=-      fl= build=DSPI_RADIO | u8 1 no radio fitted (plain Pico; the radio stays off and RADIO.STATUS error is NO_RADIO 17), 0 radio assumed 
0x0D20 WIFI_SSID                GS addr=NONE       get=33    set=1-32   fl=SET_USB_ONLY build=DSPI_RADIO | GET stored network: u8 length, SSID[32]. SET stages a new SSID (1 to 32 bytes) for WIFI_COMMIT
0x0D21 WIFI_PASSPHRASE          S  addr=INDEX      get=-     set=1-32   fl=USB_ONLY build=DSPI_RADIO | SET only: passphrase bytes, wValue half 0 (bytes 0 to 31, starts over) or 1 (bytes 32 to 63); 64 hex digits be
0x0D22 WIFI_COUNTRY             GS addr=NONE       get=6     set=2      fl=DEFERRED,FLASH,RESTART build=DSPI_RADIO | GET: char[2] stored, char[2] in use, u8 flags (1 radio refused the stored code, 2 write queued), 0. SET: two l
0x0D23 WIFI_COMMIT              S  addr=NONE       get=-     set=1      fl=SET_USB_ONLY,DEFERRED,FLASH build=DSPI_RADIO | SET u8 security (0 auto, 1 open, 2 WPA2, 3 WPA3, 4 WPA2/WPA3): store the staged network and join
0x0D24 WIFI_FORGET              S  addr=NONE       get=-     set=1      fl=SET_USB_ONLY,DEFERRED,FLASH build=DSPI_RADIO | SET u8 scope: 0 the Wi-Fi network, 1 every radio setting (country, enables, bonds), 2 every Bluetooth pairing 
0x0D25 WIFI_STATUS              G  addr=NONE       get=40    set=-      fl= build=DSPI_RADIO | u8 state, reason, security, flags; i8 RSSI; u8 channel; u8[6] BSSID; u16 attempts, joins, losses; u8 auth fail
0x0D26 WIFI_ENABLE              GS addr=NONE       get=1     set=1      fl=DEFERRED,FLASH build=DSPI_RADIO | u8 0 or 1: join the stored network
0x0D27 WIFI_SCAN                GS addr=NONE       get=16    set=1-33   fl= build=DSPI_RADIO | GET: u8 state (0 idle, 1 waiting, 2 running, 3 done, 4 failed), entries, capacity, flags (1 results held, 2 di
0x0D28 WIFI_SCAN_RESULTS        G  addr=INDEX      get=var   set=-      fl= build=DSPI_RADIO | wValue first entry: u8 total, first, count (up to 5), entry size 44; then entries: u8 SSID length, SSID[32], B
0x0D30 NET_STATUS               G  addr=NONE       get=68    set=-      fl= build=DSPI_RADIO | u8 DHCP state, flags (1 link up, 2 address in use), NAKs, declines; u8[4] IP, mask, router, DHCP server; u32 l
0x0D31 MDNS_STATUS              G  addr=NONE       get=56    set=-      fl= build=DSPI_RADIO | u8 state (0 off, 1 joining group, 2 probing, 3 announcing, 4 on, 5 goodbye), flags (1 UDP control on, 2 groups
0x0D40 CTRL_CONFIG              GS addr=NONE       get=8     set=4      fl=SET_USB_ONLY,DEFERRED,FLASH build=DSPI_RADIO | GET u8 stored enable bits (1 UDP, 2 BLE, 4 open mode: no token check), flags (1 token provisioned, 2 write que
0x0D41 CTRL_TOKEN               S  addr=NONE       get=-     set=8      fl=USB_ONLY,DEFERRED,FLASH build=DSPI_RADIO | SET only: the 8-byte wireless control token; all zero removes it. Never readable
0x0D42 CTRL_STATUS              G  addr=NONE       get=40    set=-      fl= build=DSPI_RADIO | u8 flags (1 UDP on, 2 token provisioned, 4 peer registered, 8 address bound), wire version; u16 port; u8[4] pe
0x0D43 AIRPLAY_CONFIG           GS addr=NONE       get=4     set=1      fl=SET_USB_ONLY,DEFERRED,FLASH build=defined(DSPI_RADIO_AIRPLAY) | GET u8 stored enable (0 or 1), flags (1 write queued, 2 receiver on), queued enable, 0. SET u8 0 or 1: store t
0x0D44 AIRPLAY_STATUS           G  addr=NONE       get=92    set=-      fl= build=defined(DSPI_RADIO_AIRPLAY) | u8 flags (1 on, 2 working memory leased, 4 large-frame buffer lent, 8 session key ready, 16 advertised, 32 on 
0x0D45 AIRPLAY_STREAM           GS addr=INDEX      get=240   set=1-3    fl= build=defined(DSPI_RADIO_AIRPLAY) | GET wValue 0 this session, 1 every session: u8 flags (1 leased, 2 ring on, 4 playing, 8 timeline locked, 16 ke
0x0D46 CTRL_HOLDER              G  addr=NONE       get=56    set=-      fl= build=DSPI_RADIO | u8 flags (1 held, 2 open mode live, 4 holder anonymous, 8 control-taken notice owed), 0; u16 holder ms left; u
0x0D47 TELEMETRY                GS addr=NONE       get=24    set=10     fl= build=DSPI_RADIO | SET (UDP holder only, else VC_ERR_BLOCKED): u16 interval ms (0 ends it, else clamped to 33 to 5000), u16 secti
0x0D50 BT_STATUS                G  addr=NONE       get=92    set=-      fl= build=DSPI_RADIO | u8 state, error, failing step, step; u8[6] BD_ADDR read back (MSB first); u8 HCI ver, LMP ver; u16 HCI rev, ma
0x0D54 BT_AUDIO_STATUS          G  addr=NONE       get=256   set=-      fl= build=DSPI_RADIO | u8 flags (1 on, 2 host running, 4 controller ready, 8 phone connected, 16 link encrypted, 32 streaming, 64 on 
0x0D55 BT_CONFIG                GS addr=NONE       get=4     set=1      fl=SET_USB_ONLY,DEFERRED,FLASH build=DSPI_RADIO | GET u8 stored config (1 audio sink on, 2 discoverable, 4 connectable, 8 auto switch: reachable whatever the in
0x0D56 BT_REMOTE                GS addr=NONE       get=8     set=1      fl= build=DSPI_RADIO | SET u8 action, a press and release sent to the phone (1 play, 2 pause, 3 stop, 4 next track, 5 previous track,
0x0D57 BT_NOW_PLAYING           G  addr=NONE       get=172   set=-      fl= build=DSPI_RADIO | u8 flags (1 AVRCP channel open, 2 the phone is registered for track changes, 4 for play status changes, 8 it r
## PAGE 0xF0 DIAG rev1 — Bench and diagnostic commands with no stability promise
0xF010 CLOCK_DIAG               G  addr=NONE       get=var   set=-      fl= build=DSPI_CLOCK_DIAG | Latest 1 Hz ClockDiagPacket snapshot
0xF020 LOOPBACK_STATS           G  addr=NONE       get=8     set=-      fl= build=DSPI_LOOPBACK | Loopback capture overflow and underrun frame counts
0xF030 LOOP_PROF_SECTION        G  addr=INDEX      get=4     set=-      fl= build=DSPI_LOOP_PROF | Worst time of main-loop section wValue (LOOP_PROF_SECTION_LIST)
0xF031 LOOP_PROF_JOB            G  addr=INDEX      get=4     set=-      fl= build=DSPI_LOOP_PROF | Worst step of background job wValue (BG_JOB_LIST)
0xF032 LOOP_PROF_COMMAND        G  addr=PAGE_CMD   get=4     set=-      fl= build=DSPI_LOOP_PROF | Worst handler time of paged command wValue, GET and SET together
0xF033 LOOP_PROF_BG_PACE        GS addr=NONE       get=2     set=2      fl= build=DSPI_LOOP_PROF | Background pacing n: above 1, one unit per step on one pass in n; 0 sets 1
0xF034 LOOP_PROF_RESET          S  addr=NONE       get=-     set=0      fl= build=DSPI_LOOP_PROF | Zero every section, job and command worst time
0xF040 EQ_PROF                  G  addr=NONE       get=48    set=-      fl= build=DSPI_EQ_PROF | Per core: u64 cycles, u32 calls, u32 samples, u32 min call cycles, u32 its samples
0xF041 EQ_PROF_RESET_MIN        S  addr=NONE       get=-     set=0      fl= build=DSPI_EQ_PROF | Restart the per-call minimum on both cores
0xF050 WIRECAP_ARM              S  addr=NONE       get=-     set=10     fl= build=DSPI_WIRECAP | Start a one-shot pin capture: u8 base, u8 count, u16 div int, u8 div frac, u8 0, u32 bytes (0 aborts)
0xF051 WIRECAP_STATUS           G  addr=NONE       get=32    set=-      fl= build=DSPI_WIRECAP | Capture state, RXSTALL flag, pins, clk_sys Hz, divider, PIO, bytes, buffer size, sequence
0xF052 WIRECAP_READ             G  addr=INDEX      get=var   set=-      fl= build=DSPI_WIRECAP | Captured bytes, 256-byte chunk wValue
0xF053 WIRECAP_CLKGEN           GS addr=NONE       get=24    set=5      fl= build=DSPI_WIRECAP | I2S clock generator on GPIO 24/25: SET u8 enable, u32 rate; GET status
0xF054 WIRECAP_CLKGEN_GLITCH    S  addr=NONE       get=-     set=2      fl= build=DSPI_WIRECAP | Inject one clock glitch: u8 kind (1 runt, 2 missing BCK, 3 LRCLK early, 4 late), u8 cells
0xF055 WIRECAP_RATE             S  addr=NONE       get=-     set=4      fl= build=DSPI_WIRECAP | Request an output rate change through the host path, u32 Hz (USB input only)
0xF060 AC3_BENCH_RUN            S  addr=NONE       get=-     set=5      fl= build=DSPI_AC3_BENCH | Start a decode bench run: u8 codec (0 AC-3, 1 DTS), u32 passes over the embedded frames (0 runs 10)
0xF061 AC3_BENCH_RESULT         G  addr=NONE       get=48    set=-      fl= build=DSPI_AC3_BENCH | Ac3BenchResult of the last or current run: state, RAM level, frames, checksum, timings
0xF062 DTS_PROF                 G  addr=INDEX      get=40    set=-      fl= build=DSPI_AC3_BENCH | Stage wValue, +0x100 for the bench copy: u64 cycles, u32 calls, units, min, max, u64 handler cycles, u32 XIP a
0xF063 DTS_PROF_INFO            G  addr=INDEX      get=64    set=-      fl= build=DSPI_AC3_BENCH | wValue 0 live, 1 bench copy: u32 stages, clk_sys Hz, XIP acc/hit x3, meter us, u64 bench cycles, u32 frames, m
0xF064 DTS_PROF_RESET           S  addr=NONE       get=-     set=0      fl= build=DSPI_AC3_BENCH | Zero the live DTS stage totals
0xF065 DTS_PROF_IRQ             G  addr=INDEX      get=8     set=-      fl= build=DSPI_AC3_BENCH | Exception number wValue, +0x100 for the bench copy: u32 handler cycles, u32 count, inside decode windows
0xF070 RADIO_BUS_PAUSE          GS addr=NONE       get=28    set=3      fl= build=DSPI_RADIO_BENCH | SET u8 fn (1 F1, 2 F2), u16 hold ms: one stalled read across passes. GET u8 state, fn, u16 ms, u32 runs, misma
0xF071 RADIO_UPLOAD_VERIFY      GS addr=NONE       get=20    set=0      fl=USB_ONLY,RESTART build=DSPI_RADIO_BENCH | SET restarts the radio with a chip RAM readback. GET u8 state, match, u16 0, u32 blob CRC, read CRC, first mis
0xF072 BT_SNOOP_READ            G  addr=OFFSET     get=var   set=-      fl= build=DSPI_RADIO_BENCH | HCI capture since the last radio restart from byte offset wValue: u16 bytes logged, records dropped, then up t
0xF074 USB_HEALTH               G  addr=NONE       get=52    set=-      fl= build=DSPI_RADIO_BENCH | u32 SETUPs queued, EP0 stages done; u16 bus resets, unplugs, suspends, resumes, mounts, unmounts; u8[8] last S
0xF075 RADIO_CTRL_ENABLE        GS addr=NONE       get=1     set=1      fl=USB_ONLY,DEFERRED,FLASH build=DSPI_RADIO_BENCH | u8 stored wireless control enable bits (RADIO_CTRL_*), kept by factory reset; SET queues a write
0xF076 RADIO_POLL_PEAKS         GS addr=NONE       get=60    set=0      fl= build=DSPI_RADIO_BENCH | u16 peak us per phase (BT bring-up, Wi-Fi idle, connecting, joined, scan), u16 worst us, u16[4] its split (ser
0xF077 RADIO_NET_RENEW          S  addr=NONE       get=-     set=1      fl=USB_ONLY build=DSPI_RADIO_BENCH | SET u8 1 renew now (T1), 2 rebind now (T2), 3 expire the lease now; ignored without a lease
0xF078 RADIO_TCP_STATUS         G  addr=NONE       get=44    set=-      fl= build=DSPI_RADIO_BENCH | u8 state (TcpState), flags, retries, last end reason; u16 our port, peer port; u32 peer IPv4; u16 peer window,
0xF079 RADIO_BIG_STATUS         GS addr=NONE       get=44    set=1-5    fl= build=DSPI_RADIO_BENCH | GET u32 datagrams, payload bytes, sum of payload bytes as little-endian u32 words, sequence numbers missed, ou
0xF07A RADIO_RSA_BENCH          GS addr=NONE       get=40    set=1      fl= build=defined(DSPI_RADIO_BENCH) && defined(DSPI_RADIO_AIRPLAY) | SET u8 op (1 RSA sign, 2 RSA-OAEP unwrap, 3 AES-CBC over 32 x 1,408 B) starts it as a background job (steps ca
0xF07B RADIO_PATH_PROF          GS addr=NONE       get=56    set=1-2    fl= build=DSPI_RADIO_BENCH | GET u32 large frames; u16 last and worst us for the checks and checksums, the datagram hook, the whole frame; 
0xF07C RADIO_SBC_BENCH          GS addr=NONE       get=32    set=1      fl= build=DSPI_RADIO_BENCH | SET u8 passes over the 24 bench frames (0 means 1) starts the decode as a background job, one SBC block per un
0xF07D USB_EP0_STATE            G  addr=NONE       get=32    set=-      fl= build=DSPI_RADIO_BENCH | u32 SETUPs the USB IRQ saw (queued or not), SETUPs queued, EP0 STALLs armed, SIE_STATUS, INTE; u16 EP0 IN, OUT
0xF07E BT_INJECT                GS addr=NONE       get=16    set=6      fl= build=DSPI_RADIO_BENCH | SET u8 mode (0 stop: the queue plays out as after a suspend; 1 start at 44.1 kHz; 2 start at 48 kHz; 3 and 4 t
0xF07F BT_PROF                  GS addr=INDEX      get=256   set=0      fl= build=DSPI_BT_PROF | GET wValue first bucket: u32 us since the last clear, main-loop passes since it, clk_sys Hz; u8 buckets (41), 
0xF080 BT_HEADROOM              GS addr=INDEX      get=256   set=0      fl= build=DSPI_RADIO_BENCH | Both pages start u8 flags (1 Bluetooth selected, 2 running, 4 settled: windows count, 8 reference taken), bins
0xF081 RADIO_SBC_PROF           G  addr=INDEX      get=92    set=-      fl= build=DSPI_SBC_PROF | wValue 0 Q31 frames, 1 PCM16 frames. u8 stages (6), wValue, u16 0; u32 clk_sys Hz, frames, fastest frame cycle
307
```

## Appendix B — every 1.1.6 opcode → 1.1.7 (from legacy_map.json)

Format: old code, old name, old direction (W = OUT with data, R = IN read, WR = write-as-read IN returning a status byte), then OUT = mapping of the old OUT form, IN = mapping of the old IN form. `wV=` gives the new wValue (from old wValue bits); no `wV=` means the old wValue passes through as the address. `act_*` = 1.1.7 action whose result is turned back into the old status byte by status family (pin / preset / flash / ack1, see §1.4).

```
0x03 OUTPUT_LATENCY                     W+R  OUT OUTPUT.LATENCY(0x0420) | IN split(old>>0&0xFFFF){0:OUTPUT.LATENCY_STATUS(0x0421) wV=0; 1:OUTPUT.LATENCY_OPTIONS(0x0422) wV=0} 
0x04 SET_CS_AUX_STATE                   W    OUT CS.AUX_STATE(0x0A60) wV=old&0xFF | IN - 
0x05 GET_CS_AUX_STATE                   R    OUT - | IN split(old>>0&0xFFFF){65535:CS.AUX_ALL(0x0A62) wV=0; else:CS.AUX_STATE(0x0A60)} 
0x06 SET_CS_AUX_LEVEL                   W    OUT CS.AUX_LEVEL(0x0A61) wV=old&0xFF | IN - 
0x07 GET_CS_AUX_LEVEL                   R    OUT - | IN CS.AUX_LEVEL(0x0A61) 
0x08 RTA_SET_CONFIG                     W    OUT MEAS.RTA_CONFIG(0x0920) | IN - note="1.1.6 STALLed a rejected config, so this rejection is not swallowed"
0x09 RTA_GET_CONFIG                     R    OUT - | IN MEAS.RTA_CONFIG(0x0920) 
0x0A RTA_GET_CAPS                       R    OUT - | IN split(old>>0&0xFFFF){0:MEAS.RTA_CAPS(0x0921) wV=0; else:MEAS.RTA_BAND_CENTRES(0x0922) wV=old} 
0x0B RTA_GET_BANDS                      R    OUT - | IN MEAS.RTA_BANDS(0x0923) 
0x0C RTA_GET_BINS                       R    OUT - | IN MEAS.RTA_BINS(0x0924) 
0x0D RTA_GET_STATUS                     R    OUT - | IN MEAS.RTA_STATUS(0x0925) 
0x0E RTA_CONTROL                        WR   OUT - | IN split(old>>0&0xFF){0:act_addr:{"target": "MEAS.RTA_STOP(0x0929)", "status": "ack1", "addr": {"const": 0}}; 1:act_addr:{"target": "MEAS.RTA_START(0x0928)", "status": "ack1", "addr": {"const": 0}}; 2:act_addr:{"target": "MEAS.RTA_RESET(0x092A)", "status": "ack1", "addr": {"const": 0}}} 
0x0F RTA_GET_BANDS_ALL                  R    OUT - | IN MEAS.RTA_BANDS_ALL(0x0926) 
0x10 SET_SUBHARM                        W    OUT FX.SUBHARM_ENABLE(0x0820) | IN - 
0x11 GET_SUBHARM                        R    OUT - | IN FX.SUBHARM_ENABLE(0x0820) 
0x12 SET_SUBHARM_LOW                    W    OUT FX.SUBHARM_LOW(0x0821) | IN - 
0x13 GET_SUBHARM_LOW                    R    OUT - | IN FX.SUBHARM_LOW(0x0821) 
0x14 SET_SUBHARM_HIGH                   W    OUT FX.SUBHARM_HIGH(0x0822) | IN - 
0x15 GET_SUBHARM_HIGH                   R    OUT - | IN FX.SUBHARM_HIGH(0x0822) 
0x16 SET_SUBHARM_BOOST                  W    OUT FX.SUBHARM_BOOST(0x0824) | IN - 
0x17 GET_SUBHARM_BOOST                  R    OUT - | IN FX.SUBHARM_BOOST(0x0824) 
0x18 SET_SUBHARM_MASK                   W    OUT FX.SUBHARM_MASK(0x0825) | IN - 
0x19 GET_SUBHARM_MASK                   R    OUT - | IN FX.SUBHARM_MASK(0x0825) 
0x1A GET_SUBHARM_HEADROOM               R    OUT - | IN FX.SUBHARM_HEADROOM(0x082E) 
0x1B SET_SUBHARM_TOP                    W    OUT FX.SUBHARM_TOP(0x0823) | IN - 
0x1C GET_SUBHARM_TOP                    R    OUT - | IN FX.SUBHARM_TOP(0x0823) 
0x1D SET_SUBHARM_SELECT                 W    OUT FX.SUBHARM_SELECT(0x0826) | IN - 
0x1E GET_SUBHARM_SELECT                 R    OUT - | IN FX.SUBHARM_SELECT(0x0826) 
0x1F GET_SUBHARM_METER                  R    OUT - | IN FX.SUBHARM_METER(0x082F) 
0x20 SET_CS_GROUP                       W    OUT CS.GROUP(0x0A40) | IN - 
0x21 GET_CS_GROUP                       R    OUT - | IN CS.GROUP(0x0A40) 
0x22 SET_CS_MACRO                       W    OUT CS.MACRO_HEADER(0x0A51) | IN - 
0x23 GET_CS_MACRO                       R    OUT - | IN CS.MACRO(0x0A50) 
0x24 SET_CS_MACRO_STEP                  W    OUT CS.MACRO_STEP(0x0A52) | IN - 
0x25 CS_MACRO_FIRE                      WR   OUT - | IN split(old>>0&0xFFFF){65535:act_addr:{"target": "CS.MACRO_CANCEL(0x0A59)", "status": "ack1", "addr": {"const": 0}}; else:act_addr:{"target": "CS.MACRO_FIRE(0x0A58)", "status": "ack1"}} 
0x26 GET_CS_EXT_STATUS                  R    OUT - | IN CS.EXT_STATUS(0x0A13) wV=0 
0x27 SET_CS_DISPLAY_CFG                 W    OUT CS.DISPLAY_CONFIG(0x0A70) wV=0 | IN - 
0x28 GET_CS_DISPLAY_CFG                 R    OUT - | IN custom:{"fn": "cs_display_cfg", "uses": ["CS.DISPLAY_CAPS(0x0A71):G", "CS.DISPLAY_CONFIG(0x0A70):G"]} 
0x29 SET_CS_DISPLAY_PAGE                W    OUT CS.DISPLAY_PAGE(0x0A72) | IN - 
0x2A GET_CS_DISPLAY_PAGE                R    OUT - | IN CS.DISPLAY_PAGE(0x0A72) 
0x2B GET_CS_DISPLAY_STATUS              R    OUT - | IN CS.DISPLAY_STATUS(0x0A73) wV=0 
0x2C SET_SUBHARM_SOLO                   W    OUT FX.SUBHARM_SOLO(0x082B) | IN - 
0x2D GET_SUBHARM_SOLO                   R    OUT - | IN FX.SUBHARM_SOLO(0x082B) 
0x2E SET_SUBHARM_LINK                   W    OUT FX.SUBHARM_LINK(0x082A) | IN - 
0x2F GET_SUBHARM_LINK                   R    OUT - | IN FX.SUBHARM_LINK(0x082A) 
0x30 SET_PSYBASS                        W    OUT FX.PSYBASS_ENABLE(0x0840) | IN - 
0x31 GET_PSYBASS                        R    OUT - | IN FX.PSYBASS_ENABLE(0x0840) 
0x32 SET_PSYBASS_CUTOFF                 W    OUT FX.PSYBASS_CUTOFF(0x0841) | IN - 
0x33 GET_PSYBASS_CUTOFF                 R    OUT - | IN FX.PSYBASS_CUTOFF(0x0841) 
0x34 SET_PSYBASS_HARMONICS              W    OUT FX.PSYBASS_HARMONICS(0x0842) | IN - 
0x35 GET_PSYBASS_HARMONICS              R    OUT - | IN FX.PSYBASS_HARMONICS(0x0842) 
0x36 SET_PSYBASS_DRIVE                  W    OUT FX.PSYBASS_DRIVE(0x0843) | IN - 
0x37 GET_PSYBASS_DRIVE                  R    OUT - | IN FX.PSYBASS_DRIVE(0x0843) 
0x38 SET_PSYBASS_CHARACTER              W    OUT FX.PSYBASS_CHARACTER(0x0844) | IN - 
0x39 GET_PSYBASS_CHARACTER              R    OUT - | IN FX.PSYBASS_CHARACTER(0x0844) 
0x3A SET_PSYBASS_ORIGINAL               W    OUT FX.PSYBASS_ORIGINAL(0x0845) | IN - 
0x3B GET_PSYBASS_ORIGINAL               R    OUT - | IN FX.PSYBASS_ORIGINAL(0x0845) 
0x3C SET_PSYBASS_MASK                   W    OUT FX.PSYBASS_MASK(0x0846) | IN - 
0x3D GET_PSYBASS_MASK                   R    OUT - | IN FX.PSYBASS_MASK(0x0846) 
0x3E SET_TUBE_PARAM                     W    OUT split(old>>0&0xFF){0:FX.TUBE_ENABLE(0x0860) wV=0; 1:FX.TUBE_OUTPUT_MASK(0x0861) wV=0; 2:FX.TUBE_TYPE(0x0862) wV=0; 3:FX.TUBE_DRIVE(0x0863) wV=0; 4:FX.TUBE_BIAS(0x0864) wV=0; 5:FX.TUBE_ASYM(0x0865) wV=0; 6:FX.TUBE_HARDNESS(0x0866) wV=0; 7:FX.TUBE_SAG(0x0867) wV=0; 8:FX.TUBE_RECTIFIER(0x0868) wV=0; 9:FX.TUBE_XFMR_ENABLE(0x0869) wV=0; 10:FX.TUBE_XFMR_DAMPING(0x086A) wV=0; 11:FX.TUBE_XFMR_RES(0x086B) wV=0; 12:FX.TUBE_MIX(0x086C) wV=0; 13:FX.TUBE_TRIM(0x086D) wV=0} | IN - 
0x3F GET_TUBE_PARAM                     R    OUT - | IN split(old>>0&0xFF){0:FX.TUBE_ENABLE(0x0860) wV=0; 1:FX.TUBE_OUTPUT_MASK(0x0861) wV=0; 2:FX.TUBE_TYPE(0x0862) wV=0; 3:FX.TUBE_DRIVE(0x0863) wV=0; 4:FX.TUBE_BIAS(0x0864) wV=0; 5:FX.TUBE_ASYM(0x0865) wV=0; 6:FX.TUBE_HARDNESS(0x0866) wV=0; 7:FX.TUBE_SAG(0x0867) wV=0; 8:FX.TUBE_RECTIFIER(0x0868) wV=0; 9:FX.TUBE_XFMR_ENABLE(0x0869) wV=0; 10:FX.TUBE_XFMR_DAMPING(0x086A) wV=0; 11:FX.TUBE_XFMR_RES(0x086B) wV=0; 12:FX.TUBE_MIX(0x086C) wV=0; 13:FX.TUBE_TRIM(0x086D) wV=0} 
0x42 SET_EQ_PARAM                       W    OUT custom:{"fn": "set_eq_param", "uses": ["FILTER.BAND(0x0610):G", "FILTER.BAND(0x0610):S"]} | IN - 
0x43 GET_EQ_PARAM                       R    OUT - | IN custom:{"fn": "get_eq_param", "uses": ["FILTER.BAND(0x0610):G"]} 
0x44 SET_PREAMP                         W    OUT custom:{"fn": "set_preamp_legacy", "uses": ["SYS.PLATFORM(0x0120):G", "ROUTE.PREAMP(0x0540):S"], "retired": true} | IN - 
0x45 GET_PREAMP                         R    OUT - | IN ROUTE.PREAMP(0x0540) wV=0 
0x46 SET_BYPASS                         W    OUT FILTER.EQ_BYPASS(0x0612) | IN - 
0x47 GET_BYPASS                         R    OUT - | IN FILTER.EQ_BYPASS(0x0612) 
0x48 SET_DELAY                          W    OUT ROUTE.CHANNEL_DELAY(0x0530) | IN - 
0x49 GET_DELAY                          R    OUT - | IN ROUTE.CHANNEL_DELAY(0x0530) 
0x4A UPMIX_SET_CONFIG                   W    OUT FX.UPMIX_CONFIG(0x0880) wV=0 | IN - note="1.1.6 STALLed a wrong length (and every request on RP2040), so this rejection is not swallowed"
0x4B UPMIX_GET_CONFIG                   R    OUT - | IN FX.UPMIX_CONFIG(0x0880) wV=0 
0x4C UPMIX_SET_PARAM                    W    OUT split(old>>0&0xFFFF){0:FX.UPMIX_ENABLE(0x0890) wV=0; 1:FX.UPMIX_CENTER_MODE(0x0891) wV=0; 2:FX.UPMIX_SURROUND_MODE(0x0892) wV=0; 3:FX.UPMIX_STRENGTH(0x0893) wV=0; 4:FX.UPMIX_CENTER_WIDTH(0x0894) wV=0; 5:FX.UPMIX_THRESHOLD(0x0895) wV=0; 6:FX.UPMIX_ATTACK(0x0896) wV=0; 7:FX.UPMIX_RELEASE(0x0897) wV=0; 8:FX.UPMIX_DET_HPF(0x0898) wV=0; 9:FX.UPMIX_SUR_DELAY(0x0899) wV=0; 10:FX.UPMIX_SUR_HPF(0x089A) wV=0; 11:FX.UPMIX_SUR_LPF(0x089B) wV=0; 12:FX.UPMIX_DECORR(0x089C) wV=0; 13:FX.UPMIX_PRESENCE(0x089D) wV=0} | IN - note="1.1.6 STALLed a short payload, an unknown index and every request on RP2040, so paged refusals are not swallowed"
0x4D UPMIX_GET_PARAM                    R    OUT - | IN split(old>>0&0xFFFF){0:FX.UPMIX_ENABLE(0x0890) wV=0; 1:FX.UPMIX_CENTER_MODE(0x0891) wV=0; 2:FX.UPMIX_SURROUND_MODE(0x0892) wV=0; 3:FX.UPMIX_STRENGTH(0x0893) wV=0; 4:FX.UPMIX_CENTER_WIDTH(0x0894) wV=0; 5:FX.UPMIX_THRESHOLD(0x0895) wV=0; 6:FX.UPMIX_ATTACK(0x0896) wV=0; 7:FX.UPMIX_RELEASE(0x0897) wV=0; 8:FX.UPMIX_DET_HPF(0x0898) wV=0; 9:FX.UPMIX_SUR_DELAY(0x0899) wV=0; 10:FX.UPMIX_SUR_HPF(0x089A) wV=0; 11:FX.UPMIX_SUR_LPF(0x089B) wV=0; 12:FX.UPMIX_DECORR(0x089C) wV=0; 13:FX.UPMIX_PRESENCE(0x089D) wV=0} 
0x4E UPMIX_GET_STATUS                   R    OUT - | IN FX.UPMIX_STATUS(0x0881) 
0x50 GET_STATUS                         R    OUT - | IN custom:{"fn": "get_status", "uses": ["MEAS.LEVELS(0x0910):G", "SYS.SYSTEM_STATUS(0x0140):G", "SYS.SPDIF_TX_STATS(0x0145):G", "SYS.USB_AUDIO_STATUS(0x0141):G", "SYS.PIPELINE_STATS(0x0143):G", "INPUT.STATUS(0x0311):G", "DIAG.LOOPBACK_STATS(0xF020):G"], "fields": {" 
0x51 SAVE_PARAMS                        WR   OUT - | IN custom:{"fn": "save_params", "uses": ["STORE.PRESET_ACTIVE(0x0214):G", "STORE.PRESET_SAVE(0x0210):S"], "retired": true} 
0x52 SAVE_OUTPUT_CONFIG                 WR   OUT - | IN act_addr:{"target": "STORE.OUTPUT_CONFIG_SAVE(0x0221)", "status": "preset", "addr": {"const": 0}} 
0x53 FACTORY_RESET                      WR   OUT - | IN act_addr:{"target": "STORE.FACTORY_RESET(0x0230)", "status": "flash", "addr": {"const": 0}} 
0x54 SET_INPUT_SOURCE_NAME              W    OUT INPUT.SOURCE_NAME(0x0312) | IN - 
0x55 GET_INPUT_SOURCE_NAME              R    OUT - | IN INPUT.SOURCE_NAME(0x0312) 
0x56 SET_DEVICE_NAME                    W    OUT SYS.DEVICE_NAME(0x0124) | IN - 
0x57 GET_DEVICE_NAME                    R    OUT - | IN SYS.DEVICE_NAME(0x0124) 
0x58 SET_LOUDNESS                       W    OUT DYN.LOUDNESS_ENABLE(0x0730) | IN - 
0x59 GET_LOUDNESS                       R    OUT - | IN DYN.LOUDNESS_ENABLE(0x0730) 
0x5A SET_LOUDNESS_REF                   W    OUT DYN.LOUDNESS_REF(0x0731) | IN - 
0x5B GET_LOUDNESS_REF                   R    OUT - | IN DYN.LOUDNESS_REF(0x0731) 
0x5C SET_LOUDNESS_INTENSITY             W    OUT DYN.LOUDNESS_INTENSITY(0x0732) | IN - 
0x5D GET_LOUDNESS_INTENSITY             R    OUT - | IN DYN.LOUDNESS_INTENSITY(0x0732) 
0x5E SET_CROSSFEED                      W    OUT FX.CROSSFEED_ENABLE(0x0810) | IN - 
0x5F GET_CROSSFEED                      R    OUT - | IN FX.CROSSFEED_ENABLE(0x0810) 
0x60 SET_CROSSFEED_PRESET               W    OUT FX.CROSSFEED_PRESET(0x0811) | IN - 
0x61 GET_CROSSFEED_PRESET               R    OUT - | IN FX.CROSSFEED_PRESET(0x0811) 
0x62 SET_CROSSFEED_FREQ                 W    OUT FX.CROSSFEED_FREQ(0x0812) | IN - 
0x63 GET_CROSSFEED_FREQ                 R    OUT - | IN FX.CROSSFEED_FREQ(0x0812) 
0x64 SET_CROSSFEED_FEED                 W    OUT FX.CROSSFEED_FEED(0x0813) | IN - 
0x65 GET_CROSSFEED_FEED                 R    OUT - | IN FX.CROSSFEED_FEED(0x0813) 
0x66 SET_CROSSFEED_ITD                  W    OUT FX.CROSSFEED_ITD(0x0814) | IN - 
0x67 GET_CROSSFEED_ITD                  R    OUT - | IN FX.CROSSFEED_ITD(0x0814) 
0x68 SET_ADAT_INPUT_ENABLE              WR   OUT - | IN act_value:{"target": "INPUT.ADAT_RX_ENABLE(0x0340)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin", "status_overrides": {"VC_ERR_STATE": 2}} 
0x69 GET_ADAT_INPUT_ENABLE              R    OUT - | IN INPUT.ADAT_RX_ENABLE(0x0340) 
0x6A SET_ADAT_INPUT_PIN                 WR   OUT - | IN act_value:{"target": "INPUT.ADAT_RX_PIN(0x0341)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin", "status_overrides": {"VC_ERR_STATE": 2}} 
0x6B GET_ADAT_INPUT_PIN                 R    OUT - | IN INPUT.ADAT_RX_PIN(0x0341) note="RP2040 1.1.6 stored and returned the pin; the boot default 0xFF is the closest fill"
0x6C SET_ADAT_INPUT_CLOCK_MODE          WR   OUT - | IN act_value:{"target": "INPUT.ADAT_RX_CLOCK_MODE(0x0342)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin"} note="RP2040 1.1.6 accepted this (0x00) so presets round-trip; an RP2350-only target answers 0x03 there"
0x6D GET_ADAT_INPUT_CLOCK_MODE          R    OUT - | IN INPUT.ADAT_RX_CLOCK_MODE(0x0342) 
0x6E GET_ADAT_INPUT_STATUS              R    OUT - | IN INPUT.ADAT_RX_STATUS(0x0343) 
0x70 SET_MATRIX_ROUTE                   W    OUT custom:{"fn": "set_matrix_route", "uses": ["ROUTE.MATRIX_ROUTE(0x0510):S"]} | IN - 
0x71 GET_MATRIX_ROUTE                   R    OUT - | IN custom:{"fn": "get_matrix_route", "uses": ["ROUTE.MATRIX_ROUTE(0x0510):G"]} 
0x72 SET_OUTPUT_ENABLE                  W    OUT ROUTE.OUTPUT_ENABLE(0x0520) | IN - 
0x73 GET_OUTPUT_ENABLE                  R    OUT - | IN ROUTE.OUTPUT_ENABLE(0x0520) 
0x74 SET_OUTPUT_GAIN                    W    OUT ROUTE.OUTPUT_GAIN(0x0521) | IN - 
0x75 GET_OUTPUT_GAIN                    R    OUT - | IN ROUTE.OUTPUT_GAIN(0x0521) 
0x76 SET_OUTPUT_MUTE                    W    OUT ROUTE.OUTPUT_MUTE(0x0522) | IN - 
0x77 GET_OUTPUT_MUTE                    R    OUT - | IN ROUTE.OUTPUT_MUTE(0x0522) 
0x78 SET_OUTPUT_DELAY                   W    OUT ROUTE.OUTPUT_DELAY(0x0523) | IN - 
0x79 GET_OUTPUT_DELAY                   R    OUT - | IN ROUTE.OUTPUT_DELAY(0x0523) 
0x7A GET_CORE1_MODE                     R    OUT - | IN SYS.CORE1_MODE(0x0123) 
0x7B GET_CORE1_CONFLICT                 R    OUT - | IN ROUTE.OUTPUT_ENABLE_CONFLICT(0x0524) note="golden 1.1.6: wValue past the last output answered 0x00, undocumented, so it is not zero-filled"
0x7C SET_OUTPUT_PIN                     WR   OUT - | IN act_packed:{"target": "OUTPUT.PIN(0x0411)", "addr": {"shift": 0, "mask": 255}, "value": {"shift": 8, "mask": 255}, "encode": "u8", "status": "pin"} 
0x7D GET_OUTPUT_PIN                     R    OUT - | IN OUTPUT.PIN(0x0411) 
0x7E GET_SERIAL                         R    OUT - | IN SYS.SERIAL(0x0121) 
0x7F GET_PLATFORM                       R    OUT - | IN SYS.PLATFORM(0x0120) 
0x80 GET_BUILD_INFO                     R    OUT - | IN SYS.BUILD_INFO(0x0122) 
0x81 LIMITER                            W+R  OUT split(old>>0&0xFF){0:DYN.LIMITER_ENABLE(0x0710) wV=(old>>8)&0xFF; 1:DYN.LIMITER_THRESHOLD(0x0711) wV=(old>>8)&0xFF; 2:DYN.LIMITER_RELEASE(0x0712) wV=(old>>8)&0xFF; 3:DYN.LIMITER_LINK_GROUP(0x0713) wV=(old>>8)&0xFF} | IN split(old>>0&0xFF){0:DYN.LIMITER_ENABLE(0x0710) wV=(old>>8)&0xFF; 1:DYN.LIMITER_THRESHOLD(0x0711) wV=(old>>8)&0xFF; 2:DYN.LIMITER_RELEASE(0x0712) wV=(old>>8)&0xFF; 3:DYN.LIMITER_LINK_GROUP(0x0713) wV=(old>>8)&0xFF; 128:DYN.LIMITER_METERS(0x0718) wV=0; 129:DYN.LIMITER_STATUS(0x0719) wV=0} 
0x82 GET_CLOCK_DIAG                     R    OUT - | IN DIAG.CLOCK_DIAG(0xF010) 
0x83 CLEAR_CLIPS                        WR   OUT - | IN custom:{"fn": "clear_clips", "uses": ["MEAS.CLIP_FLAGS(0x0911):G", "MEAS.CLIP_CLEAR(0x0912):S"]} 
0x84 SET_CS_BINDING                     W    OUT CS.BINDING(0x0A20) | IN - 
0x85 GET_CS_BINDING                     R    OUT - | IN CS.BINDING(0x0A20) 
0x86 GET_CS_CAPS                        R    OUT - | IN split(old>>0&0xFFFF){65535:CS.CAPS(0x0A10) wV=0; else:CS.NOUN_DESC(0x0A11)} 
0x87 GET_CS_STATUS                      R    OUT - | IN CS.STATUS(0x0A12) wV=0 
0x88 SET_I2S_CLOCK_MODE                 W    OUT CLOCK.I2S_CLOCK_MODE(0x0C12) | IN - 
0x89 GET_I2S_CLOCK_MODE                 R    OUT - | IN CLOCK.I2S_CLOCK_MODE(0x0C12) 
0x8A GET_I2S_SLAVE_STATUS               R    OUT - | IN CLOCK.I2S_SLAVE_STATUS(0x0C13) 
0x8B SET_CS_NAME                        W    OUT CS.SLOT_NAME(0x0A21) | IN - 
0x8C GET_CS_NAME                        R    OUT - | IN CS.SLOT_NAME(0x0A21) wV=old&0xFF 
0x8D SET_CS_IR_CMD                      W    OUT CS.IR_CMD(0x0A30) | IN - 
0x8E GET_CS_IR_CMD                      R    OUT - | IN CS.IR_CMD(0x0A30) 
0x8F CS_IR_LEARN                        WR   OUT - | IN split(old>>0&0xFFFF){0:act_addr:{"target": "CS.IR_LEARN_CANCEL(0x0A33)", "status": "ack1", "addr": {"const": 0}}; 1:act_addr:{"target": "CS.IR_LEARN_ARM(0x0A32)", "status": "ack1", "addr": {"const": 0}}; 2:CS.IR_LEARN_STATUS(0x0A31) wV=0} 
0x90 PRESET_SAVE                        WR   OUT - | IN act_addr:{"target": "STORE.PRESET_SAVE(0x0210)", "status": "preset", "addr": {"shift": 0, "mask": 255}} 
0x91 PRESET_LOAD                        WR   OUT - | IN act_addr:{"target": "STORE.PRESET_LOAD(0x0211)", "status": "preset", "addr": {"shift": 0, "mask": 255}} 
0x92 PRESET_DELETE                      WR   OUT - | IN act_addr:{"target": "STORE.PRESET_DELETE(0x0212)", "status": "preset", "addr": {"shift": 0, "mask": 255}} 
0x93 PRESET_GET_NAME                    R    OUT - | IN STORE.PRESET_NAME(0x0213) wV=old&0xFF 
0x94 PRESET_SET_NAME                    W    OUT STORE.PRESET_NAME(0x0213) | IN - 
0x95 PRESET_GET_DIR                     R    OUT - | IN STORE.DIRECTORY(0x0215) 
0x96 PRESET_SET_STARTUP                 W    OUT STORE.STARTUP(0x0216) | IN - 
0x97 PRESET_GET_STARTUP                 R    OUT - | IN custom:{"fn": "preset_get_startup", "uses": ["STORE.STARTUP(0x0216):G", "STORE.DIRECTORY(0x0215):G"]} 
0x98 SET_OUTPUT_CONFIG_MODE             W    OUT STORE.OUTPUT_CONFIG_MODE(0x0220) | IN - 
0x99 GET_OUTPUT_CONFIG_MODE             R    OUT - | IN STORE.OUTPUT_CONFIG_MODE(0x0220) 
0x9A PRESET_GET_ACTIVE                  R    OUT - | IN STORE.PRESET_ACTIVE(0x0214) 
0x9B SET_CHANNEL_NAME                   W    OUT ROUTE.CHANNEL_NAME(0x0531) | IN - 
0x9C GET_CHANNEL_NAME                   R    OUT - | IN ROUTE.CHANNEL_NAME(0x0531) 
0x9D CS_SAVE                            WR   OUT - | IN act_addr:{"target": "CS.SAVE(0x0A18)", "status": "ack1", "addr": {"const": 0}} 
0x9E CS_REVERT                          WR   OUT - | IN act_addr:{"target": "CS.REVERT(0x0A19)", "status": "ack1", "addr": {"const": 0}} 
0xA0 GET_ALL_PARAMS                     R    OUT - | IN STORE.ALL_PARAMS(0x0240) 
0xA1 SET_ALL_PARAMS                     W    OUT custom:{"fn": "set_all_params", "uses": ["STORE.ALL_PARAMS(0x0240):S"], "bulk": true, "len": 6136} | IN - note="1.1.6 ACKed and ignored 64 bytes or fewer, STALLed any other length but 6136 at SETUP, and dropped a bad header after the ACK"
0xA2 GET_ALL_PARAMS_CHUNK               R    OUT - | IN STORE.ALL_PARAMS_CHUNK(0x0241) 
0xA3 SET_ALL_PARAMS_CHUNK               W    OUT STORE.ALL_PARAMS_CHUNK(0x0241) | IN - note="1.1.6 STALLed an out-of-order chunk at SETUP, so this rejection is not swallowed"
0xA4 SIGGEN_SET_CONFIG                  W    OUT MEAS.SIGGEN_CONFIG(0x0940) | IN - note="1.1.6 STALLed a rejected config, so this rejection is not swallowed"
0xA5 SIGGEN_GET_CONFIG                  R    OUT - | IN MEAS.SIGGEN_CONFIG(0x0940) 
0xA6 SIGGEN_CONTROL                     WR   OUT - | IN split(old>>0&0xFF){0:act_addr:{"target": "MEAS.SIGGEN_STOP(0x0949)", "status": "ack1", "addr": {"const": 0}}; 1:act_addr:{"target": "MEAS.SIGGEN_START(0x0948)", "status": "ack1", "addr": {"const": 0}}; 2:act_addr:{"target": "MEAS.SIGGEN_STOP_NOW(0x094A)", "status": "ack1", "addr": {"const": 0}}} 
0xA7 SIGGEN_GET_STATUS                  R    OUT - | IN MEAS.SIGGEN_STATUS(0x0941) 
0xA8 SIGGEN_GET_CAPS                    R    OUT - | IN split(old>>0&0xFFFF){65535:MEAS.SIGGEN_CAPS(0x0942) wV=0; else:MEAS.SIGGEN_TYPE_DESC(0x0943)} 
0xA9 SET_SUBHARM_DEPTH                  W    OUT FX.SUBHARM_DEPTH(0x0827) | IN - 
0xAA GET_SUBHARM_DEPTH                  R    OUT - | IN FX.SUBHARM_DEPTH(0x0827) 
0xAB SET_SUBHARM_HOLD                   W    OUT FX.SUBHARM_HOLD(0x0828) | IN - 
0xAC GET_SUBHARM_HOLD                   R    OUT - | IN FX.SUBHARM_HOLD(0x0828) 
0xAD SET_SUBHARM_CEILING                W    OUT FX.SUBHARM_CEILING(0x0829) | IN - 
0xAE GET_SUBHARM_CEILING                R    OUT - | IN FX.SUBHARM_CEILING(0x0829) 
0xB0 GET_BUFFER_STATS                   R    OUT - | IN SYS.BUFFER_STATS(0x0142) 
0xB1 RESET_BUFFER_STATS                 WR   OUT - | IN act_value:{"target": "SYS.STATS_RESET(0x014F)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "ack1"} 
0xB2 GET_USB_ERROR_STATS                R    OUT - | IN custom:{"fn": "usb_error_stats", "uses": [], "retired": true} 
0xB3 RESET_USB_ERROR_STATS              WR   OUT - | IN custom:{"fn": "reset_usb_error_stats", "uses": [], "retired": true} 
0xB4 SET_LEVELLER_ENABLE                W    OUT DYN.LEVELLER_ENABLE(0x0720) | IN - 
0xB5 GET_LEVELLER_ENABLE                R    OUT - | IN DYN.LEVELLER_ENABLE(0x0720) 
0xB6 SET_LEVELLER_AMOUNT                W    OUT DYN.LEVELLER_AMOUNT(0x0721) | IN - 
0xB7 GET_LEVELLER_AMOUNT                R    OUT - | IN DYN.LEVELLER_AMOUNT(0x0721) 
0xB8 SET_LEVELLER_SPEED                 W    OUT DYN.LEVELLER_SPEED(0x0722) | IN - 
0xB9 GET_LEVELLER_SPEED                 R    OUT - | IN DYN.LEVELLER_SPEED(0x0722) 
0xBA SET_LEVELLER_MAX_GAIN              W    OUT DYN.LEVELLER_MAX_GAIN(0x0723) | IN - 
0xBB GET_LEVELLER_MAX_GAIN              R    OUT - | IN DYN.LEVELLER_MAX_GAIN(0x0723) 
0xBC SET_LEVELLER_LOOKAHEAD             W    OUT DYN.LEVELLER_LOOKAHEAD(0x0724) | IN - 
0xBD GET_LEVELLER_LOOKAHEAD             R    OUT - | IN DYN.LEVELLER_LOOKAHEAD(0x0724) 
0xBE SET_LEVELLER_GATE                  W    OUT DYN.LEVELLER_GATE(0x0725) | IN - 
0xBF GET_LEVELLER_GATE                  R    OUT - | IN DYN.LEVELLER_GATE(0x0725) 
0xC0 SET_OUTPUT_TYPE                    WR   OUT - | IN act_packed:{"target": "OUTPUT.TYPE(0x0410)", "addr": {"shift": 0, "mask": 255}, "value": {"shift": 8, "mask": 255}, "encode": "u8", "status": "pin", "status_overrides": {"VC_ERR_VALUE": 1}} 
0xC1 GET_OUTPUT_TYPE                    R    OUT - | IN OUTPUT.TYPE(0x0410) 
0xC2 SET_I2S_BCK_PIN                    WR   OUT - | IN act_packed:{"target": "CLOCK.I2S_BCK_PIN(0x0C10)", "addr": {"shift": 8, "mask": 255}, "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin"} 
0xC3 GET_I2S_BCK_PIN                    R    OUT - | IN CLOCK.I2S_BCK_PIN(0x0C10) 
0xC4 SET_MCK_ENABLE                     WR   OUT - | IN act_value:{"target": "CLOCK.MCK_ENABLE(0x0C20)", "value": {"shift": 0, "mask": 65535}, "encode": "bool", "status": "pin"} 
0xC5 GET_MCK_ENABLE                     R    OUT - | IN CLOCK.MCK_ENABLE(0x0C20) 
0xC6 SET_MCK_PIN                        WR   OUT - | IN act_value:{"target": "CLOCK.MCK_PIN(0x0C21)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin"} 
0xC7 GET_MCK_PIN                        R    OUT - | IN CLOCK.MCK_PIN(0x0C21) 
0xC8 SET_MCK_MULTIPLIER                 WR   OUT - | IN act_value:{"target": "CLOCK.MCK_MULTIPLIER(0x0C22)", "value": {"shift": 0, "mask": 65535}, "encode": "u8_sat", "status": "pin", "status_overrides": {"VC_ERR_VALUE": 1}} 
0xC9 GET_MCK_MULTIPLIER                 R    OUT - | IN CLOCK.MCK_MULTIPLIER(0x0C22) 
0xCA SET_ADAT_ENABLE                    WR   OUT - | IN act_value:{"target": "OUTPUT.ADAT_TX_ENABLE(0x0430)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin"} 
0xCB GET_ADAT_ENABLE                    R    OUT - | IN OUTPUT.ADAT_TX_ENABLE(0x0430) 
0xCC SET_ADAT_PIN                       WR   OUT - | IN act_value:{"target": "OUTPUT.ADAT_TX_PIN(0x0431)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin"} 
0xCD GET_ADAT_PIN                       R    OUT - | IN OUTPUT.ADAT_TX_PIN(0x0431) 
0xCE GET_ADAT_STATUS                    R    OUT - | IN OUTPUT.ADAT_TX_STATUS(0x0432) 
0xD0 SET_PREAMP_CH                      W    OUT ROUTE.PREAMP(0x0540) | IN - 
0xD1 GET_PREAMP_CH                      R    OUT - | IN ROUTE.PREAMP(0x0540) 
0xD2 SET_MASTER_VOLUME                  W    OUT ROUTE.MASTER_VOLUME(0x0550) | IN - 
0xD3 GET_MASTER_VOLUME                  R    OUT - | IN ROUTE.MASTER_VOLUME(0x0550) 
0xD4 SET_MASTER_VOLUME_MODE             W    OUT ROUTE.MASTER_VOLUME_MODE(0x0551) | IN - 
0xD5 GET_MASTER_VOLUME_MODE             R    OUT - | IN ROUTE.MASTER_VOLUME_MODE(0x0551) 
0xD6 SAVE_MASTER_VOLUME                 WR   OUT - | IN act_addr:{"target": "ROUTE.MASTER_VOLUME_SAVE(0x0552)", "status": "preset", "addr": {"const": 0}} 
0xD7 GET_SAVED_MASTER_VOLUME            R    OUT - | IN ROUTE.MASTER_VOLUME_SAVED(0x0553) 
0xD8 SET_BAND_BYPASS                    W    OUT FILTER.BAND_BYPASS(0x0611) | IN - 
0xD9 GET_BAND_BYPASS                    R    OUT - | IN FILTER.BAND_BYPASS(0x0611) 
0xDA SET_USER_VOLUME                    W    OUT ROUTE.USER_VOLUME(0x0560) | IN - 
0xDB GET_USER_VOLUME                    R    OUT - | IN ROUTE.USER_VOLUME(0x0560) 
0xDC SET_USER_MUTE                      W    OUT ROUTE.USER_MUTE(0x0561) | IN - 
0xDD GET_USER_MUTE                      R    OUT - | IN ROUTE.USER_MUTE(0x0561) 
0xDE SET_LEVELLER_MASKS                 W    OUT DYN.LEVELLER_MASKS(0x0726) | IN - 
0xDF GET_LEVELLER_MASKS                 R    OUT - | IN DYN.LEVELLER_MASKS(0x0726) 
0xE0 SET_INPUT_SOURCE                   W    OUT INPUT.SOURCE(0x0310) | IN - 
0xE1 GET_INPUT_SOURCE                   R    OUT - | IN INPUT.SOURCE(0x0310) 
0xE2 GET_SPDIF_RX_STATUS                R    OUT - | IN INPUT.SPDIF_RX_STATUS(0x0320) 
0xE3 GET_SPDIF_RX_CH_STATUS             R    OUT - | IN INPUT.SPDIF_RX_CH_STATUS(0x0321) 
0xE4 SET_SPDIF_RX_PIN                   WR   OUT - | IN act_packed:{"target": "INPUT.SPDIF_RX_PIN(0x0322)", "addr": {"shift": 8, "mask": 255}, "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin"} 
0xE5 GET_SPDIF_RX_PIN                   R    OUT - | IN INPUT.SPDIF_RX_PIN(0x0322) 
0xE6 SET_LG_SOUND_SYNC_ENABLE           W    OUT INPUT.LG_SOUND_SYNC_ENABLE(0x0350) | IN - 
0xE7 GET_LG_SOUND_SYNC_ENABLE           R    OUT - | IN INPUT.LG_SOUND_SYNC_ENABLE(0x0350) 
0xE8 GET_LG_SOUND_SYNC_STATUS           R    OUT - | IN INPUT.LG_SOUND_SYNC_STATUS(0x0351) 
0xE9 SET_SPDIF_INPUT_ENABLE             WR   OUT - | IN custom:{"fn": "spdif_input_enable_legacy", "uses": ["INPUT.SPDIF_RX_COUNT(0x0326):G", "INPUT.SPDIF_RX_COUNT(0x0326):S", "INPUT.SPDIF_RX_ENABLE(0x0327):S"], "retired": true} note="1.1.7 has no per-input enable. The S/PDIF block holds inputs 1 to INPUT.SPDIF_RX_COUNT(0x0326) while INPUT.SPDIF_RX_ENABLE(0x0327) is on, so enabling input N means a count of 
0xEA SET_DAC_HW_MUTE_CONFIG             W    OUT OUTPUT.DAC_MUTE_CONFIG(0x0440) | IN - 
0xEB GET_DAC_HW_MUTE_CONFIG             R    OUT - | IN OUTPUT.DAC_MUTE_CONFIG(0x0440) 
0xEC TEST_DAC_HW_MUTE                   WR   OUT - | IN act_addr:{"target": "OUTPUT.DAC_MUTE_TEST(0x0441)", "status": "pin", "addr": {"const": 0}, "status_overrides": {"VC_ERR_STATE": 3}} 
0xED SET_INPUT_RATE                     W    OUT INPUT.I2S_RX_RATE(0x0332) | IN - 
0xEE GET_INPUT_RATE                     R    OUT - | IN custom:{"fn": "get_input_rate", "uses": ["SYS.SYSTEM_STATUS(0x0140):G", "INPUT.I2S_RX_RATE(0x0332):G"]} 
0xEF GET_SPDIF_INPUT_CONFIG             R    OUT - | IN INPUT.SPDIF_RX_CONFIG(0x0324) 
0xF0 ENTER_BOOTLOADER                   WR   OUT - | IN act_addr:{"target": "SYS.ENTER_BOOTLOADER(0x0130)", "status": "ack1", "addr": {"const": 0}} 
0xF1 SET_I2S_RX_PIN                     WR   OUT - | IN act_packed:{"target": "INPUT.I2S_RX_PIN(0x0330)", "addr": {"shift": 8, "mask": 255}, "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin"} 
0xF2 GET_I2S_RX_PIN                     R    OUT - | IN INPUT.I2S_RX_PIN(0x0330) 
0xF3 SET_I2S_INPUT_CHANNELS             WR   OUT - | IN act_value:{"target": "INPUT.I2S_RX_CHANNELS(0x0331)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin", "status_overrides": {"VC_ERR_VALUE": 1, "VC_ERR_UNSUPPORTED": 3}} 
0xF4 GET_I2S_INPUT_CHANNELS             R    OUT - | IN INPUT.I2S_RX_CHANNELS(0x0331) 
0xF5 SET_UART_CONFIG                    W    OUT XPORT.UART_CONFIG(0x0B10) | IN - 
0xF6 GET_UART_CONFIG                    R    OUT - | IN XPORT.UART_CONFIG(0x0B10) 
0xF7 SET_I2C_CONFIG                     W    OUT XPORT.I2C_CONFIG(0x0B11) | IN - 
0xF8 GET_I2C_CONFIG                     R    OUT - | IN XPORT.I2C_CONFIG(0x0B11) 
0xF9 GET_CTRL_IFACE_STATUS              R    OUT - | IN XPORT.STATUS(0x0B12) 
0xFA SET_LOUDNESS_MASK                  W    OUT DYN.LOUDNESS_MASK(0x0733) | IN - 
0xFB GET_LOUDNESS_MASK                  R    OUT - | IN DYN.LOUDNESS_MASK(0x0733) 
0xFC SET_CROSSFEED_OUTPUTS              W    OUT FX.CROSSFEED_OUTPUTS(0x0815) | IN - 
0xFD GET_CROSSFEED_OUTPUTS              R    OUT - | IN FX.CROSSFEED_OUTPUTS(0x0815) 
0xFE SET_I2S_CLOCK_PIN_MODE             WR   OUT - | IN act_value:{"target": "CLOCK.I2S_CLOCK_PIN_MODE(0x0C11)", "value": {"shift": 0, "mask": 255}, "encode": "u8", "status": "pin"} 
0xFF GET_I2S_CLOCK_PIN_MODE             R    OUT - | IN CLOCK.I2S_CLOCK_PIN_MODE(0x0C11) 
```

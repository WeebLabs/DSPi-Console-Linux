# D — Wi-Fi / Bluetooth / UDP control: gap analysis and Linux design

Scope: Wi-Fi (Pico W / Pico 2 W radio) device support, Bluetooth, UDP control, adoption,
USB↔Wi-Fi failover, telemetry push, disposable display reads, Settings > Wireless, Bluetooth
as an input source and on the Inputs page, AirPlay, the RADIO vendor page, and the picker's
handling of Wi-Fi devices.

References (read-only clones under `/tmp/claude-1000/s/665247727845/scratchpad/refs/`):
- macOS `DSPi-Console` v1.1.7-beta3 (HEAD 4b28188). Files are under `DSPi Console/WiFi/`, with
  `Link/LinkHub.swift`, `Link/CompositeTransport.swift`, `Link/HubTransport.swift`,
  `Link/DeviceTransport.swift`, `Commands.swift`, `DSPViewModel.swift`,
  `DSPi_ConsoleApp.swift`, `SpectrumAnalyser.swift` and `PresetDocumentTransfer.swift`.
  Docs: `Documentation/wifi_device_support_plan.md` and `Documentation/wifi_device_ux_shape.md`.
- Firmware `DSPi` v1.1.7-beta3 (d66f9be):
  - `firmware/DSPi/radio/ctrl_wire.{h,c}`, `radio/ctrl_radio.c`, `vendor/vc_page_radio.c`
  - `Documentation/current_architecture.md` (§ "UDP control transport (Phase 4)" around line 1753,
    "One network controller", "Telemetry push" around line 1935, "mDNS/DNS-SD" around line 2037)
  - `Documentation/protocol/dspi_commands.json`, `notify.h`, `notification_protocol_v2_spec.md`
  - `tools/radio_test/ctrl_wire_test.c`
- DSPi-Link (89811cb), `spec/dspi_link_protocol_spec.md`: §3.4 (devices on Wi-Fi) and §9.1.2
  (Wi-Fi device link, lines 1152–1541). This is the cleanest normative summary of the hub/client
  rules.
- Windows `DSPi-Console-Windows` (6bf98b7):
  - `DSPiConsole.Usb/Transport/Wifi/*`
  - `docs/macos-1.1.7-parity-plan.md` P8/P9 (lines 466–667)

---

## 0. Headline findings

1. **The Linux Console has none of this area.** There are no `wifi`, `radio`, `bluetooth` or UDP
   symbols anywhere in `core/` or `qt/`. Input source 7 (Bluetooth) is unknown and no
   notifications above 0x0C are handled.
2. **Hard prerequisite: the 1.1.7 paged vendor protocol.** Wi-Fi exists only in 1.1.7 firmware.
   The UDP header carries `bRequest` plus `wIndex` with the page in the high byte, the same
   numbering as USB (but low byte 0, not 2). The Linux core still sends legacy 1.1.6 bRequest
   codes with `wIndex` high byte 0. 1.1.7 firmware refuses page 0, so nothing in this document can
   work until the core's command layer speaks `(page<<8)|cmd`. It must also have a
   capability/`implements()` model built on `SYS.PAGE_LIST` / `SYS.PAGE_COMMANDS`. This is
   presumably another agent's area. Wi-Fi phases must start after it.
3. **Hard prerequisite: a transport abstraction.** `commands.rs` calls
   `self.device_manager.connection() -> &UsbConnection` directly (`commands.rs:23-37`). The RTA
   worker and the notify listener each hold the rusb handle (`device.rs`, `rta.rs`, `notify.rs`).
   The macOS design treats Wi-Fi as just another `DeviceTransport`, and the same trait is needed
   for DSPi Link. Wi-Fi and Link should share one trait introduced once.
4. **The firmware's `ctrl_wire.c` is SDK-free** (the `radio_ram.h` section macros compile to
   nothing without `DSPI_RADIO`). It can be built into the Rust test binary with the `cc` crate.
   That gives the Linux tests the *real* device-side state machine on 127.0.0.1, which is a better
   oracle than the hand-written Swift `WiFiFakeDevice` or the C# `WifiFakeDevice`.
5. **Radio presence gate.** Every 1.1.7 board has the RADIO page, even a plain Pico.
   - Gate on `RADIO.PRESENCE` (0x0D14, byte 0 == 1 means "no radio"), as Windows does. RADIO SETs
     on a board without a radio return `VC_ERR_UNSUPPORTED`.
   - macOS gates only on `implements(RADIO.STATUS)` / `implements(RADIO.BT_CONFIG)`. That is
     weaker: on a plain Pico running a radio build it would show the page.
   - Use presence AND implements.
6. **AirPlay**: the commands exist (`RADIO.AIRPLAY_*` 0x0D43–0x0D45) but are built only with
   `DSPI_RADIO_AIRPLAY` plus a key. The macOS Console exposes nothing, and Windows ignores it too.
   **Out of scope for parity.** Do not add UI, and treat a 0x0D43 GET failure as normal.
7. **Windows found 15 real bugs while porting the macOS code** (§3.3). At least the three
   Wireless-page ones exist in macOS too. The Linux port must follow the *corrected* behaviour,
   not copy macOS line by line in those places.

---

## 1. Feature inventory and behaviour rules

Each item lists its macOS source. "UX" means `Documentation/wifi_device_ux_shape.md` and
"Plan" means `wifi_device_support_plan.md` (macOS repo).

### 1.1 Wi-Fi as a device link (one device entry, two routes)

- One picker entry per device serial. Route preference: **USB > this host's Wi-Fi > a hub with a
  session > a hub known only from TXT > Wi-Fi held by another controller**.
  - Sources: `CompositeTransport.mergeRoutes`, lines 284–330. Rank 0 is local (USB or own Wi-Fi),
    1 a hub session, 2 TXT, 3 local Wi-Fi with `inUseBy != nil`, 4 pinned.
  - Within a serial, the local list has one entry (`HubTransport.publishAll`, lines 200–250).
- `DSPiDevice.link = .wifi`, `inUseBy: WiFiHolder?` and `routeLabel` (`USBDevice.swift`):
  - "via Wi-Fi"
  - "via USB (Direct)"
  - "via <hub> (Hub/Bridge)"
- The picker shows a Wi-Fi glyph and a status dot: green online, amber degraded, grey offline.
  - An "In use by <name>" subtitle appears with a **Take Control** action.
  - Copy is in UX § "Device picker".
- Notices last 6 s (`DeviceLinkStatusFeeder.swift`; the UX doc says 4 s, the code wins):
  - "USB disconnected. Continuing over Wi-Fi."
  - "Back on USB."
  - A failover notice must never follow "Back on USB" (Windows bug 9).
- While on Wi-Fi:
  - Firmware install is disabled with the tooltip "Connect the device over USB to install
    firmware." (`DeviceLinkStatus.firmwareInstallAvailable`).
  - Every wired-only control is disabled with "Available over USB only.", and the Wireless page
    shows "Connect over USB to change these settings." (UX "Wired-only").
- `DeviceLinkStatus` (`WiFi/DeviceLinkStatus.swift`) fields:
  - `link` (usb/wifi/hub)
  - `viaHub`
  - `liveness` (idle/online/degraded/offline)
  - `accessProblem`
  - `notice`
  - `wifiHost`
  - `conflict`
  - `isAvailable`
  - `firmwareInstallAvailable`

### 1.2 Discovery (`WiFi/WiFiDiscovery.swift`, 777 lines)

- Runs only when ≥1 Wi-Fi device record exists, or the Link "Find hubs automatically" option is
  on (`DSPi_ConsoleApp.startWiFiLinks`, `followWiFiDiscoveryRule`).
- **DISCOVER broadcast** (`WiFiBroadcast`):
  - Uses a UDP socket with SO_BROADCAST on an ephemeral port.
  - Each round sends DISCOVER (a 20 B header with zero token, type 0x10, wLength 0) to
    255.255.255.255, then to every interface's directed broadcast, then to each known record
    address.
  - `directedBroadcasts` skips interfaces that are not UP, are loopback, are point-to-point, or
    have a mask of /31 or narrower.
  - Listens 1 s; the first reply per source IP wins. A round runs every 5 s.
  - The Link spec §9.1.2 says that sending only to 255.255.255.255 is *not enough* (VPNs route
    it away).
- **DNS-SD**: `WiFiBonjourBrowser` uses NWBrowser for `_dspi._udp` and resolves IPv4 only.
  - TXT keys: `txtvers, wire, vc, plat, fw, sn`.
  - `parseBonjour` drops an instance when `wire != 1`.
- **Merger** (union-find): key on serial, else MAC, else host; the freshest wins.
  - `WiFiSightingTable`: DISCOVER entries expire after 3 missed rounds or 30 s.
- `parseDiscoverReply`:
  - requires reply status OK, payload ≥ 48 and `p[0] == 1`
  - serial at 48..64 (`WiFiIdentityField`)
  - control fields at 64..97 when present
  - Link spec: skip a device whose reply is shorter than 97 B (such firmware was never released).

### 1.3 Adoption and provisioning (`WiFi/WiFiAdoption.swift`, 755 lines; UI in `WirelessSettingsView.swift`)

All adoption is over USB (SET_USB_ONLY / USB_ONLY commands).

- **Join a network.** `join(ssid, passphrase, security, country?)`:
  1. Optional `WIFI_COUNTRY` SET (2 ASCII bytes; restarts the radio), then `waitForWrite`.
  2. `WIFI_SSID` SET (1–32 B).
  3. `WIFI_PASSPHRASE` SET in halves: wValue 0 carries bytes 0–31 and wValue 1 bytes 32–63, each
     32 B zero-padded.
  4. `WIFI_COMMIT` SET (1 B security: 0 auto, 1 open, 2 WPA2, 3 WPA3, 4 WPA2/WPA3).
  5. Read a baseline `WIFI_STATUS` (attempts, joins), then `waitForWrite` (flag 0x04 clears).
  6. `waitForJoin`. It ends on one of:
     - state 3 joined with the `joins` counter ≠ baseline
     - state 5 failed
     - 3 NOT_FOUND attempts
     - 60 s
  7. `waitForAddress` (NET_STATUS flag 2, IP at bytes 4..8; 20 s).
  - The passphrase buffer is wiped after use.
- **Password rule** (Windows, matches firmware):
  - 8–63 printable ASCII, or 64 hex characters only with WPA2 or Auto.
  - Auto with no password commits as open.
- **Provision control.** `provision()`:
  1. Generate an 8 B token from a CSPRNG, never all-zero (`WiFiTokenStore.makeToken`).
  2. Store it in the Keychain *first*.
  3. `CTRL_TOKEN` SET: busy is retried 50×100 ms; on failure the Keychain entry is restored.
  4. `waitForWrite`.
  5. `CTRL_CONFIG` SET with the current bits | UDP, preserving other bits and the port.
  6. Poll `CTRL_CONFIG` / `CTRL_STATUS` until the token is provisioned and UDP is live (5 s).
  7. Save the `WiFiDeviceRecord` (serial, MAC in lower-case colon form, port, lastHost,
     adoptedAt).
  - If the device already has a token (CTRL_CONFIG flag 1) but this host holds none: ask before
    overwriting. The Link spec requires this.
- **Disable control**: clear the UDP bit and **keep the open-mode bit** (commit 1ccf0c0).
- **Open mode**: set or clear bit 0x04 (named `open` in the UI) with a confirmation when turning
  it on. The copy warns that anyone on the network can control the device.
- **Forget network**: `WIFI_FORGET` scope 0.
- **Reset**:
  - Scope 2 forgets Bluetooth pairings.
  - Scope 1 resets all wireless settings. Once it is accepted, the local token and record are
    removed immediately.
  - The old claim that there is "no forget bonds command" is outdated: scope 2 is that command.
- Timeouts: set 10 s, write 8 s, join 60 s, address 20 s, live 5 s.
- Error enums and user messages: `WiFiAdoptionError.userMessage` in `WiFiAdoption.swift`.
  - Join reasons 0–9 map to: none, not found, auth failed, handshake, join failed, timeout,
    link lost, ioctl, bad config, radio.
  - Join states: 0 off, 1 waitRadio, 2 joining, 3 joined, 4 retryWait, 5 failed.

### 1.4 UDP control link behaviour (`WiFi/UDPControlLink.swift`, 571 lines; `WiFiDeviceLink.swift`, 401 lines)

- **Two lanes.**
  - **Reliable**: one request in flight. Resends the same datagram/seq at +150, +300, +600 and
    +1200 ms, then reports TIMEOUT at about 2.25 s.
  - **Disposable**: display reads, sent once with a 200 ms deadline, at most one outstanding,
    never blocking the reliable lane.
  - The seq starts random.
  - Busy-chunk retry: 50 ms within a 3 s window.
- **Guard HELLO.** Before a request is sent, a HELLO is inserted when `needsHello`. That is true on
  a new socket, or when ≥ 7 s (`reclaimAfter`) have passed since the last reply. Telemetry does not
  count for `needsHello`. A poll that needs a HELLO is dropped (reported as a timeout) and the
  HELLO is queued.
- **Keepalive.**
  - When notifications are wanted: HELLO every 3 s.
  - Otherwise: a `SYS.PROTOCOL_INFO` GET after 3 s quiet.
  - Each engine start is a new "generation".
- **Liveness.** A timer checks every 0.5 s:
  - degraded after 4 s without a reply
  - offline after 10 s without a reply
- **Status handling:**
  - `AUTH` with a zero token gives `openModeOff`; otherwise `tokenRejected`. Both are terminal:
    fail everything and refuse further sends.
  - `DISABLED` gives offline, *not* terminal.
    - Windows bug 1: a DISABLED reply to a guard HELLO looped forever and later sent timed-out
      SETs. Fail the pending request instead.
  - `IN_USE` gives `controlTaken(by)` if we ever held control, else `inUse(holder)`. The holder
    name comes only from a HELLO reply payload.
- The `A5 41` control-taken notice is ignored unless we are holding and not mid-take.
- Telemetry datagrams are delivered only while holding with no access problem.
- `stop(releaseWait)` sends one BYE, without waiting for an ack, if holding. On app quit:
  `releaseWiFiForQuit(0.3 s)`.
- `takeControl()` / `prepareToConnect()` clear the held-elsewhere problem. The take flag is set
  **only on a person's explicit request**: never from a timer, retry, reconnect, failover or
  startup (Link spec "A displaced controller never takes control back by itself").
- **Local refusal** (`WiFiDeviceLink.execute`):
  - `WiFiWire.isRefusedOverWiFi(cmd, isSet) = usbOnly || (isSet && (setUsbOnly || wiredOnly))`,
    except `STORE.ALL_PARAMS` / `ALL_PARAMS_CHUNK`, which are chunked.
  - A refused command is answered locally with `vcBlocked` (0x16), never sent.
- **Bulk over UDP**:
  - `STORE.ALL_PARAMS` is rewritten to `STORE.ALL_PARAMS_CHUNK` (0x0241, wValue = byte offset,
    ≤ 512 B per chunk).
  - On a GET, a `VC_ERR_STATE` reply to the resent *final* chunk means "restart at offset 0"; at
    most 2 restarts.
  - The device drops a session after 500 ms without a chunk.
  - Other requests may interleave.
- **Identity** (`readIdentity`):
  - `SYS.PROTOCOL_INFO`: magic "DSPi" plus a major-version check.
  - `SYS.SERIAL` must match exactly.
  - `SYS.PLATFORM` (7 B).
  - `SYS.DEVICE_NAME` (2 tries).
  - All within a 2 s identify window (`LinkHub.connectWiFi`).
- **Client identity** (`WiFiClientIdentity.swift`):
  - 8 random bytes persisted (`wifiClientID`), never all-zero.
  - The name is the computer name truncated to 24 B at a UTF-8 boundary.
  - The same ID and name go to every device.
- **Holder display** (`WiFiWire.holderName`): strip control characters, NUL-trim, and show
  "another device" if empty.

### 1.5 One-controller UX (`LinkHub.swift` around lines 920–1250 and 1327; `WiFiWire.WiFiAccessProblem`)

- States: tokenRejected, openModeOff, controlDisabled, inUse(holder), controlTaken(by).
- The exact `userMessage` and `inUseText` strings are in `WiFiWire.swift`. Copy them verbatim.
- `WiFiControlConflict.message(deviceName:)` and `takeControlHelp` (around line 1327).
- `LinkHub` messages:
  - "Could not reach the device over Wi-Fi."
  - "Lost contact with the device over Wi-Fi."
- `heldElsewhere` ledger (`wifiHeldElsewhere`): after we lose control, we never reclaim
  automatically. The device stays listed "In use by X / Taken by X" until the user picks
  **Take Control**.
- Take Control must go through the **unsaved-changes prompts** first (Windows bug 8). Linux:
  `main.qml switchDevice` → `withUnsaved` → `bridge.takeWiFiControl(serial)`.
- `DeviceRegistry.LinkOfflineReason` maps `wifi_control_taken` and `wifi_in_use` to the Link
  `offline_reason` values `taken` and `in_use` (for the hub side).

### 1.6 USB↔Wi-Fi failover (`WiFi/WiFiFailover.swift` `WiFiLinkCoordinator`; `LinkHub.usbDetached`, `switchLink`, `bindWiFi`, `dropWiFi`, `startWiFiRetry`)

- One Wi-Fi path per adopted serial with a token.
  - An open-mode device the user chose gets a zero-token path.
  - A reply without a serial is matched by MAC.
  - Address and port changes update the record's lastHost/port, and a live path survives an
    address change.
- **USB detach.** Within the 2 s failover window, claim over Wi-Fi with the **same device
  handle/generation**.
  - On success, `switchLink` emits a RESYNC (a synthetic `BULK_INVALIDATED` / deviceReattached),
    so the view model re-reads everything. Show the notice "USB disconnected. Continuing over
    Wi-Fi."
  - On failure, go offline and retry every 3 s through a 60 s offline grace.
  - Windows bug 7: Linux must do the retry.
- **USB re-attach.** Move back to USB, send BYE over Wi-Fi, RESYNC, and show "Back on USB."
- A command in flight on the old link completes with NO_DEVICE/TIMEOUT and is not replayed.
- `holder(forSerial)` ignores our own client ID.
- Windows bugs to avoid:
  - 4: Take Control lost during a connect.
  - 5: hub auto-select during a failover.
  - 6: a pick during a failover stranded the view model.
  - 10: a hub-driven device was listed by its Wi-Fi route.

### 1.7 Telemetry push consumer (`WiFi/WiFiTelemetry.swift`, 482 lines; Plan § Telemetry)

- **Demand-driven.** Every display read registers its key as "wanted" for
  `max(1 s, min(10 s, 3 × its poll period))`. An evaluator runs every 0.25 s.
  - It computes the section mask and RTA channel mask and (re)subscribes with
    `RADIO.TELEMETRY` SET: interval 60 ms, slow divider 4.
  - Slow sections are SYSTEM_STATUS, SIGGEN_STATUS, UPMIX and SUBHARM; check this list against
    `WiFiTuning`.
  - It unsubscribes (interval 0) when nothing is wanted.
- **Capability**: subscribe only if `PAGE_COMMANDS` for page 0x0D lists TELEMETRY.
- **Statuses**: unknown, direction, address, blocked or unsupported stop telemetry for this
  connection.
- **Epoch.** States: none → awaitingReply → awaitingFirst → known.
  - After each subscribing SET, a `TELEMETRY` GET reads the epoch.
  - Pushes whose epoch ≠ known are dropped.
  - A new subscription restarts seq at 0.
- **Sequencer**: wrap-aware u16. Drop duplicates and stale packets; a gap is fine (display data).
- **Parts**: 1 or 2. Strict decode: `part < count`, count ∈ {1, 2}. Each section is complete
  within a part.
- **Idle analyser**: if section 3 (RTA_STATUS) arrives without any section 2, drop the cached
  bands. The device never pushes bands while the analyser is idle, so a client must still send its
  RTA keepalive GETs.
- **Serving reads**: `executePoll` serves a covered GET (same id and wValue) from the cache if its
  age is under 1 s (+0.24 s for slow sections). Otherwise it sends a disposable GET.
- **Stall**: no push for 1 s while subscribed triggers resubscribe with backoff
  0.5/1/2/4/8/15/30 s. Keepalive 3 s.
- Telemetry counts for liveness.

### 1.8 Disposable display reads (commit 50eb397)

- `DeviceTransport.poll(cmd, value, length) -> Result<Data, LinkStatus>` and `pollData`.
- On USB they are a normal GET.
- On Wi-Fi they use the disposable lane and the telemetry cache.
- `LinkStatus.isPollLoss` means lost, not refused: keep the old value and do not mark it
  unsupported.
- Poll list (`WiFiPollClass.displayTelemetry`):
  - LEVELS
  - RTA_BANDS, RTA_BANDS_ALL, RTA_BINS, RTA_STATUS
  - SIGGEN_STATUS, LIMITER_METERS, UPMIX_STATUS, SUBHARM_METER
  - LATENCY_STATUS, PIPELINE_STATS, USB_AUDIO_STATUS, SPDIF_TX_STATS, I2S_SLAVE_STATUS,
    BUFFER_STATS, ADAT_TX_STATUS, LG_SOUND_SYNC_STATUS, SPDIF_RX_STATUS
- Analyser (`SpectrumAnalyser.swift` `RtaEngine`, around lines 896–940):
  - `RTA_BANDS_ALL` is USB-only, so over Wi-Fi it returns BLOCKED. Set `bandsAllUnavailable` and
    read `RTA_BANDS` per channel for the rest of the connection.
  - A poll loss counts as "read" (keep the frames).
  - In `readBinFrame`, a lost chunk abandons the frame.
- The hub poll cap is 50 req/s, and the router timeout over Wi-Fi is 2.75 s.

### 1.9 Settings > Wireless page (`WirelessSettingsView.swift`, 850 lines; UX § "Settings > Wireless")

- Sidebar entry "Wireless" in the Control group after Control Interfaces. The macOS icon is `wifi`
  with tint `#7e62a8`.
- Shown when the device has a radio. Linux: PRESENCE AND `implements(RADIO.STATUS)`.
- Sections:
  1. **Banner** while not on local USB: "Connect over USB to change these settings." The page is
     read-only over Wi-Fi or a hub (`WirelessSettingsTab.isLocalUSB`).
  2. **Wi-Fi Network**:
     - Network name with a Choose…/Change… button that opens the **join sheet**.
     - Status line (Connected / Joining / Not found / Wrong password …, from WIFI_STATUS state and
       reason), signal word, Address (NET_STATUS IP).
     - "Join This Network" toggle (`WIFI_ENABLE`).
     - Signal words: good ≥ -60 dBm, fair -61 to -72, weak below that.
  3. **Wi-Fi Control**:
     - Status pill Active / Inactive / Disabled.
       - Windows bug 11: Active must mean enabled *and* joined with an address. The CTRL_CONFIG
         flag 4 only mirrors the switch.
     - Control toggle.
     - Open-mode row, with a confirmation when turning it on.
     - Token row: "Set Up" when there is no token, "Regenerate" otherwise (overwrite confirm).
     - Port field with "(default)" for 43715.
  4. **Reset**: "Forget Bluetooth Pairings" (scope 2) and "Reset Wireless Settings" (scope 1),
     each with a destructive confirm.
  5. Footer note.
- **Join sheet**: Network name, Password (secure), Security (Auto / Open / WPA2 / WPA3 /
  WPA2/WPA3), Country (2 letters), plus a Forget Network button.
  - Windows bugs 12 and 13:
    - Do not give up after one NOT_FOUND (the attempt baseline goes stale).
    - Do not wait 60 s when the join switch is off, or when that network is already joined.
- `failureLine` routes an error to the section it came from (network / control / reset).
- **Edits survive a refresh.** Pending edits are not overwritten by a re-read.
  - Windows bug 15: a reset that never ran discarded the Bluetooth edits.
- Out of scope (UX): scan list (`WIFI_SCAN` exists but neither Console exposes it), diagnostics,
  AirPlay, multi-device hubs.

### 1.10 Bluetooth (commits 73767e5, ff1180d, 891880c, 5b3fab0)

- **The Bluetooth Input section on Settings > Inputs** (`BluetoothInputSection.swift`, 243 lines).
  - Supported when `implements(RADIO.BT_CONFIG)`; add the presence gate on Linux.
  - Rows:
    - **Bluetooth Audio** enable (`BT_CONFIG` bit 1, sink).
    - **Status pill**:
      - Playing, Waiting or Active when `BT_AUDIO_STATUS` byte 169 bit 0 (selected) and bit 1
        (playing) are set.
      - Otherwise Inactive, with a memory note.
    - **Discoverable** (bit 2) and **Connectable** (bit 4).
    - **Auto Switch** (bit 8), offered only if the CS capability is ≥ 23 or the device already has
      the bit set.
    - **Paired Devices** count (BT_AUDIO_STATUS byte 25), with **Forget** (WIFI_FORGET scope 2)
      behind a confirm.
    - **Apply / Revert** (staged edits).
  - `WirelessSwitches` preserves unknown bits. When flags bit 0 (queued) is set, the queued byte
    is used.
  - A `BT_CONFIG` SET that turns the sink off while Bluetooth is the source gets VC_ERR_STATE →
    `inputSourceHoldsMessage`.
  - Copy strings are in the UX doc and the Swift file.
- **Bluetooth as input source 7** (ff1180d):
  - `INPUT_SOURCE_BLUETOOTH = 7` (`Constants.swift:749`).
  - `allInputSources` appends 7 when `bluetoothInputSupported` (`DSPViewModel.swift:1602`).
  - `inputSourceSelectable(7) = supported && sink enabled` (line 1621). The picker lists it when
    selectable or when it is the current source.
  - Label "Bluetooth", subtitle "From paired devices", SF icon
    `dot.radiowaves.left.and.right` (`DSPi_ConsoleApp.swift:8123-8133`).
  - Channels: stereo (`effectiveInputChannels` → BASE_MATRIX_INPUTS, `DSPViewModel.swift:2037`).
  - `setInputSource(7)` is a checked SET. On VC_ERR_STATE show "Bluetooth input is off. Turn it
    on in Settings > Inputs." and re-fetch `BT_CONFIG` (`Commands.swift:2339-2352`).
  - Source name slot 7 is read only when `BT_CONFIG` is implemented
    (`Commands.swift:2228-2240`), and `setInputSourceName` accepts 7.
  - Preset import skips Bluetooth with a reason (`PresetDocumentTransfer.bluetoothSourceSkip`,
    line 830).
  - Stats label "Bluetooth" (`StatsView.swift:102`).
  - Tests: `BluetoothSourceTests.swift` (250 lines).
- **Now Playing / CS nouns** (891880c):
  - Control-surface nouns 81–93: Bluetooth triggers from caps v23, text nouns from v24.
  - `CS_KIND_TEXT = 3`, `CS_NDF_DISPLAY = 0x02`, `isBindable` / `isDisplayable`.
  - Display config byte 10 `scrollStep`, zeroed when caps < 24.
    - Choices: 0, 10, 15, 20, 25, 30, 40, 50, 75, 100, 150, 200, 250 (× 10 ms).
    - 0 is labelled "Default (350 ms)".
    - Picker label "Text Scroll Speed".
  - **Coordinate with the control-surface agent.** This lives in CS display config, not the radio
    code.
- **Notifications** (`notify.h`, v2 spec):
  - `0x12 RADIO`: `[2, 0x12, 0, seq, subsystem(0 = wifi), state, reason, 0]`. Refresh the
    Wireless page.
  - `0x13 BT_STATE`: `[2, 0x13, 0, seq, link bits (1 connected, 2 streaming, 4 AVRCP,
    8 return armed), play 0–3, moved bits, return input or 0xFF]`. Refresh the Bluetooth status
    pill. "return input" is the source Auto Switch will return to.
  - `0x14 BT_NOW_PLAYING`: `[2, 0x14, 0, seq, text change count, 0, 0, 0]`. Re-read
    `BT_NOW_PLAYING` only if something displays it (currently only the CS display, on the device
    itself).
  - New param sources: `PARAM_SRC_UDP = 10` and `PARAM_SRC_BLE = 11`.
    - Over Wi-Fi our own writes echo with source 10, **not** HOST_SET (1).
    - The "is this my own echo" test must use the transport's `attributedOrigin`
      (`WiFiDeviceTransport.swift`).
    - The source byte offset is per event: 8 for PARAM_CHANGED and CS_AUX, 4 for
      BULK_INVALIDATED, 16 for RTA_CONFIG, 5 for INPUT_SOURCE_NAME and DEVICE_NAME.
    - Linux today hard-codes `SRC_HOST_SET = 1` (`notify.rs:47`).
- Bluetooth remote (`BT_REMOTE` 0x0D56, actions 1–6) and now-playing GET: the macOS Console has
  **no UI** for these beyond the CS nouns. Not needed for parity.

### 1.11 AirPlay

- Not exposed by macOS or Windows. Ignore it. See §0.6.

### 1.12 RADIO vendor page (0x0D)

- The full table is in §2.6. Console uses:
  - STATUS, PRESENCE
  - WIFI_SSID, WIFI_PASSPHRASE, WIFI_COUNTRY, WIFI_COMMIT, WIFI_FORGET, WIFI_STATUS, WIFI_ENABLE
  - NET_STATUS
  - CTRL_CONFIG, CTRL_TOKEN, CTRL_STATUS, CTRL_HOLDER, TELEMETRY
  - BT_AUDIO_STATUS, BT_CONFIG
- Unused by the Consoles:
  - FW_VERSION, BUS_STATS, RESTART
  - WIFI_SCAN, WIFI_SCAN_RESULTS
  - MDNS_STATUS
  - AIRPLAY_*
  - BT_STATUS, BT_REMOTE, BT_NOW_PLAYING
  - DIAG.RADIO_*

---

## 2. Wire formats (little-endian throughout)

### 2.1 UDP datagrams (`firmware/DSPi/radio/ctrl_wire.h`)

Constants (`ctrl_wire.h:13-45`):

| Constant | Value |
|---|---|
| PORT_DEFAULT | 43715 |
| SYNC | 0xA5 |
| VERSION | 1 |
| REQ_HDR | 20 |
| REPLY_HDR | 8 |
| NOTIFY_HDR | 6 |
| TOKEN_LEN | 8 |
| CHUNK_MAX | 512 |
| DISCOVER_LEN | 97 |
| DISC_HOLDER | 64 |
| ID_LEN | 8 |
| NAME_LEN | 24 |
| HELLO_LEN | 33 |
| PEER_US | 10 s |
| LIMIT_US | 10 s |
| LIMIT_BAD | 8 |
| LIMIT_SLOTS | 4 |
| TELEM_HDR | 13 |
| TELEM_SEC_HDR | 3 |
| TELEM_MIN_MS / MAX_MS | 33 / 5000 |
| TELEM_SUB_LEN | 10 |
| TELEM_GET_LEN | 24 |

Request types (`ctrl_wire.h:35`): SET 0x01, GET 0x02, DISCOVER 0x10, HELLO 0x20, BYE 0x21.

```
Request (20 B + payload)
 0  u8   0xA5
 1  u8   type
 2  u16  seq
 4  u8[8] token           (zeros in open mode or for DISCOVER)
12  u8   bRequest         (cmd byte of the paged id)
13  u8   flags = 0
14  u16  wValue
16  u16  wIndex           (page<<8; low byte 0 over UDP. macOS: wireIndex = usbIndex & 0xFF00)
18  u16  wLength          (GET: reply size wanted, 0 or >512 → 512; SET: == payload length)
20  ...  payload          (SET ≤512 else OVERSIZE 0x06; GET with payload → FRAME 0x07)

Reply (8 B + payload)
 0 0xA5 | 1 type|0x80 | 2 u16 seq | 4 u8 status | 5 u8 0 | 6 u16 len | 8 payload

Notification   A5 40 | u16 0 | u16 len | v2 notify packet (one per datagram)
Control taken  A5 41 | u16 0 | u16 24  | holder name[24]               (30 B)
Telemetry      A5 42 | u16 seq | u16 body len | u32 device time µs | u8 part | u8 parts(1..2) | u8 epoch
               then sections: u8 id | u16 len | payload (== the GET reply, byte for byte)
HELLO payload  client id[8] | name[24] UTF-8 NUL-padded | u8 flags (bit0 take)   wLength 33
               (wLength 0 = legacy anonymous HELLO; 1..32 → FRAME)
BYE            no payload
```

Max datagram is 532 B (request). The device drops IP fragments. The max telemetry UDP payload is
580.

**Transport statuses** (`LinkStatus`, `Link/DeviceTransport.swift:25-52`):

| Status | Code |
|---|---|
| OK | 0 |
| BUSY | 1 |
| ERROR | 2 |
| BLOCKED | 3 |
| BULK_LOCKED | 4 |
| CRC | 5 |
| OVERSIZE | 6 |
| FRAME | 7 |
| AUTH | 0x08 |
| DISABLED | 0x09 |
| IN_USE | 0x0A |

Vendor-command statuses 0x10–0x1A:

| Status | Code |
|---|---|
| VC_UNKNOWN | 0x10 |
| VC_DIRECTION | 0x11 |
| VC_LENGTH | 0x12 |
| VC_ADDRESS | 0x13 |
| VC_VALUE | 0x14 |
| VC_UNSUPPORTED | 0x15 |
| VC_BLOCKED | 0x16 |
| VC_BUSY | 0x17 |
| VC_STATE | 0x18 |
| PIN_INVALID | 0x19 |
| PIN_IN_USE | 0x1A |

Host-side statuses 0x80–0x87: NO_DEVICE, DENIED, TIMEOUT, TOO_LARGE, RATE_LIMITED, LOCKED,
UNSUPPORTED, BAD_FRAME. AUTH, DISABLED and IN_USE are never surfaced to callers as command
statuses; they map to `.noDevice` plus a link-state change (`WiFiWire.linkStatus`).

**Firmware logic and line refs** (`ctrl_wire.c`):
- Constant-time token compare: `ctrl_wire_token_eq`, line 28.
- Limiter: lines 67–93. More than 8 bad tokens per IP per 10 s mutes AUTH replies; 4 slots plus a
  shared bucket. Skipped in open mode.
- Transient statuses are not deduped: `transient()`, line 120 (BUSY, LOCKED, VC_BUSY).
- `do_set` (lines 130–157): one dedupe record (ip, port, seq, status). A resend with the same
  seq is answered from the record and not re-run.
- `do_get`: lines 159–180.
- `hello_bye` (lines 246–293):
  - HELLO while free claims.
  - The holder's address keeps control.
  - The same nonzero ID from a new socket moves control silently.
  - HELLO with take displaces the holder; the old holder is owed `A5 41`.
  - HELLO without take while held gets IN_USE plus name[24] (`reply_name`, line 233).
  - BYE from the holder releases; BYE from anyone else gets OK.
- `holder_slow`: lines 296–311.
- `do_discover` (lines 313–336): answered only while control is on; no token needed.
- `ctrl_wire_rx` (lines 338–411):
  - A broadcast that is not DISCOVER is dropped.
  - A wrong token gets AUTH while on and silence while off.
  - A non-holder GET/SET gets IN_USE with no payload.
  - A GET/SET while free claims anonymously.
- `send_taken`: lines 414–426.
- Every holder change calls `session_reset` (aborts the chunk session), clears dedupe and ends
  telemetry (`holder_clean`, line 189).
- Telemetry: `telem_poll` lines 462–527, `ctrl_wire_telem_set` 529–558,
  `ctrl_wire_telem_get` 560–579. Wake/poll: lines 582–611.
- Glue: `radio/ctrl_radio.c`.
  - `op_discover` fills bytes 1..63.
  - `op_peek` runs telemetry GETs as UDP-source dispatches without `vc_record`.
  - `op_telem_live` blocks section 2 while the RTA is idle.
  - `ctrl_radio_telem_set` drops sections whose GET this build lacks.

### 2.2 DISCOVER reply (97 B, append-only; Link spec §9.1.2 table at lines 1242–1255)

| Off | Size | Field |
|---|---|---|
| 0 | 1 | wire version (1) |
| 1 | 1 | platform 0 RP2040, 1 RP2350 |
| 2 | 4 | fw major, minor, patch, beta |
| 6 | 1 | VC protocol major |
| 7 | 1 | flags: bit1 token provisioned; bit0 set in both modes (NOT open mode) |
| 8 | 6 | radio MAC |
| 14 | 2 | UDP port |
| 16 | 32 | device name (UTF-8, NUL-padded) |
| 48 | 16 | serial (16 upper-case hex characters = SYS.SERIAL) |
| 64 | 1 | holder flags: bit0 open mode on, bit1 held |
| 65 | 8 | holder client ID (0 = free or anonymous) |
| 73 | 24 | holder display name |

Read open mode **only** from byte 64 bit 0.

### 2.3 Telemetry (`ctrl_wire.h:40-60`; arch "Telemetry push" around line 1935)

`RADIO.TELEMETRY` 0x0D47 **SET (10 B)**:

| Off | Field |
|---|---|
| 0 | u16 interval ms (0 = unsubscribe; clamped 33..5000) |
| 2 | u16 section mask (bits 1..8; `CTRL_WIRE_TELEM_MASK` 0x01FE) |
| 4 | u16 RTA channel mask |
| 6 | u16 slow mask |
| 8 | u8 slow divider |
| 9 | u8 0 |

- Allowed only from the current holder over UDP. Otherwise the reply is VC_BLOCKED (0x16), or
  VC_ERR_STATE when nobody holds control.

**GET (24 B)**:

| Off | Field |
|---|---|
| 0 | flags |
| 1 | end reason (0 none, 1 unsub, 2 bye, 3 holder, 4 lapse, 5 config, 6 token, …, 8 address lost; enum `CW_TE_*` at `ctrl_wire.h:59`) |
| 2 | interval |
| 4 | mask |
| 6 | rta mask |
| 8 | slow mask |
| 10 | divider |
| 11 | epoch |
| 12 | next seq |
| 14 | sent |
| 16 | skipped |
| 18 | cut |
| 20 | worst µs |
| 22 | last µs |

**Sections** (`ctrl_wire.h:47-56`):

| Id | Command | Notes |
|---|---|---|
| 1 | MEAS.LEVELS 0x0910 | |
| 2 | MEAS.RTA_BANDS 0x0923 | one section per channel; wValue = channel; byte 1 of the payload is the channel; only while the analyser runs |
| 3 | MEAS.RTA_STATUS 0x0925 | |
| 4 | DYN.LIMITER_METERS 0x0718 | |
| 5 | FX.SUBHARM_METER 0x082F | |
| 6 | FX.UPMIX_STATUS 0x0881 | RP2350 only |
| 7 | SYS.SYSTEM_STATUS 0x0140 | |
| 8 | MEAS.SIGGEN_STATUS 0x0941 | |

- A refresh may split into 2 parts. Anything beyond that is cut (the GET `cut` counter).
- A new subscription increments the epoch and restarts seq at 0.
- A push never arms an idle analyser.

### 2.4 Notifications over UDP

- The `A5 40` wrapper carries exactly the USB notify packet. Only the holder receives them.
- Datagrams are unacknowledged. A gap in the v2 `seq` triggers a full re-read (the same rule as
  USB).
- Event layouts for 0x12–0x14 are in §1.10.

### 2.5 mDNS/DNS-SD (arch around line 2037)

- Service `_dspi._udp.local.`, instance `DSPi-xxxx`, host `dspi-xxxx.local`, SRV port = control
  port.
- TXT: `txtvers=1 wire=1 vc=1 plat=rp2040|rp2350 fw=1.1.7-beta3 sn=<serial>`.
- IPv4 only. Advertised only while control is on.
- The TXT record carries no open-mode or holder information.

### 2.6 RADIO page 0x0D (`Documentation/protocol/dspi_commands.json`; handlers in `vendor/vc_page_radio.c`)

| ID | Name | GET | SET | Flags / notes |
|---|---|---|---|---|
| 0x0D10 | STATUS | 32 | – | MAC at bytes 12..18 (`RadioReplies`) |
| 0x0D11 | FW_VERSION | 80 | – | radio chip firmware string |
| 0x0D12 | BUS_STATS | 52 | – | diag |
| 0x0D13 | RESTART | – | yes | USB_ONLY |
| 0x0D14 | PRESENCE | 8 | – | byte0 == 1 means no radio fitted (the gate) |
| 0x0D20 | WIFI_SSID | 33 | 1–32 | SET_USB_ONLY |
| 0x0D21 | WIFI_PASSPHRASE | – | 32 | USB_ONLY; wValue 0 for bytes 0–31, 1 for bytes 32–63 |
| 0x0D22 | WIFI_COUNTRY | 6 | 2 | restarts the radio (link may drop over Wi-Fi) |
| 0x0D23 | WIFI_COMMIT | – | 1 | security 0 auto, 1 open, 2 WPA2, 3 WPA3, 4 WPA2/3; SET_USB_ONLY |
| 0x0D24 | WIFI_FORGET | – | 1 | scope 0 network, 1 everything, 2 BT pairings; SET_USB_ONLY |
| 0x0D25 | WIFI_STATUS | 40 | – | see below |
| 0x0D26 | WIFI_ENABLE | 1 | 1 | 0 over Wi-Fi drops its own link |
| 0x0D27 | WIFI_SCAN | 16 | 1–33 | not used by the Consoles |
| 0x0D28 | WIFI_SCAN_RESULTS | 4 + 5×44 | – | wValue = first index; not used |
| 0x0D30 | NET_STATUS | 68 | – | flags; IPv4 at 4..8 when flag 2 |
| 0x0D31 | MDNS_STATUS | 56 | – | diag |
| 0x0D40 | CTRL_CONFIG | 8 | 4 | SET `[bits, 0, port u16]`; SET_USB_ONLY |
| 0x0D41 | CTRL_TOKEN | – | 8 | USB_ONLY; all-zero removes |
| 0x0D42 | CTRL_STATUS | 40 | – | counters |
| 0x0D43 | AIRPLAY_CONFIG | 4 | 1 | only with `DSPI_RADIO_AIRPLAY`; SET_USB_ONLY; ignore |
| 0x0D44 | AIRPLAY_STATUS | 92 | – | ignore |
| 0x0D45 | AIRPLAY_STREAM | | | ignore |
| 0x0D46 | CTRL_HOLDER | 56 | – | holder info (flags, ID, name, address) |
| 0x0D47 | TELEMETRY | 24 | 10 | §2.3 |
| 0x0D50 | BT_STATUS | 92 | – | not used by the Consoles |
| 0x0D54 | BT_AUDIO_STATUS | 256 | – | see below |
| 0x0D55 | BT_CONFIG | 4 | 1 | bits 1 sink, 2 discoverable, 4 connectable, 8 auto switch; SET_USB_ONLY; VC_STATE if the sink is turned off while BT is the source |
| 0x0D56 | BT_REMOTE | 8 | 1 | actions 1–6; unused |
| 0x0D57 | BT_NOW_PLAYING | 172 | – | title[64], artist[48], album[48], length/position |

**WIFI_STATUS GET** (`vc_page_radio.c` around line 162; `WiFiAdoption.RadioReplies`):
- byte 0 flags: 1 ssid stored, 2 enabled, 4 write pending, 8 stage, 0x10 key stored, 0x20 hold
  - macOS reads bit 2 (enabled) and bit 4 (write pending)
- join state (0–5) and reason (0–9) bytes
- RSSI i8 at byte 4
- channel at byte 5
- attempts u16 at 12
- joins u16 at 14
- Check the state and reason byte positions against `RadioReplies` when implementing.

**CTRL_CONFIG GET** (`vc_page_radio.c:292-303`):
- byte 0 enable bits (as SET: 1 UDP, 4 open)
- byte 1 flags: 1 token present, 2 queued, 4 enabled (`w->enabled`, *not* "joined"),
  8 enabled && open
- port u16

**BT_AUDIO_STATUS**:
- byte 0 flags
- bonds count at 25
- playout block from 168; byte 169 bit 0 = selected, bit 1 = playing (as macOS reads it)
- sample rate u32 at 228

**Gating flags** (`dspi_commands.json`):
- USB_ONLY:
  - RADIO.RESTART, WIFI_PASSPHRASE, CTRL_TOKEN
  - MEAS.RTA_BANDS_ALL
  - DIAG.RADIO_*
- SET_USB_ONLY:
  - WIFI_SSID, WIFI_COMMIT, WIFI_FORGET
  - CTRL_CONFIG, AIRPLAY_CONFIG, BT_CONFIG
  - XPORT.UART_CONFIG, XPORT.I2C_CONFIG
- WIRED_ONLY (0x80): only SYS.ENTER_BOOTLOADER 0x0130 since firmware 908d029.
- STORE.FACTORY_RESET keeps radio settings.

---

## 3. Reference architectures

### 3.1 macOS

```
DSPViewModel ── DeviceTransport (protocol: get/set/send/poll/pollData/implements/attributedOrigin)
      │
CompositeTransport (Link/CompositeTransport.swift)   merges local + hubs, route ranks, pinned
      │
HubTransport (Link/HubTransport.swift)  ── in-process LinkHub (Link/LinkHub.swift)
      │                                        │ HubDevice per serial, HubLinkSlot (USB | Wi-Fi), USB wins
      │                                        │ usbDetached → 2 s failover → switchLink (RESYNC)
      │                                        │ heldElsewhere ledger, takeWiFiControl, releaseWiFi(ForQuit)
      ├─ USB DeviceTransport                   │
      └─ WiFiDeviceLink (WiFi/WiFiDeviceLink.swift)
              ├─ UDPControlLink  (two lanes, guard HELLO, liveness, access problems)
              ├─ WiFiTelemetry   (subscription, epoch, cache → executePoll)
              └─ capability cache per generation (PAGE_COMMANDS)
WiFiLinkCoordinator (WiFi/WiFiFailover.swift)  paths per adopted serial, reachable list, holder
WiFiDiscovery (broadcast + Bonjour + merger + sighting table)
WiFiAdoption   (USB-side join/provision/reset; used by WirelessSettingsView)
WiFiTokenStore (Keychain) · WiFiDeviceRecords (UserDefaults JSON) · WiFiClientIdentity
DeviceLinkStatus + DeviceLinkStatusFeeder (UI status, notices)
WirelessSettingsView · BluetoothInputSection (Settings > Inputs)
```

- Every Wi-Fi device goes through the in-process LinkHub, even without any remote Link use. This
  is how Link sessions also reach Wi-Fi boards (`link:"wifi"`).
- The view model never knows which link is active. It only sees RESYNC and
  `DeviceLinkStatus`.

### 3.2 Windows (`DSPiConsole.Usb/Transport/Wifi/`)

- Files: `WifiWire`, `UdpControlLink`, `WifiTelemetry`, `WifiDeviceLink`, `WifiTransport`,
  `WifiDiscovery`, `WifiLinkCoordinator`, `WifiTokenStore` (DPAPI), `WifiDeviceRecords`,
  `WifiClientIdentity`, `WifiPlatform` (injectable clock and sockets, `WifiEventQueue`) and
  `WifiLinkStatus`.
- Radio commands: `DspDevice.Radio.cs`. Models: `Core/Models/WirelessModels.cs` and
  `BluetoothModels.cs`.
- View models: `MainViewModel.Wireless.cs`, `.WifiLink.cs`, `.Bluetooth.cs`.
- Pages: `Settings/Pages/ControlWirelessPage.cs`, and Bluetooth on its own page
  (`HardwareBluetoothPage.cs`). macOS puts Bluetooth on Inputs; Linux should follow macOS.
- **Failover lives inside `CompositeTransport`** (same Generation plus a synthetic
  BULK_INVALIDATED). This is simpler than the macOS hub-centred design and a better model for
  Linux.
- Gate: `RADIO.PRESENCE`.
- Tests: `WifiFakeDevice`, `WifiTransport`, `WifiTelemetry`, `WifiDiscovery`, `WifiAdoption`,
  `CompositeWifi`, `WiredOnlyGate`.

### 3.3 Bugs Windows found (parity plan P8/P9, lines 466–667). Linux must avoid all of them

1. A DISABLED reply to a guard HELLO looped forever, then sent timed-out SETs late.
2. Link events ran on the UDP receive thread (deadlock).
3. Blocking DNS under the link lock, and a socket leak.
4. Take Control was lost during a connect.
5. A hub was auto-selected during a failover.
6. A pick during a failover stranded the view model.
7. The macOS Wi-Fi retry was missing (port it).
8. Take Control skipped the unsaved-changes prompts.
9. A failover notice could follow "Back on USB."
10. A hub-driven device was listed by its Wi-Fi route.
11. The Control pill said Active before the device joined (CTRL_CONFIG flag 4 only mirrors the
    switch).
12. Join gave up after one NOT_FOUND (stale attempt baseline).
13. Join waited 60 s with the join switch off, or for a network already joined.
14. A briefly locked token file wiped other entries. Linux: write a temp file and rename; never
    rewrite from an empty read on error.
15. A reset that never ran discarded the Bluetooth edits.

Windows notes that bugs 11–13 are also present in macOS.

---

## 4. Linux design

### 4.1 Current Linux state (relevant)

- `core/src/usb.rs`: `UsbConnection` (rusb, 1 s timeouts, a `bus` mutex for chunked sessions and
  the RTA worker).
- `core/src/device.rs` `DeviceManager`:
  - `devices: HashMap<serial, DeviceInfo>`, `connection: Option<UsbConnection>`
  - `notify_hub`, `notify_listener`, `rta_hub`, `rta_worker`
  - scan, select, `poll_changes`
- `core/src/commands.rs:23-37`: `conn() / send() / get() / get_exact()` all go through
  `&UsbConnection`.
- `core/src/notify.rs`: reads EP 0x83, hard-codes `SRC_HOST_SET`, and handles events
  0x02–0x0C only.
- `core/src/rta.rs` (1096 lines): an RTA worker that polls over USB.
- Bridge: `qt/src/DSPiBridge.{h,cpp}`. `availableSerials`, `selectDevice(serial)`,
  `scanDevices()`. The picker lives in `main.qml` (`switchDevice` → `withUnsaved`).
- Settings registry: `qt/qml/SettingsWindow.qml` (lines 49–85).
- Dependencies: rusb, log, env_logger, thiserror, serde_json.

### 4.2 Core layering (Rust)

Put **all** protocol, state machines and timing in the Rust core, and keep Qt to presentation.
This mirrors the existing split. It also keeps the engine testable with `cargo test` against the
real `ctrl_wire.c`.

```
core/src/transport/mod.rs     trait Transport (shared with USB and DSPi Link)
core/src/transport/usb.rs     UsbTransport (wraps today's UsbConnection; poll == get)
core/src/wifi/wire.rs         encode/decode, statuses, isRefusedOverWiFi, DISCOVER/TXT parse, HELLO
core/src/wifi/link.rs         UdpControlLink: socket thread + two lanes + liveness + access problems
core/src/wifi/device.rs       WiFiDeviceLink: identity, bulk chunking, keepalive, local refusal
core/src/wifi/telemetry.rs    subscription/epoch/sequencer/cache
core/src/wifi/discovery.rs    broadcast rounds, getifaddrs, sighting table, (optional) mDNS
core/src/wifi/coordinator.rs  paths per adopted serial, reachable list, holder per serial
core/src/wifi/adoption.rs     USB-side join/provision/disable/open/forget/reset (blocking fns
                              run on a worker; progress via events)
core/src/wifi/store.rs        records + client id (JSON in config dir) + token store
core/src/radio.rs             RADIO page decoders (RadioSnapshot, WirelessSwitches, BluetoothLive)
```

**Transport trait** (sketch; finalise together with the 1.1.7 port and Link agents):

```rust
pub trait Transport: Send + Sync {
    fn kind(&self) -> LinkKind;                       // Usb | WiFi | Hub
    fn get(&self, cmd: u16, value: u16, len: u16) -> Result<Vec<u8>, LinkStatus>;
    fn set(&self, cmd: u16, value: u16, data: &[u8]) -> Result<(), LinkStatus>;   // checked
    fn send(&self, cmd: u16, value: u16, data: &[u8]);                            // fire & forget, ordered
    fn poll(&self, cmd: u16, value: u16, len: u16) -> Result<Vec<u8>, LinkStatus>; // disposable
    fn bulk_get(&self) -> Result<Vec<u8>, LinkStatus>;  // ALL_PARAMS or chunked
    fn bulk_set(&self, image: &[u8]) -> Result<(), LinkStatus>;
    fn implements(&self, cmd: u16, set: bool) -> Option<bool>;
    fn attributed_origin(&self) -> u8;                // 1 HOST_SET on USB, 10 UDP on Wi-Fi
    fn generation(&self) -> u64;
    fn notifications(&self) -> Receiver<Vec<u8>>;     // raw v2 packets, same as EP 0x83
}
```

- `LinkStatus` is a Rust enum with the exact byte values from §2.1, including the host statuses
  0x80–0x87. Add `is_poll_loss()` (TIMEOUT or NO_DEVICE on the disposable lane), `is_transient()`
  and `is_final_refusal()`.
- `DeviceManager.connection` becomes a `LinkSlot { current: Arc<dyn Transport>, generation }`
  that can swap USB↔Wi-Fi while keeping the device handle and serial. That is the failover point
  (the Windows model: failover inside the composite, not a hub).
- `notify.rs` reads `transport.notifications()` instead of EP 0x83. USB keeps its listener thread
  feeding a channel.
  - The own-echo test compares the event's source byte to `attributed_origin()`, at the
    per-event offsets in §1.10.
  - Add events 0x12, 0x13 and 0x14 as new `NOTIFY_*` flags (`NOTIFY_RADIO`, `NOTIFY_BT`).
  - On a swap, emit a synthetic BULK_INVALIDATED (`NOTIFY_REFRESHED`). The bridge then re-reads
    everything and emits `stateChanged` **once**.
- `rta.rs` and the meter and stat polls call `transport.poll()`.
  - On a BLOCKED reply to `RTA_BANDS_ALL`, latch per-channel `RTA_BANDS` for the connection.
  - A poll loss keeps the previous frame.
  - Bin frame reads abandon on a lost chunk.
  - This is exactly the macOS 50eb397 change.

**UDP engine on Linux** (`std::net::UdpSocket`; no async runtime needed):

- One socket per device path, `connect()`ed to `ip:port`, so `recv` only sees that peer and ICMP
  port-unreachable surfaces as `ECONNREFUSED`, which we treat as a loss.
- One **receive thread** per link. It decodes, then pushes to an mpsc **event queue** handled by a
  separate **link worker thread**, which owns all state, timers and callbacks. Never run
  user-visible callbacks on the receive thread (Windows bug 2).
- Timers live in the worker: `recv_timeout` on the channel, with a deadline min-heap for resends
  (150/300/600/1200 ms), the 200 ms poll deadline, the 0.5 s liveness tick, the 3 s keepalive and
  the 0.25 s telemetry evaluation.
- Callers block on a per-request `oneshot` (`std::sync::mpsc::sync_channel(1)`) with the overall
  timeout. This matches today's synchronous `get_control`. The bridge already calls the core off
  the GUI thread for slow paths; check that every Wi-Fi-reachable call is safe at a 2.25 s worst
  case (§6 risks).
- Never resolve DNS under a lock (Windows bug 3). Addresses come from DISCOVER/mDNS as IPv4 only.
  `dspi-xxxx.local` is resolved by mDNS, never by `getaddrinfo` on the worker.
- **Discovery**:
  - `socket2` or `libc` for SO_BROADCAST (std `UdpSocket::set_broadcast` is enough).
  - Directed broadcasts from `libc::getifaddrs` (or the `nix` / `if-addrs` crates), skipping
    `!IFF_UP`, `IFF_LOOPBACK`, `IFF_POINTOPOINT` (tun/wg VPNs) and prefix ≥ 31.
  - Send to 255.255.255.255, each directed broadcast, and each record's lastHost.
  - Listen 1 s; rounds every 5 s; only while records exist (or Link "find hubs" is on).
  - Firewalls (firewalld on Fedora) may drop unsolicited replies to an ephemeral port. A
    broadcast reply comes from the device's unicast address, so conntrack *usually* does not
    match it. Mitigations:
    1. Also send DISCOVER unicast to known addresses.
    2. Use mDNS as a second path.
    3. Document a firewalld rule in the release notes. Test this risk on hardware at the end.
- **mDNS (optional, phase W6)**:
  - Pure-Rust `mdns-sd` crate (no daemon dependency), or Avahi over D-Bus (`zbus`).
  - Recommendation: `mdns-sd`. It works in the AppImage without Avahi; it binds 5353 with
    SO_REUSEPORT, so it coexists with avahi-daemon.
  - DISCOVER alone is sufficient per the firmware docs. mDNS is a robustness add.
- **Token store**:
  - Secret Service via the `keyring` crate (Linux backend: `secret-service` / `zbus`).
    Service `io.github.weeblabs.DSPiConsole.wifi-token`, account = serial.
  - Fallback: a `0600` JSON file in `~/.config/DSPi Console/wifi-tokens.json`, used when no
    Secret Service is running (headless, some tiling WMs). The fallback must log once that it is
    used.
  - Write the file atomically (temp file plus rename). Never rewrite on a read error (Windows
    bug 14).
  - Never log a token, a passphrase, or a request header hex dump that contains a token.
- **Records and client ID**: JSON in the app config dir, next to the existing settings. The
  client display name is `gethostname()` (or the user's pretty hostname from
  `/etc/machine-info`), truncated to 24 B at a UTF-8 boundary.

### 4.3 Qt / QML

- **Bridge** (`DSPiBridge`) additions. Each property has its own NOTIFY signal, not
  `stateChanged`, so a status tick does not rebind the whole app:
  - `linkKind`, `linkLiveness`, `linkNotice`, `wifiHost`, `accessProblem` (code + text),
    `firmwareInstallAvailable`
  - `wirelessSupported`, `wireless` (a QVariantMap snapshot), `bluetoothSupported`, `bluetooth`
    (map)
  - per-device entries for the picker: link, `inUseBy`, `routeLabel`
  - invokables: `takeWiFiControl(serial)`, `wifiJoin(...)`, `wifiForgetNetwork()`,
    `wifiSetEnabled(b)`, `wifiProvision(overwrite)`, `wifiDisableControl()`,
    `wifiSetOpenMode(b)`, `wifiSetPort(p)`, `wirelessReset(scope)`, `setBluetoothConfig(bits)`
  - Long operations (join, provision) run on a worker and report progress signals:
    `wirelessOpProgress(stage)` and `wirelessOpFinished(ok, area, message)`.
- **Wired-only gating in QML**: a bridge helper `wiredOnly(cmdId, isSet)` (or a precomputed
  property per control area). Controls bind `enabled` to it with `ToolTip.text: "Available over
  USB only."`. List every control macOS greys (search macOS for `isRefusedOverWiFi` /
  `wiredOnlyHelp`); after 908d029 this is little more than the bootloader, firmware install and
  the Wireless/Bluetooth SETs.
- **Settings > Wireless page**: `qt/qml/settings/pages/WirelessPage.qml`.
  - Registry entry in the Control group after "control":
    `{ id: "wireless", title: "Wireless", icon: "wifi", tint: "#7e62a8", needsDevice: true,
    needs: "wireless" }`.
  - Add a `wifi` shape to `components/Icon.qml` and `qt/icons/wifi.svg`.
  - Use `SettingsSection` and the `Settings*Row` components, `ToggleSwitch`, `ValueField` (port),
    and status pills in the existing pill style.
- **Join sheet**: a compact `AppWindow` or popup, about 300 px wide, with `ValueField`-style text
  entry (password masked), `StyledComboBox` for security, a 2-letter country field, and Forget
  Network as a destructive `AppDialog`.
- **Confirmations** (open mode on, regenerate token, resets, forget pairings) use `AppDialog`
  with a destructive role.
- **Bluetooth Input section**: `qt/qml/settings/BluetoothInputSection.qml`, included at the end
  of `InputsPage.qml` when `bridge.bluetoothSupported`. Apply/Revert follow the page's existing
  staged-edit pattern (`settingsWindow.hasPendingChanges` must include it).
- **Input source 7**: wherever source lists are built (`Sidebar.qml`, `InputHeaderCard.qml`,
  `InputsPage.qml`, `CsHelper.qml`).
  - Label "Bluetooth", subtitle "From paired devices", a new `bluetooth`/radiowaves icon shape.
  - Selectable rule and checked SET in the core, as in §1.10.
  - Preset import skip text in the core preset-transfer code.
  - Stats label.
- **Picker** (`main.qml`, around lines 860–915, and the picker component):
  - Wi-Fi glyph and status dot, route label, "In use by X" with a **Take Control** item
    (`ActionMenu`).
  - Take Control goes `switchDevice`-style through `settingsDiscard` and `withUnsaved`
    (Windows bug 8).
- **Notices**: reuse the existing transient banner or toast, held for 6 s.
- **Firmware install**: disable it while `linkKind == wifi`, with the tooltip from §1.1.
- **Rendering rules**: liveness and telemetry updates must not emit `stateChanged`. Meters
  already poll on their own timers; feeding them from the telemetry cache changes nothing in QML.

---

## 5. Test strategy (no hardware, no network)

1. **Real firmware state machine in-process.** Add `core/tests/fake_device/` with a
   `build.rs`-gated (dev-only) `cc` build of the firmware's `radio/ctrl_wire.c` and `ctrl_wire.h`
   plus a stub `radio_ram.h`.
   - Pin a vendored copy at the beta3 commit, or point to the refs path with an env var. Vendoring
     the two files, about 800 lines plus a header, is preferred for reproducibility; record the
     source commit in a comment.
   - Implement `CtrlWireOps` in Rust via `extern "C"` callbacks:
     - `get` / `set`: a fake dispatcher with a register map and scripted statuses
     - `discover`: fills bytes 1..63
     - `tx_buf` / `tx_send`: write to a real `UdpSocket` bound to 127.0.0.1:0
     - `now_us`: a controllable clock
     - `peek` / `telem_live`: fake meter bytes
   - A loop thread feeds received datagrams to `ctrl_wire_rx` and calls `ctrl_wire_poll`.
   - Result: every engine test talks to the real holder, dedupe, limiter and telemetry logic.
2. **Fault injection** in the fake's socket shim: seeded drop, delay, jitter and duplicate (so
   reordering too), plus a `silent` switch and a reply delay. These are the macOS
   `WiFiFakeDevice.conditions` and the Windows `WifiPlatform` equivalents.
3. **Injectable clock** in the Rust engine (a `Clock` trait), so liveness, resends and lapse run
   in virtual time where possible. Keep the socket real on loopback.
4. **Port the test lists as a checklist.**
   - macOS `DSPi ConsoleTests`:
     - `WiFiWireTests` (202 lines)
     - `WiFiTransportTests` (407)
     - `WiFiDeliveryTests` (446)
     - `WiFiControlHolderTests` (648)
     - `WiFiTelemetryTests` (634)
     - `WiFiFailoverTests` (592)
     - `WiFiDiscoveryTests` (341)
     - `WiFiAdoptionTests` (719)
     - `WiFiCapabilityTests` (177)
     - `WiFiTokenStoreTests` (97)
     - `RtaWiFiChunkTests` (103)
     - `BluetoothSourceTests` (250)
     - `WirelessSettingsSnapshotTests` (734)
     - `DeviceLinkSnapshotTests` (155)
   - Windows: `WiredOnlyGate` and `CompositeWifi`, plus a regression test for **each of the 15
     Windows bugs** in §3.3.
   - Firmware `tools/radio_test/ctrl_wire_test.c` (233 checks) tells you which device behaviours
     to assert client-side.
5. **Adoption tests against a fake USB transport.** Script RADIO GET/SET replies covering:
   - join success
   - NOT_FOUND ×3
   - auth failed
   - the join switch off
   - already joined
   - provision with an existing token
   - busy on `CTRL_TOKEN`
   - reset scopes
6. **Golden decode tests** for every RADIO reply layout in §2.6, with fixture bytes derived from
   `vc_page_radio.c`.
7. **QML**: render `WirelessPage`, `BluetoothInputSection` and the picker states offscreen with a
   stub bridge, following the CLAUDE.md harness. Compare against the macOS
   `wifi_device_ux_shape.md` copy and the macOS `Images/`.
8. Tests must never open a real network socket except on 127.0.0.1, and never touch USB. Add
   `#[ignore]` opt-in tests (`DSPI_WIFI_HW=ip`) for the final real-hardware pass.

---

## 6. Phased implementation (ordered by dependency)

**Prerequisites (other areas):**
- P-A: 1.1.7 paged vendor protocol and capability cache (`PAGE_LIST` / `PAGE_COMMANDS`,
  `implements`).
- P-B: the transport trait and the `LinkStatus` enum, shared with DSPi Link.

The W phases cannot start before P-A. W1 can be written alongside P-B if the trait shape is agreed
first.

| Phase | Content | Files | Depends |
|---|---|---|---|
| **W0** Transport seam | Introduce the `Transport` trait; `UsbTransport` wraps `UsbConnection`; `commands.rs` / `rta.rs` / `notify.rs` go through it; `poll()`; notification channel; `attributed_origin`; `LinkSlot` with generation | `core/src/transport/{mod,usb}.rs`, `commands.rs`, `device.rs`, `rta.rs`, `notify.rs`, `lib.rs` | P-A (likely the same as P-B) |
| **W1** Wire + fake device | `wifi/wire.rs` (all encode/decode, statuses, refusal rule, DISCOVER/TXT parse, HELLO/name helpers); `cc`-built `ctrl_wire.c` fake with Rust ops; fault injection; wire unit tests | `core/src/wifi/wire.rs`, `core/tests/fake_device/*`, `core/build.rs` (dev), `Cargo.toml` (`cc` dev-dep) | P-A registry flags |
| **W2** UDP engine | `UdpControlLink`: socket, receive thread, event worker, two lanes, resend schedule, guard HELLO, keepalive, liveness, access problems, BYE, take; `WiFiDeviceLink`: identity, local refusal, bulk chunking with restart, capability read per generation; `WiFiTransport: Transport` | `core/src/wifi/{link,device}.rs` | W0, W1 |
| **W3** Telemetry + disposable reads | `wifi/telemetry.rs`; `executePoll` cache; RTA `RTA_BANDS_ALL` → per-channel latch; poll-loss semantics in rta.rs, meters and stats | `core/src/wifi/telemetry.rs`, `rta.rs`, meter/stat call sites | W2 |
| **W4** Radio decoders + USB adoption | `radio.rs` (snapshot, WIFI_STATUS, NET_STATUS, CTRL_CONFIG, BT_AUDIO_STATUS, BT_CONFIG switches); `adoption.rs` (join with the Windows fixes 12/13, provision with overwrite-ask and Keychain-first rollback, disable keeps open, open mode, port, forget, reset scopes 1/2 removing token and record); `store.rs` (records, client ID, keyring plus 0600 fallback, atomic writes); PRESENCE gate | `core/src/{radio.rs, wifi/adoption.rs, wifi/store.rs}`, `Cargo.toml` (`keyring`) | P-A, W1 (token type) |
| **W5** Bluetooth input | Source 7 in the source model and selectable rule, checked SET plus message, name slot 7, stereo channel count, preset skip, stats label; notify events 0x12/0x13/0x14; UDP/BLE param sources | `core/src/{types,state,commands,notify,preset*}.rs`, bridge, `Sidebar.qml`, `InputHeaderCard.qml`, `InputsPage.qml`, `CsHelper.qml` | P-A, W4 decoders |
| **W6** Discovery + coordinator + failover | `discovery.rs` (getifaddrs directed broadcasts, rounds, sighting table, optional `mdns-sd`); `coordinator.rs` (paths per serial, MAC match, address update, holder, reachable); failover in `DeviceManager`/`LinkSlot` (2 s window, RESYNC, 3 s retry for 60 s, BYE on USB return, heldElsewhere ledger, never auto-take); device list merge with route ranks | `core/src/wifi/{discovery,coordinator}.rs`, `device.rs`, `lib.rs` C ABI, `Cargo.toml` (`libc`/`if-addrs`, `mdns-sd`) | W2, W4 store |
| **W7** C ABI + bridge | cbindgen exports for link status, wireless snapshot, BT config, adoption ops (async with progress callbacks/queue), take control, device list with link and holder; bridge properties with their own NOTIFY signals; worker threads | `core/src/lib.rs`, `include/dspi_core.h`, `qt/src/DSPiBridge.{h,cpp}` | W3–W6 |
| **W8** QML: Wireless page + BT section | `WirelessPage.qml`, join sheet, `BluetoothInputSection.qml`, SettingsWindow registry, Icon shapes (`wifi`, `bluetooth`), qrc + qmldir; staged-edit integration; banner when not local USB | `qt/qml/settings/pages/WirelessPage.qml`, `qt/qml/settings/BluetoothInputSection.qml`, `qt/qml/settings/WiFiJoinSheet.qml`, `SettingsWindow.qml`, `InputsPage.qml`, `components/Icon.qml`, `qt/icons/*.svg`, `resources.qrc`, `qmldir` | W7 |
| **W9** QML: picker, notices, gating | Picker glyph, dot, route label, "In use by", Take Control through the unsaved prompts; failover/back notices; wired-only disabling and tooltips; firmware install disabled on Wi-Fi | `main.qml`, picker component, firmware-update UI, controls listed by the wired-only audit | W7 |
| **W10** Text Scroll Speed / CS nouns 81–93 | Hand to the control-surface agent if that is theirs: `scrollStep` byte 10 (caps ≥ 24), nouns and kinds | CS files | P-A |
| **W11** Hardware pass (end) | Join, provision, failover in both directions, take/taken between two Consoles (Linux plus Mac/Windows), open mode, telemetry under the analyser, firewalld behaviour, mDNS | – | all |

**Risks:**

- **No hardware.** Everything except W11 is verified only against the fake. Using the real
  `ctrl_wire.c` reduces device-side risk; the radio, the join and DHCP remain untested until the
  end.
- **Prerequisite slip.** Without P-A/P-B, nothing here runs. W0 touches every command path; do
  it in one reviewed phase with no behaviour change on USB, and diff USB traffic before and after
  with the monitor log.
- **Blocking calls on the GUI thread.** A Wi-Fi SET can take up to 2.25 s. Audit every bridge
  path that calls the core synchronously on the GUI thread (drags already use `Throttle`/
  `sendOnly`). `send()` must queue, not block, on Wi-Fi.
- **Thread model.** Callbacks must not run on the receive thread (Windows bug 2). No DNS under
  locks (bug 3). Join every thread on drop: no socket or thread leaks across reconnects.
- **Take-control loop.** The take flag is set from exactly one code path: the user's Take Control
  action. Add a test asserting that no other path sets it.
- **Firewall.** firewalld may drop DISCOVER replies. Mitigate with unicast to known hosts and
  mDNS, and note it in the docs.
- **Secret Service availability** in AppImage and minimal desktops: the fallback file is
  required. Tokens must never be logged.
- **macOS bugs 11–13** must not be copied. Use the Windows-fixed logic for the Control pill and
  the join wait.
- **Presence gate.** Use RADIO.PRESENCE, not only `implements()`, or plain Pico boards on radio
  builds show a dead Wireless page.
- **Own-echo source.** Over Wi-Fi our writes come back as source 10. With a HOST_SET-only check,
  every own write would trigger re-reads and flicker.
- **Scope creep.** AirPlay, the scan list, BT remote and now-playing UI are not in macOS. Do not
  add them.

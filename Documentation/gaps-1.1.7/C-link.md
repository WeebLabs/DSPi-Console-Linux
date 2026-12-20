# C — DSPi Link: gap analysis and port design for DSPi Console for Linux

Area owner: DSPi Link in full (hub, server, discovery, auth, client, picker,
pairing, locks, analyser sharing, Networking settings, tray/background mode).
Reference: macOS Console `v1.1.7-beta3` (4b28188). Second reference: Windows
Console `v1.1.7-beta3`. Protocol authority: DSPi-Link at 89811cb
("Registry and spec: follow firmware v1.1.7-beta3 (908d029)"), spec 1.3 draft.

Read-only study; nothing in the project was changed.

---

## 0. Headline findings

1. **Linux has zero Link code.** No transport seam, no hub, no server, no
   discovery, no client, no Networking page, no tray mode. Every item in §1 is
   a gap.
2. **Hard dependency on the firmware 1.1.7 paged-protocol port (another
   area).** Link 1.3 is defined over paged command IDs (`wIndex = (page<<8)|2`),
   `SYS.PROTOCOL_INFO` probing, `SYS.LAST_RESULT` STALL explanation, status
   codes 0x10–0x1A, `STORE.ALL_PARAMS` (0x0240) / `_CHUNK` (0x0241), and the
   1.1.7 policy table. The Linux core is still 1.1.6 / V32 opcodes
   (`core/src/protocol.rs`, `commands.rs`). A 1.3 hub forwards nothing to a
   legacy board (spec §7.4). Link phases L2+ must sit on top of the paged port;
   L0/L1 can run in parallel with it if the transport trait is agreed first.
3. **Linux usbfs caps a control transfer's data stage at 4096 bytes**
   (`devio.c proc_control`, which is why the core already reads/writes the
   bulk blob in 2048-byte chunks, `protocol.rs:503 BULK_CHUNK_SIZE`). So a
   Linux hub is a "Windows-style" hub (spec §9.1.1): it must serve a client's
   single-shot `STORE.ALL_PARAMS` GET/SET by running the chunked session
   internally, holding the device for the whole session, and nothing (polls
   included) may touch the device between chunks.
4. **Qt 5.15's QWebSocketServer cannot negotiate a sub-protocol** (added in
   Qt 6.4), and browsers fail a WebSocket whose requested protocol
   (`dspi-link-1`) is not echoed. It also cannot share the port with plain
   HTTP cleanly. → The server (and, for the command layer's sake, the client)
   belongs in the **Rust core**: tokio + tokio-tungstenite + httparse.
5. **The macOS hub shares only the one board the local Console has open**, at
   handle 0, and **the local UI always runs through the hub** (session 1,
   admin) even with sharing off. Windows copies both. Linux should too: it
   fits the current single-connection `DeviceManager`.
6. **mDNS:** Avahi over D-Bus (pure-Rust `zbus`, no system library to bundle)
   as the primary backend; pure-Rust `mdns-sd` as fallback when
   `org.freedesktop.Avahi` is absent (Arch/AUR users often have no avahi-daemon;
   also the CMake macOS build of this app). Justification in §3.4.
7. **Web UI**: the built bundle is checked into the macOS repo at
   `DSPi Console/Web/` (`index.html` + `assets/index-PaFQXaKP.js`,
   `index-CUIl9Kty.css`, `wifi-DeENXRbx.js`, ~82 KB, built from DSPi-Link
   `js/apps/web`). Copy those bytes; embed them in the core with `include_bytes!`.
8. **Tooling on this box:** `qt5-qtwebsockets(-devel)` 5.15.18 installed;
   `avahi` 0.9~rc2 + `avahi-tools` + `avahi-devel` installed, `avahi-daemon`
   active; crates.io reachable (`cargo search` works: tungstenite 0.30.0,
   tokio-tungstenite 0.30.0, mdns-sd 0.23.1, zbus 6.8.0, httparse 1.10.1,
   sha2 0.11.3, if-addrs 0.16.0); offline cache already holds tokio 1.53.1,
   zbus 5.19.0, base64 0.22.1, rand 0.9.5, getrandom 0.3.4, socket2 0.6.5,
   serde 1.0.228. **No node/npm**; `podman` is present (node via
   `docker.io/library/node:22`). Python 3.14 with **`websockets` 15.0.1**
   (independent peer for tests); no python `zeroconf`.

---

## 1. Feature inventory and behaviour rules

Notation: spec §n = DSPi-Link `spec/dspi_link_protocol_spec.md`; mac
`File.swift:func` = macOS `DSPi Console/Link/…` unless another folder given.

### 1.1 Hub identity, discovery, HTTP surface

| Feature | Rule | Where |
|---|---|---|
| DNS-SD advertise | `_dspi._tcp`, instance = hub name, port (default **11915**). TXT: `v=1`, `hid`=lowercase UUID, `kind=console`, `auth=none\|pin`, `n`=shared device count, `d`=comma serials (omit if TXT > 400 B), `web=1` when bundle present. Re-advertise on rename (instance name), TXT refresh on auth mode / device change. `n`/`d` list only online, protocol-1 boards (not offline-grace, not legacy). | §3.1; mac `LinkDiscovery.swift`, `LinkService.advertise/refreshAdvertisement/advertisement`, `LinkHub.sharedDevices` |
| Info endpoint | `GET /dspi/v1/info` → `{proto{major:1,minor:3}, hub{id,name,kind:"console",version}, auth, tls:false, ws:"/dspi/v1", web:bool, devices:[{serial,name}]}`; `Access-Control-Allow-Origin: *` on this route only. | §3.2; mac `LinkServer.swift LinkHTTPHandler.infoJSON` |
| HTTP routes | `/dspi/v1` without upgrade → 400; `/dspi/v1/info`; `/` + static web assets (type allow-list, `Cache-Control: no-cache`, `..` rejected); everything else 404. No REST device control. | §4.2; mac `LinkHTTPHandler.route`, `LinkWebBundle` |
| Upgrade | Only `/dspi/v1` requesting `Sec-WebSocket-Protocol: dspi-link-1`, echoed. | §4; mac `LinkServer.shouldUpgrade` |
| Origin check | No `Origin` (native) → allow. Else must be `http(s)://<own host>:<hub port>`; own host = `localhost`, `<hostname>.local`, any own interface address (IPv4-mapped unwrapped, zone dropped). `null`, lists, foreign → refuse. Never compare with `Host`. Windows also accepts DNS-suffixed own names (router `.lan`, MagicDNS). | §4; mac `LinkServer.isAllowedOrigin/isOwnHost` |
| Peer gate | Close any connection whose peer is not loopback, RFC1918, 169.254/16, 100.64/10 (CGNAT/Tailscale), fe80::/10, fc00::/7, or on-link with an up interface (subnet from `getifaddrs`, read per connection). | §6.4; mac `LinkServer.isLocalPeer/isOnLink/isLocalIP` |
| Bind | Dual-stack `[::]` (v6only=0), fall back to `0.0.0.0`; `SO_REUSEADDR`; backlog 256. Port editable only while sharing is off (1024–65535). | mac `LinkServer.start`; `NetworkingSettingsView.hubSection` |
| Per-address cap | Windows: ≤ 8 sockets per LAN address (loopback exempt). macOS has none. Optional. | Win `LinkServer` |

### 1.2 Session lifecycle, keepalive, close codes

| Rule | Value | Where |
|---|---|---|
| First message | client `hello` `{proto{1,3}, client{name, app:"DSPi Console", version}}`; hub replies `hello` (no id) with `hub`, `auth`, `pin_source` (only when pin; console hub = window → may omit), `caps`, `limits`. | §5, §7.2; mac `LinkSessionHandler.handleHello` |
| Console hub caps | `cmd notify poll snapshot lock rename` + `web` if bundle. **No** `fw_install`, `hub_config`, `wifi`, `auth_config`, `reset`, `hub_update`. | mac `LinkSessionHandler.capabilities` |
| Limits | `max_frame 65536, max_payload 8192, max_inflight 8, poll_max_hz 20, poll_budget_bps 200000`. | same |
| Auth gate | Before auth (unless `auth:none`), every message but hello/auth → `err unauthenticated`; binary frames dropped. | §5; `dispatch` |
| Auth deadline | Close **4001** after 30 s without auth. | §5; mac `LinkWebSocketHandler` authDeadline |
| Keepalive | Hub pings every 10 s; closes **1001** after 30 s with no inbound frame. | §4; `LinkServerTuning` |
| Backpressure | Write buffer high 256 KB / low 64 KB; unwritable for 10 s → **1011**; while lagging shed POLL frames (Windows also folds NOTIFY into one owed RESYNC). | §5; `channelWritabilityChanged`, `shed` |
| Flood | > 4096 held (unanswered) CMD replies → **1013**. | `LinkSessionHandler.maxHeldReplies` |
| Malformed JSON | close **4000**. | `receiveText` |
| Fragments | reassemble ≤ 65536 B, else 4000. | Win `LinkWebSocketSession` |
| Stop sharing / quit | every socket hears **4003** then closes; advertisement withdrawn; on quit, sharing stops before the device detaches. | `LinkServer.stop`; Win L3 audit |
| Revocation | **4002** to the revoked client's live sessions. | §6.2; `LinkHub.closeSessions(forClient:)` |
| Unknown request type | `err unknown_type` (web UI's `{"t":"ping"}` gets this, harmless); unknown events dropped; unknown fields ignored. | §7.1, §10 |

### 1.3 Authentication, pairing, tokens, roles, policy

| Feature | Rule | Where |
|---|---|---|
| Modes | `none` (default for a new hub; every session admin, opened at hello) / `pin` (window PIN only on a console hub). Console hubs never offer fixed PIN. | §6.1–6.2; mac `AuthStore.swift LinkAuthMode` |
| Courtesy pair | In `none`, `auth.pair`/`auth.token` answer `ok` with the existing admin session (do not replace it); failure leaves the session usable. | §6.1; `confirmOpenAccess` |
| Pairing window | "Allow new client" → 6-digit PIN (rejection sampling over u32), valid 120 s, killed after 5 failures; consumed by a successful pair. | §6.2; `AuthStore.beginPairing`, `LinkService.allowNewClient/tickPairing` |
| Rate limit | 5 failed `auth.pair`/`auth.token` per address per 60 s → `rate_limited` for 60 s. | §6.2; `AuthStore.isBlockedLocked` |
| Token | 32 random bytes base64url; store only lowercase-hex SHA-256; record `{cid (never reused), name, role, created, last_seen, tokenHash}`. | §6.2; `PairedClient` |
| Same client re-auth | keeps its session (polls, lock). A different client's auth replaces the old session, closed outside the auth-mode gate. | `authenticate`, `closeReplacedSession` |
| Mode switch | Any change revokes every token (client list empties); switching to `pin` closes every other session 4002; to `none` makes every session admin. TXT + info updated at once. | §7.12, §6.2; `LinkHub.authModeChanged`, `withAuthModeGate` |
| Role change | applies to the next command (router reads live role); a demoted viewer loses its lock (Win). | §6.2; `LinkHub.setRole` |
| Roles | viewer = read GETs, polls, notifies; control = + control SETs; admin = everything incl. config, `auth.list/revoke/set_role`, `hub.stats`, `hub.rename`. Viewer `lock.acquire` → `denied`; viewer `device.rename` → `denied`. | §6.3 |
| Policy table | `policy/commands.json` (307 rows, spec 1.3, firmware 1.1.7; macOS copy identical in content). Class by command ID `(wIndex & 0xFF00) \| bRequest` and direction; every GET read; absent ID/direction = config. Embedded as a resource; record spec version. | §6.3, §9.3; mac `LinkPolicy.swift` |
| Auth ok | `{session, role, token?, policy:{denied:[], denied_ids:[[id,dir]…]}}` (dir 0 SET, 1 GET). | §7.3; `sendAuthOk` |
| Client side | Token stored keyed by lowercase `hid` (never address); offered only to a hello naming that hid; refused token = forget it and ask for PIN; request role `control`. macOS/Windows do not grey controls from `denied_ids` (deferred). | §6.2, §12; mac `LinkTokenStore.swift`, `NetworkTransport` token rules |
| `auth.list` | admin; `clients:[{cid,name,role,created,last_seen,online}]`. | §7.3; `handleAuthList` |

### 1.4 Commands (CMD), router, attribution

| Rule | Where |
|---|---|
| CMD frame 0x01 / response 0x81 layouts, LE; `tag` = client request id 1..65535 skipping 0 and in-use. | §8.2; mac `LinkFrames.swift` |
| Check order: policy (`DENIED 0x81`) → shut down (`NO_DEVICE 0x80`) → lock (`LOCKED 0x85`) → per-session in-flight cap 8 for remote sessions (`RATE_LIMITED 0x84`); local UI exempt. Payload > 8192 → `TOO_LARGE 0x83`. Unknown request frame type → `UNSUPPORTED 0x86` under its tag; unreadable CMD body → `BAD_FRAME 0x87`. | mac `CommandRouter.submit`, `LinkSessionHandler.receiveBinary/handleCommand` |
| Per-device FIFO across sessions; replies to a session leave in arrival order even when a rejection is decided early (reply slots). | §8.2; `reserveReply/reply` |
| Timeouts: 2 s, bulk 5 s → `TIMEOUT 0x82`; a wedged device call is abandoned; a command whose device was replaced (generation) answers NO_DEVICE. | `runWithTimeout` |
| USB result mapping: OK; timeout→0x82; gone→0x80; STALL → read `SYS.LAST_RESULT` (0x0114, 8 B) at once; if record matches (cmd id u16@0, dir@2, wValue u16@4) forward code @3, else 0x02. | §9.1 |
| Statuses 0x00–0x7F forwarded verbatim. Client retries only 0x01, 0x04, 0x17, 0x84 (3×, 30/60/120 ms, never overtaking a newer write to the same command+address); a timed-out read retried once after 150 ms over Link; a timed-out write is confirmed by read-back. | §8.1; mac `DeviceTransport.swift CommandRetry/WriteSequence` |
| Writer FIFO for `origin`: every SET recorded before its device call (64 entries, same session+command+wValue merged in place), rolled back on failure, consumed oldest-first within 0.5 s by each host-sourced notification (PARAM_CHANGED/CS_AUX src@8, BULK_INVALIDATED @4, RTA_CONFIG @16, name events @5; sources HOST_SET 1, BULK_SET 2, UART 8). **Deviation to adopt from Windows:** do not record writers for SETs that never notify (`MEAS.RTA_START/STOP/RESET`) — macOS bea9981 records every SET and re-introduces a stale-writer mis-attribution. | §8.3; mac `CommandRouter.consumeAttribution`, `LinkHub.ingest`; Win 1.1.7 plan line 86 |
| **wIndex low byte**: a hub always sends a tunnelled request to its own vendor interface (2), keeping the page byte. (macOS clients sent `wIndex` low byte 0 for some reads; on Windows interface 0 = audio → "not found" → reconnect loop. Same failure mode on Linux: usbfs rejects recipient=interface for an unclaimed interface.) | Win plan "First Mac-client test" |
| Bulk on a Linux hub: client's `STORE.ALL_PARAMS` GET → chunked `STORE.ALL_PARAMS_CHUNK` reads (2048 B, `wValue` offset) concatenated into one response; SET → chunk writes; whole session exclusive on the device; after a refused chunk read LAST_RESULT, forward, don't resume. Client-sent `_CHUNK` passes through. | §9.1.1 |
| Legacy board: every CMD → 0x86, `poll.subscribe` → `unsupported`; may be listed (with legacy `fw`) only so a client can offer an update. | §7.4 |
| `RADIO.CTRL_TOKEN` SET from any client → `DENIED` (Wi-Fi link feature). | §9.1.2 |

### 1.5 Device inventory, names, events

| Rule | Where |
|---|---|
| Device object: `handle, serial, name, platform, fw, fw_beta, outputs, inputs?, protocol{major,minor}?, wire_version?, state online\|offline\|updating, link usb\|uart\|wifi, locked_by (write explicit null), offline_reason?, holder?`. | §7.4; mac `LinkSessionHandler.linkDeviceInfo` |
| Handles: serial → lowest free 0..254; offline grace 60 s keeps the handle (reaper every 10 s); then `device.removed`. Events `device.added/changed/removed` to every session; `RESYNC reason 1` to remote sessions when a known device returns. | §7.4, §8.6; mac `DeviceRegistry.swift`, `LinkHub.attachDevice` |
| Identity probe at attach: `SYS.PROTOCOL_INFO` first (16 B, "DSPi", major 1), then `SYS.SERIAL` (16), `SYS.PLATFORM` (7), `SYS.DEVICE_NAME`; retry with backoff 0/0.1/0.2/0.4/0.8/1.0 s while a board boots. | §7.4; `LinkHub.usbDidConnect`, `USBHubDevice.readInfo` |
| Name order: board name (`SYS.DEVICE_NAME`) → hub-stored name (by serial) → `"DSPi " + last 6 of serial`. Hub-stored name written onto an unnamed board once at attach; stored entry retired on accept, on a non-empty board name, or on any `NOTIFY_EVT_DEVICE_NAME` (0x10). | §7.4; `DeviceRegistry.resolveName/adoptionName`, `LinkHub.noteBoardName` |
| `device.rename {handle,name}` (control+admin): ASCII-reduce ≤ 31 chars, write `SYS.DEVICE_NAME` SET as the requesting session (honours locks/in-flight: `locked`/`busy`), `ok` on board accept, `device.changed` when 0x10 arrives; unknown handle → `no_device`. | §7.4; `LinkHub.renameDevice` |

### 1.6 Snapshot cache and epochs

- One blob per device + last `MEAS.LEVELS` status frame. Warm read after attach
  (retries 0.5/1/2/4/8 s), as the hub's internal session `0xFFFF`.
- Patch in place from every relayed `PARAM_CHANGED` (offset u16@4, size u16@6,
  value @12); `BULK_INVALIDATED` (or a firmware seq gap, Win) → invalidate,
  bump **epoch**; a read started before an invalidation is not stored
  (`setBulk(ifEpoch:)`); refresh soon after (Win: 150 ms).
- `device.snapshot` → `{handle, wire_version, age_ms, bulk_b64, status_b64}`;
  cold cache → read on demand as the asking session; failure → error code.
- Windows: no snapshot reads while no remote client is connected (saves a
  chunked read on every edit burst — relevant for Linux, whose bulk read is
  chunked too).
- §7.5; mac `SnapshotCache.swift`, `LinkHub.warmSnapshot/snapshot(handle:for:)`.

### 1.7 Poll subscriptions

- `poll.subscribe {handle, polls:[{slot 0..15, req, val, idx, len 1..8192, hz}]}`
  → `granted:[{slot,hz}]`; same slot replaces; `poll.unsubscribe {slots}`.
- Dedupe identical `(handle, req, wValue, wIndex, len)`; run each at its
  fastest subscriber's rate; per-session cap 20 Hz and Σ(len·hz) ≤ 200000 B/s,
  scaled by one factor; only *read*-class commands (GETs); legacy → `unsupported`;
  bulk commands not pollable (Win).
- POLL frame 0x03 `{handle, slot, len, payload}`, tag = per-session sequence.
- 3 consecutive failures → one `poll.error {handle, slot, code, msg}`, then
  half rate until recovery. Stop polling a spec the instant its last
  subscriber leaves; subscriptions end on session close or device offline.
- Tick 50 ms. macOS runs polls beside the router (direct device call);
  **Windows runs them through the router** so a poll never lands inside a
  chunked bulk session — Linux must do the latter or equivalent (device mutex).
- §7.6, §8.4; mac `PollScheduler.swift`.

### 1.8 Notification relay

- Relay every non-idle v2 packet from EP 0x83 to every authenticated session as
  NOTIFY 0x02 `{handle, origin u16, packet}`, tag = per-session sequence.
- Per-session bounded queue 256; on overflow drop oldest and send one
  `RESYNC {handle, reason 0}` when caught up. RESYNC reasons: 0 dropped,
  1 reattached/link changed, 2 cache rebuilt.
- Local UI: relay frames go to the local session; a RESYNC becomes a synthetic
  `BULK_INVALIDATED` (`02 03 00 00 00 00 00 00`) so the view model's existing
  full re-read runs.
- §8.3, §8.6; mac `NotifyRelay.swift`, `HubTransport.init`.

### 1.9 Locks

- `lock.acquire {handle, reason, timeout_ms}` → `ok {timeout_ms granted}` (cap
  60000, negative → `bad_request`, viewer → `denied`, held by other →
  `locked`); `lock.release`. Released on session close / expiry (`locked_by`
  cleared within 10 s, Win). While held, other sessions' CMDs → `0x85 LOCKED`;
  hub's own polls/snapshot reads are not refused (Win).
- Console flows that take the lock (local: as session 1 on its own hub;
  remote: `lock.acquire`; skipped without the `lock` cap), released on every exit:

  | Flow | reason | timeout |
  |---|---|---|
  | Config import (`.dspipreset`) | Applying configuration | 60 s |
  | Preset save | Saving preset | 5 s |
  | Preset copy | Copying preset | 10 s |
  | Output config save | Saving output configuration | 5 s |
  | Flash save (= preset save to active slot) | Saving to flash | 5 s |
  | IR learn | Learning an IR code | 15 s |
  | Firmware install (local only) | Installing firmware | 60 s |

- Refused → flow sends nothing; alert "Another console is applying changes"
  (viewer: "This console has view-only access to this device and cannot make
  changes"). Any ordinary command answered LOCKED shows the same wording in the
  status row for 4 s (`DeviceLockNotice`). A LOCKED answer to the bulk read
  must not mark the link disconnected.
- §7.7; mac `DeviceTransport.swift DeviceLock*`, `withDeviceLock`.

### 1.10 Refusal notices (1.1.7 behaviour that Link relies on)

`DeviceRefusalNotice`: every refused write (final status other than OK,
NO_DEVICE, LOCKED) shows "Device refused a change: <reason>" for 5 s with a
`<COMMAND> (wValue n): <reason>` tooltip, then the view model re-reads. Reason
table in mac `DeviceTransport.swift VendorRefusal.reason` (Link codes included:
DENIED "not permitted for this console", UNSUPPORTED "not supported by this
hub", RATE_LIMITED "the hub was overloaded", …). Probably shared with the
paged-port area; Link needs the Link-code rows.

### 1.11 Analyser sharing (rta_sharing_spec + spec §7.15)

Hub side (router):
- Watching = a session read `MEAS.RTA_BANDS` 0x0923 / `RTA_BINS` 0x0924 /
  `RTA_BANDS_ALL` 0x0926 or sent `RTA_START` 0x0928 within 5000 ms, or holds a
  poll subscription on one of them. Decided on the router queue in order.
- `MEAS.RTA_STOP` 0x0929 from a session is answered `OK` (empty) without
  touching the device while any other session watches; otherwise forwarded.
  START and RESET 0x092A always forwarded. Session close forgets its watcher
  entry and sends nothing (firmware stops itself 5 s after the last read).
- `NOTIFY_EVT_RTA_CONFIG` (0x0D, source @16) attributed like PARAM_CHANGED.
- Viewers can watch but not configure (START/STOP/RESET/CONFIG SET are control).
- mac `CommandRouter.rtaStopIsSwallowed`, `otherSessionPolls`.

Engine side (every console, local or remote):
- `RtaOwnership { driving, following(origin) }`. Own echo (origin == own
  session) confirms the push; any other origin (incl. 0) whose tap/mask/order
  differ exactly → following. Readback (500 ms) only until the first
  RTA_CONFIG event on this connection, then only while a push is unconfirmed.
- Following: adopt the device's config as `effectiveSelection` (views draw it),
  poll bands for its mask, read bins when it is one channel and a view draws
  bins; never push.
- Take control: a real change of requested tap/channels, a device option
  change, or the **Take control** button; showing/hiding a display of the same
  selection never takes control. STOP on last release keeps ownership state.
- UI: "Following another console" + **Take control** in the graph gear
  popover and the analyser status strip; chips/picker show the followed selection.
- mac `SpectrumAnalyser.swift`, `SpectrumAnalyserView.swift`, tests
  `RtaSharingTests`, `LinkRtaArbitrationTests`.

Linux today: `core/src/rta.rs` pushes config with read-back verify and
give-up after 3, sends STOP 300 ms after the last view leaves, has no
ownership state and no RTA_CONFIG handling; `notify.rs` drops own echoes by
`source == HOST_SET`. All of the above is a gap.

### 1.12 Hub stats and rename

- `hub.stats` (admin) → `{sessions (remote only), uptime_s, devices:[{handle,
  cmds, errors, avg_rtt_ms, notify_dropped}]}`. mac `LinkHub.deviceStats`.
- `hub.rename {name}` (admin) → stores, Settings field follows
  (`auth.onHubNameChanged`, only if still current), re-advertise. Names cleaned,
  ≤ 63 UTF-8 bytes (Win). Default hub name `"<computer name> DSPi Console"`.

### 1.13 Not in a Console hub (answer `unknown_type`)

`fw.install`/FWDATA (FWDATA answered ack status UNSUPPORTED), `hub.config.*`,
`hub.wifi.*`, `hub.auth.set`, `hub.restart/reset`, `hub.update`. A console
client does not need them either (bridge admin is via the bridge's web page).

### 1.14 Client: discovery and hub list

| Rule | Where |
|---|---|
| Browse `_dspi._tcp`, decode TXT (`v hid kind auth n d tls path web`); filter own `hid`; resolve to host/port; IPv6 link-local keeps its zone. | §3.1; mac `HubBrowser.swift` |
| Restart the browse at 5, 10, 20 s after start, then every 30 s (long-lived browses back off; ESP32s miss multicast); 1 s gap between cancel and restart; results only add hubs for 5 s after a restart (settle). | `HubBrowser` tunables |
| Resolve failures: retry 1 s doubling to 30 s; after 3 in a row ask the responder to reconfirm the record; resolve timeout 5 s. | same |
| A hub that leaves the browse list is pruned after 10 s if its session is down; the active device stays listed (placeholder handle 255) while its hub is unreachable. | `CompositeTransport`; Win L2 |
| Manual entry: `host`, `host:port`, `[v6]`, `[v6]:port`, IPv6 with `%zone`; probe `/dspi/v1/info` (retry every 5→… s / Win 15 s); a typed address that is our own hub is kept, marked "this Console's own hub", never used; same hub typed twice refused; persisted list `LinkManualHubs`. | §3.3; `HubBrowser.parseAddress/addManual`, `LinkClientCoordinator` |
| Preference `LinkLookForHubs`, **default off** on macOS (Windows chose on). | `LinkClientCoordinator.init` |
| A failed connection asks the browser to refresh that hub's address. | `composite.hubUnreachable` |

### 1.15 Client: LinkClient / NetworkTransport

| Rule | Where |
|---|---|
| One WebSocket per hub, sub-protocol `dspi-link-1`; hello; `none` → courtesy `auth.pair` with PIN "000000" (failure → ready with session 0, admin); `pin` → `auth.token` (keyed by hid named in hello) else `awaitingAuth(needsPairing)`. | mac `LinkClient.handleHubHello` |
| Ready → `device.list`; maintain the list from `device.added/changed/removed`. | `becameReady`, `upsertDevice` |
| Requests: 10 s timeout, bulk 15 s; refuse locally before ready (NO_DEVICE), over `max_payload` (TOO_LARGE), page-0 requests and zero-length GETs (Win L-d). | `LinkClient.command` |
| Pace to `max_inflight`: queue beyond it; a newer SET to the same handle+command+wValue with payload supersedes a queued, unsent one (completion answered with the newer status); zero-length SETs (actions) never dropped; timeout starts when sent. | `takeSupersededLocked`, `pumpCommandsLocked` |
| Keepalive: client pings every 15 s, fails the session if no pong in 10 s. | `pingInterval/pongTimeout` |
| Sequence checks: a gap in the NOTIFY tag (across all handles) or in the firmware `seq` → synthetic BULK_INVALIDATED (full re-read); RESYNC any reason → same. Reset on ready. | `checkNotifySequenceLocked` |
| Close codes: 1000 and 4000 final (no reconnect; reselecting the device retries); 1001/1011/1013/4003 and socket loss → backoff 1,2,4…30 s; 4002 → forget token, redial, ask to pair; 4001 → a PIN already typed redials now, a prompt still up redials on answer, nobody to type → stop; a token session backs off. | `NetworkTransport` close policy, `LinkClient.reason(forCloseCode:)` |
| NetworkTransport binds by serial, resolves the handle from the inventory (255 until known); "connected" only for a board with `protocol.major == 1`; legacy/unknown → not connected with a reason ("needs a firmware update" etc.). | `NetworkTransport.bind`, `unusableReason` |
| First/any bulk read: `device.snapshot` when cap `snapshot`, else single-shot `STORE.ALL_PARAMS` GET; **never** `_CHUNK` over Link. | §8.2; `NetworkTransport` (line ~657) |
| Client does **not** use `poll.subscribe` (meters/RTA are CMD GETs) — same as Windows. A GET issued on the UI thread fails at once with no session and otherwise waits ≤ 1 s (Win, from mac 0adb7f1). | Win L2 |
| Locks via `lock.acquire` when cap `lock`; the release waits for queued commands to drain; a late grant is released. | `NetworkTransport.acquireDeviceLock` |
| Firmware update never over a hub: the update window shows "This board is connected to "<hub>" and can only be updated over USB…", start disabled; bootloader entry is never sent over Link; Getting Started install disabled for remote. | mac `DSPViewModel.isRemoteBoard/canEnterBootloader`, `FirmwareUpdateView.swift:235,419`; Win P-item |
| Device-local facts skipped for remote boards (Windows skips Core Audio input count; Linux analogue: PipeWire/ALSA card lookups by serial, if any). | Win L2 |

### 1.16 Client: composite transport and device picker

- One list keyed by serial: local USB boards (through the local hub
  session), connected hubs' devices, TXT `d` serials of not-yet-connected hubs
  (handle 255), and the active device. A board reachable several ways carries
  `routes` (default first); picker shows a route submenu "via USB (Direct)" /
  "via <hub> (Hub|Bridge)".
- Label: `"<name> via <hub name>"`; base name `remoteName ?? "DSPi (<last 8>)"`.
- Selecting a remote device re-points connection/selection/error/notify
  streams at that transport; the view model sees a disconnect then a connect.
- Auto-select a remote only when no local board exists and its hub is open or
  already paired; never raise a PIN prompt for an automatic pick (give up,
  keep previous, don't auto-pick it again this run); a local board appearing
  later takes over from an auto-selected remote.
- Cancelling a pairing prompt returns to the previously selected device and
  drops that hub's connection (and token, Win 4aa01f5); choosing the device
  again retries.
- A device `offline` with `offline_reason in_use|taken` shows the holder and
  prefers a hub that has it online (Wi-Fi link feature; parse both the spec's
  `in_use`/`taken` + `holder{name,id}` and macOS's `wifi_in_use` /
  `wifi_control_taken` + `offline_holder` string).
- mac `CompositeTransport.swift`, `USBDevice.swift DSPiDevice/RemoteHubRef`.

### 1.17 Pairing prompt

- Sheet "Pair with <hub name>"; text from `pin_source`: window → "Enter the
  PIN shown on the hub", fixed → "Enter the hub's PIN"; 6-digit field
  (placeholder 000000, pasted text keeps digits only), Pair / Cancel. One prompt
  at a time; a wrong PIN asks again. If the main window is hidden (menu bar)
  or busy, an app-modal alert instead. mac `PairingPrompt.swift`,
  `ContentView.swift:1013 PairingSheet`.

### 1.18 Networking settings page (mac `NetworkingSettingsView.swift`, group "Application", icon `network`, tint #4a7499)

1. **Header card**: 40 px tinted tile with network glyph, title "Share
   Devices on This Network", subtitle when off "Lets phones, browsers and
   other Consoles control the DSPi devices plugged into this Mac.", when on a
   green dot + "`<ip>:<port>` · N clients connected" (or "No clients
   connected"); switch on the right; orange error line ("Could not start on
   port N: …").
2. **This Hub**: Name (text field, commit on Enter/focus-out, empty reverts),
   Access (Open / Require Pairing), Port (disabled while sharing). Footer:
   "Other Consoles see this Mac as a hub with this name. Sharing works on your
   local network only. To reach it from elsewhere, use a VPN such as
   Tailscale. Don't forward the port on your router." + "Turn sharing off to
   change the port."
3. **Paired Clients** (only when Require Pairing): PIN panel ("Enter this code
   on the new client", big code, "Expires in …", Cancel) or "Pair a New
   Client" button; rows: name, "Last seen … ago"/"Never connected", Role
   picker Viewer/Control/Admin, remove (trash/minus) button; empty state "No
   paired clients yet."; footer "Viewer can only watch. Control can adjust
   devices. Admin can also change these hub settings." / "Turn sharing on to
   pair a new client."
4. **Other Hubs**: toggle "Find hubs automatically"; hub rows (kind icon
   bridge/console/network, name, "address, N devices", badge Open (green,
   lock.open) / Private (blue, lock), remove button reserved column, active
   for manual rows only); "Looking for hubs…" / "No hubs added."; "Add by
   Address…" popover (title "Add a Hub by Address", field placeholder
   "192.168.1.20 or studio.local", Cancel/Add, Add disabled until parseable);
   footer "Devices from these hubs appear in the device menu, labelled with
   their hub."
5. **Running in the Background**: "Show in the menu bar" (+ "Closing the
   window keeps Console running in the menu bar."), "Start in the menu bar
   only" (disabled unless shown), "Open at login" (+ orange error), "Keep this
   Mac awake while sharing".

Persisted: `LinkSharingEnabled` (false), `LinkSharingPort` (11915),
`LinkPreventSleep` (false), `LinkLookForHubs` (false), `LinkManualHubs`,
`showInMenuBar` (false), `startMinimised` (false); hub id/name/mode/clients in
`link-auth.json`; hub-stored device names `LinkDeviceNames`.

### 1.19 Menu bar / service mode (mac `MenuBarMode.swift`)

- Glyph `waveform.circle(.fill)` (filled while sharing).
- Menu: status line ("DSPi connected|No DSPi connected, sharing, N clients" /
  ", not sharing"), listen address, "Pairing code NNNNNN" while open; "Open
  DSPi Console"/"Show DSPi Console"; checkable "Share on This Network";
  "Allow a New Client..."/"Cancel Pairing" (pin mode, disabled when not
  running); "Quit DSPi Console".
- Close button: with the menu bar item on → hide to menu bar, no prompt
  (nothing lost); otherwise quit through the unsaved-changes prompt.
- Window menu "Minimise to Menu Bar" (Cmd+Opt+M). Turning the item off while
  minimised restores the window. Start minimised only if the item is on.
- Start at login (`SMAppService`); keep awake = idle-sleep assertion while
  sharing (not tied to client presence).
- Quit: release Wi-Fi control; sharing stops (4003).

### 1.20 Adjacent, not in this area: Wi-Fi device link (spec §9.1.2)

macOS beta3 also reaches Pico W boards over the firmware's UDP control
service (`DSPi Console/WiFi/*`, ~5.4k lines; `WirelessSettingsView.swift`;
hub hooks `LinkHub.wifi*`, `HubLinkSlot`, `WiFiFailover`). It is a separate
feature (another area). The hub design below leaves the hooks: `HubDevice`
carries `link`; a `HubLinkSlot` keeps the handle/router/poller across a link
change; `device.changed` + RESYNC 1 on a link change; `offline_reason/holder`;
`fw.install` unsupported for wifi; client's `RADIO.CTRL_TOKEN` SET denied;
UDP-source attribution only for a wifi link.

---

## 2. Reference architectures

### 2.1 macOS

```
USBDevice (IOKit, EP 0x83 reader USBNotificationReader)
  └─ LinkHub (one device at a time, handle from DeviceRegistry)
       ├─ HubLinkSlot → USBHubDevice | WiFiDeviceTransport   (HubDevice protocol)
       ├─ CommandRouter      per-device DispatchQueue + execQueue (timeout guard) + Wi-Fi pollQueue
       ├─ PollScheduler      own serial timer queue, 50 ms tick, lock held across device reads
       ├─ NotifyRelay        per-session serial queues, 256 deep
       ├─ SnapshotCache      lock + epoch
       ├─ DeviceRegistry     reaper Timer 10 s, DeviceNameStore (UserDefaults)
       ├─ LinkAuthStore      JSON in Application Support, one lock
       └─ sessions: 1 = local UI (admin, exempt), 2.. remote (wrap, skip 0/1/0xFFFF/in use), 0xFFFF internal
  HubTransport (DeviceTransport, session 1) ─┐
  NetworkTransport ×N (LinkClient/URLSessionWebSocketTask) ─┤→ CompositeTransport → DSPViewModel (+ tool windows, RtaEngine)
  LinkServer (SwiftNIO, 1 event loop) → LinkWebSocketHandler → LinkSessionHandler (socket-free) → LinkHub
  LinkService (@MainActor): prefs, server start/stop, LinkDiscovery (dnssd DNSServiceRegister), pairing UI state, power assertion
  LinkClientCoordinator: HubBrowser (NWBrowser) → composite.updateHubs
  MenuBarController + MenuBarExtra; PairingPrompt
```

- `DeviceTransport` (DeviceTransport.swift) is the seam: `session`,
  `generation`, connection/selection/error publishers, `sendControlResult`
  (async SET with status), `getControlResult` (blocking GET), `pollControlResult`,
  notification observers (main thread, with origin), `acquire/releaseDeviceLock`,
  `implements(cmd)`, `deviceProtocol`. Extension adds paged `get/set/send/
  setAndWait/poll`, retries (§8.1), `localRefusal` from the registry, and
  `withDeviceLock`.
- Echo suppression: `isOwnWrite(origin) = origin != 0 && origin == session`.
- Threading: GETs block the caller (callers keep them off the main thread
  where possible; HubTransport waits ≤ 10 s for the router); SETs complete on
  arbitrary queues; UI updates hop to main. Router completions → session
  handler reply slots under a lock → NIO channel.
- Wire per operation:

| Operation | Local UI (session 1) | Remote Console client | Browser (web UI) |
|---|---|---|---|
| Read a parameter | router CMD GET → USB | CMD 0x01 GET → 0x81 | CMD GET |
| Write a parameter | router CMD SET (async) | CMD SET, paced, superseded | CMD SET |
| First load | `STORE.ALL_PARAMS` single-shot through router | `device.snapshot` (or `STORE.ALL_PARAMS` GET) | `device.snapshot` |
| Meters / RTA | CMD GETs on timers | CMD GETs on timers | `poll.subscribe` → POLL 0x03 |
| Others' changes | relay NOTIFY → fanout (origin) | NOTIFY 0x02 | NOTIFY 0x02 |
| Re-read trigger | RESYNC → synthetic BULK_INVALIDATED | RESYNC / tag or seq gap → same | RESYNC |
| Long op | `hub.acquireLock(session:1)` | `lock.acquire/release` | `lock.*` |
| Device list | registry events | `device.list` + events | same |
| Firmware | local installer only | refused locally | n/a |

### 2.2 Windows (for comparison)

- Seam cut **below** the `DspDevice` facade: `IDspTransport` (In/Out → status,
  notify stream with origin, `Exclusive` section, lock, identity, generation)
  with `UsbTransport` (LibUsb + EP3 reader), `HubLocalTransport` (session 1),
  `NetworkTransport`, `CompositeTransport` (+ `.Wifi`). Hub in
  `DSPiConsole.Core/Link/Hub/` mirrors macOS names one-to-one.
- Differences worth copying on Linux: hand-written `TcpListener` server +
  minimal HTTP parser + `WebSocket.CreateFromStream` (no web framework);
  polls go **through the router**; `UsbHubDevice` serves 0xA0/0xA1 (now
  0x0240) via chunked reads/writes inside one exclusive section; always sends
  to vendor interface 2; writer FIFO excludes non-notifying SETs; per-address
  socket cap; snapshot reads skipped with no remote client; DNS-SD
  re-registration on TXT change (no update call); DPAPI token file keyed by
  lowercase hid; Win32 `DnsService*` instead of a managed mDNS library (to not
  fight the OS responder on 5353); tray `NotifyIcon`, HKCU Run key, single
  instance, firewall rule check.
- Status: built to spec 1.2 for 1.1.6 (L0–L6, ~1000 tests), moved to 1.3 for
  1.1.7 (P5: ID-keyed policy, `denied_ids`, status pass-through,
  LAST_RESULT, reply order, cold snapshot, poll gates); Wi-Fi hub link last.
  Docs: `docs/macos-1.1.6-parity-plan.md` §4 (L0–L6 with audits — the best
  checklist of pitfalls), `docs/macos-1.1.7-parity-plan.md` P5.

---

## 3. Linux design

### 3.1 What goes where

**Rust core (`core/src/link/…`)** — everything protocol, hub, server,
discovery, client and transport. Reasons: the command layer (`commands.rs`,
`cs.rs`, `preset.rs`, `siggen.rs`, `stats.rs`, `rta.rs`) is Rust and must run
unchanged over USB or a hub; the hub must own the USB device the core owns;
Qt 5.15 cannot do the server (§0.4); logic is unit-testable with `cargo test`
and loopback sockets without Qt.

**Qt/QML** — UI only: Networking settings page, device picker entries,
pairing dialog, lock/refusal notices, firmware-window guard, analyser
"Following" UI, tray icon (`QSystemTrayIcon`), autostart file, single
instance (`QLocalServer`), close-to-tray. Talks to the core through new
`dspi_link_*` FFI calls (JSON strings for lists) and one event callback.

### 3.2 Crates (all pure Rust; nothing new to bundle in packages)

| Crate | Use |
|---|---|
| `serde` (derive) + existing `serde_json` | control-plane messages, persistence |
| `base64` 0.22 | `_b64` fields, base64url tokens |
| `sha2` | token hashes |
| `rand` 0.9 / `getrandom` | tokens, PIN, hub UUID v4 |
| `tokio` (rt-multi-thread, net, time, sync, macros, io-util) | server, client, timers; runtime started lazily on its own 2 worker threads |
| `tokio-tungstenite` (no TLS features) | WebSocket framing both sides (`accept_hdr_async`/`from_raw_socket` after our own HTTP head; `client_async` with `Sec-WebSocket-Protocol` header) |
| `httparse` | HTTP/1.1 request heads (info, web, upgrade) |
| `if-addrs` (or `libc::getifaddrs`) | peer gate subnets, own-host origin check, status address |
| `zbus` (5.x cached offline, or 6.x; `tokio` feature, blocking-free) | Avahi D-Bus (EntryGroup, ServiceBrowser/Resolver), logind sleep inhibitor |
| `mdns-sd` | fallback advertiser/browser when Avahi is absent |

`Cargo.toml` today: rusb, log, env_logger, thiserror, serde_json. The core is
a staticlib linked into the app, so these add only binary size.

### 3.3 Transport seam in the core

Today: `DspiCore::{send,get,get_exact}` → `self.conn()?` (`commands.rs:23–37`);
chunked bulk takes `conn.bus()`; `RtaWorker::start(shared_handle, bus, hub)`
and `NotifyListener::start(shared_handle, notify_hub)` use the libusb handle
directly (`device.rs:79,175`; `rta.rs:687,693`; `notify.rs:179`).

Target (agree with the paged-port area; ideally that port introduces it):

```rust
pub trait Transport: Send + Sync {
    fn session(&self) -> u16;                 // own session id (0 = unknown)
    fn generation(&self) -> u64;
    fn exec(&self, req: CmdRequest) -> CmdResponse;          // blocking; status + payload
    fn exec_async(&self, req: CmdRequest, done: Box<dyn FnOnce(LinkStatus) + Send>); // SETs
    fn read_bulk(&self) -> Result<Vec<u8>, LinkStatus>;      // single-shot STORE.ALL_PARAMS or snapshot
    fn write_bulk(&self, blob: &[u8]) -> LinkStatus;
    fn acquire_lock(&self, reason: &str, timeout: Duration) -> LockOutcome;
    fn release_lock(&self);
    fn caps(&self) -> TransportCaps;          // is_remote, retries_timed_out_reads, hub caps
}
```

- `CmdRequest { handle, dir, b_request, w_value, w_index, payload|w_length }`
  is literally the Link CMD frame, so the hub router and the network client
  carry it unchanged.
- Implementations: `HubTransport` (local UI = session 1 on the in-process hub;
  GET blocks on a oneshot with timeout; SET async), `NetworkTransport` (Link
  client), test `FakeTransport`. `UsbConnection` is no longer a transport the
  command layer sees; it becomes `UsbHubDevice`'s driver.
- The command layer always issues **single-shot** `STORE.ALL_PARAMS` GET/SET;
  `UsbHubDevice` turns them into the chunked session (2048 B) under its device
  mutex. This removes `bus()` from `commands.rs` and makes local and remote
  identical.
- Notifications: `NotifyHub` items become `{packet, origin}`; own-echo test
  becomes `origin != 0 && origin == transport.session()` (replaces the
  `p[8] == SRC_HOST_SET` drops in `notify.rs:226,253`).
- `RtaWorker`, stats, siggen, CS polling take `Arc<dyn Transport>`; they keep
  their own timers (like macOS/Windows clients, no `poll.subscribe` from the
  Console).
- `DeviceManager` keeps scan/select/hotplug for USB but hands the opened
  connection to `LinkHub::attach_usb(conn)`; the bridge's "connected" becomes
  "hub attached a paged board" (not "USB opened").
- GUI-thread rule (Win/mac 0adb7f1): a remote GET from the GUI thread fails at
  once without a session and otherwise waits ≤ 1 s; connect-time reads over
  Link run on a worker (QtConcurrent or a core thread) if measured slow.

### 3.4 mDNS on Linux — decision

| Option | For | Against |
|---|---|---|
| **Avahi over D-Bus (zbus)** | The system responder already owns UDP 5353 on Ubuntu 22.04 / Fedora 42 desktops (avahi-daemon enabled by default); correct conflict handling, host name, interface selection, `.local` resolution; TXT update via `EntryGroup.Reset`+re-add+`Commit`; no library to link (zbus speaks the bus socket), works unchanged from the AppImage, deb, rpm and AUR; avahi-tools on this box allow `avahi-browse -rpt _dspi._tcp` verification | Needs avahi-daemon; D-Bus API quirks (create ServiceBrowser via `ServiceBrowserPrepare`+`Start` on avahi ≥ 0.8 to avoid the signal race; Ubuntu 22.04 ships 0.8, Fedora 42 0.8/0.9) |
| `mdns-sd` alone | One code path, no daemon, also runs on the CMake macOS build | Second responder on 5353 beside Avahi: unicast replies reach only one of the SO_REUSEPORT sockets; if it publishes the machine's own `<host>.local` with a different address set, Avahi sees a conflict and renames the host (`host-2.local`); Windows rejected the analogous choice for the same reason |
| libavahi-client (C) | Mature | A shared library to link and bundle; no gain over D-Bus |
| QtDBus in C++ | Already in qtbase | Moves browser/advertiser logic out of the testable Rust core |

**Recommendation:** a `DnsSd` trait in the core with an Avahi backend (zbus)
used whenever `org.freedesktop.Avahi` is on the system bus, and an `mdns-sd`
backend otherwise (Arch without avahi, macOS build), the latter publishing
under its own host name `dspi-<first 8 of hid>.local.` so it can never
collide with a responder that appears later. Browser logic (restarts,
settle, prune, reconfirm, own-hid filter, manual probes) sits above the trait
and is tested with a fake backend. Clients should dial the resolved address
(prefer private IPv4, then scoped link-local IPv6), and on failure re-resolve
and retry (Win: resolve can pick a Tailscale address first).

Firewall: Fedora Workstation's default firewalld zone allows inbound
1025–65535 and mDNS; Ubuntu's ufw is off by default; Arch has none. Optional:
if firewalld is running and the active zone does not allow the port
(`org.fedoraproject.FirewallD1.zone.queryPort`), show an orange hint with the
`firewall-cmd --add-port=11915/tcp --permanent` command. No privileged
helper.

### 3.5 Hub components (Rust, mirroring macOS names)

`core/src/link/`:
- `frames.rs` (CMD/NOTIFY/POLL/FWDATA/RESYNC codec), `messages.rs` (serde
  enum keyed by `t`, lenient decoding of open vocabularies: unknown auth →
  pin, unknown role → viewer, unknown state not offline, bad list entries
  skipped), `status.rs` (`LinkStatus` incl. 0x10–0x1A, unknown → final),
  `policy.rs` (`include_str!("…/commands.json")`, by id+dir, absent = config,
  `denied_ids(role)`).
- `hub/registry.rs`, `hub/router.rs` (one std thread per device + exec helper
  thread for the timeout guard; check order; reply attribution; writer FIFO
  with the Windows exclusion; RTA STOP arbitration), `hub/poll.rs` (50 ms tick
  thread; executes through the router or under the device mutex), `hub/relay.rs`,
  `hub/snapshot.rs` (epoch), `hub/auth.rs` (`link-auth.json`: hub_id,
  hub_name, auth_mode, clients with token hashes, next cid; atomic write;
  unreadable file retried, never overwritten), `hub/names.rs`
  (`link-device-names.json`), `hub/mod.rs` (`LinkHub`: sessions, attach/
  detach, ingest/attribution, rename/adoption, locks, stats, legacy listing).
- `usb_hub_device.rs`: identity probe, execute (force wIndex low byte 2,
  STALL → LAST_RESULT, chunked bulk), device mutex, generation.
- `server/`: `listener.rs` (dual-stack bind, peer gate, per-address cap),
  `http.rs` (httparse, routes, info JSON, web bundle table generated by
  `build.rs` from `core/web/`), `ws_session.rs` (tokio task: reader, writer
  with bounded queue + POLL shedding + NOTIFY→RESYNC folding, ping 10 s, idle
  30 s → 1001, auth 30 s → 4001, stall 10 s → 1011, 4003 on stop),
  `session_handler.rs` (socket-free port of `LinkSessionHandler`).
- `service.rs` (`LinkService`: start/stop, advertise, pairing window ticks,
  client list, status line data, keep-awake inhibitor via logind
  `Inhibit("idle:sleep", "DSPi Console", "Sharing DSPi devices", "block")`).
- `dnssd/{mod,avahi,mdnssd}.rs`.

### 3.6 Client components (Rust)

`core/src/link/client/`: `client.rs` (LinkClient on tokio-tungstenite: hello,
auth, tags, pump, supersede, timeouts, ping/pong, close codes, seq checks),
`network_transport.rs`, `composite.rs` (merged list, routes, auto-select,
pending switch revert), `browser.rs` (HubBrowser + manual addresses +
`/dspi/v1/info` probe via a tiny HTTP GET on tokio), `tokens.rs`
(`link-tokens.json`, mode 0600, keyed by lowercase hid; stand-in id rules for
typed hubs; Secret Service can come later).

### 3.7 FFI surface (sketch)

- Lifecycle/config: `dspi_core_set_data_dir(core, path)` (call before link
  use; `QStandardPaths::AppConfigLocation`).
- Sharing: `dspi_link_set_sharing(core, on, port) -> i32`,
  `dspi_link_status_json(core, buf, len)` (`running, port, address,
  sessions, last_error, hub_name, auth_mode, pin, pin_expires_ms`),
  `dspi_link_set_hub_name`, `dspi_link_set_auth_mode`,
  `dspi_link_pairing_begin/cancel`, `dspi_link_clients_json`,
  `dspi_link_client_set_role/revoke/rename`, `dspi_link_set_keep_awake`.
- Client: `dspi_link_set_browse(core, on)`, `dspi_link_hubs_json`,
  `dspi_link_parse_address(addr) -> bool`, `dspi_link_manual_add/remove`,
  `dspi_link_devices_json` (merged picker list with routes, hub names,
  `in_use_by`, unusable reasons), `dspi_link_select(serial, route_id)`,
  `dspi_link_pairing_reply(request_id, pin_or_null)`.
- Notices: `dspi_link_take_notice(buf)` or carried by events.
- Events: `dspi_link_set_event_callback(core, cb, user)`; codes
  `SHARING`, `CLIENTS`, `HUBS`, `DEVICES`, `PAIRING_REQUEST{id, hub, pin_source}`,
  `LOCK_NOTICE{text}`, `REFUSAL_NOTICE{text, detail}`, `CONNECTION`. Called on
  core threads; the bridge forwards with `Qt::QueuedConnection` to specific
  signals (`linkStatusChanged`, `hubsChanged`, …). **Never** `stateChanged`
  for these (CLAUDE.md rule), and no polling timers for Link state.

### 3.8 Web UI bundle

- Copy macOS `DSPi Console/Web/` (index.html + 3 assets) into `core/web/`
  (record source: macOS v1.1.7-beta3 / DSPi-Link `js/apps/web`), embed via a
  `build.rs`-generated `&[(path, mime, bytes)]`; type allow-list html/js/css/
  svg/png/ico/woff2/json; `no-cache`. `web` cap and TXT `web=1` when present.
- Optional rebuild script `packaging/link-web/build.sh`: `podman run --rm -v
  <DSPi-Link>/js:/js:Z -w /js docker.io/library/node:22 sh -c 'npm ci && npm
  run build'` → copy `apps/web/dist` (exclude `setup.html`, a bridge page).

### 3.9 Background mode on Linux

| macOS | Linux |
|---|---|
| `MenuBarExtra` + accessory policy | `QSystemTrayIcon` (Qt Widgets; on KDE/most panels via StatusNotifierItem over D-Bus, else XEmbed). Context menu is a `QMenu` exported by the shell (dbusmenu) — the one sanctioned exception to "no stock Menu", since the shell draws it. Items as §1.19. Icon: stroke `waveform` glyph from `qt/icons`, filled variant while sharing (tray icons must be `QIcon` pixmaps/SVG, not `Icon.qml`). |
| Tray availability | `QSystemTrayIcon::isSystemTrayAvailable()`; GNOME without the AppIndicator extension has none (Ubuntu ships it on, Fedora GNOME doesn't) → toggle disabled with a tooltip, and close never hides with no way back. |
| Close → hide | `main.qml onClosing`: if `showInTray` → hide all windows (keep Settings etc. as they are or hide too), `close.accepted = false`, no unsaved prompt; else current quit path. Add "Minimise to Tray" to the app menu, Ctrl+Alt+M. |
| `SMAppService` | XDG autostart `~/.config/autostart/dspi-console.desktop` (`Exec=<binary> --hidden`; AppImage: use `$APPIMAGE` path; deb/rpm: `dspi-console`; `X-GNOME-Autostart-enabled=true`); state = file exists and points at us; write errors → orange line. |
| Start minimised | `--hidden` or setting: don't show the main window (still create it), tray only; ignored when no tray. |
| Idle-sleep assertion | logind `Inhibit("idle:sleep", …, "block")` fd held while sharing (zbus in core, or QtDBus). |
| App Nap | none needed; the hub runs on core threads, not GUI timers. |
| Single instance | new: `QLocalServer` named per user; a second launch asks the first to show its window and exits (needed once autostart + tray exist; two instances would fight over USB and port 11915). |
| Quit | stop sharing (4003, withdraw advert) before USB detach; release locks. |

### 3.10 Settings page and other QML (design rules from CLAUDE.md)

- New `qt/qml/settings/pages/NetworkingPage.qml` registered in
  `SettingsWindow.qml` group "Application" (after Advanced), keywords "link hub
  share network pairing pin clients tray login web browser". Add to
  `qt/resources.qrc` and `settings/qmldir`.
- Build from `SettingsSection`/`SettingsSwitchRow`/`SettingsValueRow`/
  `SettingsChoiceRow`/`SettingsStatusLine`/`SettingsButtonRow`, `ValueField`
  (port, name), `ToggleSwitch`, `StyledComboBox`/`ChoiceMenu` (role picker),
  segmented Open/Require Pairing, `AppDialog`/compact popup for Add by
  Address (≈270 px, like the limiter popup), `ActionMenu` for row actions.
  Header tile 28 px (scale rule), accent `#0a7cff`, OK `#32d74b` dot, warning
  `#ff9f0a`, Open badge green / Private badge accent.
- New icons in `components/Icon.qml` + `qt/icons/`: `network`, `lock`,
  `lock-open`, `desktop` (console hub), `bridge`, `tray-waveform`.
- Pairing dialog `components/PairingDialog.qml` on the `AppDialog` pattern
  with a 6-digit centred field; shows the main window first if hidden.
- Device picker (`components/CpuSection.qml` footer menu): remote entries,
  route submenus, red-dot tooltip with last error/unusable reason, right-click
  reconnect.
- Status row: lock notice (orange, 4 s) and refusal notice (orange triangle,
  5 s, tooltip detail), lock notice wins.
- Firmware window: "Update over USB" card for a remote board.
- Analyser: "Following another console" + Take control in the graph gear
  popover and the Spectrum Analyser window status bar.

### 3.11 Packaging

- No new system libraries (zbus, mdns-sd, tokio are pure Rust).
- AppImage: if the tray uses the SNI path, make sure `libQt5DBus` and the
  platform-theme DBus tray support are deployed (link `Qt5::DBus` or add to
  `EXTRA_QT_PLUGINS`; verify `ldd` in the AppDir). Ubuntu container needs no
  `qtwebsockets` (not used).
- deb/rpm/AUR: optional dependency/recommend `avahi-daemon` (Recommends on
  deb, Recommends on rpm, optdepends on Arch) — fallback works without it.
- metainfo: mention local-network sharing; README Linux chapter mirroring the
  macOS "DSPi Link" chapter with Linux wording (tray, autostart, firewalld).

---

## 4. Test strategy (no hardware, no second machine)

1. **Fixture tests** (vendor DSPi-Link 89811cb `spec/ policy/ fixtures/
   LICENSE` into `third_party/dspi-link/` with a `VENDORED.md`):
   - every `fixtures/frames/*.bin` decodes to `frames.json` and re-encodes
     byte-exact;
   - every `fixtures/messages/*.json` decodes and re-encodes to equal JSON
     (serde_json `Value` comparison);
   - `fixtures/device/{bulk_v32.bin,status_wvalue9.bin,platform.bin}` through
     the core decoders against `capture.json` (bulk is V32: valid for the
     current decoder; keep after the V38 move as a legacy-decoder test);
   - policy: 307 rows load; every command ID the core sends is classified;
     absent → config; `denied_ids(control)` contains 0x0130 and 0x0230 SETs.
2. **Hub logic with a `FakeHubDevice`** (port mac `LinkHubCoreTests`,
   `LinkHubTests`, `LinkHubDeviceNameTests`, `LinkNotifyRelayTests`,
   `LinkPollSchedulerTests`, `LinkSnapshotCacheTests`,
   `LinkRtaArbitrationTests`, `LinkAuthStoreTests`, `LinkPolicyTests`,
   `LinkLockUsageTests`; Windows `HubRtaSharingTests`, chunk-interleave
   tests): ordering across 3 sessions, inflight cap, reply order, lock +
   expiry + viewer denied, attribution window and merge/rollback, STOP
   arbitration incl. 4.9 s edge and poll-held watchers, poll dedupe/budget/
   half-rate/poll.error, relay overflow → one RESYNC, snapshot patch/epoch,
   handles/grace/adoption, pairing window/5 failures/rate limit/revoke
   4002/mode switch, chunked bulk never interleaved by a poll, wIndex low
   byte forced to 2, LAST_RESULT mapping. Deterministic clocks injected.
3. **Socket-free session handler tests** (port `LinkSessionHandlerTests`):
   feed JSON/binary, assert the outbound list (hello caps/limits, auth flows,
   errors, close codes 4000/1013).
4. **Loopback integration in `cargo test`**: start the real server on
   `127.0.0.1:0` (and `[::1]:0`) with a fake device; connect the Rust
   `LinkClient`/`NetworkTransport`: open and pin modes, pairing, token reuse,
   CMD round trip, NOTIFY origin and echo suppression, snapshot, lock between
   two clients, 4002 on revoke, 4003 on stop + client backoff, keepalive with
   shortened timers (1001), auth deadline (4001), Origin refusal, `/info`,
   web bundle MIME, 404, 400 on plain `/dspi/v1`. Same for the composite
   (local fake + remote hub) and the browser with a fake DNS-SD backend.
5. **Independent peers**:
   - Python `websockets` 15 (installed): `tools/link/probe_hub.py` (run with
     `python3 -I`) as a client against the Linux hub (handshake, subprotocol
     echo, hello, auth, CMD, poll, close codes); `tools/link/fake_hub.py` as a
     hub for the Linux client (scripted close codes, slow pongs, pin mode).
   - DSPi-Link js: `podman run node:22` → `npm ci && npm test` (library's own
     tests) and `npm run build`; then run the library against the Linux hub
     with a small `.mjs` (connect, `device.list`, `device.snapshot`,
     `poll.subscribe` MEAS.LEVELS, CMD set/get). `bridge/esp32/tools/
     link_conformance.mjs` assumes a bridge (heap stats, UART offline test):
     reuse its checks selectively, not as-is.
   - A hub debug mode `DSPI_LINK_FAKE_DEVICE=<fixture dir>` serving
     `bulk_v32.bin`/`platform.bin`/`status_wvalue9.bin` lets the web UI be
     opened at `http://localhost:11915/` in a browser and the second-instance
     client be exercised with no DSPi.
6. **mDNS**: with avahi-daemon running here, `avahi-browse -rpt _dspi._tcp`
   must show the hub and TXT; `avahi-publish-service "Fake Hub" _dspi._tcp
   11916 v=1 hid=… kind=bridge auth=none n=0` must appear in the Linux
   browser. Stop avahi in a podman container (or test with
   `DSPI_LINK_DNSSD=mdns-sd`) to exercise the fallback.
7. **Second instance on one machine**: `DSPiConsole --profile b --no-usb
   --link-port 11916` (debug switches: separate config dir, no USB, own port)
   as a client of the first instance over loopback.
8. **Offscreen QML renders** of the Networking page, pairing dialog, picker
   and tray-less states per CLAUDE.md (harness with a stub `bridge`).
9. **Deferred to real-world gates (end of project)**: Mac hub ↔ Linux
   client; Linux hub ↔ Mac/Windows client; phone browser; ESP32 bridge; USB
   unplug/replug with RESYNC; sleep/wake; analyser between consoles; tray on
   KDE and GNOME.

---

## 5. Phased implementation (dependency order)

Each phase is one sitting for one engineer; "verify" = `cargo test`, build,
qmllint, offscreen render, relaunch. The macOS sources named are the
reference to port line by line.

**P-dep (other area, blocking L2+): firmware 1.1.7 paged-protocol port** —
VendorCommand registry, `SYS.PROTOCOL_INFO` probe, `LinkStatus` incl.
0x10–0x1A, LAST_RESULT, `STORE.ALL_PARAMS(_CHUNK)`, V38 blob, device name
commands, refusal notice. Agree the `Transport` trait (§3.3) with that area
before either starts.

**L0 — Link groundwork (core only, no behaviour change).**
Files: `third_party/dspi-link/**` (+`VENDORED.md`), `core/Cargo.toml`
(serde derive, base64, sha2, rand), `core/src/link/{mod,frames,messages,
status,policy}.rs`, `core/tests/link_fixtures.rs`. Port mac `LinkFrames.swift`,
`LinkMessages.swift`, `LinkPolicy.swift`, `LinkRole.swift`.
Risk: message decoding strictness — follow Windows' lenient rules for
open vocabularies; keep requests strict.

**L1 — Transport seam (core).** `Transport` trait, `UsbTransport` adapter
(temporary, pre-hub), `NotifyHub` items with origin, origin-based echo
suppression, `RtaWorker`/stats/siggen/cs/preset over the trait, bulk via
`read_bulk/write_bulk`. Files: `core/src/{usb,device,commands,notify,rta,
stats,siggen,cs,preset,lib}.rs`, new `core/src/transport.rs`. Exit: no
behaviour change over USB (hand to the user for a USB regression pass).
Risk: collision with the paged port — do it inside/after that port.

**L2a — Hub core, pure (core).** `link/hub/{registry,router,poll,relay,
snapshot,auth,names,mod}.rs`, `HubDevice` trait, `FakeHubDevice`, all tests
of §4.2. Port `DeviceRegistry.swift`, `CommandRouter.swift`,
`PollScheduler.swift`, `NotifyRelay.swift`, `SnapshotCache.swift`,
`AuthStore.swift`, `LinkHub.swift` (minus Wi-Fi), `LinkRole.swift`.
Deviations: polls through the router/device mutex; writer FIFO excludes
non-notifying SETs; no snapshot reads without remote sessions.
Risk: thread/lock ordering (scheduler holds its lock across device reads in
mac; avoid calling the router's `otherSessionPolls` under the router lock).

**L2b — Local UI through the hub (core + bridge).** `usb_hub_device.rs`
(probe, chunked bulk, wIndex fix, LAST_RESULT), `HubTransport` (session 1,
admin, exempt; GET ≤ 10 s; SET async), `DeviceManager` hands the connection to
the hub; notify listener → `hub.ingest`; "connected" = attached; internal
session 0xFFFF snapshot warm-up; device lock API used by the 7 flows (import,
preset save/copy, output-config save, flash save, IR learn, firmware
install); lock + refusal notices to Qt. Files: `core/src/{device,lib,notify,
rta}.rs`, `core/src/link/{usb_hub_device,hub_transport}.rs`,
`qt/src/DSPiBridge.{h,cpp}`, `qt/src/FirmwareUpdater.cpp`, status-row QML.
Exit: USB regression pass by the user (the only path for every command now).
Risk: latency/jank from blocking GETs through a thread hop on the GUI thread
— measure; `generation` binding on reconnect after reflash.

**L3 — Server (core).** `link/server/{listener,http,ws_session,
session_handler}.rs`, `core/web/**` + `build.rs` table, tokio runtime holder.
Port `LinkServer.swift`, `LinkSessionHandler.swift`. Tests §4.3–4.5 (Python
peer). Risk: tokio-tungstenite after a self-parsed HTTP head (use
`WebSocketStream::from_raw_socket` with our own 101 response and
`derive_accept_key`, or `accept_hdr_async` on a stream that replays the
buffered head); fragment cap; backpressure accounting.

**L4 — Sharing service, advertising, Networking page (hub half).**
Core: `link/service.rs`, `link/dnssd/{mod,avahi,mdnssd}.rs`, logind
inhibitor, FFI (§3.7 sharing calls + events), persistence. Qt:
`NetworkingPage.qml` header + This Hub + Paired Clients, registry entry,
icons, `DSPiBridge` Link properties/signals, `main.cpp` data dir.
Tests: avahi-browse check, fake DNS-SD backend, offscreen renders.
Risk: Avahi name collision handling (`EntryGroup` state `COLLISION` → pick
"Name (2)" as Avahi does); TXT > 400 B drops `d`; hub rename re-registers.

**L5 — Client core.** `link/client/{client,network_transport,composite,
browser,tokens}.rs`, FFI client calls/events, `/info` probe. Port
`LinkClient.swift`, `NetworkTransport.swift`, `CompositeTransport.swift`,
`HubBrowser.swift`, `LinkTokenStore.swift`, `LinkClientCoordinator.swift`.
Tests: loopback against the L3 hub, Python fake hub, fake DNS-SD.
Risk: IPv6 link-local zones (connect by `SocketAddrV6` with scope id; never a
zone in the URL); one hub reachable at several addresses; reconnect storms.

**L6 — Client UI.** Networking page Other Hubs section + Add by Address
popup; picker remote entries/routes/red-dot reasons; `PairingDialog.qml`;
remote guards in the firmware window and Getting Started; "Select Device"
when only remote boards are listed. Files: `qt/qml/settings/pages/
NetworkingPage.qml`, `qt/qml/components/{CpuSection,PairingDialog}.qml`,
`qt/qml/FirmwareUpdateWindow.qml`, `qt/qml/GettingStartedView.qml`,
`qt/src/DSPiBridge.*`, `qt/resources.qrc`, qmldirs.
Risk: the view model's connect sequence assumes USB timing; device-switch
unsaved-changes prompt must also fire on local↔remote switches.

**L7 — Analyser sharing.** `rta.rs` ownership state, RTA_CONFIG (0x0D)
handling with origin, readback fallback rules, effective selection, Take
control; QML in the graph gear popover, `SpectrumAnalyserWindow.qml` status
bar, chips. Port `SpectrumAnalyser.swift` ownership code and `RtaSharingTests`.
Risk: interaction with the Linux worker's "STOP 300 ms after the last view
leaves" and multi-view request merging in `RtaController`.

**L8 — Background mode.** `qt/src/TrayController.{h,cpp}` (QSystemTrayIcon,
menu, glyph states), `qt/src/Autostart.{h,cpp}`, single instance in
`main.cpp` (`QLocalServer`), close-to-tray in `main.qml`, app-menu item +
Ctrl+Alt+M, start hidden, keep-awake toggle wiring, quit ordering; Running
in the Background section of the page. Risk: no tray on stock GNOME
(detect and disable); AppImage autostart path changes when the file moves
(rewrite the entry at each launch if enabled).

**L9 — Packaging, docs, polish.** AppImage DBus check, deb/rpm/AUR
recommends `avahi-daemon`, optional firewalld hint, README "DSPi Link"
chapter for Linux, What's New entry, debug switches documented
(`--profile`, `--no-usb`, `--link-port`, `DSPI_LINK_FAKE_DEVICE`), web
rebuild script. Then the real-world gates (§4.9) at the very end.

Suggested size: L0 S, L1 M, L2a L, L2b L, L3 L, L4 M–L, L5 L, L6 M, L7 M,
L8 M, L9 S. L0 and L2a can proceed in parallel with the paged port; L1/L2b
must follow it.

---

## 6. Open points and deviations to record

1. macOS hub `offline_reason`/`offline_holder` spelling differs from spec
   1.3 (`in_use`/`taken`, `holder{name,id}`). Linux hub (no Wi-Fi link) never
   emits them; Linux client accepts both.
2. Writer-FIFO stale-entry bug in macOS (bea9981): take Windows' exclusion of
   non-notifying SETs; also the wider "same-value write doesn't notify" issue
   is upstream (best effort).
3. Force wIndex low byte 2 at the hub (macOS clients may send 0).
4. Poll execution through the router (Linux chunked bulk), unlike macOS.
5. Default `LinkLookForHubs`: macOS false (reference) — keep false.
6. Hub stays single-device (the selected USB board), as macOS and Windows.
7. Greying controls from `denied_ids`, client `poll.subscribe`, `fw.install`,
   hub-admin messages: not built on macOS/Windows; not needed for parity.
8. README text (older) and the SwiftUI code differ in section names; the
   code wins ("This Hub", "Paired Clients", "Other Hubs", "Running in the
   Background").

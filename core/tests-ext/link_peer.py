#!/usr/bin/env python3
"""An independent DSPi Link peer (Python `websockets`) against the Linux hub.

Loads the core library, starts sharing through the C ABI with the fixture
device (DSPI_LINK_FAKE_DEVICE), and drives the hub over real sockets:
HTTP info and web UI, hello, pairing with the PIN, token re-auth, GET, SET,
whole-blob bulk read, poll subscription, lock, viewer denial, and the close
codes 4000, 4002 and 4003, plus the foreign-Origin refusal.

    python3 -I core/tests-ext/link_peer.py --lib target/release/libdspi_core.so \
        --data-dir /tmp/some-empty-dir [--port 11999] [--serve 20]

--serve N keeps the hub sharing N seconds after the checks (for curl and
avahi-browse). Needs `websockets` (>= 13). Exit status 0 when all pass.

--board shares the DSPi plugged in over USB instead of the fixture, as the
app does (the core holds the board, the hub shares it): pairing, GET, SET
with read-back, whole-blob bulk, polls, the lock both ways, and the
notification origin both ways - a remote write reaches the local state
(NOTIFY_STATE), a local write reaches the peer with origin 1 and is not
re-applied locally (no echo). The master volume is changed and put back.
"""

import argparse
import asyncio
import base64
import ctypes
import json
import os
import struct
import sys
import time
import urllib.error
import urllib.request

from websockets.asyncio.client import connect
from websockets.exceptions import ConnectionClosed, InvalidStatus

FAILURES = []


def fixture(name):
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../third_party/dspi-link/fixtures/device", name)
    with open(path, "rb") as f:
        return f.read()


def check(cond, what):
    print(("PASS " if cond else "FAIL ") + what, flush=True)
    if not cond:
        FAILURES.append(what)


# ── Frames (spec 4) ──

GET, SET = 1, 0
OK, DENIED, LOCKED = 0x00, 0x81, 0x85
SYS_PLATFORM, SYS_DEVICE_NAME = 0x0120, 0x0124
STORE_ALL_PARAMS, MEAS_LEVELS = 0x0240, 0x0910
ROUTE_MASTER_VOLUME = 0x0550
NOTIFY_STATE, NOTIFY_REFRESHED = 1 << 0, 1 << 2
EVT_PARAM_CHANGED = 0x02


class NotifyResult(ctypes.Structure):
    _fields_ = [("flags", ctypes.c_uint32), ("filter_channels", ctypes.c_uint32), ("pin_generation", ctypes.c_uint32)]


class DeviceInfo(ctypes.Structure):
    _fields_ = [("serial", ctypes.c_uint8 * 64), ("serial_len", ctypes.c_uint32), ("location_id", ctypes.c_uint32)]


def cmd(tag, handle, cid, direction, w_length=0, payload=b"", w_value=0):
    w_index = (cid & 0xFF00) | 2
    head = struct.pack("<BBHBBBBHH", 0x01, 0, tag, handle, direction, cid & 0xFF, 0, w_value, w_index)
    if direction == SET:
        return head + struct.pack("<H", len(payload)) + payload
    return head + struct.pack("<H", w_length)


def parse(frame):
    t = frame[0]
    if t == 0x81:
        tag, status, _, n = struct.unpack_from("<HBBH", frame, 2)
        return ("resp", tag, status, frame[8:8 + n])
    if t == 0x03:
        tag, handle, slot, n = struct.unpack_from("<HBBH", frame, 2)
        return ("poll", handle, slot, frame[8:8 + n])
    if t == 0x02:
        tag, handle, _, origin = struct.unpack_from("<HBBH", frame, 2)
        return ("notify", handle, origin, frame[8:])
    return ("other", t)


class Peer:
    def __init__(self, ws):
        self.ws = ws
        self.tag = 0

    async def send(self, **msg):
        await self.ws.send(json.dumps(msg))

    async def text(self, want=None):
        """The next JSON message (of type `want`), skipping binary frames."""
        while True:
            m = await asyncio.wait_for(self.ws.recv(), 5)
            if isinstance(m, str):
                j = json.loads(m)
                if want is None or j.get("t") in want:
                    return j

    async def request(self, t, **fields):
        self.tag += 1
        rid = 1000 + self.tag
        await self.send(t=t, id=rid, **fields)
        while True:
            j = await self.text(("ok", "err"))
            if j.get("id") == rid:
                return j

    async def command(self, handle, cid, direction, w_length=0, payload=b""):
        self.tag += 1
        tag = self.tag
        await self.ws.send(cmd(tag, handle, cid, direction, w_length, payload))
        while True:
            m = await asyncio.wait_for(self.ws.recv(), 5)
            if isinstance(m, bytes):
                f = parse(m)
                if f[0] == "resp" and f[1] == tag:
                    return f[2], f[3]
                if f[0] == "notify" and self.notes is not None:
                    self.notes.append(f)

    notes = None

    async def notifications(self, seconds):
        """Every NOTIFY frame for `seconds`, with those seen while waiting
        for responses."""
        got, self.notes = self.notes or [], []
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            try:
                m = await asyncio.wait_for(self.ws.recv(), max(0.01, end - time.monotonic()))
            except asyncio.TimeoutError:
                break
            if isinstance(m, bytes):
                f = parse(m)
                if f[0] == "notify":
                    got.append(f)
        return got

    async def hello(self):
        await self.send(t="hello", proto={"major": 1, "minor": 3}, client={"name": "python-peer", "app": "link_peer.py"})
        return await self.text(("hello",))


async def close_code(ws):
    try:
        while True:
            await asyncio.wait_for(ws.recv(), 5)
    except ConnectionClosed as e:
        return e.rcvd.code if e.rcvd else None


def http(port, path, headers=None):
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status, dict(r.headers), r.read()
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read()


async def run(lib, core, port):
    uri = f"ws://127.0.0.1:{port}/dspi/v1"
    sub = ["dspi-link-1"]
    buf = ctypes.create_string_buffer(65536)

    def status():
        lib.dspi_link_status_json(core, buf, len(buf))
        return json.loads(buf.value)

    # HTTP
    st, hd, body = http(port, "/dspi/v1/info")
    info = json.loads(body)
    check(st == 200 and hd.get("Access-Control-Allow-Origin") == "*", "info: 200 with ACAO *")
    check(info["proto"] == {"major": 1, "minor": 3} and info["hub"]["kind"] == "console", "info: proto 1.3, console hub")
    check(info["auth"] == "pin" and info["ws"] == "/dspi/v1" and info["web"] is True, "info: pin, ws path, web")
    check(info["devices"] == [{"serial": "0123456789ABCDEF", "name": "Fixture DSPi"}], "info: lists the fixture device")
    st, hd, body = http(port, "/")
    check(st == 200 and hd.get("Content-Type", "").startswith("text/html") and b"<script" in body, "web: index.html served")

    # Hello, pre-auth refusal, pairing
    async with connect(uri, subprotocols=sub) as ws:
        p = Peer(ws)
        check(ws.subprotocol == "dspi-link-1", "upgrade echoes dspi-link-1")
        h = await p.hello()
        check(h["auth"] == "pin" and h.get("pin_source") == "window", "hello: pin auth, pin_source window")
        check(set(["cmd", "notify", "poll", "snapshot", "lock", "rename", "web"]) <= set(h["caps"]), "hello: caps")
        check(h["limits"]["max_payload"] == 8192 and h["limits"]["max_inflight"] == 8, "hello: limits")
        r = await p.request("device.list")
        check(r["t"] == "err" and r["code"] == "unauthenticated", "device.list before auth: unauthenticated")
        r = await p.request("auth.pair", pin="000000", name="Peer", role="control")
        check(r["t"] == "err" and r["code"] == "unauthenticated", "auth.pair with no window: refused")
        pin = ctypes.create_string_buffer(16)
        check(lib.dspi_link_pairing_begin(core, pin, 16), "FFI: pairing window opens")
        pin = pin.value.decode()
        check(status()["pin"] == pin and status()["pin_expires_ms"] > 100000, "status shows the PIN and expiry")
        wrong = "%06d" % ((int(pin) + 1) % 1000000)
        r = await p.request("auth.pair", pin=wrong, name="Peer", role="control")
        check(r["t"] == "err", "auth.pair with a wrong PIN: refused")
        r = await p.request("auth.pair", pin=pin, name="Peer", role="control")
        check(r["t"] == "ok" and r["role"] == "control" and len(r.get("token", "")) > 20, "auth.pair with the PIN: ok, control, token")
        token = r["token"]
        check(status()["pin"] is None, "the PIN is spent")
        r = await p.request("device.list")
        devs = r["devices"]
        check(len(devs) == 1 and devs[0]["serial"] == "0123456789ABCDEF" and devs[0]["state"] == "online", "device.list: fixture online")
        handle = devs[0]["handle"]

    # Token re-auth, commands, polls, lock
    async with connect(uri, subprotocols=sub) as ws:
        p = Peer(ws)
        await p.hello()
        r = await p.request("auth.token", token=token)
        check(r["t"] == "ok" and r["role"] == "control" and "token" not in r, "auth.token re-auth: ok, no new token")
        s, payload = await p.command(handle, SYS_PLATFORM, GET, 7)
        check(s == OK and payload == fixture("platform.bin")[:7], "GET SYS.PLATFORM: fixture bytes")
        name = b"Peer Test".ljust(32, b"\0")
        s, _ = await p.command(handle, SYS_DEVICE_NAME, SET, payload=name)
        check(s == OK, "SET SYS.DEVICE_NAME: OK")
        s, payload = await p.command(handle, SYS_DEVICE_NAME, GET, 32)
        check(s == OK and payload == name, "GET SYS.DEVICE_NAME reads the SET back")
        s, blob = await p.command(handle, STORE_ALL_PARAMS, GET, 8192)
        total = struct.unpack_from("<H", blob, 6)[0] if len(blob) >= 8 else -1
        check(s == OK and len(blob) == total == len(fixture("bulk_v42.bin")), f"whole-blob bulk read: {len(blob)} B, header total {total}")
        s, payload = await p.command(handle, MEAS_LEVELS, GET, 9000)
        check(s != OK, "GET over max_payload refused")
        r = await p.request("poll.subscribe", handle=handle, polls=[{"slot": 1, "req": 0x10, "val": 0, "idx": 0x0902, "len": 41, "hz": 10}])
        check(r["t"] == "ok" and r["granted"] == [{"slot": 1, "hz": 10}], "poll.subscribe: granted 10 Hz")
        polls, t0 = 0, time.monotonic()
        while polls < 5 and time.monotonic() - t0 < 3:
            m = await asyncio.wait_for(ws.recv(), 3)
            if isinstance(m, bytes):
                f = parse(m)
                if f[0] == "poll" and f[1] == handle and f[2] == 1 and len(f[3]) == len(fixture("levels.bin")):
                    polls += 1
        rate = polls / (time.monotonic() - t0)
        check(polls == 5 and rate < 15, f"POLL frames arrive at ~10 Hz ({rate:.1f}/s)")
        r = await p.request("poll.unsubscribe", handle=handle, slots=[1])
        check(r["t"] == "ok", "poll.unsubscribe: ok")
        r = await p.request("device.snapshot", handle=handle)
        check(r["t"] == "ok" and r["wire_version"] == fixture("bulk_v42.bin")[0] and base64.b64decode(r["bulk_b64"]) == fixture("bulk_v42.bin"),
              "device.snapshot: the fixture's blob and wire version")
        r = await p.request("lock.acquire", handle=handle, timeout_ms=5000)
        check(r["t"] == "ok" and r["timeout_ms"] == 5000, "lock.acquire: ok, timeout reported")
        r = await p.request("hub.stats")
        check(r["t"] == "err" and r["code"] == "denied", "hub.stats needs admin")

        # A second client (viewer) meets the lock and its role.
        pin = ctypes.create_string_buffer(16)
        lib.dspi_link_pairing_begin(core, pin, 16)
        async with connect(uri, subprotocols=sub) as ws2:
            q = Peer(ws2)
            r = await q.request("auth.pair", pin=pin.value.decode(), name="Viewer", role="viewer")
            check(r["t"] == "ok" and r["role"] == "viewer" and len(r["policy"]["denied_ids"]) > 0, "viewer pairs; auth ok lists denied ids")
            s, _ = await q.command(handle, SYS_DEVICE_NAME, SET, payload=name)
            check(s == DENIED, f"viewer SET: DENIED (0x{s:02x})")
            r = await q.request("lock.acquire", handle=handle)
            check(r["t"] == "err" and r["code"] == "denied", "viewer lock.acquire: denied")
            clients_buf = ctypes.create_string_buffer(65536)
            lib.dspi_link_clients_json(core, clients_buf, len(clients_buf))
            clients = json.loads(clients_buf.value)
            check([c["online"] for c in clients] == [True, True], "FFI clients: both online")
            viewer = [c for c in clients if c["name"] == "Viewer"][0]
            check(lib.dspi_link_client_set_role(core, viewer["cid"], 1), "FFI: viewer promoted to control")
            await asyncio.sleep(0.1)
            s, _ = await q.command(handle, SYS_DEVICE_NAME, SET, payload=name)
            check(s == LOCKED, f"control SET while another holds the lock: LOCKED (0x{s:02x})")
            check(lib.dspi_link_client_revoke(core, viewer["cid"]), "FFI: revoke")
            check(await close_code(ws2) == 4002, "revoked client closed with 4002")
        r = await p.request("lock.release", handle=handle)
        check(r["t"] == "ok", "lock.release: ok")

    # Malformed JSON → 4000
    async with connect(uri, subprotocols=sub) as ws:
        await ws.send("{not json")
        check(await close_code(ws) == 4000, "malformed JSON closed with 4000")

    # Foreign origin → 403
    try:
        async with connect(uri, subprotocols=sub, origin="http://evil.example"):
            check(False, "foreign Origin refused")
    except InvalidStatus as e:
        check(e.response.status_code == 403, "foreign Origin refused with 403")
    async with connect(uri, subprotocols=sub, origin=f"http://localhost:{port}") as ws:
        check((await Peer(ws).hello())["t"] == "hello", "own Origin accepted")

    # Stop sharing → 4003
    async with connect(uri, subprotocols=sub) as ws:
        p = Peer(ws)
        await p.request("auth.token", token=token)
        waiter = asyncio.ensure_future(close_code(ws))
        await asyncio.sleep(0.1)
        await asyncio.get_running_loop().run_in_executor(None, lambda: lib.dspi_link_set_sharing(core, False, 0))
        check(await waiter == 4003, "stop sharing closes with 4003")
    check(status()["running"] is False, "status: not running after stop")


def param_notes(notes, handle):
    """(origin, offset, payload) of the PARAM_CHANGED notifications."""
    out = []
    for _, h, origin, pkt in notes:
        if h == handle and len(pkt) >= 12 and pkt[1] == EVT_PARAM_CHANGED:
            off, size = struct.unpack_from("<HH", pkt, 4)
            out.append((origin, off, pkt[12:12 + size]))
    return out


async def run_board(lib, core, port, serial):
    """The hub sharing the real board the core holds."""
    uri = f"ws://127.0.0.1:{port}/dspi/v1"
    sub = ["dspi-link-1"]
    res = NotifyResult()

    def local_flags():
        lib.dspi_process_notifications(core, ctypes.byref(res))
        return res.flags

    # The hub probes the board it was handed on its own thread
    for _ in range(50):
        st, hd, body = http(port, "/dspi/v1/info")
        info = json.loads(body)
        if info["devices"]:
            break
        time.sleep(0.1)
    check(st == 200 and [d["serial"] for d in info["devices"]] == [serial], f"info: lists the board {serial}")
    st, hd, body = http(port, "/")
    check(st == 200 and b"<script" in body, "web: index.html served")

    async with connect(uri, subprotocols=sub, max_size=None) as ws:
        p = Peer(ws)
        p.notes = []
        await p.hello()
        pin = ctypes.create_string_buffer(16)
        check(lib.dspi_link_pairing_begin(core, pin, 16), "FFI: pairing window opens")
        r = await p.request("auth.pair", pin=pin.value.decode(), name="Board Peer", role="control")
        check(r["t"] == "ok" and r["role"] == "control", "auth.pair with the PIN: ok, control")
        devs = []
        for _ in range(50):
            devs = (await p.request("device.list"))["devices"]
            if devs and devs[0]["state"] == "online":
                break
            await asyncio.sleep(0.1)
        check(len(devs) == 1 and devs[0]["serial"] == serial and devs[0]["state"] == "online", "device.list: the board, online")
        handle = devs[0]["handle"]

        s, payload = await p.command(handle, SYS_PLATFORM, GET, 7)
        check(s == OK and len(payload) == 7, f"GET SYS.PLATFORM: {payload.hex()}")
        s, payload = await p.command(handle, ROUTE_MASTER_VOLUME, GET, 4)
        check(s == OK and len(payload) == 4, "GET ROUTE.MASTER_VOLUME")
        orig = struct.unpack("<f", payload)[0]
        a = -20.0 if orig > -19 else -10.0
        b = a - 3.0
        local_flags()   # drain

        # Remote write: read back, the local state hears it, the peer's own
        # notification carries its session
        s, _ = await p.command(handle, ROUTE_MASTER_VOLUME, SET, payload=struct.pack("<f", a))
        check(s == OK, f"SET ROUTE.MASTER_VOLUME {a} dB: OK")
        s, payload = await p.command(handle, ROUTE_MASTER_VOLUME, GET, 4)
        check(s == OK and struct.unpack("<f", payload)[0] == a, "GET reads the SET back")
        own = param_notes(await p.notifications(0.5), handle)
        check(own and all(o >= 2 for o, _, _ in own), f"the peer's write comes back with its session as origin {[o for o, _, _ in own]}")
        f = local_flags()
        check(f & NOTIFY_STATE and not f & NOTIFY_REFRESHED, f"local UI applies the remote write (flags 0x{f:x})")

        # Local write: reaches the peer with origin 1 (the local UI), no echo refresh locally
        check(lib.dspi_set_master_volume(core, ctypes.c_float(b)), f"local SET master volume {b} dB")
        notes = param_notes(await p.notifications(0.5), handle)
        check(any(o == 1 and len(v) == 4 and struct.unpack("<f", v)[0] == b for o, _, v in notes),
              f"the peer hears the local write with origin 1 {[(o, off) for o, off, _ in notes]}")
        f = local_flags()
        check(not f & NOTIFY_STATE and not f & NOTIFY_REFRESHED, f"local UI does not re-apply its own write (flags 0x{f:x})")
        s, payload = await p.command(handle, ROUTE_MASTER_VOLUME, GET, 4)
        check(s == OK and struct.unpack("<f", payload)[0] == b, "the peer reads the local write back")

        # Whole-blob bulk and the snapshot
        s, blob = await p.command(handle, STORE_ALL_PARAMS, GET, 8192)
        total = struct.unpack_from("<H", blob, 6)[0] if len(blob) >= 8 else -1
        check(s == OK and len(blob) == total and total > 4096, f"whole-blob bulk read: {len(blob)} B, header total {total}, wire {blob[0] if blob else '?'}")
        r = await p.request("device.snapshot", handle=handle)
        check(r["t"] == "ok" and r["wire_version"] == blob[0], f"device.snapshot: wire {r.get('wire_version')}, as the blob")

        # Polls of the levels
        s, levels = await p.command(handle, MEAS_LEVELS, GET, 256)
        check(s == OK and len(levels) > 0, f"GET MEAS.LEVELS: {len(levels)} B")
        r = await p.request("poll.subscribe", handle=handle, polls=[{"slot": 1, "req": MEAS_LEVELS & 0xFF, "val": 0,
                                                                      "idx": (MEAS_LEVELS & 0xFF00) | 2, "len": len(levels), "hz": 10}])
        check(r["t"] == "ok" and r["granted"] == [{"slot": 1, "hz": 10}], "poll.subscribe: granted 10 Hz")
        polls, t0 = 0, time.monotonic()
        while polls < 5 and time.monotonic() - t0 < 3:
            m = await asyncio.wait_for(ws.recv(), 3)
            if isinstance(m, bytes):
                fr = parse(m)
                if fr[0] == "poll" and fr[1] == handle and fr[2] == 1 and len(fr[3]) == len(levels):
                    polls += 1
        check(polls == 5, f"POLL frames from the board ({polls / (time.monotonic() - t0):.1f}/s)")
        await p.request("poll.unsubscribe", handle=handle, slots=[1])

        # The peer's lock: the local UI is refused, reads included
        r = await p.request("lock.acquire", handle=handle, timeout_ms=5000)
        check(r["t"] == "ok", "lock.acquire: ok")
        check(not lib.dspi_set_master_volume(core, ctypes.c_float(a)), "local write while the peer holds the lock: refused")
        check(not lib.dspi_fetch_all(core), "local read while the peer holds the lock: refused")
        check(not lib.dspi_enter_bootloader(core), "restart into the bootloader while the peer holds the lock: refused, and says so")
        s, payload = await p.command(handle, ROUTE_MASTER_VOLUME, GET, 4)
        check(s == OK and struct.unpack("<f", payload)[0] == b, "the board kept the value (the refused write never went out)")
        r = await p.request("lock.release", handle=handle)
        check(r["t"] == "ok", "lock.release: ok")
        check(lib.dspi_set_master_volume(core, ctypes.c_float(a)), "local write after the release: OK")
        check(lib.dspi_fetch_all(core), "local read after the release: OK")

        # Put the master volume back
        s, _ = await p.command(handle, ROUTE_MASTER_VOLUME, SET, payload=struct.pack("<f", orig))
        check(s == OK, f"master volume restored to {orig} dB")
        local_flags()

        waiter = asyncio.ensure_future(close_code(ws))
        await asyncio.sleep(0.1)
        await asyncio.get_running_loop().run_in_executor(None, lambda: lib.dspi_link_set_sharing(core, False, 0))
        check(await waiter == 4003, "stop sharing closes with 4003")
    check(lib.dspi_is_connected(core) and lib.dspi_fetch_all(core), "the local UI keeps the board after sharing stops")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lib", required=True)
    ap.add_argument("--data-dir", required=True)
    ap.add_argument("--port", type=int, default=11999)
    ap.add_argument("--serve", type=int, default=0)
    ap.add_argument("--board", action="store_true", help="share the USB board instead of the fixture")
    a = ap.parse_args()

    if not a.board:
        os.environ["DSPI_LINK_FAKE_DEVICE"] = "1"
    lib = ctypes.CDLL(os.path.abspath(a.lib))
    lib.dspi_scan_devices.argtypes = [ctypes.c_void_p, ctypes.POINTER(DeviceInfo), ctypes.c_uint32]
    lib.dspi_scan_devices.restype = ctypes.c_uint32
    lib.dspi_select_device.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    lib.dspi_select_device.restype = ctypes.c_bool
    for f in ("dspi_enter_bootloader", "dspi_fetch_all", "dspi_is_connected"):
        getattr(lib, f).argtypes = [ctypes.c_void_p]
        getattr(lib, f).restype = ctypes.c_bool
    lib.dspi_set_master_volume.argtypes = [ctypes.c_void_p, ctypes.c_float]
    lib.dspi_set_master_volume.restype = ctypes.c_bool
    lib.dspi_process_notifications.argtypes = [ctypes.c_void_p, ctypes.POINTER(NotifyResult)]
    lib.dspi_link_usb_changed.argtypes = [ctypes.c_void_p]
    lib.dspi_core_new.restype = ctypes.c_void_p
    for f in ("dspi_link_init",):
        getattr(lib, f).argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p]
        getattr(lib, f).restype = ctypes.c_bool
    lib.dspi_link_set_sharing.argtypes = [ctypes.c_void_p, ctypes.c_bool, ctypes.c_uint16]
    lib.dspi_link_set_auth_mode.argtypes = [ctypes.c_void_p, ctypes.c_uint8]
    lib.dspi_link_set_auth_mode.restype = ctypes.c_bool
    for f in ("dspi_link_status_json", "dspi_link_clients_json", "dspi_link_stats_json"):
        getattr(lib, f).argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_uint32]
        getattr(lib, f).restype = ctypes.c_uint32
    lib.dspi_link_pairing_begin.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_uint32]
    lib.dspi_link_pairing_begin.restype = ctypes.c_bool
    lib.dspi_link_client_set_role.argtypes = [ctypes.c_void_p, ctypes.c_int64, ctypes.c_uint8]
    lib.dspi_link_client_set_role.restype = ctypes.c_bool
    lib.dspi_link_client_revoke.argtypes = [ctypes.c_void_p, ctypes.c_int64]
    lib.dspi_link_client_revoke.restype = ctypes.c_bool
    lib.dspi_link_set_hub_name.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    lib.dspi_link_shutdown.argtypes = [ctypes.c_void_p]
    lib.dspi_core_free.argtypes = [ctypes.c_void_p]

    core = lib.dspi_core_new()
    serial = None
    if a.board:
        found = (DeviceInfo * 8)()
        n = lib.dspi_scan_devices(core, found, 8)
        check(n >= 1, f"a DSPi on USB ({n} found)")
        if n:
            serial = bytes(found[0].serial[:found[0].serial_len]).decode()
            check(lib.dspi_select_device(core, serial.encode()) and lib.dspi_fetch_all(core), f"core opens and reads {serial}")
    check(lib.dspi_link_init(core, a.data_dir.encode(), b"1.1.7-peer"), "FFI: dspi_link_init")
    lib.dspi_link_set_hub_name(core, b"Link Peer Test")
    check(lib.dspi_link_set_auth_mode(core, 1), "FFI: require pairing")
    rc = lib.dspi_link_set_sharing(core, True, a.port)
    check(rc == 0, f"FFI: sharing on port {a.port} (rc {rc})")
    if a.board:
        lib.dspi_link_usb_changed(core)
    if rc == 0 and a.board and serial:
        asyncio.run(run_board(lib, core, a.port, serial))
    elif rc == 0 and not a.board:
        asyncio.run(run(lib, core, a.port))
    if a.serve:
        lib.dspi_link_set_sharing(core, True, a.port)
        buf = ctypes.create_string_buffer(65536)
        time.sleep(2)
        lib.dspi_link_status_json(core, buf, len(buf))
        print("SERVING", buf.value.decode(), flush=True)
        time.sleep(a.serve)
    lib.dspi_link_shutdown(core)
    lib.dspi_core_free(core)
    print(f"{'ALL PASSED' if not FAILURES else str(len(FAILURES)) + ' FAILED'}", flush=True)
    sys.exit(1 if FAILURES else 0)


if __name__ == "__main__":
    main()

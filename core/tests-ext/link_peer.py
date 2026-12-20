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
"""

import argparse
import asyncio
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


def check(cond, what):
    print(("PASS " if cond else "FAIL ") + what, flush=True)
    if not cond:
        FAILURES.append(what)


# ── Frames (spec 4) ──

GET, SET = 1, 0
OK, DENIED, LOCKED = 0x00, 0x81, 0x85
SYS_PLATFORM, SYS_DEVICE_NAME = 0x0120, 0x0124
STORE_ALL_PARAMS, MEAS_LEVELS = 0x0240, 0x0910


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
        return ("notify",)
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
        check(s == OK and payload == bytes.fromhex("01011609010605"), "GET SYS.PLATFORM: fixture bytes")
        name = b"Peer Test".ljust(32, b"\0")
        s, _ = await p.command(handle, SYS_DEVICE_NAME, SET, payload=name)
        check(s == OK, "SET SYS.DEVICE_NAME: OK")
        s, payload = await p.command(handle, SYS_DEVICE_NAME, GET, 32)
        check(s == OK and payload == name, "GET SYS.DEVICE_NAME reads the SET back")
        s, blob = await p.command(handle, STORE_ALL_PARAMS, GET, 8192)
        total = struct.unpack_from("<H", blob, 6)[0] if len(blob) >= 8 else -1
        check(s == OK and len(blob) == 6136 and total == 6136, f"whole-blob bulk read: {len(blob)} B, header total {total}")
        s, payload = await p.command(handle, MEAS_LEVELS, GET, 9000)
        check(s != OK, "GET over max_payload refused")
        r = await p.request("poll.subscribe", handle=handle, polls=[{"slot": 1, "req": 0x10, "val": 0, "idx": 0x0902, "len": 41, "hz": 10}])
        check(r["t"] == "ok" and r["granted"] == [{"slot": 1, "hz": 10}], "poll.subscribe: granted 10 Hz")
        polls, t0 = 0, time.monotonic()
        while polls < 5 and time.monotonic() - t0 < 3:
            m = await asyncio.wait_for(ws.recv(), 3)
            if isinstance(m, bytes):
                f = parse(m)
                if f[0] == "poll" and f[1] == handle and f[2] == 1 and len(f[3]) == 41:
                    polls += 1
        rate = polls / (time.monotonic() - t0)
        check(polls == 5 and rate < 15, f"POLL frames arrive at ~10 Hz ({rate:.1f}/s)")
        r = await p.request("poll.unsubscribe", handle=handle, slots=[1])
        check(r["t"] == "ok", "poll.unsubscribe: ok")
        r = await p.request("device.snapshot", handle=handle)
        check(r["t"] == "ok" and r["wire_version"] == 32 and len(r["bulk_b64"]) > 8000, "device.snapshot: base64 blob, wire 32")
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


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lib", required=True)
    ap.add_argument("--data-dir", required=True)
    ap.add_argument("--port", type=int, default=11999)
    ap.add_argument("--serve", type=int, default=0)
    a = ap.parse_args()

    os.environ["DSPI_LINK_FAKE_DEVICE"] = "1"
    lib = ctypes.CDLL(os.path.abspath(a.lib))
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
    check(lib.dspi_link_init(core, a.data_dir.encode(), b"1.1.7-peer"), "FFI: dspi_link_init")
    lib.dspi_link_set_hub_name(core, b"Link Peer Test")
    check(lib.dspi_link_set_auth_mode(core, 1), "FFI: require pairing")
    rc = lib.dspi_link_set_sharing(core, True, a.port)
    check(rc == 0, f"FFI: sharing on port {a.port} (rc {rc})")
    if rc == 0:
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

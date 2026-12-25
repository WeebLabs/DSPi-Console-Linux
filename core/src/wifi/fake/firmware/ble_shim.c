/*
 * ble_shim.c: the test harness around the firmware's bt_le.c and bt_gatt.c (ours, not the firmware's).
 *
 * Stands in for ctrl_radio.c's BLE glue (the ops table, dispatch and link hooks below follow it line
 * for line) and for the HCI controller: commands succeed at once, ACL packets come from and go to
 * Rust (core/src/wifi/fake/ble.rs), which plays the central.
 */
#include <stdlib.h>
#include <string.h>

#include "bt_le.h"
#include "shim.h"

extern uint8_t rs_cw_get(uint8_t bReq, uint16_t wValue, uint16_t wIndex, uint16_t wLength,
                         const uint8_t **resp, uint16_t *len);
extern uint8_t rs_cw_set(uint8_t bReq, uint16_t wValue, uint16_t wIndex, const uint8_t *p, uint16_t n);
extern void rs_cw_get_done(void);
extern void rs_cw_discover(uint8_t *out);
extern void rs_cw_peer_active(bool on);
extern uint16_t rs_cw_notify_peek(uint8_t *out, uint16_t max);
extern void rs_cw_notify_commit(void);
extern void rs_cw_session_reset(void);
extern uint32_t rs_cw_now_us(void *ctx);
extern uint8_t rs_cw_peek(uint16_t id, uint16_t wValue, const uint8_t **resp, uint16_t *len);
extern bool rs_cw_telem_live(uint8_t section);
extern void rs_cw_name(char *out);

#define FAKE_LE_HANDLE 0x0040u

typedef struct FakeBle {
    BtHost h;
    bool req;                    /* a whole request waits in the host's msg */
    uint8_t adv[32], rsp[32];    /* advertising and scan response data as last written */
} FakeBle;

/* The device whose ctrl_wire is running; its callbacks carry no device. One per fake device thread. */
static _Thread_local FakeCw *s_cur;

static BtHost *host(void) { return s_cur && s_cur->ble ? &s_cur->ble->h : NULL; }

bool bt_host_cmd(BtHost *h, uint16_t op, const uint8_t *p, uint8_t n) {
    (void)h; (void)op; (void)p; (void)n;
    return true;
}

static uint8_t op_get(uint8_t bReq, uint16_t wValue, uint16_t wIndex, uint16_t wLength,
                      const uint8_t **resp, uint16_t *len) {
    if (wLength > CTRL_WIRE_BLE_MSG - CTRL_WIRE_REPLY_HDR) wLength = CTRL_WIRE_BLE_MSG - CTRL_WIRE_REPLY_HDR;
    return rs_cw_get(bReq, wValue, wIndex, wLength, resp, len);
}
static uint8_t *op_tx_buf(void *ctx, uint16_t *cap) {
    (void)ctx;
    return host() ? bt_le_msg_buf(host(), cap) : NULL;
}
static bool op_tx_send(void *ctx, const CtrlAddr *to, uint16_t len) {
    (void)ctx; (void)to;
    return host() && bt_le_msg_send(host(), len);
}
static uint8_t op_tx_track(void *ctx, bool mark) {
    (void)ctx;
    return host() ? bt_le_msg_track(host(), mark) : CW_TX_LOST;
}

static const CtrlWireOps BLE_OPS = {
    .get = op_get,
    .set = rs_cw_set,
    .get_done = rs_cw_get_done,
    .discover = rs_cw_discover,
    .peer_active = rs_cw_peer_active,
    .notify_peek = rs_cw_notify_peek,
    .notify_commit = rs_cw_notify_commit,
    .session_reset = rs_cw_session_reset,
    .tx_buf = op_tx_buf,
    .tx_send = op_tx_send,
    .now_us = rs_cw_now_us,
    .peek = rs_cw_peek,
    .telem_live = rs_cw_telem_live,
    .tx_track = op_tx_track,
};

const CtrlWireOps *fake_ble_enter(FakeCw *f) {
    s_cur = f;
    return f->ble ? &BLE_OPS : NULL;
}

static void le_name(char out[32]) { rs_cw_name(out); }
static bool le_addr(void *ctx, uint8_t addr[6]) {
    static const uint8_t a[6] = { 0x01, 0x02, 0x03, 0x04, 0x05, 0xC6 };
    (void)ctx;
    memcpy(addr, a, 6);
    return true;
}
static void le_link(void *ctx, bool up) {
    (void)ctx;
    if (!up) ctrl_wire_drop_xport(&s_cur->w, &BLE_OPS, true, CW_TE_LINK);
}
static void le_msg(void *ctx, uint8_t *msg, uint16_t n) {
    (void)ctx; (void)msg; (void)n;
    s_cur->ble->req = true;
}

/* Runs the LE commands the host owes; each succeeds. True when it disconnected its central. */
bool fake_ble_service(FakeCw *f, uint32_t now) {
    bool down = false;
    if (!f->ble) return false;
    s_cur = f;
    BtHost *h = &f->ble->h;
    h->now_us = now;
    if (h->le_conn) bt_le_tick(h, now);
    for (int i = 0; i < 16; i++) {
        uint8_t c[64];
        if (!bt_le_cmd(h, c, sizeof c)) break;
        uint16_t op = (uint16_t)(c[0] | c[1] << 8);
        if (op == 0x2008u) memcpy(f->ble->adv, c + 3, 32);
        if (op == 0x2009u) memcpy(f->ble->rsp, c + 3, 32);
        bt_le_cmd_done(h, op, 0);
        if (op == 0x0406u && h->le_conn) {
            bt_le_down(h);
            down = true;
        }
    }
    bt_le_sync(h);
    return down;
}

void fake_ble_config(FakeCw *f, bool on, uint32_t now) {
    s_cur = f;
    if (!f->ble) {
        if (!on) return;
        f->ble = calloc(1, sizeof *f->ble);
        if (!f->ble) return;
        BtHost *h = &f->ble->h;
        h->state = BT_HOST_READY;
        h->ops.name = le_name;
        h->ops.le_addr = le_addr;
        h->ops.le_link = le_link;
        h->ops.le_msg = le_msg;
        h->now_us = now;
        bt_le_init(h, 251, 8);
    }
    ctrl_wire_config_ble(&f->w, &BLE_OPS, on);
    bt_le_enable(&f->ble->h, on);
}

void fake_ble_rename(FakeCw *f) {
    if (f->ble) bt_le_rename(&f->ble->h);
}

/* The advertising (32 bytes, length first) and scan response data; false while not advertising. */
bool fake_ble_adv(const FakeCw *f, uint8_t *adv, uint8_t *rsp) {
    if (!f->ble || !(f->ble->h.le.adv & BT_LE_A_ON)) return false;
    memcpy(adv, f->ble->adv, 32);
    memcpy(rsp, f->ble->rsp, 32);
    return true;
}

/* A central connects: LE Connection Complete, as the controller reports it. */
bool fake_ble_connect(FakeCw *f, const uint8_t mac[6], uint32_t now) {
    if (!f->ble || !(f->ble->h.le.adv & BT_LE_A_ON)) return false;
    s_cur = f;
    uint8_t e[19] = { 0x01, 0x00, FAKE_LE_HANDLE & 0xFF, FAKE_LE_HANDLE >> 8, 0x01 };
    memcpy(e + 6, mac, 6);
    f->ble->h.now_us = now;
    f->ble->req = false;
    bt_le_meta(&f->ble->h, e, sizeof e);
    return f->ble->h.le_conn;
}

void fake_ble_down(FakeCw *f) {
    if (!f->ble || !f->ble->h.le_conn) return;
    s_cur = f;
    bt_le_down(&f->ble->h);
}

/* One ATT PDU from the central, in ACL packets of at most 251 bytes. */
void fake_ble_att(FakeCw *f, const uint8_t *d, uint16_t n, uint32_t now) {
    if (!f->ble || !f->ble->h.le_conn) return;
    s_cur = f;
    f->ble->h.now_us = now;
    uint8_t l2[4 + 600];
    if (n > 600) return;
    l2[0] = (uint8_t)n;
    l2[1] = (uint8_t)(n >> 8);
    l2[2] = 0x04;
    l2[3] = 0x00;
    memcpy(l2 + 4, d, n);
    n = (uint16_t)(n + 4);
    for (uint16_t off = 0; off < n;) {
        uint16_t k = (uint16_t)(n - off < 251 ? n - off : 251);
        uint8_t p[4 + 251];
        uint16_t hd = (uint16_t)(FAKE_LE_HANDLE | (off ? 0x1000u : 0x0000u));
        p[0] = (uint8_t)hd;
        p[1] = (uint8_t)(hd >> 8);
        p[2] = (uint8_t)k;
        p[3] = (uint8_t)(k >> 8);
        memcpy(p + 4, l2 + off, k);
        bt_le_acl(&f->ble->h, p, (uint16_t)(k + 4));
        off = (uint16_t)(off + k);
    }
}

/* ctrl_radio.c ble_dispatch() in two halves: the waiting request, then its run (or drop). */
const uint8_t *fake_ble_req(FakeCw *f, uint16_t *n) {
    if (!f->ble || !f->ble->req) return NULL;
    f->ble->req = false;
    return bt_le_req(&f->ble->h, n);
}
void fake_ble_run(FakeCw *f, void *ctx, const uint8_t *m, uint16_t n, bool drop) {
    s_cur = f;
    BtHost *h = &f->ble->h;
    if (!drop) {
        CtrlAddr from = { 0, 0, { 0 } };
        memcpy(from.mac, h->le.peer + 1, 6);
        ctrl_wire_rx(&f->w, &BLE_OPS, ctx, &from, false, m, n);
    }
    bt_le_req_done(h);
}

/* The next ATT PDU to the central (one ACL packet's worth), 0 for none. */
uint16_t fake_ble_tx(FakeCw *f, uint8_t *out, uint16_t cap) {
    if (!f->ble || !f->ble->h.le_conn) return 0;
    BtHost *h = &f->ble->h;
    uint8_t p[256];
    h->le_credits = h->le.credits_max;   /* the last packet has gone out */
    uint16_t n = bt_le_acl_tx(h, p, sizeof p);
    if (n <= 8 || n - 8 > cap) return 0;
    memcpy(out, p + 8, n - 8u);
    return (uint16_t)(n - 8u);
}

bool fake_ble_connected(const FakeCw *f) { return f->ble && f->ble->h.le_conn; }

/* bt_le.c's counters (BT_LE_N_*), 13 u16. */
void fake_ble_stats(const FakeCw *f, uint16_t *out) {
    memset(out, 0, BT_LE_N_COUNT * 2u);
    if (f->ble) memcpy(out, f->ble->h.le.n, sizeof f->ble->h.le.n);
}

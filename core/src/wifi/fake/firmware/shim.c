/*
 * shim.c: the test harness around the firmware's ctrl_wire.c (ours, not the firmware's).
 *
 * Wraps one CtrlWire with a fixed ops table whose callbacks are Rust functions (rs_cw_*), so the
 * fake device in core/src/wifi/fake runs the firmware's own framing, token check, dedupe, holder
 * rules and telemetry. Built for the test binary only (core/build.rs).
 */
#include <stdlib.h>
#include <string.h>

#include "ctrl_wire.h"

extern uint8_t rs_cw_get(uint8_t bReq, uint16_t wValue, uint16_t wIndex, uint16_t wLength,
                         const uint8_t **resp, uint16_t *len);
extern uint8_t rs_cw_set(uint8_t bReq, uint16_t wValue, uint16_t wIndex, const uint8_t *p, uint16_t n);
extern void rs_cw_get_done(void);
extern void rs_cw_discover(uint8_t *out);
extern void rs_cw_peer_active(bool on);
extern uint16_t rs_cw_notify_peek(uint8_t *out, uint16_t max);
extern void rs_cw_notify_commit(void);
extern void rs_cw_session_reset(void);
extern uint8_t *rs_cw_tx_buf(void *ctx, uint16_t *cap);
extern bool rs_cw_tx_send(void *ctx, const CtrlAddr *to, uint16_t len);
extern uint32_t rs_cw_now_us(void *ctx);
extern uint8_t rs_cw_peek(uint16_t id, uint16_t wValue, const uint8_t **resp, uint16_t *len);
extern bool rs_cw_telem_live(uint8_t section);

static const CtrlWireOps OPS = {
    .get = rs_cw_get,
    .set = rs_cw_set,
    .get_done = rs_cw_get_done,
    .discover = rs_cw_discover,
    .peer_active = rs_cw_peer_active,
    .notify_peek = rs_cw_notify_peek,
    .notify_commit = rs_cw_notify_commit,
    .session_reset = rs_cw_session_reset,
    .tx_buf = rs_cw_tx_buf,
    .tx_send = rs_cw_tx_send,
    .now_us = rs_cw_now_us,
    .peek = rs_cw_peek,
    .telem_live = rs_cw_telem_live,
};

typedef struct {
    CtrlWire w;
    /* Two token buffers: the firmware's config call sees a new token as a new pointer. */
    uint8_t token[2][CTRL_WIRE_TOKEN_LEN];
    int cur;          /* -1: no token */
} FakeCw;

FakeCw *fake_cw_new(void) {
    FakeCw *f = calloc(1, sizeof *f);
    if (!f) return NULL;
    ctrl_wire_init(&f->w);
    f->cur = -1;
    return f;
}

void fake_cw_free(FakeCw *f) { free(f); }

/* token: CTRL_WIRE_TOKEN_LEN bytes, or NULL for none provisioned. */
void fake_cw_config(FakeCw *f, bool enabled, bool open, uint16_t port, const uint8_t *token) {
    const uint8_t *ptr = NULL;
    if (token) {
        if (f->cur < 0 || memcmp(f->token[f->cur], token, CTRL_WIRE_TOKEN_LEN) != 0) {
            f->cur = f->cur == 0 ? 1 : 0;
            memcpy(f->token[f->cur], token, CTRL_WIRE_TOKEN_LEN);
        }
        ptr = f->token[f->cur];
    } else {
        f->cur = -1;
    }
    ctrl_wire_config(&f->w, &OPS, enabled, open, port, ptr);
}

void fake_cw_rx(FakeCw *f, void *ctx, uint32_t ip, uint16_t port, bool bcast, const uint8_t *d, uint16_t n) {
    CtrlAddr from;
    memset(&from, 0, sizeof from);
    from.ip = ip;
    from.port = port;
    ctrl_wire_rx(&f->w, &OPS, ctx, &from, bcast, d, n);
}

void fake_cw_poll(FakeCw *f, void *ctx) { ctrl_wire_poll(&f->w, &OPS, ctx); }

void fake_cw_drop_peer(FakeCw *f, uint8_t why) { ctrl_wire_drop_peer(&f->w, &OPS, why); }

uint8_t fake_cw_telem_set(FakeCw *f, uint32_t now, const uint8_t *p, uint16_t n) {
    return ctrl_wire_telem_set(&f->w, now, p, n);
}

void fake_cw_telem_get(const FakeCw *f, uint8_t *out) { ctrl_wire_telem_get(&f->w, out); }

uint16_t fake_cw_telem_cmd(uint8_t section) { return ctrl_wire_telem_cmd(section); }

/* The holder: 1 when held, its address, ID and name. */
bool fake_cw_holder(const FakeCw *f, uint32_t *ip, uint16_t *port, uint8_t *id, uint8_t *name) {
    if (ip) *ip = f->w.peer.ip;
    if (port) *port = f->w.peer.port;
    if (id) memcpy(id, f->w.holder_id, CTRL_WIRE_ID_LEN);
    if (name) memcpy(name, f->w.holder_name, CTRL_WIRE_NAME_LEN);
    return f->w.has_peer;
}

/* Counters, in CtrlWireStats then CtrlHolderStats order (13 + 7 u16). */
void fake_cw_stats(const FakeCw *f, uint16_t *out) {
    memcpy(out, &f->w.st, sizeof f->w.st);
    memcpy(out + sizeof f->w.st / 2, &f->w.hst, sizeof f->w.hst);
}

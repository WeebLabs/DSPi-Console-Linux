/* shim.h: shared by shim.c and ble_shim.c (ours, not the firmware's). */
#ifndef DSPI_FAKE_SHIM_H
#define DSPI_FAKE_SHIM_H

#include "ctrl_wire.h"

struct FakeBle;

typedef struct {
    CtrlWire w;
    /* Two token buffers: the firmware's config call sees a new token as a new pointer. */
    uint8_t token[2][CTRL_WIRE_TOKEN_LEN];
    int cur;               /* -1: no token */
    struct FakeBle *ble;   /* the LE host, NULL until BLE is first switched on */
} FakeCw;

/* The BLE ops for a call into ctrl_wire on f, NULL while f has no LE host. */
const CtrlWireOps *fake_ble_enter(FakeCw *f);

#endif

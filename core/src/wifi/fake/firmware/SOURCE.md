# Vendored firmware sources (test only)

`ctrl_wire.{c,h}`, `radio_ram.h`, and for the BLE link `bt_le.{c,h}`,
`bt_gatt.{c,h}`, `bt_host.h`, `wl_share.h` and `radio_name.h` are copied
unchanged from the
DSPi firmware repository (`WeebLabs/DSPi`), tag `v1.1.7-beta4`, commit
`309cfdc`, directory `firmware/DSPi/radio/`.

They are compiled by `core/build.rs` (with the `cc` crate) into a static
library that only the unit tests link: the Wi-Fi tests talk to the firmware's
own UDP control state machine (token, rate limiter, SET dedupe, DISCOVER,
HELLO, the one network controller and telemetry push) through the fake device
in `core/src/wifi/fake/`. Nothing here is part of the shipped application.

The BLE half (advertising data, ATT server, message fragments, the 30 s idle
drop) runs the same way: `core/src/wifi/fake/ble.rs` is its controller and
central.

`shim.c`, `ble_shim.c` and `shim.h` are ours. They give Rust an opaque `CtrlWire` and a fixed operations
table that calls back into Rust, so the struct layout never has to be mirrored.

When the firmware's `ctrl_wire.{h,c}` change, copy them again and run
`cargo test wifi`.

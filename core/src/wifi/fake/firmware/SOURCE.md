# Vendored firmware sources (test only)

`ctrl_wire.c`, `ctrl_wire.h` and `radio_ram.h` are copied unchanged from the
DSPi firmware repository (`WeebLabs/DSPi`), tag `v1.1.7-beta3`, commit
`d66f9be`, directory `firmware/DSPi/radio/`.

They are compiled by `core/build.rs` (with the `cc` crate) into a static
library that only the unit tests link: the Wi-Fi tests talk to the firmware's
own UDP control state machine (token, rate limiter, SET dedupe, DISCOVER,
HELLO, the one network controller and telemetry push) through the fake device
in `core/src/wifi/fake/`. Nothing here is part of the shipped application.

`shim.c` is ours: it gives Rust an opaque `CtrlWire` and a fixed operations
table that calls back into Rust, so the struct layout never has to be mirrored.

When the firmware's `ctrl_wire.{h,c}` change, copy them again and run
`cargo test wifi`.

# Vendor protocol registry

Verbatim copies of the firmware's `Documentation/protocol/` files
(`WeebLabs/DSPi`, tag `v1.1.7-beta3`, commit `d66f9be`; identical to the
macOS Console's `Protocol/`):

- `dspi_commands.json`: every page and command of the paged protocol.
  `core/build.rs` generates the `vc::PAGE::NAME` constants
  (`core/src/registry.rs`) from it at build time.
- `legacy_map.json`: each 1.1.6 opcode's 1.1.7 replacement and the result
  code to old status byte families (used by `transport::LegacyStatusFamily`).

A release that bundles new firmware replaces both files with the copies from
that firmware tag. Never edit them by hand; `registry::tests` checks the
generated table against the file.

# Vendored DSPi Link

Copied from https://github.com/WeebLabs/DSPi-Link: `spec/`, `policy/`,
`fixtures/` and `LICENSE` (MIT), unmodified.

- Commit: `2f3b7af` (2026-12-24, protocol spec following firmware `61fb265`,
  wire V42), the commit the macOS Console's `release/v1.1.7` (eab86e7) follows.
  Its registry copy differs from `core/protocol/` only in the text of
  `RADIO.BLE_STATUS`.

Used by the core's `link` module (`core/src/link/`):

- `policy/commands.json` is embedded with `include_str!` as the hub's command
  authorization table (spec 6.3, 9.3), keyed by paged command ID and
  direction. Its `spec_version` is reported by `Policy::spec_version`.
- `policy/firmware/dspi_commands.json` (the firmware's command registry) is
  read by the tests (`core/src/link/policy.rs`) to check the policy table
  covers every command.
- `fixtures/` drive the codec tests (`core/src/link/fixture_tests.rs`): every frame
  decodes to what `frames.json` says and encodes back byte for byte, every
  message decodes and re-encodes to the same JSON, and the device captures go
  through the hub's decoders.

Do not edit these files here. Change them upstream, then copy them again and
update the commit above.

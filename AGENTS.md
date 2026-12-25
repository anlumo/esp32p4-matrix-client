# Matrix client for the Waveshare ESP32-P4-WIFI6-Touch-LCD-7

Rust firmware: WiFi setup on the screen, Matrix chat with end-to-end encryption, and calls
compatible with Element Call / Element X (MatrixRTC through LiveKit). UI in Slint.

## Never
- The user's own Matrix login, keys and chats are on the display, in the flash partition
  `store`. Do not read, erase or write it, and do not use that account for tests. Test
  builds (feature `remote`) use `store_test`.
- Do not write the bootloader (0x2000), do not flash the ESP32-C6, do not switch on flash
  encryption or burn eFuses.
- Do not print or commit anything from `testserver/data`, WiFi passwords or tokens.
- Do not push. Do not merge into `main` from a worktree.

## The display
There is one, on `/dev/ttyACM0`, and several worktrees.
- Reserve it before every use: `tools/board.sh take 30 "what for"`. Release it as soon as
  you do not need it: `tools/board.sh release` puts the user's firmware back.
- Flash only with `tools/flash.sh --features remote`. The build without `remote` is the
  user's firmware; only the main checkout may install it.
- Opening the serial port restarts the board. Keep one recorder running for a whole test.
- NVS (WiFi login, brightness, volumes) is shared with the user's firmware. Put changed
  values back.
- The board gets its address by DHCP; it is in the console log. Its radio is 2.4 GHz only.

## Layout
- `src/`: firmware. `src/board/` has the drivers.
- `crates/core`: logic without hardware or network. `crates/client`: Matrix client, with
  HTTP and flash behind traits. `crates/app`: connects client and screens. `crates/ui`:
  Slint. `crates/sim`: the same screens on the PC, and tests through them.
- `testserver/`: Synapse, LiveKit, lk-jwt-service and Element Web in Docker. It is shared:
  `up.sh` changes it for everybody. Usually it runs with `HOST_IP=10.200.0.1`, which works
  in every WiFi, but only for programs on this computer, not for the display.
- `vendor/`: patched crates. The `[patch.crates-io]` sections in `Cargo.toml` and
  `crates/Cargo.toml` must match.

## Build and test
- Firmware: `. ~/esp/esp-idf-6.0.2/export.sh`, then `cargo build --release --features remote`.
  Always `--release`; debug builds are far too slow on the board.
- On the PC, from `crates/`:
  - `cargo test -q --workspace`
  - `cargo test -q -p p4m-client --features pc --test synapse -- --ignored` (test server)
  - `cargo test -q -p p4m-sim --test live --test trust -- --ignored` (test server)
- Run the tests before a commit, not after it.
- Other builds may run at the same time: `export CARGO_BUILD_JOBS=8`.

## Code
- It has to run on the ESP32-P4 (RISC-V, 32 bit): no aws-lc or ring, no `AtomicU64`, big
  buffers and deep stacks in PSRAM. Matrix tasks need 256 KB of stack.
- Text on screens is German. Code, comments and commits are English.
- Comments are short and say why.
- "Verified" means it ran. Say separately what was only built or not tested.

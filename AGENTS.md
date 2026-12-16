# Repository Guidelines

## Project Structure

MultiDat uses independent Rust crates. Run Cargo inside each crate so it picks up the local toolchain and target configuration.

- `firmware/esp32/src/` contains the BSD-style kernel in `kern/` and the board shell in `sh/`.
- `abi/` defines the shared syscall table. `userland/mdat-rt/` wraps it for programs such as `userland/hello/` and `userland/clock/`.
- `rcc/src/` contains the C compiler, runtime, and Xtensa emulator.
- `host/mdat/` provides the CLI and serial library. `host/mdat-studio/` contains the GTK4 GUI and bundled C examples in `src/examples/`.

## Build and Run

Run these commands from the repository root.

| Command | Purpose |
| --- | --- |
| `(cd host/mdat && cargo build --release)` | Build the host CLI. |
| `(cd rcc && cargo build)` | Check the default `no_std` compiler build. |
| `(cd firmware/esp32 && . ~/export-esp.sh && cargo build --release)` | Build firmware with the Xtensa toolchain installed by `espup`. |
| `host/mdat/target/release/mdat run userland/hello Мир` | Build, upload, and run the example on a connected ESP32 running MultiDat. |

For Studio, run `host/mdat-studio/setup-gtk.sh` once, then `host/mdat-studio/build.sh && host/mdat-studio/target/release/mdat-studio`.

## Coding Style and ABI

Use four spaces, `snake_case` for functions and modules, `UpperCamelCase` for types, and `SCREAMING_SNAKE_CASE` for constants. Keep comments, project documentation, and user-facing messages in Russian. Firmware Clippy settings specify a 1,024-byte stack threshold.

Append fields to `SysTable` in `abi/src/lib.rs` to preserve existing offsets. Increment `ABI_VERSION` for incompatible changes.

## Testing

Run RCC regressions in the host emulator without a board.

```sh
(cd rcc && cargo run --features std --example rcch -- test tests/c)
```

Add cases under `rcc/tests/c/` as `NN_name.c` with optional `NN_name.in` for stdin. Review and commit the expected `NN_name.out`. The runner creates missing expectations automatically and writes mismatches to `.got`. After RCC changes, also build RCC and firmware because the emulator and kernel share the runtime.

## Commits and Pull Requests

Recent commits use short Russian subjects naming the affected component or release. Follow that pattern where practical.

In pull requests, summarize the behavior change, link relevant issues, and list checks run. Distinguish emulator results from ESP32 tests. Include screenshots for visible Studio changes.

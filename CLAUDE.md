# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

MultiDat — UNIX-like firmware for microcontrollers (ESP32 now, RP Pico 2 W later) plus host tools, all in Rust. Kernel design follows 4.4BSD → FreeBSD/NetBSD (`struct proc`, `sched_4bsd`, `tsleep`/`wakeup`, SYSINIT, sysctl, rctl). Docs, comments and user-facing strings are in Russian — keep it that way.

## Layout: separate crates, no workspace

There is no top-level Cargo workspace. Each crate is built from its own directory with its own `Cargo.lock`, `target/` and often its own `rust-toolchain.toml`:

| Crate | Toolchain | Notes |
|---|---|---|
| `abi/` (mdat-abi) | any | `no_std`; `SysTable` shared by kernel and userland. Field order is ABI — only append; bump `ABI_VERSION` on incompatible change |
| `rcc/` | stable | on-board C compiler; `no_std` by default, `std` feature enables `rcc::emu` and the `rcch` example |
| `firmware/esp32/` | `esp` (espup, Xtensa) | kernel; target `xtensa-esp32-none-elf`, `build-std = core` |
| `userland/mdat-rt`, `hello`, `clock` | `esp` | user programs; built by `mdat`, not directly |
| `host/mdat/` | stable | CLI + library (`mdat::board`, `compile`, `image`) |
| `host/mdat-studio/` | pinned 1.100.1 (needs ≥1.92 for gtk4-rs 0.11) | GTK4/libadwaita/GtkSourceView 5 GUI |

On this Intel Mac the latest espup toolchain is 1.90 (`espup install --toolchain-version 1.90.0.0`). Firmware builds need `. ~/export-esp.sh` first; `mdat` reads `~/export-esp.sh` itself when invoking cargo.

## Commands

```sh
# RCC (fast host-side loop — no board needed)
cd rcc
cargo run --features std --example rcch -- test tests/c     # regression tests: tests/c/*.c vs *.out (*.in = stdin)
cargo run --features std --example rcch -- run prog.c [args] # run in Xtensa emulator (6 KB stack, 24 KB heap, leak/double-free checks)
cargo run --features std --example rcch -- dis prog.c        # disassemble (needs XTENSA_OBJDUMP)
cargo build                                                  # verify no_std build still compiles

# Kernel
(cd firmware/esp32 && . ~/export-esp.sh && cargo build --release)

# Host CLI
(cd host/mdat && cargo build --release)
host/mdat/target/release/mdat flash                 # flash kernel via espflash
host/mdat/target/release/mdat run userland/hello Мир
host/mdat/target/release/mdat cc rcc/tests/c/05_string.c
host/mdat/target/release/mdat console               # board sh, exit Ctrl-]

# Studio (GTK lives in ~/.local/mdat-gtk via micromamba, not Homebrew)
host/mdat-studio/setup-gtk.sh                       # once
host/mdat-studio/build.sh && host/mdat-studio/target/release/mdat-studio [file.c]
```

To add an RCC test: drop `NN_name.c` (+ optional `.in`) into `rcc/tests/c/` and commit the expected `.out`.

## Architecture

**Programs are linked at install time, not relocated.** The kernel has 4 fixed slots (16 KB IRAM + 8 KB DRAM each). `mdat build/run` asks the board for a free slot's addresses, writes a linker script into `<prog>/target/slotN/`, and passes the slot bases via `RUSTFLAGS --defsym` (so cargo relinks when slot addresses change after a kernel update). The image (code, data, bss size, entry) is sent over USB-Serial with CRC-32.

**Syscalls are a function-pointer table, not traps.** `_start(sys: &SysTable, args, len)` receives `mdat_abi::SysTable`; `userland/mdat-rt` is the crt0 + thin libc on top of it.

**RCC runs on the board.** `rcc` is a heap-free single-pass compiler (`lex.rs` → `cg.rs` parses and emits Xtensa directly into a `CodeSink`, ~18 KB `Workspace`). Expressions use a register stack a2..a7 with the windowed ABI (`entry`/`retw`, `call8`). Compiled code calls runtime helpers through a table (`rcc::abi`, `RT_COUNT`); `rcc::rt` implements them generically over `Env`, so the **same runtime** runs in the kernel (`firmware/esp32/src/kern/rcc_rt.rs`, `rcc_drv.rs`) and in the host emulator (`rcc::emu`, used by `rcch` and Studio). Changes to `rcc` affect firmware, `mdat` and Studio at once — run the regression tests and build firmware after touching it. Runtime errors (bounds, div0, stack overflow via sp check in each prologue) must kill only the process, with a line number.

**Kernel** (`firmware/esp32/src/kern/`): preemptive via CCOMPARE0 (hz=200, quantum hz/10); context switch by swapping the xtensa-lx-rt interrupt frame (`machdep.rs`). Hard limits in `param.rs` (maxproc 9, 6×6 KB stacks with canaries, 32 KB process heap, 12 KB tmpfs). Everything is in RAM — no MPU protection, no persistent FS. `src/sh/` is the system shell (pid 2).

**Host ↔ board protocol** is line-based over the sh console (`host/mdat/src/board.rs`). `mdat-studio` reuses it: `worker.rs` is the sole owner of the serial port (commands `Cmd` via mpsc, events `Ev` via async-channel to the GTK loop); `ui.rs` holds all UI logic, runs the emulator in its own thread and flushes output every 30 ms.

## Hardware quirks

- On port open macOS raises DTR and RTS; `mdat` must drop RTS first, then DTR, or the DevKit auto-reset circuit reboots the ESP32.
- Enabling Wi-Fi through the current USB hub causes brownout — needs a direct cable or powered hub.

## Checking the GUI without a screen

`MDAT_STUDIO_SNAPSHOT=out.png` renders the window to PNG via GSK and exits; `MDAT_STUDIO_SCRIPT` runs `|`-separated steps first (`page:editor|console|board`, `example:N`, `text:…`, `run-emu`, `run-board`, `stop`, `ctrl-c`, `connect`, `console:cmd`, `input:line`, `wait:ms`, `shot:file.png`). See `host/mdat-studio/README.md`.

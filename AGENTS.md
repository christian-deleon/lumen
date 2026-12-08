# Agent Guidelines for Lumen

Lumen runs **in-process inside an interactive `bash` PID** via `enable -f`. Every constraint below prevents crashing or corrupting a live user shell. User-facing behavior and usage live in [README.md](README.md).

## Hard invariants

1. **Never unwind across FFI.** Every `extern "C"` function in `src/ffi.rs` (`lumen_builtin`, `rl_redisplay_function`, `rl_completion_display_matches_hook`, and every Readline key callback) MUST wrap its body in `std::panic::catch_unwind`. On panic, fall back to Readline's stock function or return `1` cleanly.
2. **Never link `libreadline` (`-lreadline`).** Debian/Ubuntu and Amazon Linux 2023 statically bundle Readline inside `/bin/bash` with no `libreadline.so` on disk, while Arch and Homebrew link `libreadline` dynamically. Resolve all Bash and Readline symbols at runtime via `libc::dlsym(libc::RTLD_DEFAULT, ...)`. If any required symbol is missing, `lumen init` must fail open and leave stock Bash untouched.
3. **Never touch `rl_startup_hook`.** Bash owns `rl_startup_hook` internally (`bash_readline_startup_hook`). Install `rl_redisplay_function` and `rl_completion_display_matches_hook` directly after ensuring Readline is initialized.
4. **Zero terminal queries.** Never emit `DA1`, `DA2`, `CPR` (`\e[6n`), OSC color queries, or tmux DCS passthrough sequences. Synchronized output (`\e[?2026h` / `\e[?2026l`) is allowed because it elicits no reply.
5. **Ghost text must never wrap or scroll.** Cap rendered ghost text at `screen_width - 1 - end_col` columns on `rl_end`'s row and erase with `\e[K`. Never let unaccepted ghost text advance the physical row count beyond Readline's `_rl_vis_botlin`, and clear ghost text in the `Enter` wrapper before `rl_newline` calls `rl_crlf()`.
6. **Confine `unsafe` to `src/ffi.rs`.** Crate-level `unsafe_code = "deny"` stays on; only `src/ffi.rs` carries `#![allow(unsafe_code)]`. Pure logic (`highlight`, `suggest`, `edit`, `render`, `history`) must remain 100% safe Rust and unit-testable without a Bash host process.
7. **Release binary compatibility.** Linux release artifacts must build against a glibc `2.28` baseline (`cargo-zigbuild` targeting `*-unknown-linux-gnu.2.28`) so one prebuilt `lumen-bash.so` loads on Ubuntu 22.04+, AL2023, Debian 12+, and Arch. Both Linux and macOS archives package the shared object as `lumen-bash.so`.

## Verification gate (mandatory before commit)

```bash
just check
```

Runs `cargo fmt --all --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo nextest run --all-features`, and `cargo test --doc`. Follow strict red/green TDD for all pure logic modules.

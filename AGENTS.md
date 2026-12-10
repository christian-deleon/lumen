# Agent Guidelines for Lumos

Lumos runs **in-process inside an interactive `bash` PID** via `enable -f`. Every constraint below prevents crashing or corrupting a live user shell. User-facing behavior and usage live in [README.md](README.md).

## Hard invariants

1. **Never unwind across FFI.** Every `extern "C"` function under `src/ffi/` (`lumos_builtin`, `rl_redisplay_function`, `rl_completion_display_matches_hook`, and every Readline key callback) MUST wrap its body in `std::panic::catch_unwind`. On panic, fall back to Readline's stock function or return `1` cleanly.
2. **Never link `libreadline` (`-lreadline`).** Debian/Ubuntu and Amazon Linux 2023 statically bundle Readline inside `/bin/bash` with no `libreadline.so` on disk, while Arch and Homebrew link `libreadline` dynamically. Resolve all Bash and Readline symbols at runtime via `libc::dlsym(libc::RTLD_DEFAULT, ...)`. If any required symbol is missing, `lumos init` must fail open and leave stock Bash untouched.
3. **Never touch `rl_startup_hook`.** Bash owns `rl_startup_hook` internally (`bash_readline_startup_hook`). Install `rl_redisplay_function` and `rl_completion_display_matches_hook` directly after ensuring Readline is initialized.
4. **Zero terminal queries.** Never emit `DA1`, `DA2`, `CPR` (`\e[6n`), OSC color queries, or tmux DCS passthrough sequences. Synchronized output (`\e[?2026h` / `\e[?2026l`) is allowed because it elicits no reply.
5. **Ghost text must never wrap or scroll.** Cap rendered ghost text at `screen_width - 1 - end_col` columns on `rl_end`'s row and erase with `\e[K`. Never let unaccepted ghost text advance the physical row count beyond Readline's `_rl_vis_botlin`, and clear ghost text in the `Enter` wrapper before `rl_newline` calls `rl_crlf()`.
6. **Display-only previews must never populate `last_ghost`.** Alias-expansion previews (`→ <expansion>`) run before `suggest_ghost` when the cursor is at EOL on an exact expandable alias (so `$PATH` prefix matches do not hide them), and must leave `last_ghost` empty so Right Arrow / End / `Ctrl+E` never insert preview text into `rl_line_buffer`.
7. **Enter-time expansion ordering.** In `on_accept_line`, run `expand_line` and replace `rl_line_buffer` _before_ the final ghost-cleared redisplay and `rl_newline` so the expanded command is what repaints, runs, and gets recorded in Bash history and frecency stats. Suppress the alias reminder whenever an alias was expanded.
8. **Bash owns `SIGCHLD` and Readline's completion state.** Spawning interactive child processes (such as `fzf` in the Tab completion hook) must handle `ECHILD` from `wait` because Bash's `SIGCHLD` handler can reap children first. Reset `rl_last_func` before invoking `rl_complete` so Readline treats each Tab press as a fresh completion.
9. **Config reload precedence.** `config.toml` (`~/.config/lumos/config.toml`, overridden by `LUMOS_CONFIG`) auto-reloads on mtime change and via `lumos reload`; `LUMOS_*` environment variables always take precedence over file values.
10. **Confine `unsafe` to `src/ffi/`.** Crate-level `unsafe_code = "deny"` stays on; only the FFI boundary submodules under `src/ffi/` carry `#[allow(unsafe_code)]`, while safe orchestration submodules (`commands`, `help_probe`, `state`) and all pure logic modules (`config`, `db`, `edit`, `expand`, `fuzzy`, `highlight`, `history`, `picker`, `render`, `stats`, `subcommands`, `suggest`, `tree`) remain 100% safe Rust and unit-testable without a Bash host process.
11. **Release binary compatibility.** Linux release artifacts must build against a glibc `2.28` baseline (`cargo-zigbuild` targeting `*-unknown-linux-gnu.2.28`) so one prebuilt `lumos.so` loads on Ubuntu 22.04+, AL2023, Debian 12+, and Arch. Both Linux and macOS archives package the shared object as `lumos.so`, statically bundle SQLite with hidden symbol visibility (zero dynamic `libsqlite3` link and zero exported `sqlite3_*` symbols), and keep keystroke rendering strictly off the SQLite path.
12. **Native-first — never wrap external interactive tools.** Do not shell out to or wrap external tools (such as `fzf`) for fuzzy finding, pickers, or interactive UI when Lumos can implement them natively in Rust. In-process native implementations eliminate subprocess overhead and external dependencies, share Lumos's fuzzy scorer and syntax highlighter, and give full control over look, feel, and live state.
13. **Public repo hygiene.** Never reference personal machines, private dotfiles, employers, or environment-specific paths in code, comments, tests, docs, or commit messages. Keep all examples and fixtures strictly generic.

## Verification, local install & releases

```bash
just check                    # Mandatory before commit: fmt, Prettier, shellcheck, clippy (-D warnings), nextest, doctests
just install-local            # Builds release .so and installs ~/.local/lib/lumos/lumos.so + ~/.local/share/lumos/lumos.bash
just release-prep <patch|minor|major|X.Y.Z>  # Bumps Cargo.toml, Cargo.lock & README.md, runs check & commits for a release PR
just release-tag [ref]                       # Creates signed vX.Y.Z tag on ref (default: origin/main) after PR merge
```

Follow strict red/green TDD for all pure logic modules. Because `lumos.so` is loaded in-process via `enable -f`, already-open shells keep the previous build until `exec bash` or a new terminal is opened.

# AGENTS.md — lumos

Lumos is a native Bash 5+ line-editor plugin loaded **in-process inside an interactive `bash` PID** via `enable -f` (Linux release baseline: glibc `2.28`). Every rule below prevents crashing, stalling, or corrupting a live user shell.

## Verify & build

```bash
just test <filter>    # Fast targeted nextest run during development
just check            # Run before claiming done / committing: fmt, Prettier, shellcheck, clippy (-D warnings), nextest, doctests
just install-local    # Build release lumos.so + loader into ~/.local/ (open shells keep the old .so in memory until `exec bash`)
```

## Architecture & design rules

- **Modularize into shared primitives — never layer wrappers.** When a new capability needs behavior similar to an existing feature, extract and generalize the shared mechanism into a reusable module instead of wrapping, piggybacking on, or special-casing feature-specific code. Reuse `src/shell/` for all Bash scanning, quoting, pipeline segmentation, `FOO=1 sudo ...` env/wrapper skipping, one-hop alias resolution, and subcommand-slot detection—never write ad-hoc `split_whitespace()` tokenizers.
- **Thin FFI adapter, pure-Rust functional core.** Keep `src/ffi/` strictly to Readline/TTY/process I/O and runtime cache orchestration; put all parsing, scoring, ranking, state machines, formatting, and frame composition in deterministic, Bash-independent modules under `src/` so they are unit-testable without a PTY. Crate-level `unsafe_code = "deny"` stays on (`Cargo.toml`); only FFI boundary submodules under `src/ffi/` may carry `#[allow(unsafe_code)]`, while `src/ffi/{commands,help_probe,state}.rs` and all non-FFI modules remain 100% safe Rust.
- **In-memory hot path; sync-ready SQLite source of truth.** Typing callbacks and `on_redisplay` run synchronously on every keystroke: never query SQLite, never spawn synchronous subprocesses, use `try_lock_state` under contention, and skip slow cross-mount filesystem `stat`s (FUSE/NFS/WSL `/mnt`). Treat `lumos.db` as the authoritative event store and in-memory structures strictly as disposable caches refreshed at prompt boundaries (`PRAGMA data_version`). Model persisted data as provenance-tagged, idempotently mergeable events (`host`, `session_id`, timestamps, scopes) rather than machine-local row IDs or lossy in-place counters so future multi-machine sync (direct peer-to-peer mesh or decentralized backend) can merge out-of-order records and materialize derived aggregates deterministically.
- **Dynamic discovery over hardcoded CLI catalogs.** Derive external command structure dynamically from `$PATH`, `--help` caches, local `justfile`/`Makefile` targets, aliases, and history/frecency—never maintain static allowlists or hardcoded subcommand tables for third-party CLIs.
- **Augment GNU Readline — never replace it.** Coexist with `inputrc`, Emacs/Vi modes, custom prompts, bracketed paste, and `bash-completion`, and fail open to stock Bash when symbols, files, or config are missing or malformed. Gate custom hooks and key callbacks on primary prompts (`is_attached()` and `is_primary_prompt()`) so `read -e`, heredocs, `PS2`, and Readline search/vi-motion states behave like stock Bash.
- **Explicit user agency.** Keep background execution of `$PATH` binaries opt-in (`features.auto_probe = false`, restricted to owned, non-world-writable, compiled `$PATH` binaries—never relative scripts or WSL GUI `.exe` binaries). Heuristic features (typo fixes, inline fuzzy replacements) require an explicit accept keystroke (`Alt+X`, `Right Arrow`) and must never silently rewrite or auto-execute on `Enter`; only deterministic user-configured expansions (aliases, `...` dot-paths, abbreviations) run on `Enter`.
- **Native-first & minimal crate footprint.** Implement pickers, fuzzy scoring, highlighting, and TUI rendering natively in Rust—never wrap external interactive tools (such as `fzf`), and avoid heavy crate dependencies (async runtimes, TUI frameworks, regex engines) so `lumos.so` stays small, self-contained, and instant to load.
- **Forward-compatible, private, sanitized state.** Auto-migrate `lumos.db` schemas forward in place (`PRAGMA user_version`) under WAL + `busy_timeout`, enforce `0600`/symlink-safe/UID-checked writes (`should_persist_state`), scrub literal secrets (`contains_secret`) before persistence or suggestion, sanitize terminal control/bidi sequences (`sanitize_for_terminal`) on untrusted text, and shell-quote completed paths.

## Hard invariants

- **Never unwind across FFI.** Wrap every `extern "C"` function under `src/ffi/` (`lumos_builtin`, `lumos_builtin_unload`, `rl_redisplay_function`, `rl_completion_display_matches_hook`, and every Readline key callback) in `std::panic::catch_unwind`, falling back to Readline's stock function or returning `1`.
- **Never link `libreadline` (`-lreadline`).** Resolve all Bash and Readline symbols at runtime via `libc::dlsym(libc::RTLD_DEFAULT, ...)` so one binary works whether Readline is statically bundled inside `/bin/bash` (Debian/Ubuntu, AL2023) or dynamically linked (Arch, Homebrew).
- **Never touch `rl_startup_hook`.** Bash owns `rl_startup_hook` internally (`bash_readline_startup_hook`). Install `rl_redisplay_function` and `rl_completion_display_matches_hook` directly after ensuring Readline is initialized.
- **Zero terminal queries.** Never emit `DA1`, `DA2`, `CPR` (`\e[6n`), OSC color queries, or tmux DCS passthrough sequences. Synchronized output (`\e[?2026h` / `\e[?2026l`) is allowed because it elicits no reply.
- **Ghost text must never wrap or scroll.** Cap rendered ghost text at `screen_width - 1 - end_col` columns on `rl_end`'s row with `\e[K`, never advance past Readline's `_rl_vis_botlin`, and clear ghost text in `on_accept_line` before `rl_newline` calls `rl_crlf()`.
- **Display-only previews must never populate `last_ghost` or `fuzzy_matches`.** Alias-expansion (`→ <expansion>`, evaluated before `suggest_ghost` at EOL) and inline typo-fix (`→ <fix>`) previews must leave `last_ghost` and `fuzzy_matches` empty so `Right Arrow` / `End` / `Ctrl+F` never insert preview text into `rl_line_buffer`.
- **Enter-time expansion ordering.** In `on_accept_line`, run `expand_line` and replace `rl_line_buffer` _before_ the final ghost-cleared redisplay and `rl_newline` so the expanded command repaints, runs, and records into history and stats; suppress the alias reminder whenever an alias expanded.
- **Bash owns `SIGCHLD` and Readline completion state.** Waiting on child processes spawned by Lumos (such as `--help` probes) must tolerate `ECHILD` because Bash's `SIGCHLD` handler can reap them first. Reset `rl_last_func` before invoking `rl_complete` so Readline treats each `Tab` press as a fresh completion.
- **Release binary ABI & symbol hiding.** Build Linux release artifacts against glibc `2.28` (`cargo-zigbuild` targeting `*-unknown-linux-gnu.2.28`), package the shared object as `lumos.so` on both Linux and macOS, and statically bundle SQLite with hidden symbol visibility (zero dynamic `libsqlite3` link and zero exported `sqlite3_*` symbols).
- **Public repo hygiene.** Never reference personal machines, private dotfiles, employers, or environment-specific paths in code, comments, tests, fixtures, docs, or commit messages.

## Coupling & gotchas

- **Adding or changing a config option:** `config.toml` (`~/.config/lumos/config.toml`, overridden by `LUMOS_CONFIG`) auto-reloads on mtime change and `lumos reload`; `LUMOS_*` environment variables always override file values, and malformed TOML falls back to defaults. Wire every option across `LumosConfig` (`src/config.rs`), `CONFIG_SCHEMA` (`src/config/schema.rs`), its `LUMOS_*` env override, `lumos status` (for feature toggles), and `docs/configuration.md`.
- **Adding or changing a Readline keybinding:** Wire the action across `KeyAction` (`src/keybindings.rs`), `CONFIG_SCHEMA` (`src/config/schema.rs`), and `handler_for_target` (`src/ffi/keys.rs`) so `sync_readline_bindings` / `restore_all_readline_bindings` manage `emacs`, `vi-insert`, and (where non-conflicting) `vi-command` and restore saved bindings on reload/`enable -d lumos`; cover FFI/terminal behavior in `tests/bash_pty.rs`, and update `docs/configuration.md` and `README.md`.
- **Releases:** Never hand-bump versions or create git tags manually; use `just release-prep <patch|minor|major|X.Y.Z>` for the release PR and `just release-tag [ref]` after merge.

## Deeper docs (load only when relevant)

| Doc                     | Load when…                                                                                                       |
| ----------------------- | ---------------------------------------------------------------------------------------------------------------- |
| `docs/configuration.md` | Adding or changing `config.toml` keys, `LUMOS_*` environment overrides, or Omarchy/color theme behavior          |
| `SECURITY.md`           | Touching `share/lumos.bash`, state file permissions, secret scrubbing, terminal sanitization, or `--help` probes |
| `README.md`             | Changing user-facing commands, keybindings, installation paths, or default behavior                              |

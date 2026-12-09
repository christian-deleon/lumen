# Contributing to Lumen

Thanks for helping make Lumen faster, safer, and more useful across Bash environments!

## Prerequisites

- **Rust** stable toolchain (see `rust-toolchain.toml`, MSRV `1.88`)
- **Bash 5+** (`/bin/bash` on Linux; `brew install bash` on macOS for PTY tests)
- [`just`](https://github.com/casey/just) and [`cargo-nextest`](https://nexte.st/)

## Local Development Loop

```bash
just check          # fmt, clippy (-D warnings), unit + Bash PTY tests, doctests
just install-local  # build release .so and install to ~/.local/lib/lumen/ + ~/.local/share/lumen/
```

Because `lumen-bash.so` is loaded in-process via `enable -f`, already-open shells keep the previous build until you run `exec bash` or open a new terminal.

## Core Design Constraints

Lumen runs inside the user's live interactive `bash` process. Please keep these invariants intact in every PR:

1. **Never unwind across FFI.** Every `extern "C"` entry point under `src/ffi/` must wrap its body in `std::panic::catch_unwind`.
2. **Never link `libreadline`.** Resolve all Bash and Readline symbols at runtime via `dlsym(RTLD_DEFAULT, ...)` so one `.so` works on both dynamically linked (Arch/Omarchy, Homebrew) and statically bundled (Debian/Ubuntu, AL2023) Bash builds.
3. **Confine `unsafe` to `src/ffi/`.** Crate-wide `unsafe_code = "deny"` stays enabled; pure logic modules (`config`, `edit`, `expand`, `fuzzy`, `highlight`, `history`, `picker`, `render`, `stats`, `subcommands`, `suggest`, `tree`) remain 100% safe Rust and unit-testable without Bash.
4. **Zero terminal queries.** Never emit `DA1`, `DA2`, `CPR` (`\e[6n`), OSC color queries, or tmux DCS passthrough sequences.
5. **Native-first.** Do not shell out to external interactive tools (such as `fzf`) for pickers or fuzzy finding.
6. **Test-driven changes.** Include unit tests (and a `tests/bash_pty.rs` test for FFI/Readline/terminal behavior) covering bug fixes and new behavior.

## Pull Requests

- Use [Conventional Commits](https://www.conventionalcommits.org/) (`feat:`, `fix:`, `perf:`, `docs:`, `refactor:`, `chore:`).
- Keep PRs focused on a single logical change.
- Run `just check` before opening a PR (and `shellcheck install.sh share/lumen.bash` if editing shell scripts).
- For large features or behavioral changes, open a feature request issue first to align on design.

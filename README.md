# Lumen

A native Bash 5+ line-editor plugin (`enable -f`) written in Rust that brings Fish/Zsh ergonomics to stock GNU Readline—sub-0.05 ms redraws, zero external dependencies, and zero terminal probing.

Because Lumen runs in-process alongside GNU Readline instead of replacing it, your existing `inputrc`, Emacs/Vi bindings, bracketed paste, prompt, and `complete` functions keep working unchanged.

## Features

- **Ghost & fuzzy autosuggestions** — frecency-ranked inline ghost text across history, aliases, commands, dynamically discovered subcommands (`--help` tree cache + local `justfile`/`Makefile`), and paths, plus inline fuzzy replacement when no exact prefix matches.
- **Live syntax highlighting & Omarchy theme sync** — distinguishes commands, builtins, aliases, wrappers, keywords, subcommands, flags, variables, quotes, substitutions, redirects, globs, URLs, `LS_COLORS` paths, matching brackets, and syntax errors; automatically follows Omarchy's active dark/light `colors.toml` live across open terminals (with optional per-token overrides in `config.toml`).
- **Native inline fuzzy pickers** — pure-Rust, zero-subprocess pickers for `Ctrl+R` history & catalog search, multi-candidate `Tab` completion, and `Shift+Tab` live-discovered `--help` subcommand trees.
- **Alias, dot-path & abbreviation expansion** — expands aliases (with a dim inline preview), `...` dot-paths, and custom mid-line abbreviations on `Enter` or in place with `Alt+E`, plus reminders when a shorter alias exists.
- **Prefix history search & `sudo` toggle** — `↑`/`↓` filters history by the current prefix; `Alt+S` toggles a leading `sudo ` without moving your cursor.
- **Structured history store** — syncs incrementally across open shells (`~/.local/state/lumen/history.tsv`, mode `0600`), scrubs literal secrets, drops exit-`127` typos, and respects `HISTCONTROL`/`HISTIGNORE`.

## Keybindings

| Key | Action |
|---|---|
| `→` / `End` / `Ctrl+F` | Accept full ghost or fuzzy suggestion (at end of line) |
| `Alt+→` / `Ctrl+→` / `Alt+F` | Accept next word of ghost suggestion |
| `Alt+N` / `Alt+P` | Cycle inline fuzzy suggestions |
| `Ctrl+R` | Fuzzy history & catalog picker (`Ctrl+S` sort, `Ctrl+D` scope, `Ctrl+T` catalog, `Ctrl+X`/`Alt+D` delete) |
| `Tab` | Complete (opens inline fuzzy picker when multiple candidates match) |
| `Shift+Tab` | Fuzzy subcommand-tree picker for the current command |
| `↑` / `↓` | Prefix-filtered history navigation |
| `Alt+S` | Toggle leading `sudo ` |
| `Alt+E` | Expand aliases, dot-paths, and abbreviations in place |
| `Enter` | Expand and execute |

## Installation

### Quick install (prebuilt release with SHA-256 verification)

```bash
curl -fsSL https://raw.githubusercontent.com/christian-deleon/lumen/main/install.sh | bash
```

Or download the archive for your platform (`linux_x86_64`, `linux_aarch64`, `darwin_x86_64`, `darwin_aarch64`) from [GitHub Releases](https://github.com/christian-deleon/lumen/releases/latest) and extract into `~/.local/lib/lumen/` and `~/.local/share/lumen/`:

```bash
mkdir -p ~/.local/lib/lumen ~/.local/share/lumen
curl -fsSL https://github.com/christian-deleon/lumen/releases/download/v0.8.0/lumen-0.8.0-linux_x86_64.tar.gz \
  | tar -xz -C ~/.local/lib/lumen lumen-bash.so
```

Load it at the end of `~/.bashrc` (after prompt, `fzf`, and completion setup):

```bash
[[ -f "$HOME/.local/share/lumen/lumen.bash" ]] && source "$HOME/.local/share/lumen/lumen.bash"
```

> **Omarchy:** Source `lumen.bash` at the bottom of `~/.bashrc` (after `source "$OMARCHY_PATH/default/bash/rc"`). Lumen preserves Omarchy's Starship prompt, `zoxide`, `mise`, lazy `bash-completion`, and `fzf` `Ctrl+T`/`Alt+C` widgets, automatically discovers `omarchy` and other CLI subcommand trees from `--help`, and follows `omarchy theme set` (dark and light themes) live in already-open terminals.
>
> **macOS:** Apple's `/bin/bash` is Bash 3.2. Install Bash 5+ via `brew install bash` and use `/opt/homebrew/bin/bash`.

### From source

```bash
just install-local
```

## Commands & Configuration

```bash
lumen init                    # Attach Readline hooks and keybindings (idempotent)
lumen reload                  # Reload config.toml and active theme immediately
lumen status                  # Print version, config path, and active feature state
lumen doctor                  # Print Bash/Readline/TERM/theme/hook diagnostics
lumen import-history [PATH]   # Import & expand entries from HISTFILE (or PATH)
lumen dedup-history [PATH]    # Deduplicate HISTFILE (defaults to $HISTFILE or ~/.bash_history)
```

Lumen reads `~/.config/lumen/config.toml` (auto-reloaded on save) and honors `LUMEN_*` environment overrides and `NO_COLOR`. See [docs/configuration.md](docs/configuration.md) for the full schema, Omarchy theme & color palette options, and environment variable reference.

## Contributing & Security

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and contribution guidelines, and [SECURITY.md](SECURITY.md) for security reporting and history-scrubbing boundaries.

## License

MIT — see [LICENSE](LICENSE).

Lumen's source code is licensed under the MIT License, which is compatible with GNU Bash and GNU Readline (`GPL-3.0-or-later`). When loaded in-process via `enable -f`, Lumen operates compatibly with GNU Bash's license terms.

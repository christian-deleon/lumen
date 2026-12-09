# Lumen

A native Bash 5+ line-editor plugin (`enable -f`) written in Rust that brings Fish/Zsh ergonomics to stock GNU Readline—sub-0.05 ms redraws, zero external dependencies, and zero terminal probing.

Because Lumen runs in-process alongside GNU Readline instead of replacing it, your existing `inputrc`, Emacs/Vi bindings, bracketed paste, prompt, and `complete` functions keep working unchanged.

## Features

- **Ghost & fuzzy autosuggestions** — frecency-ranked inline ghost text across history, aliases, commands, subcommands (`just`/`make` + CLI catalog), and paths, plus inline fuzzy replacement when no exact prefix matches.
- **Live syntax highlighting** — distinguishes commands, builtins, aliases, wrappers, keywords, subcommands, flags, variables, quotes, substitutions, redirects, globs, URLs, `LS_COLORS` paths, matching brackets, and syntax errors with a customizable palette.
- **Native inline fuzzy pickers** — pure-Rust, zero-subprocess pickers for `Ctrl+R` history & catalog search, multi-candidate `Tab` completion, and `Shift+Tab` live-discovered `--help` subcommand trees.
- **Alias, dot-path & abbreviation expansion** — expands aliases (with a dim inline preview), `...` dot-paths, and custom mid-line abbreviations on `Enter` or in place with `Alt+E`, plus reminders when a shorter alias exists.
- **Prefix history search & `sudo` toggle** — `↑`/`↓` filters history by the current prefix; `Alt+S` toggles a leading `sudo ` without moving your cursor.
- **Structured history store** — syncs incrementally across open shells (`~/.local/state/lumen/history.tsv`), scrubs literal secrets, drops exit-`127` typos, and respects `HISTCONTROL`/`HISTIGNORE`.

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

### Prebuilt release

Download the archive for your platform (`linux_x86_64`, `linux_aarch64`, `darwin_x86_64`, `darwin_aarch64`) from [GitHub Releases](https://github.com/christian-deleon/lumen/releases/latest) and extract `lumen-bash.so` into `~/.local/bin/`:

```bash
curl -fsSL https://github.com/christian-deleon/lumen/releases/download/v0.6.2/lumen-0.6.2-linux_x86_64.tar.gz \
  | tar -xz -C ~/.local/bin lumen-bash.so
```

Load it at the end of `~/.bashrc` (after prompt and completion setup):

```bash
if [[ -n "$BASH_VERSION" && $- == *i* && -f "$HOME/.local/bin/lumen-bash.so" ]]; then
    enable -f "$HOME/.local/bin/lumen-bash.so" lumen && lumen init
fi
```

> **macOS:** Apple's `/bin/bash` is Bash 3.2. Install Bash 5+ via `brew install bash` and use `/opt/homebrew/bin/bash`.

### From source

```bash
just install-local
```

## Commands & Configuration

```bash
lumen init                    # Attach Readline hooks and keybindings (idempotent)
lumen reload                  # Reload config.toml immediately
lumen status                  # Print version, config path, and active feature state
lumen import-history [PATH]   # Import & expand entries from HISTFILE (or PATH)
lumen dedup-history [PATH]    # Deduplicate HISTFILE (defaults to $HISTFILE or ~/.bash_history)
```

Lumen reads `~/.config/lumen/config.toml` (auto-reloaded on save) and honors `LUMEN_*` environment overrides. See [docs/configuration.md](docs/configuration.md) for the full schema, color palette options, and environment variable reference.

## License

MIT

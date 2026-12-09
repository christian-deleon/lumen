# Lumn

A native Bash 5+ line-editor plugin (`enable -f`) written in Rust that brings Fish/Zsh ergonomics to stock GNU Readline—sub-0.05 ms redraws, zero external dependencies, and zero terminal probing.

Because Lumn runs in-process alongside GNU Readline instead of replacing it, your existing `inputrc`, Emacs/Vi bindings, bracketed paste, prompt, and `complete` functions keep working unchanged.

## Features

- **Ghost & fuzzy autosuggestions** — frecency-ranked inline ghost text across history, aliases, commands, dynamically discovered subcommands (`--help` tree cache + local `justfile`/`Makefile`), and paths, plus inline fuzzy replacement when no exact prefix matches.
- **Live syntax highlighting & Omarchy theme sync** — distinguishes commands, builtins, aliases, wrappers, keywords, subcommands, flags, variables, quotes, substitutions, redirects, globs, URLs, `LS_COLORS` paths, matching brackets, and syntax errors; automatically follows Omarchy's active dark/light `colors.toml` live across open terminals (with optional per-token overrides in `config.toml`).
- **Native inline fuzzy pickers** — pure-Rust, zero-subprocess pickers for `Ctrl+R` history & catalog search, multi-candidate `Tab` completion, and `Shift+Tab` live-discovered `--help` subcommand trees.
- **Alias, dot-path & abbreviation expansion** — expands aliases (with a dim inline preview), `...` dot-paths, and custom mid-line abbreviations on `Enter` or in place with `Alt+E`, plus reminders when a shorter alias exists.
- **Prefix history search & `sudo` toggle** — `↑`/`↓` filters history by the current prefix; `Alt+S` toggles a leading `sudo ` without moving your cursor.
- **Structured history store** — syncs incrementally across open shells (`~/.local/state/lumn/history.tsv`, mode `0600`), scrubs literal secrets, drops exit-`127` typos, and respects `HISTCONTROL`/`HISTIGNORE`.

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

### Quick install (Omarchy, Linux & macOS — SHA-256 verified)

```bash
curl -fsSL https://raw.githubusercontent.com/christian-deleon/lumn/main/install.sh | bash
```

Then source the loader at the end of `~/.bashrc`:

```bash
[[ -f "$HOME/.local/share/lumn/lumn.bash" ]] && source "$HOME/.local/share/lumn/lumn.bash"
```

> **Omarchy:** Place that line at the bottom of `~/.bashrc` (after `source "$OMARCHY_PATH/default/bash/rc"`). Lumn preserves Omarchy's Starship prompt, `zoxide`, `mise`, lazy `bash-completion`, and `fzf` `Ctrl+T`/`Alt+C` widgets, automatically discovers `omarchy` and other CLI subcommand trees from `--help`, and follows `omarchy theme set` (dark and light themes) live in already-open terminals.
>
> **macOS:** Apple's `/bin/bash` is Bash 3.2. Install Bash 5+ via `brew install bash` and use `/opt/homebrew/bin/bash`.

Or download a platform tarball (`linux_x86_64`, `linux_aarch64`, `darwin_x86_64`, `darwin_aarch64`) directly from [GitHub Releases](https://github.com/christian-deleon/lumn/releases/latest):

```bash
mkdir -p ~/.local/lib/lumn ~/.local/share/lumn
curl -fsSL https://github.com/christian-deleon/lumn/releases/download/v0.1.0/lumn-0.1.0-linux_x86_64.tar.gz \
  | tar -xz -C ~/.local/lib/lumn lumn.so
```

### Homebrew (macOS & Linux)

```bash
brew install christian-deleon/tap/lumn
```

Then add this line to the end of `~/.bashrc`:

```bash
[[ -f "$(brew --prefix)/share/lumn/lumn.bash" ]] && source "$(brew --prefix)/share/lumn/lumn.bash"
```

### Arch Linux & Omarchy (`PKGBUILD`)

Ready-to-build `PKGBUILD` manifests live under [`packaging/aur/`](packaging/aur/) (`lumn-bin` and `lumn-git` — AUR publication is pending Arch reopening new AUR account registration):

```bash
git clone https://github.com/christian-deleon/lumn.git
cd lumn/packaging/aur/lumn-bin && makepkg -si
# Then add to the end of ~/.bashrc:
# [[ -f /usr/share/lumn/lumn.bash ]] && source /usr/share/lumn/lumn.bash
```

### Nix (Flakes)

```bash
nix profile install github:christian-deleon/lumn
# Then add to the end of ~/.bashrc:
# [[ -f "$HOME/.nix-profile/share/lumn/lumn.bash" ]] && source "$HOME/.nix-profile/share/lumn/lumn.bash"
```

### From source

```bash
just install-local
```

## Commands & Configuration

```bash
lumn init                    # Attach Readline hooks and keybindings (idempotent)
lumn reload                  # Reload config.toml and active theme immediately
lumn status                  # Print version, config path, and active feature state
lumn doctor                  # Print Bash/Readline/TERM/theme/hook diagnostics
lumn import-history [PATH]   # Import & expand entries from HISTFILE (or PATH)
lumn dedup-history [PATH]    # Deduplicate HISTFILE (defaults to $HISTFILE or ~/.bash_history)
```

Lumn reads `~/.config/lumn/config.toml` (auto-reloaded on save) and honors `LUMN_*` environment overrides and `NO_COLOR`. See [docs/configuration.md](docs/configuration.md) for the full schema, Omarchy theme & color palette options, and environment variable reference.

## Contributing & Security

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and contribution guidelines, and [SECURITY.md](SECURITY.md) for security reporting and history-scrubbing boundaries.

## License

MIT — see [LICENSE](LICENSE).

Lumn's source code is licensed under the MIT License, which is compatible with GNU Bash and GNU Readline (`GPL-3.0-or-later`). When loaded in-process via `enable -f`, Lumn operates compatibly with GNU Bash's license terms.

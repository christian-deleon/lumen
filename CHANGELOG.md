# Changelog

All notable changes to Lumos are documented in this file.

## [0.1.0] - 2026-12-08

Initial public release of **Lumos** — a native Bash 5+ line-editor plugin (`enable -f`) written in Rust.

### Highlights
- **Ghost & inline fuzzy autosuggestions** ranked by directory-scoped frecency across history, aliases, `$PATH` commands, dynamically discovered `--help` subcommand trees, local `justfile`/`Makefile` recipes, and filesystem paths.
- **Live syntax highlighting & Omarchy theme sync** (`theme = "auto" | "omarchy" | "ansi"`, `LUMOS_THEME`) following `~/.local/state/omarchy/current/theme/colors.toml` live across dark and light themes, with per-token overrides in `~/.config/lumos/config.toml`.
- **Native inline fuzzy pickers** (zero subprocesses) for `Ctrl+R` history search, multi-candidate `Tab` completion, and `Shift+Tab` subcommand-tree discovery.
- **Alias, dot-path, and abbreviation expansion** with dim inline previews, `Alt+E` in-place expansion, `Alt+S` `sudo` toggle, and prefix-filtered `↑`/`↓` history navigation.
- **Structured, cross-shell history store** (`~/.local/state/lumos/history.tsv`, mode `0600`) with secret scrubbing, exit-`127` typo dropping, and `HISTCONTROL`/`HISTIGNORE` support.
- **Shell & environment hardening**: safe `enable -d lumos` unload (`lumos_builtin_unload` + `RTLD_NODELETE`), full Emacs + Vi (`vi-insert` / `vi-command`) keymap support, `lumos doctor` diagnostics, `TERM=dumb`/`TERM=linux`/`NO_COLOR` guards, and glibc `2.28` release compatibility.
- **Packaging**: `install.sh` (SHA-256 verified), `share/lumos.bash` loader, AUR `PKGBUILD`s (`lumos-bin` and `lumos-git`), Homebrew formula (`christian-deleon/tap/lumos`), and Nix flake (`flake.nix`).

# Changelog

All notable changes to Lumen are documented in this file.

## [Unreleased]

### Added
- Live Omarchy theme sync (`theme = "auto" | "omarchy" | "ansi"`, `LUMEN_THEME`), reading `~/.local/state/omarchy/current/theme/colors.toml` on mtime change across syntax highlighting, ghost text, alias tips, and inline pickers (dark and light themes).
- Expanded built-in `omarchy`, `hyprctl`, `mise`, `journalctl`, and `coredumpctl` subcommand catalogs.
- `lumen doctor` diagnostic subcommand reporting Bash/Readline versions, `TERM`, `NO_COLOR`, active theme, and hook integrity.
- `share/lumen.bash` loader script and SHA-256-verifying `install.sh` installer.
- Community governance files (`CONTRIBUTING.md`, `SECURITY.md`, GitHub issue and PR templates).

### Changed
- Moved default user install location from `~/.local/bin/lumen-bash.so` to `~/.local/lib/lumen/lumen-bash.so` (with `~/.local/share/lumen/lumen.bash` loader) so the shared library no longer sits on `$PATH`.
- Bundled `lumen.bash` and `LICENSE` in Linux and macOS release archives.
- Replaced the static built-in subcommand catalog and positional-`help` allowlist with universal dynamic `--help` discovery (`trees/*.tsv` `TreeIndex`, safe background probing, and `justfile`/`Makefile` detection).

### Fixed
- Prevented `SIGSEGV` on `enable -d lumen` by exporting `lumen_builtin_unload` (restoring Readline hooks and keybindings) and pinning the DSO with `RTLD_NODELETE`.
- Fixed picker input handling: `Delete` (`\e[3~`) now forward-deletes query text instead of deleting history; focus events (`\e[I`/`\e[O`), bracketed paste (`\e[200~`/`\e[201~`), and unknown CSI/Ctrl chords no longer cancel the picker.
- Bound Lumen keymaps explicitly across `emacs`, `vi-insert`, and `vi-command` so Vi mode works regardless of `set -o vi` placement and `Enter` in normal mode clears ghost text cleanly.
- Fixed `RL_STATE_MOREINPUT` bitmask constant (`0x0000_0040`) and added `RL_STATE_VIMOTION` and `RL_STATE_READSTR`.
- Escaped all shell metacharacters (`$`, `` ` ``, `\`, `|`, `*`, `?`, `<`, `>`, `{`, `}`, `!`, `#`) and expanded `~/` for directory detection in `Tab` completion.
- Prevented `Shift+Tab` `--help` probing from executing relative/explicit script paths and restricted positional `help` fallback to known multi-command CLIs.
- Stopped `dot_expand` from rewriting `...` in command position when `alias_expand` is disabled.
- Added `TERM=dumb`, `TERM=linux`, `NO_COLOR`, and non-TTY guards; enforced `0600` permissions on `stats.tsv` and executable-bit filtering on `$PATH` scans.
- Eliminated per-keystroke history sorting/cloning in `on_redisplay`, decoupled 1-second `config.toml` mtime checks from `$PATH` scans, and added horizontal query scrolling in the picker header.

## [0.7.0] - 2026-12-08

- Wrapped long and multi-line commands in the inline picker preview strip.
- Tightened inline fuzzy matching and skipped valid or recalled commands.
- Added `just release` recipe with annotated tags.
- Split `src/ffi/` into focused submodules with a minimal `unsafe` boundary.

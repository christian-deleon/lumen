# Configuration Reference

Lumos reads `~/.config/lumos/config.toml` (or `$XDG_CONFIG_HOME/lumos/config.toml`, overridden by `LUMOS_CONFIG`). Changes reload automatically on save, or immediately with `lumos reload`.

Lumos never modifies `config.toml` automatically at runtime. To inspect or update your file after upgrading:

```bash
lumos config default   # Print a full commented reference config.toml
lumos config diff      # List options missing from your config.toml with their active defaults
lumos config sync      # Insert missing options as commented lines (follows symlinks for dotfiles)
```

Environment variables always take precedence over `config.toml`.

## Full `config.toml`

All settings shown below are defaults unless commented out:

```toml
# Palette source: "auto" (follow Omarchy colors.toml when present, else ANSI), "omarchy", or "ansi"
theme = "auto"

[features]
highlight = true
suggest = true
predict_next = true
fuzzy_suggest = true
frecency = true
tab_picker = true          # also accepts legacy alias `fzf_tab`
subcommand_tree = true
auto_probe = false         # opt-in background `--help` probing while typing
history_search = true
history_picker = true
sudo_toggle = true
alias_remind = true
typo_fix = true

[alias_expand]
enabled = true
preview = true
skip_self_wrapping = true
ignore = []                # e.g. ["ls", "la", "ll", "v", "nv", "vim"]

[dot_expand]
enabled = true

[abbreviations]
# Standalone mid-line tokens expanded on Enter or Alt+E (empty by default)
# L = "| less"
# J = "| jq"
# G = "| grep"

[history]
enabled = true
max_entries = 100000
scrub_secrets = true
drop_not_found = true
expand_historical = true
dedup_bash_histfile = false
prefer_session = true
ignore = []

[suggest]
failure_ranking = true     # demote frequently failing commands in suggestions and Ctrl+R;
                           # hide never-successful subcommand typos (`tofu appyl`) when the working spelling exists
gate_destructive = true
destructive_min_chars = 2
destructive_extra = []
destructive_ignore = []

[colors]
# Optional palette overrides. Each field accepts:
#   - raw SGR params: "1;36", "38;5;208"
#   - truecolor hex:  "#89b4fa"
#   - named styles:   "bold bright_cyan", "underline bright blue"
#   - disable style:  "none" (or "off", "plain", "default")
#
# Defaults:
# plain = "none"
# command = "32"
# builtin = "92"
# alias = "1;36"
# wrapper = "1;32"
# keyword = "1;35"
# subcommand = "94"
# invalid_subcommand = "4;33"
# invalid = "1;31"
# error = "1;91"
# flag = "36"
# variable = "95"
# string = "33"
# escape = "1;93"
# operator = "35"
# redirect = "93"
# number = "96"
# glob = "1;95"
# url = "4;94"
# comment = "38;5;242"
# matching_bracket = "1;93"
# ghost = "38;5;242"
# picker_accent = "1;36"
# picker_selection_bg = "48;5;236"
# picker_border = "38;5;239"
# picker_muted = "38;5;242"
# picker_preview = "none"
# picker_scope_dot = "32"
```

## Opt-In Settings Disabled by Default

Two features default to `false` to follow a conservative security posture out of the box and can be enabled at any time in `~/.config/lumos/config.toml` or via environment variables:

- **`features.auto_probe` (default: `false`, env: `LUMOS_AUTO_PROBE`):** Disabled by default so Lumos never executes unfamiliar `$PATH` binaries with `--help` automatically while you type. Explicit `Shift+Tab` still discovers and caches a command's subcommand tree on demand. Enabling `auto_probe = true` pre-populates `~/.local/state/lumos/trees/*.tsv` in the background as soon as you type `<cmd> `, lighting up cold-start subcommand syntax highlighting, ghost suggestions, unseen-command fuzzy suggestions, and `Ctrl+R` catalog search before you press `Shift+Tab`. When enabled, background probing still restricts itself to root- or user-owned, non-world-writable compiled binaries (ELF/Mach-O) in absolute, non-world-writable `$PATH` directories, runs in an isolated `setsid` session with `/` as working directory and a 256 KiB output cap, and never runs as `root`.
  ```toml
  [features]
  auto_probe = true
  ```
- **`history.dedup_bash_histfile` (default: `false`, env: `LUMOS_HISTORY_DEDUP_BASH_HISTFILE`):** Disabled by default so Lumos does not rewrite Bash's `~/.bash_history` file automatically on shell startup. Lumos's own SQLite `lumos.db` store maintains deduplicated command summaries alongside per-execution events, and `lumos dedup-history` remains available whenever you want to deduplicate `$HISTFILE` on demand.

## Environment Variables

Boolean overrides accept `1`/`true`/`on`/`yes` and `0`/`false`/`off`/`no`.

| Variable                              | Overrides                                                          |
| ------------------------------------- | ------------------------------------------------------------------ |
| `LUMOS_CONFIG`                        | Config file path                                                   |
| `LUMOS_STATE_DIR`                     | State directory (default: `~/.local/state/lumos`)                  |
| `LUMOS_THEME`                         | `theme` (`auto`, `omarchy`, or `ansi`)                             |
| `NO_COLOR`                            | Standard no-color flag (disables syntax/tip colors when non-empty) |
| `LUMOS_HIGHLIGHT`                     | `features.highlight`                                               |
| `LUMOS_GHOST`                         | `features.suggest`                                                 |
| `LUMOS_PREDICT_NEXT`                  | `features.predict_next`                                            |
| `LUMOS_FUZZY_SUGGEST`                 | `features.fuzzy_suggest`                                           |
| `LUMOS_FRECENCY`                      | `features.frecency`                                                |
| `LUMOS_TAB_PICKER`                    | `features.tab_picker` (`LUMOS_FZF_TAB` also supported)             |
| `LUMOS_SUBCOMMAND_TREE`               | `features.subcommand_tree`                                         |
| `LUMOS_AUTO_PROBE`                    | `features.auto_probe`                                              |
| `LUMOS_HISTORY_SEARCH`                | `features.history_search`                                          |
| `LUMOS_HISTORY_PICKER`                | `features.history_picker`                                          |
| `LUMOS_SUDO_TOGGLE`                   | `features.sudo_toggle`                                             |
| `LUMOS_ALIAS_TIP`                     | `features.alias_remind`                                            |
| `LUMOS_TYPO_FIX`                      | `features.typo_fix`                                                |
| `LUMOS_ALIAS_EXPAND`                  | `alias_expand.enabled`                                             |
| `LUMOS_ALIAS_PREVIEW`                 | `alias_expand.preview`                                             |
| `LUMOS_DOT_EXPAND`                    | `dot_expand.enabled`                                               |
| `LUMOS_HISTORY_STORE`                 | `history.enabled`                                                  |
| `LUMOS_HISTORY_SCRUB_SECRETS`         | `history.scrub_secrets`                                            |
| `LUMOS_HISTORY_DROP_NOT_FOUND`        | `history.drop_not_found`                                           |
| `LUMOS_HISTORY_EXPAND_HISTORICAL`     | `history.expand_historical`                                        |
| `LUMOS_HISTORY_DEDUP_BASH_HISTFILE`   | `history.dedup_bash_histfile`                                      |
| `LUMOS_HISTORY_PREFER_SESSION`        | `history.prefer_session`                                           |
| `LUMOS_SUGGEST_FAILURE_RANKING`       | `suggest.failure_ranking`                                          |
| `LUMOS_SUGGEST_GATE_DESTRUCTIVE`      | `suggest.gate_destructive`                                         |
| `LUMOS_SUGGEST_DESTRUCTIVE_MIN_CHARS` | `suggest.destructive_min_chars` (clamped to `0..=64`)              |
| `LUMOS_REQUIRE_ATTESTATION`           | Require `gh attestation verify` in `install.sh` when set to `1`    |

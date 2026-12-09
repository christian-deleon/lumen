# Configuration Reference

Lumen reads `~/.config/lumen/config.toml` (or `$XDG_CONFIG_HOME/lumen/config.toml`, overridden by `LUMEN_CONFIG`). Changes reload automatically on save, or immediately with `lumen reload`.

Environment variables always take precedence over `config.toml`.

## Full `config.toml`

All settings shown below are defaults unless commented out:

```toml
# Palette source: "auto" (follow Omarchy colors.toml when present, else ANSI), "omarchy", or "ansi"
theme = "auto"

[features]
highlight = true
suggest = true
fuzzy_suggest = true
frecency = true
tab_picker = true          # also accepts legacy alias `fzf_tab`
subcommand_tree = true
history_search = true
history_picker = true
sudo_toggle = true
alias_remind = true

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
max_entries = 25000
scrub_secrets = true
drop_not_found = true
expand_historical = true
dedup_bash_histfile = true
ignore = []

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

## Environment Variables

Boolean overrides accept `1`/`true`/`on`/`yes` and `0`/`false`/`off`/`no`.

| Variable | Overrides |
|---|---|
| `LUMEN_CONFIG` | Config file path |
| `LUMEN_STATE_DIR` | State directory (default: `~/.local/state/lumen`) |
| `LUMEN_THEME` | `theme` (`auto`, `omarchy`, or `ansi`) |
| `NO_COLOR` | Standard no-color flag (disables syntax/tip colors when non-empty) |
| `LUMEN_HIGHLIGHT` | `features.highlight` |
| `LUMEN_GHOST` | `features.suggest` |
| `LUMEN_FUZZY_SUGGEST` | `features.fuzzy_suggest` |
| `LUMEN_FRECENCY` | `features.frecency` |
| `LUMEN_TAB_PICKER` | `features.tab_picker` (`LUMEN_FZF_TAB` also supported) |
| `LUMEN_SUBCOMMAND_TREE` | `features.subcommand_tree` |
| `LUMEN_HISTORY_SEARCH` | `features.history_search` |
| `LUMEN_HISTORY_PICKER` | `features.history_picker` |
| `LUMEN_SUDO_TOGGLE` | `features.sudo_toggle` |
| `LUMEN_ALIAS_TIP` | `features.alias_remind` |
| `LUMEN_ALIAS_EXPAND` | `alias_expand.enabled` |
| `LUMEN_ALIAS_PREVIEW` | `alias_expand.preview` |
| `LUMEN_DOT_EXPAND` | `dot_expand.enabled` |
| `LUMEN_HISTORY_STORE` | `history.enabled` |
| `LUMEN_HISTORY_SCRUB_SECRETS` | `history.scrub_secrets` |
| `LUMEN_HISTORY_DROP_NOT_FOUND` | `history.drop_not_found` |
| `LUMEN_HISTORY_EXPAND_HISTORICAL` | `history.expand_historical` |

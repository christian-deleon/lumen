# Lumen

Lumen is a lightweight native Bash 5+ plugin (`enable -f`) written in Rust that layers Fish/Zsh ergonomics onto stock GNU Readline with sub-0.05 ms redraws and zero terminal probing.

Unlike shell-script line editors that replace Readline and reimplement terminal emulation in interpreted Bash, Lumen runs in-process alongside GNU Readline—keeping your existing `inputrc`, Emacs/Vi bindings, bracketed paste, `fzf`, Starship prompt, and `complete` functions intact.

## Features

- **Multi-tier inline ghost autosuggestions** ranked by **frecency** (frequency + recency) with **alias-aware history matching**: checks history and persisted usage stats first (matching both direct prefixes and leading alias expansions), then falls back to installed commands/aliases/builtins, subcommands (built-in CLI catalog, learned subcommands, and local `justfile`/`Makefile` targets), and local file/directory paths (`→`, `End`, or `Ctrl+F` accepts the full suggestion; `Alt+→`, `Ctrl+→`, or `Alt+F` accepts the next word).
- **Inline fuzzy command suggestions** (`kugesec` or `ku g sec` → `→ kubectl get secrets`) across history, persisted stats, the built-in CLI catalog, and cached `--help` trees when no exact prefix matches (`→`, `End`, or `Ctrl+F` replaces the typed fragment; `Alt+N` / `Alt+P` cycles runner-up matches; never auto-runs on `Enter`).
- **Native inline `Ctrl+R` fuzzy history & catalog picker** written in pure Rust with zero subprocess overhead: pre-fills from the current prompt line, matches alias queries against expanded commands, syntax-highlights entries, shows relative timestamps and repository/directory scope badges, and supports live toggles (`Ctrl+S` sort Recent/Frecency/Dir-first, `Ctrl+D` filter to current repo/dir, `Ctrl+T` flip between History and Subcommand Catalog, `Ctrl+X` / `Alt+D` delete bad entries across all open shells).
- **Rich live syntax highlighting** with a customizable `[colors]` palette: distinguishes external commands, builtins/functions, aliases, wrappers (`sudo`, `env`, `time`), shell keywords, recognized subcommands (built-in catalog, `just`/`make`, and learned subcommands), flags vs. values (`--flag=val`), env assignments (`VAR=val`), double-quote interpolations (`$VAR`, escapes, `$(...)`), recursive command/process substitutions, redirects vs. control operators, globs, numbers, URLs, `LS_COLORS` file paths, matching brackets, and unclosed-quote / unmatched-bracket error markers.
- **Native inline `Tab` completion picker** when multiple candidates match (single matches still complete inline with zero overhead; zero external dependencies).
- **Native subcommand-tree fuzzy finder (`Shift+Tab`)** that discovers and caches multi-level subcommand combinations (plus their `--help` descriptions) for the command on your line, streams discoveries live into Lumen's native inline picker, lets you fuzzy-search across commands and descriptions in any order, and pastes the chosen command cleanly onto your prompt.
- **Prefix-aware `↑` / `↓` history navigation** that filters history to what you have already typed on the current line.
- **Quick `sudo` toggle (`Alt+S`)** that adds or removes `sudo ` without losing your cursor position.
- **Alias expansion with dim preview (`Enter` or `Alt+E`)** that expands shell aliases into the full command on `Enter` (so scrollback and `~/.bash_history` record the real command) or in place without executing via `Alt+E`, automatically skips self-wrapping aliases (like `mkdir='mkdir -pv'`), and shows a subtle `→ <expansion>` preview while typing.
- **Dot-path expansion & mid-line abbreviations (`Enter` or `Alt+E`)**: turns `...` into `../..`, `....` into `../../..`, and expands any custom mid-line abbreviations configured in `config.toml` (e.g., `L` → `| less`, `J` → `| jq`).
- **Alias reminder** on execution when a shorter shell alias exists for the command you just typed (automatically skipped when the command was just expanded from an alias).
- **Structured history store & automatic hygiene (`~/.local/state/lumen/history.tsv`)**: automatically imports and expands `~/.bash_history` on first run, syncs incrementally across open tmux panes with tombstone deletes and background compaction, trims trailing whitespace, respects `HISTCONTROL=ignorespace` and `HISTIGNORE`, scrubs accidental literal secrets before writing to disk, auto-drops exit-`127` ("command not found") typos, and retroactively expands newly added aliases—while leaving Bash's in-memory `!!`/`!$` intact.

## Keybindings

| Keybinding | Action |
|---|---|
| `→` / `End` / `Ctrl+F` | Accept full inline ghost autosuggestion or inline fuzzy replacement (at end of line) |
| `Alt+→` / `Ctrl+→` / `Alt+F` | Accept next word of inline ghost autosuggestion (at end of line) |
| `Alt+N` / `Alt+P` | Cycle next / previous inline fuzzy suggestion |
| `Ctrl+R` | Native inline fuzzy history & catalog picker (`Ctrl+S` sort, `Ctrl+D` repo/dir scope, `Ctrl+T` catalog, `Ctrl+X`/`Alt+D` delete) |
| `Tab` | Single-step completion (native inline fuzzy picker when multiple candidates match) |
| `Shift+Tab` | Native fuzzy finder over all multi-level subcommand combinations for the current command (cached `--help` discovery + built-in catalog, streamed live) |
| `↑` / `↓` | Prefix-filtered history navigation |
| `Alt+S` | Toggle `sudo ` at the start of the line without losing cursor position |
| `Alt+E` | Expand aliases, dot-paths (`...`), and abbreviations in place without executing |
| `Enter` | Expand configured aliases, dot-paths, and abbreviations, then execute |

## Installation

### Prebuilt release

Download the latest release archive for your platform (`linux_x86_64`, `linux_aarch64`, `darwin_x86_64`, `darwin_aarch64`) from [GitHub Releases](https://github.com/christian-deleon/lumen/releases/latest) and place `lumen-bash.so` in `~/.local/bin/`:

```bash
curl -fsSL https://github.com/christian-deleon/lumen/releases/latest/download/lumen-0.1.0-linux_x86_64.tar.gz \
  | tar -xz -C ~/.local/bin lumen-bash.so
```

Then load it at the very end of `~/.bashrc` (after prompt, `fzf`, and completion setup):

```bash
if [[ -n "$BASH_VERSION" && $- == *i* && -f "$HOME/.local/bin/lumen-bash.so" ]]; then
    enable -f "$HOME/.local/bin/lumen-bash.so" lumen && lumen init
fi
```

> **macOS note:** Apple's `/bin/bash` is Bash 3.2 (2007). Install modern Bash via Homebrew (`brew install bash`) and set `/opt/homebrew/bin/bash` as your terminal/tmux shell to run the exact same setup across macOS, Linux, and WSL.

### From source

```bash
just install-local
```

## Subcommands & Configuration

```bash
lumen init                    # Attach Readline hooks and keybindings (idempotent)
lumen reload                  # Reload ~/.config/lumen/config.toml immediately
lumen status                  # Print version, config path, and active feature state
lumen import-history [PATH]   # Import & expand entries from HISTFILE (or PATH) into Lumen's history store
lumen dedup-history [PATH]    # Deduplicate HISTFILE (defaults to $HISTFILE or ~/.bash_history)
```

### Configuration file

Lumen reads `~/.config/lumen/config.toml` (or `$XDG_CONFIG_HOME/lumen/config.toml`, overridden by `LUMEN_CONFIG`) and reloads automatically when the file changes:

```toml
[features]
highlight = true
suggest = true
fuzzy_suggest = true
frecency = true
tab_picker = true
subcommand_tree = true
history_search = true
history_picker = true
sudo_toggle = true
alias_remind = true

[alias_expand]
enabled = true
preview = true
skip_self_wrapping = true
ignore = ["ls", "la", "ll", "v", "nv", "vim", "assume"]

[dot_expand]
enabled = true

[abbreviations]
# Standalone mid-line tokens expanded on Enter (empty by default)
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
# Optional palette overrides: raw SGR ("1;36", "38;5;208"), hex ("#89b4fa"),
# named styles ("bold bright_cyan", "underline bright blue"), or "none".
# command = "32"
# alias = "1;36"
# subcommand = "94"
# flag = "36"
# variable = "95"
# ghost = "38;5;242"
```

Environment variables (`LUMEN_GHOST`, `LUMEN_FUZZY_SUGGEST`, `LUMEN_FRECENCY`, `LUMEN_HIGHLIGHT`, `LUMEN_TAB_PICKER`, `LUMEN_SUBCOMMAND_TREE`, `LUMEN_HISTORY_SEARCH`, `LUMEN_HISTORY_PICKER`, `LUMEN_HISTORY_STORE`, `LUMEN_HISTORY_SCRUB_SECRETS`, `LUMEN_HISTORY_DROP_NOT_FOUND`, `LUMEN_HISTORY_EXPAND_HISTORICAL`, `LUMEN_SUDO_TOGGLE`, `LUMEN_ALIAS_TIP`, `LUMEN_ALIAS_EXPAND`, `LUMEN_ALIAS_PREVIEW`, `LUMEN_DOT_EXPAND`, `LUMEN_CONFIG`, `LUMEN_STATE_DIR`) still override individual settings dynamically when set.

## License

MIT

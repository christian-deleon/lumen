# Lumen

Lumen is a lightweight native Bash 5+ plugin (`enable -f`) written in Rust that layers Fish/Zsh ergonomics onto stock GNU Readline with sub-0.05 ms redraws and zero terminal probing.

Unlike shell-script line editors that replace Readline and reimplement terminal emulation in interpreted Bash, Lumen runs in-process alongside GNU Readline—keeping your existing `inputrc`, Emacs/Vi bindings, bracketed paste, `fzf`, Starship prompt, and `complete` functions intact.

## Features

- **Multi-tier inline ghost autosuggestions** ranked by **frecency** (frequency + recency): checks history and persisted usage stats first, then falls back to installed commands/aliases/builtins, subcommands (built-in CLI catalog, learned subcommands, and local `justfile`/`Makefile` targets), and local file/directory paths (`→`, `End`, or `Ctrl+F` accepts the full suggestion; `Alt+→`, `Ctrl+→`, or `Alt+F` accepts the next word).
- **Inline fuzzy command suggestions** (`kugesec` or `ku g sec` → `→ kubectl get secrets`) across history, persisted stats, the built-in CLI catalog, and cached `--help` trees when no exact prefix matches (`→`, `End`, or `Ctrl+F` replaces the typed fragment; `Alt+N` / `Alt+P` cycles runner-up matches; never auto-runs on `Enter`).
- **Native inline `Ctrl+R` fuzzy history & catalog picker** written in pure Rust with zero subprocess overhead: pre-fills from the current prompt line, syntax-highlights entries, shows relative timestamps and repository/directory scope badges, and supports live toggles (`Ctrl+S` sort Recent/Frecency/Dir-first, `Ctrl+D` filter to current repo/dir, `Ctrl+T` flip between History and Subcommand Catalog, `Ctrl+X` / `Alt+D` delete bad entries from live history, `HISTFILE`, and `stats.tsv`).
- **Live syntax highlighting** for valid vs. unknown commands (builtins, functions, aliases, keywords, and `$PATH` executables), quoted strings, flags, operators, variables, `LS_COLORS` file paths, and matching brackets under the cursor.
- **Native inline `Tab` completion picker** when multiple candidates match (single matches still complete inline with zero overhead; zero external dependencies).
- **Native subcommand-tree fuzzy finder (`Shift+Tab`)** that discovers and caches multi-level subcommand combinations (plus their `--help` descriptions) for the command on your line, streams discoveries live into Lumen's native inline picker, lets you fuzzy-search across commands and descriptions in any order, and pastes the chosen command cleanly onto your prompt.
- **Prefix-aware `↑` / `↓` history navigation** that filters history to what you have already typed on the current line.
- **Quick `sudo` toggle (`Alt+S`)** that adds or removes `sudo ` without losing your cursor position.
- **Alias expansion with dim preview (`Enter` or `Alt+E`)** that expands shell aliases into the full command on `Enter` (so scrollback and `~/.bash_history` record the real command) or in place without executing via `Alt+E`, automatically skips self-wrapping aliases (like `mkdir='mkdir -pv'`), and shows a subtle `→ <expansion>` preview while typing.
- **Dot-path expansion & mid-line abbreviations (`Enter` or `Alt+E`)**: turns `...` into `../..`, `....` into `../../..`, and expands any custom mid-line abbreviations configured in `config.toml` (e.g., `L` → `| less`, `J` → `| jq`).
- **Alias reminder** on execution when a shorter shell alias exists for the command you just typed (automatically skipped when the command was just expanded from an alias).
- **Fast native history deduplication (`lumen dedup-history`)** that collapses duplicate `~/.bash_history` entries while preserving timestamps and `HISTIGNORE` rules.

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
    enable -f "$HOME/.local/bin/lumen-bash.so" lumen && {
        lumen dedup-history
        lumen init
    }
fi
```

> **macOS note:** Apple's `/bin/bash` is Bash 3.2 (2007). Install modern Bash via Homebrew (`brew install bash`) and set `/opt/homebrew/bin/bash` as your terminal/tmux shell to run the exact same setup across macOS, Linux, and WSL.

### From source

```bash
just install-local
```

## Subcommands & Configuration

```bash
lumen init                   # Attach Readline hooks and keybindings (idempotent)
lumen reload                 # Reload ~/.config/lumen/config.toml immediately
lumen status                 # Print version, config path, and active feature state
lumen dedup-history [PATH]   # Deduplicate HISTFILE (defaults to $HISTFILE or ~/.bash_history)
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
```

Environment variables (`LUMEN_GHOST`, `LUMEN_FUZZY_SUGGEST`, `LUMEN_FRECENCY`, `LUMEN_HIGHLIGHT`, `LUMEN_TAB_PICKER`, `LUMEN_SUBCOMMAND_TREE`, `LUMEN_HISTORY_SEARCH`, `LUMEN_HISTORY_PICKER`, `LUMEN_SUDO_TOGGLE`, `LUMEN_ALIAS_TIP`, `LUMEN_ALIAS_EXPAND`, `LUMEN_ALIAS_PREVIEW`, `LUMEN_DOT_EXPAND`, `LUMEN_CONFIG`, `LUMEN_STATE_DIR`) still override individual settings dynamically when set.

## License

MIT

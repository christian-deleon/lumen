# Lumen

Lumen is a lightweight native Bash 5+ plugin (`enable -f`) written in Rust that layers Fish/Zsh ergonomics onto stock GNU Readline with sub-0.05 ms redraws and zero terminal probing.

Unlike shell-script line editors that replace Readline and reimplement terminal emulation in interpreted Bash, Lumen runs in-process alongside GNU Readline—keeping your existing `inputrc`, Emacs/Vi bindings, bracketed paste, `fzf`, Starship prompt, and `complete` functions intact.

## Features

- **Multi-tier inline ghost autosuggestions** ranked by **frecency** (frequency + recency): checks history and persisted usage stats first, then falls back to installed commands/aliases/builtins, subcommands (built-in CLI catalog, learned subcommands, and local `justfile`/`Makefile` targets), and local file/directory paths (`→`, `End`, or `Ctrl+F` accepts the full suggestion; `Alt+→`, `Ctrl+→`, or `Alt+F` accepts the next word).
- **Live syntax highlighting** for valid vs. unknown commands (builtins, functions, aliases, keywords, and `$PATH` executables), quoted strings, flags, operators, variables, `LS_COLORS` file paths, and matching brackets under the cursor.
- **`fzf`-powered `Tab` completion** when multiple candidates match (single matches still complete inline with zero subprocess overhead; automatically falls back to standard Readline columns when `fzf` is absent).
- **Prefix-aware `↑` / `↓` history navigation** that filters history to what you have already typed on the current line.
- **Quick `sudo` toggle (`Alt+S`)** that adds or removes `sudo ` without losing your cursor position.
- **Alias reminder** on execution when a shorter shell alias exists for the command you just typed.
- **Fast native history deduplication (`lumen dedup-history`)** that collapses duplicate `~/.bash_history` entries while preserving timestamps and `HISTIGNORE` rules.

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
lumen status                 # Print version and active feature state
lumen dedup-history [PATH]   # Deduplicate HISTFILE (defaults to $HISTFILE or ~/.bash_history)
```

Optional environment variables (read dynamically):

| Variable | Default | Effect |
|---|---|---|
| `LUMEN_GHOST` | `1` | Set `0` to disable inline ghost autosuggestions |
| `LUMEN_FRECENCY` | `1` | Set `0` to use plain recency instead of frecency stats |
| `LUMEN_STATE_DIR` | `$XDG_STATE_HOME/lumen` | Directory where `stats.tsv` is persisted |
| `LUMEN_HIGHLIGHT` | `1` | Set `0` to disable live syntax highlighting |
| `LUMEN_FZF_TAB` | `1` | Set `0` to use stock Readline completion columns instead of `fzf` |
| `LUMEN_ALIAS_TIP` | `1` | Set `0` to suppress alias reminders on `Enter` |

## License

MIT

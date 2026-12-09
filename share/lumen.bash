# Source this file at the end of ~/.bashrc to load Lumen in interactive Bash 5+ shells.
# shellcheck shell=bash

[[ -n "${BASH_VERSION-}" && $- == *i* && "${TERM-}" != "dumb" ]] || return 0
((BASH_VERSINFO[0] >= 5)) || return 0

_lumen_find_so() {
    local candidate
    for candidate in \
        "${LUMEN_SO_PATH-}" \
        "$HOME/.local/lib/lumen/lumen-bash.so" \
        "/usr/lib/lumen/lumen-bash.so" \
        "/usr/local/lib/lumen/lumen-bash.so" \
        "/opt/homebrew/lib/lumen/lumen-bash.so" \
        "/home/linuxbrew/.linuxbrew/lib/lumen/lumen-bash.so" \
        "$HOME/.local/bin/lumen-bash.so"; do
        if [[ -n "$candidate" && -f "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

if _lumen_so=$(_lumen_find_so); then
    enable -f "$_lumen_so" lumen && lumen init
fi

unset _lumen_so
unset -f _lumen_find_so

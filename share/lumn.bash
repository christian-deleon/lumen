# Source this file at the end of ~/.bashrc to load Lumn in interactive Bash 5+ shells.
# shellcheck shell=bash

[[ -n "${BASH_VERSION-}" && $- == *i* && "${TERM-}" != "dumb" ]] || return 0
((BASH_VERSINFO[0] >= 5)) || return 0

_lumn_find_so() {
    local candidate script_dir=""
    if [[ -n "${BASH_SOURCE[0]-}" ]]; then
        script_dir=$(cd -- "${BASH_SOURCE[0]%/*}" 2>/dev/null && pwd -P) || script_dir=""
    fi
    for candidate in \
        "${LUMN_SO_PATH-}" \
        "${script_dir:+${script_dir}/../../lib/lumn/lumn.so}" \
        "$HOME/.local/lib/lumn/lumn.so" \
        "/usr/lib/lumn/lumn.so" \
        "/usr/local/lib/lumn/lumn.so" \
        "/opt/homebrew/lib/lumn/lumn.so" \
        "/home/linuxbrew/.linuxbrew/lib/lumn/lumn.so"; do
        if [[ -n "$candidate" && -f "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

if _lumn_so=$(_lumn_find_so); then
    enable -f "$_lumn_so" lumn && lumn init
fi

unset _lumn_so
unset -f _lumn_find_so

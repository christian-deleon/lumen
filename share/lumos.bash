# Source this file at the end of ~/.bashrc to load Lumos in interactive Bash 5+ shells.
# shellcheck shell=bash

[[ -n "${BASH_VERSION-}" && $- == *i* && "${TERM-}" != "dumb" ]] || return 0
((BASH_VERSINFO[0] >= 5)) || return 0

_lumos_find_so() {
    local candidate script_dir=""
    if [[ -n "${BASH_SOURCE[0]-}" ]]; then
        script_dir=$(cd -- "${BASH_SOURCE[0]%/*}" 2>/dev/null && pwd -P) || script_dir=""
    fi
    for candidate in \
        "${LUMOS_SO_PATH-}" \
        "${script_dir:+${script_dir}/../../lib/lumos/lumos.so}" \
        "$HOME/.local/lib/lumos/lumos.so" \
        "/usr/lib/lumos/lumos.so" \
        "/usr/local/lib/lumos/lumos.so" \
        "/opt/homebrew/lib/lumos/lumos.so" \
        "/home/linuxbrew/.linuxbrew/lib/lumos/lumos.so"; do
        if [[ -n "$candidate" && -f "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

if _lumos_so=$(_lumos_find_so); then
    enable -f "$_lumos_so" lumos && lumos init
fi

unset _lumos_so
unset -f _lumos_find_so

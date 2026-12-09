# Source this file at the end of ~/.bashrc to load Lumos in interactive Bash 5+ shells.
# shellcheck shell=bash

[[ -n "${BASH_VERSION-}" && $- == *i* && "${TERM-}" != "dumb" ]] || return 0
((BASH_VERSINFO[0] >= 5)) || return 0

_lumos_is_trusted_path() {
    local target="$1"
    local info uid mode
    info=$(stat -L -c '%u %a' -- "$target" 2>/dev/null || stat -L -f '%u %Lp' -- "$target" 2>/dev/null) || return 1
    read -r uid mode <<< "$info"
    [[ "$uid" =~ ^[0-9]+$ && "$mode" =~ ^[0-7]+$ ]] || return 1
    ((uid == 0 || uid == EUID)) || return 1
    (((8#$mode & 8#0002) == 0)) || return 1
    return 0
}

_lumos_is_trusted_so() {
    local so="$1"
    local parent
    parent=$(cd -- "${so%/*}" 2>/dev/null && pwd -P) || return 1
    _lumos_is_trusted_path "$parent" && _lumos_is_trusted_path "$so"
}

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
        "/opt/homebrew/lib/lumos/lumos.so"; do
        if [[ -n "$candidate" && -f "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

if _lumos_so=$(_lumos_find_so); then
    if _lumos_is_trusted_so "$_lumos_so"; then
        enable -f "$_lumos_so" lumos && lumos init
    fi
fi

unset _lumos_so
unset -f _lumos_find_so _lumos_is_trusted_so _lumos_is_trusted_path

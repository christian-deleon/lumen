#!/usr/bin/env bash
# Install a prebuilt Lumen release (lumen-bash.so + lumen.bash) with SHA-256 verification.
#
# Usage: install.sh [VERSION]
#   VERSION defaults to the latest GitHub Release (e.g. v0.7.0).
set -Eeuo pipefail
shopt -s inherit_errexit nullglob
IFS=$'\n\t'

readonly REPO="christian-deleon/lumen"
readonly LIB_DIR="${LUMEN_LIB_DIR:-$HOME/.local/lib/lumen}"
readonly SHARE_DIR="${LUMEN_SHARE_DIR:-$HOME/.local/share/lumen}"

die() {
    printf '%s: %s\n' "${0##*/}" "$*" >&2
    exit 1
}

require_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

detect_platform() {
    local os arch
    os=$(uname -s)
    arch=$(uname -m)

    case "$os" in
        Linux) os="linux" ;;
        Darwin) os="darwin" ;;
        *) die "unsupported OS: $os" ;;
    esac

    case "$arch" in
        x86_64 | amd64) arch="x86_64" ;;
        aarch64 | arm64) arch="aarch64" ;;
        *) die "unsupported architecture: $arch" ;;
    esac

    printf '%s_%s\n' "$os" "$arch"
}

resolve_version() {
    if (($# > 0)) && [[ -n "$1" ]]; then
        printf '%s\n' "v${1#v}"
        return
    fi

    local latest_url tag
    latest_url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest") \
        || die "failed to resolve latest release from GitHub"
    tag="${latest_url##*/}"
    [[ "$tag" == v* ]] || die "unexpected release tag: $tag"
    printf '%s\n' "$tag"
}

verify_checksum() {
    local file="$1" checksums="$2" archive_name="$3"
    local expected actual

    expected=$(awk -v f="$archive_name" '$2 == f { print $1; exit }' "$checksums")
    [[ -n "$expected" ]] || die "checksum for $archive_name not found in checksums.txt"

    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum -- "$file" | awk '{ print $1 }')
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 -- "$file" | awk '{ print $1 }')
    else
        die "neither sha256sum nor shasum found for verification"
    fi

    [[ "$actual" == "$expected" ]] \
        || die "checksum mismatch for $archive_name (expected $expected, got $actual)"
}

main() {
    require_cmd curl
    require_cmd tar
    require_cmd awk

    local platform tag version archive base_url tmp
    platform=$(detect_platform)
    tag=$(resolve_version "${1-}")
    version="${tag#v}"
    archive="lumen-${version}-${platform}.tar.gz"
    base_url="https://github.com/${REPO}/releases/download/${tag}"

    tmp=$(mktemp -d) || die "mktemp failed"
    trap 'rm -rf -- "$tmp"' EXIT

    printf 'Downloading %s (%s)...\n' "$archive" "$tag"
    curl -fsSL -o "$tmp/$archive" "${base_url}/${archive}" \
        || die "failed to download ${base_url}/${archive}"
    curl -fsSL -o "$tmp/checksums.txt" "${base_url}/checksums.txt" \
        || die "failed to download ${base_url}/checksums.txt"

    verify_checksum "$tmp/$archive" "$tmp/checksums.txt" "$archive"

    tar -xzf "$tmp/$archive" -C "$tmp"
    [[ -f "$tmp/lumen-bash.so" ]] || die "archive missing lumen-bash.so"

    mkdir -p -- "$LIB_DIR" "$SHARE_DIR"
    cp -- "$tmp/lumen-bash.so" "$LIB_DIR/.lumen-bash.so.new"
    chmod 755 -- "$LIB_DIR/.lumen-bash.so.new"
    mv -f -- "$LIB_DIR/.lumen-bash.so.new" "$LIB_DIR/lumen-bash.so"

    if [[ -f "$tmp/lumen.bash" ]]; then
        cp -- "$tmp/lumen.bash" "$SHARE_DIR/lumen.bash"
        chmod 644 -- "$SHARE_DIR/lumen.bash"
    fi

    printf 'Installed %s/lumen-bash.so\n' "$LIB_DIR"
    printf '\nAdd this line to the end of your ~/.bashrc:\n\n'
    printf '  [[ -f "%s/lumen.bash" ]] && source "%s/lumen.bash"\n' "$SHARE_DIR" "$SHARE_DIR"
}

main "$@"

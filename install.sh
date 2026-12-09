#!/usr/bin/env bash
# Install a prebuilt Lumos release (lumos.so + lumos.bash) with SHA-256 verification.
#
# Usage: install.sh [VERSION]
#   VERSION defaults to the latest GitHub Release (e.g. v0.7.0).
set -Eeuo pipefail
shopt -s inherit_errexit nullglob
IFS=$'\n\t'

readonly REPO="christian-deleon/lumos"
readonly LIB_DIR="${LUMOS_LIB_DIR:-$HOME/.local/lib/lumos}"
readonly SHARE_DIR="${LUMOS_SHARE_DIR:-$HOME/.local/share/lumos}"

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
    local tag
    if (($# > 0)) && [[ -n "$1" ]]; then
        tag="v${1#v}"
    else
        local latest_url
        latest_url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest") \
            || die "failed to resolve latest release from GitHub"
        tag="${latest_url##*/}"
    fi
    [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] \
        || die "unexpected release tag: $tag"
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

verify_attestation() {
    local file="$1"
    if [[ "${LUMOS_REQUIRE_ATTESTATION:-0}" == "1" ]]; then
        require_cmd gh
        gh attestation verify --repo "$REPO" -- "$file" \
            || die "build-provenance attestation verification failed for ${file##*/}"
        return
    fi
    if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
        if gh attestation verify --repo "$REPO" -- "$file" >/dev/null 2>&1; then
            printf 'Verified GitHub build-provenance attestation for %s\n' "${file##*/}"
        fi
    fi
}

main() {
    require_cmd curl
    require_cmd tar
    require_cmd awk

    local platform tag version archive base_url tmp
    platform=$(detect_platform)
    tag=$(resolve_version "${1-}")
    version="${tag#v}"
    archive="lumos-${version}-${platform}.tar.gz"
    base_url="https://github.com/${REPO}/releases/download/${tag}"

    tmp=$(mktemp -d) || die "mktemp failed"
    trap 'rm -rf -- "$tmp"' EXIT

    printf 'Downloading %s (%s)...\n' "$archive" "$tag"
    curl -fsSL -o "$tmp/$archive" "${base_url}/${archive}" \
        || die "failed to download ${base_url}/${archive}"
    curl -fsSL -o "$tmp/checksums.txt" "${base_url}/checksums.txt" \
        || die "failed to download ${base_url}/checksums.txt"

    verify_checksum "$tmp/$archive" "$tmp/checksums.txt" "$archive"
    verify_attestation "$tmp/$archive"

    tar -xzf "$tmp/$archive" --no-same-owner --no-same-permissions -C "$tmp"
    [[ ! -L "$tmp/lumos.so" && -f "$tmp/lumos.so" ]] || die "archive missing regular lumos.so"

    mkdir -p -- "$LIB_DIR" "$SHARE_DIR"
    cp -- "$tmp/lumos.so" "$LIB_DIR/.lumos.so.new"
    chmod 755 -- "$LIB_DIR/.lumos.so.new"
    mv -f -- "$LIB_DIR/.lumos.so.new" "$LIB_DIR/lumos.so"

    if [[ ! -L "$tmp/lumos.bash" && -f "$tmp/lumos.bash" ]]; then
        cp -- "$tmp/lumos.bash" "$SHARE_DIR/.lumos.bash.new"
        chmod 644 -- "$SHARE_DIR/.lumos.bash.new"
        mv -f -- "$SHARE_DIR/.lumos.bash.new" "$SHARE_DIR/lumos.bash"
    fi

    printf 'Installed %s/lumos.so\n' "$LIB_DIR"
    printf '\nAdd this line to the end of your ~/.bashrc:\n\n'
    printf '  [[ -f "%s/lumos.bash" ]] && source "%s/lumos.bash"\n' "$SHARE_DIR" "$SHARE_DIR"
}

main "$@"

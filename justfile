set quiet
set shell := ["bash", "-cu"]

prettier_version := "3.10.2"

[private]
default:
    @just --list --unsorted

# Format Rust, Markdown, and YAML files
[group('dev')]
fmt:
    cargo fmt --all
    just fmt-docs

# Format Markdown and YAML files with Prettier
[group('dev')]
fmt-docs:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v prettier >/dev/null 2>&1; then
        prettier --write --no-error-on-unmatched-pattern "**/*.md" "**/*.{yml,yaml}"
    elif command -v npx >/dev/null 2>&1; then
        npx --yes "prettier@{{ prettier_version }}" --write --no-error-on-unmatched-pattern "**/*.md" "**/*.{yml,yaml}"
    else
        echo "Install prettier or Node.js (npx) to format Markdown and YAML files." >&2
        exit 1
    fi

# Check Markdown and YAML formatting with Prettier
[group('dev')]
check-docs:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v prettier >/dev/null 2>&1; then
        prettier --check --no-error-on-unmatched-pattern "**/*.md" "**/*.{yml,yaml}"
    elif command -v npx >/dev/null 2>&1; then
        npx --yes "prettier@{{ prettier_version }}" --check --no-error-on-unmatched-pattern "**/*.md" "**/*.{yml,yaml}"
    else
        echo "Install prettier or Node.js (npx) to check Markdown and YAML files." >&2
        exit 1
    fi

# Run formatting, linting, shellcheck, and all tests
[group('dev')]
check:
    cargo fmt --all --check
    just check-docs
    shellcheck install.sh share/lumos.bash
    cargo clippy --all-targets --all-features -- -D warnings
    cargo nextest run --all-features
    cargo test --doc

# Run test suite via nextest
[group('dev')]
test *args='':
    cargo nextest run --all-features {{ args }}

# Build optimized shared library and stage ~/.local/lib/lumos/lumos.so + loader
[group('build')]
install-local:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --release
    lib_dir="${LUMOS_LIB_DIR:-$HOME/.local/lib/lumos}"
    share_dir="${LUMOS_SHARE_DIR:-$HOME/.local/share/lumos}"
    mkdir -p -- "$lib_dir" "$share_dir"
    if [[ -f target/release/liblumos.so ]]; then
        src=target/release/liblumos.so
    elif [[ -f target/release/liblumos.dylib ]]; then
        src=target/release/liblumos.dylib
    else
        echo "No shared library produced under target/release/" >&2
        exit 1
    fi
    cp -- "$src" "$lib_dir/.lumos.so.new"
    chmod 755 -- "$lib_dir/.lumos.so.new"
    mv -f -- "$lib_dir/.lumos.so.new" "$lib_dir/lumos.so"
    cp -- share/lumos.bash "$share_dir/lumos.bash"
    chmod 644 -- "$share_dir/lumos.bash"
    echo "Installed $lib_dir/lumos.so and $share_dir/lumos.bash"

# Bump version (patch | minor | major | X.Y.Z), run checks, and commit for a release PR
[group('release')]
release-prep bump:
    #!/usr/bin/env bash
    set -euo pipefail

    dirty="$(git diff --name-only | grep -vx 'CHANGELOG.md' || true)"
    staged="$(git diff --cached --name-only | grep -vx 'CHANGELOG.md' || true)"
    if [[ -n "$dirty" || -n "$staged" ]]; then
        echo "Working tree has uncommitted changes outside CHANGELOG.md; commit or stash first." >&2
        exit 1
    fi

    current="$(sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' Cargo.toml | head -n1)"
    if [[ -z "$current" ]]; then
        echo "Could not read current version from Cargo.toml" >&2
        exit 1
    fi

    IFS=. read -r major minor patch <<< "$current"
    raw="{{ bump }}"
    case "$raw" in
        major) next="$((major + 1)).0.0" ;;
        minor) next="${major}.$((minor + 1)).0" ;;
        patch) next="${major}.${minor}.$((patch + 1))" ;;
        *)
            next="${raw#v}"
            if ! [[ "$next" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
                echo "Expected patch, minor, major, or X.Y.Z (got '${raw}')" >&2
                exit 1
            fi
            ;;
    esac

    tag="v${next}"
    if git rev-parse -q --verify "refs/tags/${tag}" >/dev/null; then
        echo "Tag ${tag} already exists." >&2
        exit 1
    fi

    if [[ -f CHANGELOG.md ]] && ! grep -qE "^## \[${next}\]" CHANGELOG.md; then
        echo "CHANGELOG.md is missing a '## [${next}]' section; add release notes before running just release-prep." >&2
        exit 1
    fi

    echo "Bumping ${current} -> ${next}"
    sed -i.bak -E "s/^version = \"${current}\"/version = \"${next}\"/" Cargo.toml
    rm -f Cargo.toml.bak
    sed -i.bak -E "s/v${current}\/lumos-${current}-/v${next}\/lumos-${next}-/g" README.md
    rm -f README.md.bak

    just check

    git add Cargo.toml Cargo.lock README.md CHANGELOG.md
    git commit -m "chore(release): bump version to ${next}"
    echo "Committed release prep for ${tag}. Push your branch, merge the PR into main, then run: just release-tag"

# Create signed release tag on target ref (default: origin/main) after the release PR merges
[group('release')]
release-tag target='origin/main':
    #!/usr/bin/env bash
    set -euo pipefail

    git fetch origin --tags
    commit="$(git rev-parse --verify "{{ target }}^{commit}")"

    version="$(git show "${commit}:Cargo.toml" | sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' | head -n1)"
    if [[ -z "$version" ]]; then
        echo "Could not read version from {{ target }}:Cargo.toml" >&2
        exit 1
    fi

    tag="v${version}"
    if git rev-parse -q --verify "refs/tags/${tag}" >/dev/null; then
        echo "Tag ${tag} already exists." >&2
        exit 1
    fi

    if ! git show "${commit}:CHANGELOG.md" | grep -qE "^## \[${version}\]"; then
        echo "{{ target }}:CHANGELOG.md is missing a '## [${version}]' section." >&2
        exit 1
    fi

    if git config --get user.signingkey >/dev/null 2>&1; then
        git tag -s "${tag}" "${commit}" -m "${tag}"
    else
        git tag -a "${tag}" "${commit}" -m "${tag}"
    fi
    echo "Created tag ${tag} on {{ target }} (${commit:0:7}). Push with: git push origin ${tag}"

# Sync AUR PKGBUILD and Homebrew formula versions + SHA-256 digests from a published release
[group('release')]
sync-packaging tag='':
    #!/usr/bin/env bash
    set -euo pipefail
    tag="{{ tag }}"
    if [[ -z "$tag" ]]; then
        tag="v$(sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' Cargo.toml | head -n1)"
    fi
    version="${tag#v}"
    checksums="$(gh release download "${tag}" -p checksums.txt -O -)"
    sha_for() {
        awk -v f="lumos-${version}-$1.tar.gz" '$2 == f { print $1; exit }' <<< "$checksums"
    }
    linux_x64="$(sha_for linux_x86_64)"
    linux_arm64="$(sha_for linux_aarch64)"
    darwin_arm64="$(sha_for darwin_aarch64)"
    darwin_x64="$(sha_for darwin_x86_64)"
    for v in "$linux_x64" "$linux_arm64" "$darwin_arm64" "$darwin_x64"; do
        [[ -n "$v" ]] || { echo "Missing checksum in ${tag}/checksums.txt" >&2; exit 1; }
    done
    sed -i.bak -E \
        -e "s/^pkgver=.*/pkgver=${version}/" \
        -e "s/^sha256sums_x86_64=.*/sha256sums_x86_64=('${linux_x64}')/" \
        -e "s/^sha256sums_aarch64=.*/sha256sums_aarch64=('${linux_arm64}')/" \
        packaging/aur/lumos-bin/PKGBUILD
    rm -f packaging/aur/lumos-bin/PKGBUILD.bak
    awk -v ver="$version" -v da="$darwin_arm64" -v dx="$darwin_x64" -v la="$linux_arm64" -v lx="$linux_x64" '
        /^  version / { print "  version \"" ver "\""; next }
        /darwin_aarch64/ { next_sha = da }
        /darwin_x86_64/  { next_sha = dx }
        /linux_aarch64/  { next_sha = la }
        /linux_x86_64/   { next_sha = lx }
        /^      sha256 / && next_sha != "" { print "      sha256 \"" next_sha "\""; next_sha = ""; next }
        { print }
    ' packaging/homebrew/lumos.rb > packaging/homebrew/lumos.rb.tmp
    mv packaging/homebrew/lumos.rb.tmp packaging/homebrew/lumos.rb
    echo "Updated packaging manifests for ${tag}."

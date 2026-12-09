set quiet
set shell := ["bash", "-cu"]

[private]
default:
    @just --list --unsorted

# Format all Rust source files
[group('dev')]
fmt:
    cargo fmt --all

# Run formatting, clippy, and all tests
[group('dev')]
check:
    cargo fmt --all --check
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

# Bump version (patch | minor | major | X.Y.Z), run checks, commit, and tag
[group('release')]
release bump:
    #!/usr/bin/env bash
    set -euo pipefail

    if ! git diff --quiet || ! git diff --cached --quiet; then
        echo "Working tree has uncommitted changes; commit or stash first." >&2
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

    echo "Bumping ${current} -> ${next}"
    sed -i.bak -E "s/^version = \"${current}\"/version = \"${next}\"/" Cargo.toml
    rm -f Cargo.toml.bak
    sed -i.bak -E "s/v${current}\/lumos-${current}-/v${next}\/lumos-${next}-/g" README.md
    rm -f README.md.bak
    sed -i.bak -E "s/^pkgver=${current}$/pkgver=${next}/" packaging/aur/lumos-bin/PKGBUILD
    rm -f packaging/aur/lumos-bin/PKGBUILD.bak
    sed -i.bak -E "s/^  version \"${current}\"$/  version \"${next}\"/" packaging/homebrew/lumos.rb
    rm -f packaging/homebrew/lumos.rb.bak

    just check

    git add Cargo.toml Cargo.lock README.md packaging/aur/lumos-bin/PKGBUILD packaging/homebrew/lumos.rb
    git commit -m "chore(release): bump version to ${next}"
    git tag -a "${tag}" -m "${tag}"
    echo "Created commit and annotated tag ${tag}. Push with: git push --follow-tags (or git push origin main ${tag})"

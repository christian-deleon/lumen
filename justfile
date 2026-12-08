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
    cargo nextest run --no-tests=warn --all-features
    cargo test --doc

# Run test suite via nextest
[group('dev')]
test *args='':
    cargo nextest run --all-features {{ args }}

# Build optimized shared library and stage ~/.local/bin/lumen-bash.so
[group('build')]
install-local:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --release
    mkdir -p "$HOME/.local/bin"
    if [[ -f target/release/liblumen.so ]]; then
        src=target/release/liblumen.so
    elif [[ -f target/release/liblumen.dylib ]]; then
        src=target/release/liblumen.dylib
    else
        echo "No shared library produced under target/release/" >&2
        exit 1
    fi
    cp "$src" "$HOME/.local/bin/.lumen-bash.so.new"
    chmod 755 "$HOME/.local/bin/.lumen-bash.so.new"
    mv -f "$HOME/.local/bin/.lumen-bash.so.new" "$HOME/.local/bin/lumen-bash.so"
    echo "Installed $HOME/.local/bin/lumen-bash.so"

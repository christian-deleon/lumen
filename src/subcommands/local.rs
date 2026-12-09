//! Fast filesystem-only discovery of local `justfile` recipes and `Makefile` targets.

use std::path::Path;

use crate::config::read_bounded_regular_file;

const MAX_LOCAL_BUILD_FILE_BYTES: u64 = 512 * 1024;

/// Discover dynamic local targets for `just` (from `justfile`/`Justfile`) or `make`
/// (from `Makefile`/`makefile`) in `cwd`. Fast filesystem-only read, no subprocesses.
pub fn dynamic_local_subcommands(cmd: &str, cwd: &Path) -> Vec<String> {
    match cmd {
        "just" => discover_just_recipes(cwd),
        "make" => discover_make_targets(cwd),
        _ => Vec::new(),
    }
}

fn discover_just_recipes(cwd: &Path) -> Vec<String> {
    const NAMES: [&str; 4] = ["justfile", "Justfile", ".justfile", ".Justfile"];
    let Some(content) = NAMES
        .iter()
        .find_map(|name| read_bounded_regular_file(&cwd.join(name), MAX_LOCAL_BUILD_FILE_BYTES))
    else {
        return Vec::new();
    };
    parse_just_recipes(&content)
}

fn parse_just_recipes(content: &str) -> Vec<String> {
    let mut recipes = Vec::new();
    for raw in content.lines() {
        let line = raw.trim_end();
        if line.is_empty()
            || line.starts_with(char::is_whitespace)
            || line.starts_with('#')
            || line.starts_with('[')
            || line.starts_with("set ")
            || line.starts_with("export ")
            || line.starts_with("alias ")
            || line.starts_with("import")
            || line.starts_with("mod ")
        {
            continue;
        }
        let cleaned = line.strip_prefix('@').unwrap_or(line);
        let Some((head, rest)) = cleaned.split_once(':') else {
            continue;
        };
        // Skip variable assignments (`foo := bar`).
        if rest.starts_with('=') {
            continue;
        }
        let name = head.split_whitespace().next().unwrap_or("");
        if !name.is_empty()
            && !name.starts_with('_')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && !recipes.iter().any(|r| r == name)
        {
            recipes.push(name.to_string());
        }
    }
    recipes
}

fn discover_make_targets(cwd: &Path) -> Vec<String> {
    const NAMES: [&str; 3] = ["Makefile", "makefile", "GNUmakefile"];
    let Some(content) = NAMES
        .iter()
        .find_map(|name| read_bounded_regular_file(&cwd.join(name), MAX_LOCAL_BUILD_FILE_BYTES))
    else {
        return Vec::new();
    };
    parse_make_targets(&content)
}

fn parse_make_targets(content: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for raw in content.lines() {
        if raw.is_empty()
            || raw.starts_with(char::is_whitespace)
            || raw.starts_with('#')
            || raw.starts_with('.')
        {
            continue;
        }
        let Some((head, rest)) = raw.split_once(':') else {
            continue;
        };
        if rest.starts_with('=') {
            continue;
        }
        let name = head.trim();
        if !name.is_empty()
            && !name.contains(' ')
            && !name.contains('$')
            && !name.contains('%')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
            && !targets.iter().any(|t| t == name)
        {
            targets.push(name.to_string());
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn parses_justfile_recipes_and_ignores_private_and_variables() {
        let justfile = r#"
set shell := ["bash", "-cu"]
export RUST_LOG := "debug"
version := "0.2.0"

# Run full checks
check: fmt clippy test

@build target="release":
    cargo build

_helper:
    echo hidden
"#;
        assert_eq!(parse_just_recipes(justfile), vec!["check", "build"]);
    }

    #[test]
    fn parses_makefile_targets_and_ignores_special_and_vars() {
        let makefile = r"
.PHONY: build test
CC := gcc
build:
	$(CC) main.c
test: build
	./a.out
%.o: %.c
	$(CC) -c $<
";
        assert_eq!(parse_make_targets(makefile), vec!["build", "test"]);
    }

    #[test]
    fn dynamic_local_subcommands_skips_fifo_without_blocking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("Makefile");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(status.success());

        let dir_path = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let targets = dynamic_local_subcommands("make", &dir_path);
            let _ = tx.send(targets);
        });
        let result = rx.recv_timeout(std::time::Duration::from_millis(500));
        assert_eq!(
            result.expect("must not block on FIFO Makefile"),
            Vec::<String>::new()
        );
    }
}

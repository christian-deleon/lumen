//! On-disk TSV cache for discovered CLI subcommand trees (`<state_dir>/trees/*.tsv`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::TreeEntry;

/// In-memory lookup index built dynamically from cached `<state_dir>/trees/*.tsv` files.
/// Feeds syntax highlighting and inline ghost autosuggestions for any CLI without hardcoded tables.
#[derive(Debug, Default, Clone)]
pub struct TreeIndex {
    subcommands: HashMap<String, Vec<String>>,
    nested: HashMap<(String, String), Vec<String>>,
}

impl TreeIndex {
    pub fn from_command_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut index = Self::default();
        for full in paths {
            let mut parts = full.split_whitespace();
            let Some(cmd) = parts.next() else {
                continue;
            };
            let Some(sub) = parts.next() else {
                continue;
            };
            let subs = index.subcommands.entry(cmd.to_string()).or_default();
            if !subs.iter().any(|s| s == sub) {
                subs.push(sub.to_string());
            }
            if let Some(sub2) = parts.next() {
                let nested = index
                    .nested
                    .entry((cmd.to_string(), sub.to_string()))
                    .or_default();
                if !nested.iter().any(|s| s == sub2) {
                    nested.push(sub2.to_string());
                }
            }
        }
        index
    }

    pub fn load_from_state_dir(state_dir: &Path) -> Self {
        let entries = load_all_cached_tree_commands(state_dir);
        Self::from_command_paths(entries.iter().map(|(cmd, _)| cmd.as_str()))
    }

    pub fn subcommands(&self, cmd: &str) -> &[String] {
        self.subcommands.get(cmd).map_or(&[], Vec::as_slice)
    }

    pub fn nested_subcommands(&self, cmd: &str, sub: &str) -> &[String] {
        self.nested
            .get(&(cmd.to_string(), sub.to_string()))
            .map_or(&[], Vec::as_slice)
    }
}

/// Serialize a cached command tree tagged with the executable's `(mtime_secs, size_bytes)` and
/// exact root command string (preserving `_` and `.` characters in binary names).
pub fn serialize_tree_cache_with_cmd(
    root_cmd: &str,
    mtime_secs: u64,
    size_bytes: u64,
    entries: &[TreeEntry],
) -> String {
    let clean_cmd = root_cmd.replace(['\t', '\n', '\r'], " ");
    let mut out = if clean_cmd.trim().is_empty() {
        format!("# v2 mtime={mtime_secs} size={size_bytes}\n")
    } else {
        format!(
            "# v2 mtime={mtime_secs} size={size_bytes} cmd={}\n",
            clean_cmd.trim()
        )
    };
    append_tree_entries(&mut out, entries);
    out
}

/// Serialize a cached command tree tagged with the executable's `(mtime_secs, size_bytes)`.
pub fn serialize_tree_cache(mtime_secs: u64, size_bytes: u64, entries: &[TreeEntry]) -> String {
    let mut out = format!("# v2 mtime={mtime_secs} size={size_bytes}\n");
    append_tree_entries(&mut out, entries);
    out
}

fn append_tree_entries(out: &mut String, entries: &[TreeEntry]) {
    for entry in entries {
        let path = entry.path.replace(['\t', '\n', '\r'], " ");
        let desc = entry.description.replace(['\t', '\n', '\r'], " ");
        out.push_str(&path);
        out.push('\t');
        out.push_str(&desc);
        out.push('\n');
    }
}

/// Deserialize a cached command tree if its recorded `(mtime_secs, size_bytes)` still match.
pub fn deserialize_tree_cache(
    content: &str,
    expected_mtime_secs: u64,
    expected_size_bytes: u64,
) -> Option<Vec<TreeEntry>> {
    let mut lines = content.lines();
    let header = lines.next()?.trim();
    let expected_prefix = format!("# v2 mtime={expected_mtime_secs} size={expected_size_bytes}");
    if header != expected_prefix
        && !header
            .strip_prefix(&expected_prefix)
            .is_some_and(|rest| rest.starts_with(' '))
    {
        return None;
    }

    let mut entries = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (path, desc) = line.split_once('\t').unwrap_or((line, ""));
        if !path.is_empty() {
            entries.push(TreeEntry {
                path: path.to_string(),
                description: desc.to_string(),
            });
        }
    }
    Some(entries)
}

fn parse_header_cmd(first_line: &str) -> Option<&str> {
    let (_, rest) = first_line.trim().split_once(" cmd=")?;
    let cmd = rest.trim();
    (!cmd.is_empty()).then_some(cmd)
}

/// Build a safe cache file path under `<state_dir>/trees/<key>.tsv`.
pub fn cache_file_path(state_dir: &Path, resolved_cmd: &str, alias_args: &[String]) -> PathBuf {
    let mut key = String::from(resolved_cmd);
    for arg in alias_args {
        key.push('_');
        key.push_str(arg);
    }
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    state_dir.join("trees").join(format!("{safe}.tsv"))
}

/// Load all cached `<cmd> <subcommand>` pairs and descriptions from `<state_dir>/trees/*.tsv`
/// without invoking any subprocesses. Used by inline fuzzy suggestions and `Ctrl+R` Catalog mode.
pub fn load_all_cached_tree_commands(state_dir: &Path) -> Vec<(String, String)> {
    let trees_dir = state_dir.join("trees");
    let Ok(read_dir) = std::fs::read_dir(&trees_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("tsv") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let root = content
            .lines()
            .next()
            .and_then(parse_header_cmd)
            .map_or_else(|| stem.replace('_', " "), str::to_string);
        for line in content.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (sub_path, desc) = line.split_once('\t').unwrap_or((line, ""));
            if sub_path.is_empty() {
                continue;
            }
            let full = format!("{root} {sub_path}");
            if seen.insert(full.clone()) {
                out.push((full, desc.to_string()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_roundtrip_and_invalidation() {
        let entries = vec![
            TreeEntry {
                path: "reconcile kustomization".into(),
                description: "Reconcile a Kustomization".into(),
            },
            TreeEntry {
                path: "get all".into(),
                description: String::new(),
            },
        ];
        let raw = serialize_tree_cache(1_700_000_000, 42_000, &entries);
        assert_eq!(
            deserialize_tree_cache(&raw, 1_700_000_000, 42_000),
            Some(entries)
        );
        assert_eq!(deserialize_tree_cache(&raw, 1_700_000_001, 42_000), None);
        assert_eq!(deserialize_tree_cache(&raw, 1_700_000_000, 42_001), None);
    }

    #[test]
    fn tree_index_indexes_first_and_second_level_subcommands() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = cache_file_path(dir.path(), "omarchy", &[]);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let payload = serialize_tree_cache(
            1,
            10,
            &[
                TreeEntry {
                    path: "theme".into(),
                    description: "Manage themes".into(),
                },
                TreeEntry {
                    path: "theme set".into(),
                    description: "Apply a theme".into(),
                },
                TreeEntry {
                    path: "theme list".into(),
                    description: "List themes".into(),
                },
            ],
        );
        std::fs::write(&path, payload).expect("write");

        let index = TreeIndex::load_from_state_dir(dir.path());
        assert_eq!(index.subcommands("omarchy"), &["theme"]);
        assert_eq!(
            index.nested_subcommands("omarchy", "theme"),
            &["set", "list"]
        );
        assert_eq!(index.subcommands("unknown"), &[] as &[String]);
    }

    #[test]
    fn tree_cache_preserves_underscores_and_dots_in_command_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (cmd, sub) in [("pg_dump", "schema"), ("python3.12", "venv")] {
            let path = cache_file_path(dir.path(), cmd, &[]);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            let payload = serialize_tree_cache_with_cmd(
                cmd,
                100,
                200,
                &[TreeEntry {
                    path: sub.into(),
                    description: "desc".into(),
                }],
            );
            assert!(
                deserialize_tree_cache(&payload, 100, 200).is_some(),
                "header with cmd= must deserialize cleanly"
            );
            std::fs::write(&path, payload).expect("write");
        }

        let index = TreeIndex::load_from_state_dir(dir.path());
        assert_eq!(index.subcommands("pg_dump"), &["schema"]);
        assert_eq!(index.subcommands("python3.12"), &["venv"]);
        assert_eq!(index.subcommands("pg"), &[] as &[String]);
        assert_eq!(index.subcommands("python3"), &[] as &[String]);
    }
}

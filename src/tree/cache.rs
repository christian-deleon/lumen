//! On-disk TSV cache for discovered CLI subcommand trees (`<state_dir>/trees/*.tsv`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::TreeEntry;

/// Serialize a cached command tree tagged with the executable's `(mtime_secs, size_bytes)`.
pub fn serialize_tree_cache(mtime_secs: u64, size_bytes: u64, entries: &[TreeEntry]) -> String {
    let mut out = format!("# v2 mtime={mtime_secs} size={size_bytes}\n");
    for entry in entries {
        let path = entry.path.replace(['\t', '\n', '\r'], " ");
        let desc = entry.description.replace(['\t', '\n', '\r'], " ");
        out.push_str(&path);
        out.push('\t');
        out.push_str(&desc);
        out.push('\n');
    }
    out
}

/// Deserialize a cached command tree if its recorded `(mtime_secs, size_bytes)` still match.
pub fn deserialize_tree_cache(
    content: &str,
    expected_mtime_secs: u64,
    expected_size_bytes: u64,
) -> Option<Vec<TreeEntry>> {
    let mut lines = content.lines();
    let header = lines.next()?;
    let expected_header = format!("# v2 mtime={expected_mtime_secs} size={expected_size_bytes}");
    if header.trim() != expected_header {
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
        let root = stem.replace('_', " ");
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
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
}

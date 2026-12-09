//! Multi-level subcommand tree discovery and caching for `Shift+Tab`.

mod cache;
mod parse;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::subcommands::{
    builtin_nested_subcommands, builtin_subcommands, dynamic_local_subcommands,
};

pub use cache::{
    cache_file_path, deserialize_tree_cache, load_all_cached_tree_commands, serialize_tree_cache,
};
pub use parse::{parse_help_subcommands, strip_ansi_and_overstrike};

/// A single subcommand combination relative to the root executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// Subcommand path relative to the root command, e.g. `"reconcile kustomization"`.
    pub path: String,
    /// Optional one-line summary from `--help` (empty if unavailable).
    pub description: String,
}

/// Parsed command-line context when invoking the subcommand tree picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeQuery {
    /// Leading prefix before the command (e.g. `"sudo "` or `""`).
    pub leading_prefix: String,
    /// Command token as typed by the user (preserved on insertion, e.g. `"k"` or `"flux"`).
    pub display_cmd: String,
    /// Executable name resolved past aliases for `--help` and catalog lookup.
    pub resolved_cmd: String,
    /// Extra subcommand words already baked into an alias (e.g. `["get"]` for `alias kg='kubectl get'`).
    pub alias_args: Vec<String>,
    /// Text already typed after the command, pre-filled into the native tree picker.
    pub initial_query: String,
    /// Whether the raw buffer ended with whitespace (used to scope into a typed subcommand like `aws ec2 `).
    pub trailing_space: bool,
}

/// Maximum children from a single node before skipping deeper recursion (e.g. `aws` has ~380 services).
pub const MAX_FANOUT_FOR_DEEP_CRAWL: usize = 60;

/// Walk a CLI's subcommand tree breadth-first in batches (one BFS level at a time), calling
/// `on_entry` as each new subcommand is discovered so callers can stream directly into the picker.
/// Returning `false` from `on_entry` stops the walk early (e.g. if the user already picked a match).
pub fn walk_command_tree_batched<B, E>(
    root_args: &[&str],
    max_depth: usize,
    max_calls: usize,
    mut run_batch: B,
    mut on_entry: E,
) -> Vec<TreeEntry>
where
    B: FnMut(&[Vec<String>]) -> Vec<Option<String>>,
    E: FnMut(&TreeEntry) -> bool,
{
    if root_args.is_empty() || max_depth == 0 || max_calls == 0 {
        return Vec::new();
    }

    let mut entries = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut calls = 0usize;
    let mut current_level: Vec<Vec<String>> = vec![Vec::new()];

    for depth in 0..max_depth {
        if current_level.is_empty() || calls >= max_calls {
            break;
        }
        let budget = max_calls - calls;
        if current_level.len() > budget {
            current_level.truncate(budget);
        }
        calls += current_level.len();

        let full_requests: Vec<Vec<String>> = current_level
            .iter()
            .map(|rel| {
                let mut full: Vec<String> = root_args.iter().map(|s| (*s).to_string()).collect();
                full.extend(rel.iter().cloned());
                full
            })
            .collect();

        let outputs = run_batch(&full_requests);
        let mut next_level = Vec::new();

        for (rel_tokens, help_opt) in current_level.into_iter().zip(outputs) {
            let Some(help_out) = help_opt else {
                continue;
            };
            let parsed = parse_help_subcommands(&help_out);
            let recurse_children = parsed.len() <= MAX_FANOUT_FOR_DEEP_CRAWL;
            for child in parsed {
                if rel_tokens.iter().any(|t| t == &child.path) {
                    continue;
                }
                let mut next_tokens = rel_tokens.clone();
                next_tokens.push(child.path);
                let full_path = next_tokens.join(" ");
                if seen_paths.insert(full_path.clone()) {
                    let entry = TreeEntry {
                        path: full_path,
                        description: child.description,
                    };
                    let keep_going = on_entry(&entry);
                    entries.push(entry);
                    if !keep_going {
                        return entries;
                    }
                    if recurse_children && depth + 1 < max_depth {
                        next_level.push(next_tokens);
                    }
                }
            }
        }

        current_level = next_level;
    }

    entries
}

/// Walk a CLI's subcommand tree breadth-first up to `max_depth` levels and `max_calls` `--help` invocations.
pub fn walk_command_tree<F>(
    root_args: &[&str],
    max_depth: usize,
    max_calls: usize,
    mut run_help: F,
) -> Vec<TreeEntry>
where
    F: FnMut(&[&str]) -> Option<String>,
{
    walk_command_tree_batched(
        root_args,
        max_depth,
        max_calls,
        |batch| {
            batch
                .iter()
                .map(|args| {
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    run_help(&refs)
                })
                .collect()
        },
        |_| true,
    )
}

/// Merge discovered `--help` entries with built-in catalog and local dynamic subcommands.
pub fn merge_tree_entries(
    mut discovered: Vec<TreeEntry>,
    resolved_cmd: &str,
    alias_args: &[String],
    cwd: Option<&Path>,
) -> Vec<TreeEntry> {
    let mut seen: HashSet<String> = discovered.iter().map(|e| e.path.clone()).collect();

    if alias_args.is_empty() {
        if let Some(dir) = cwd {
            for target in dynamic_local_subcommands(resolved_cmd, dir) {
                if seen.insert(target.clone()) {
                    discovered.push(TreeEntry {
                        path: target,
                        description: String::new(),
                    });
                }
            }
        }

        for &sub in builtin_subcommands(resolved_cmd) {
            let nested = builtin_nested_subcommands(resolved_cmd, sub);
            if seen.insert(sub.to_string()) {
                discovered.push(TreeEntry {
                    path: sub.to_string(),
                    description: String::new(),
                });
            }
            for &leaf in nested {
                let combo = format!("{sub} {leaf}");
                if seen.insert(combo.clone()) {
                    discovered.push(TreeEntry {
                        path: combo,
                        description: String::new(),
                    });
                }
            }
        }
    } else if alias_args.len() == 1 {
        for &leaf in builtin_nested_subcommands(resolved_cmd, &alias_args[0]) {
            if seen.insert(leaf.to_string()) {
                discovered.push(TreeEntry {
                    path: leaf.to_string(),
                    description: String::new(),
                });
            }
        }
    }

    discovered
}

/// Extract the root command, alias resolution, leading prefix (`sudo `), and initial query from `line`.
pub fn parse_tree_line<S: std::hash::BuildHasher>(
    line: &str,
    aliases: &HashMap<String, String, S>,
) -> Option<TreeQuery> {
    let trimmed_start = line.trim_start();
    if trimmed_start.is_empty() {
        return None;
    }

    let leading_ws_len = line.len() - trimmed_start.len();
    let mut leading_prefix = line[..leading_ws_len].to_string();
    let mut rest = trimmed_start;

    if let Some(after_sudo) = rest.strip_prefix("sudo")
        && let Some(first_ch) = after_sudo.chars().next()
        && first_ch.is_ascii_whitespace()
    {
        let after_ws = after_sudo.trim_start();
        let ws_len = after_sudo.len() - after_ws.len();
        leading_prefix.push_str("sudo");
        leading_prefix.push_str(&after_sudo[..ws_len]);
        rest = after_ws;
    }

    if rest.is_empty() {
        return None;
    }

    let (display_cmd, after_cmd) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };

    if display_cmd.is_empty() {
        return None;
    }

    // Resolve alias one hop to find the underlying binary and any baked-in subcommand words.
    let (resolved_cmd, alias_args) = if let Some(val) = aliases.get(display_cmd) {
        let mut parts = val.split_whitespace();
        let mut cmd = parts.next().unwrap_or(display_cmd);
        if cmd == "sudo" {
            cmd = parts.next().unwrap_or(display_cmd);
        }
        let args: Vec<String> = parts
            .take_while(|p| !p.starts_with('-') && !p.contains('='))
            .map(ToString::to_string)
            .collect();
        (cmd.to_string(), args)
    } else {
        (display_cmd.to_string(), Vec::new())
    };

    Some(TreeQuery {
        leading_prefix,
        display_cmd: display_cmd.to_string(),
        resolved_cmd,
        alias_args,
        initial_query: after_cmd.to_string(),
        trailing_space: line.ends_with(char::is_whitespace),
    })
}

/// If the user has already typed a complete top-level subcommand of a wide CLI (e.g. `aws ec2 `
/// or `aws ec2 inst` where `ec2` is a known top-level service), narrow the query to that subtree.
pub fn scope_tree_query(query: &TreeQuery, top_level: &[TreeEntry]) -> Option<TreeQuery> {
    if query.initial_query.is_empty() {
        return None;
    }
    let (first, rest) = if let Some(idx) = query.initial_query.find(char::is_whitespace) {
        (
            &query.initial_query[..idx],
            query.initial_query[idx..].trim(),
        )
    } else {
        if !query.trailing_space {
            return None;
        }
        (query.initial_query.as_str(), "")
    };
    if first.is_empty() || !top_level.iter().any(|e| e.path == first) {
        return None;
    }
    let mut alias_args = query.alias_args.clone();
    alias_args.push(first.to_string());
    Some(TreeQuery {
        leading_prefix: query.leading_prefix.clone(),
        display_cmd: format!("{} {first}", query.display_cmd),
        resolved_cmd: query.resolved_cmd.clone(),
        alias_args,
        initial_query: rest.to_string(),
        trailing_space: query.trailing_space,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_command_tree_bfs_with_depth_and_budget() {
        let tree = walk_command_tree(&["flux"], 3, 20, |args| {
            match args {
                ["flux"] => Some(
                    "Available Commands:\n  reconcile  Reconcile resources\n  get        Get resources\n"
                        .into(),
                ),
                ["flux", "reconcile"] => Some(
                    "Available Commands:\n  kustomization  Reconcile a Kustomization\n  source         Reconcile a source\n"
                        .into(),
                ),
                ["flux", "get"] => {
                    Some("Available Commands:\n  all            Get all resources\n".into())
                }
                ["flux", "reconcile", "source"] => Some(
                    "Available Commands:\n  git            Reconcile a GitRepository\n  helm           Reconcile a HelmRepository\n"
                        .into(),
                ),
                _ => Some("Usage:\n  flux ...\nFlags:\n  -h, --help  help\n".into()),
            }
        });

        let paths: Vec<&str> = tree.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "reconcile",
                "get",
                "reconcile kustomization",
                "reconcile source",
                "get all",
                "reconcile source git",
                "reconcile source helm",
            ]
        );
        assert_eq!(tree[5].description, "Reconcile a GitRepository");
    }

    #[test]
    fn merges_discovered_and_builtin_without_duplicates() {
        let discovered = vec![TreeEntry {
            path: "reconcile kustomization".into(),
            description: "Reconcile a Kustomization".into(),
        }];
        let merged = merge_tree_entries(discovered, "flux", &[], None);
        assert_eq!(merged[0].path, "reconcile kustomization");
        assert_eq!(merged[0].description, "Reconcile a Kustomization");
        assert_eq!(
            merged
                .iter()
                .filter(|e| e.path == "reconcile kustomization")
                .count(),
            1
        );
        assert!(merged.iter().any(|e| e.path == "suspend helmrelease"));
    }

    #[test]
    fn parses_tree_line_with_aliases_sudo_and_query() {
        let mut aliases = HashMap::new();
        aliases.insert("k".into(), "kubectl".into());
        aliases.insert("kg".into(), "kubectl get".into());

        assert_eq!(parse_tree_line("   ", &aliases), None);

        assert_eq!(
            parse_tree_line("flux kusto rec", &aliases),
            Some(TreeQuery {
                leading_prefix: String::new(),
                display_cmd: "flux".into(),
                resolved_cmd: "flux".into(),
                alias_args: Vec::new(),
                initial_query: "kusto rec".into(),
                trailing_space: false,
            })
        );

        assert_eq!(
            parse_tree_line("k roll", &aliases),
            Some(TreeQuery {
                leading_prefix: String::new(),
                display_cmd: "k".into(),
                resolved_cmd: "kubectl".into(),
                alias_args: Vec::new(),
                initial_query: "roll".into(),
                trailing_space: false,
            })
        );

        assert_eq!(
            parse_tree_line("kg pod", &aliases),
            Some(TreeQuery {
                leading_prefix: String::new(),
                display_cmd: "kg".into(),
                resolved_cmd: "kubectl".into(),
                alias_args: vec!["get".into()],
                initial_query: "pod".into(),
                trailing_space: false,
            })
        );

        assert_eq!(
            parse_tree_line("sudo docker comp", &aliases),
            Some(TreeQuery {
                leading_prefix: "sudo ".into(),
                display_cmd: "docker".into(),
                resolved_cmd: "docker".into(),
                alias_args: Vec::new(),
                initial_query: "comp".into(),
                trailing_space: false,
            })
        );
    }

    #[test]
    fn batched_walker_streams_entries_and_stops_early() {
        let mut streamed = Vec::new();
        let entries = walk_command_tree_batched(
            &["flux"],
            2,
            10,
            |batch| {
                batch
                    .iter()
                    .map(|args| match args.len() {
                        1 => Some(
                            "Available Commands:\n  reconcile  Reconcile resources\n  get        Get resources\n"
                                .into(),
                        ),
                        _ => Some("Available Commands:\n  kustomization  Sync\n".into()),
                    })
                    .collect()
            },
            |entry| {
                streamed.push(entry.path.clone());
                streamed.len() < 2
            },
        );
        assert_eq!(streamed, vec!["reconcile", "get"]);
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn skips_deep_crawl_when_level_exceeds_fanout_limit() {
        use std::fmt::Write as _;
        let mut help_lines = String::from("Available Services\n");
        for i in 0..80 {
            let _ = writeln!(help_lines, "     * svc{i}");
        }
        let mut batch_calls = 0usize;
        let entries = walk_command_tree_batched(
            &["aws"],
            3,
            45,
            |batch| {
                batch_calls += batch.len();
                batch.iter().map(|_| Some(help_lines.clone())).collect()
            },
            |_| true,
        );
        assert_eq!(batch_calls, 1);
        assert_eq!(entries.len(), 80);
    }

    #[test]
    fn scopes_query_into_known_top_level_subcommand() {
        let top = vec![
            TreeEntry {
                path: "ec2".into(),
                description: String::new(),
            },
            TreeEntry {
                path: "s3".into(),
                description: String::new(),
            },
        ];
        let aliases = HashMap::new();

        // No trailing space on "aws s3" keeps root listing (so s3, s3api, etc. stay visible).
        let q1 = parse_tree_line("aws s3", &aliases).expect("q1");
        assert_eq!(scope_tree_query(&q1, &top), None);

        // Trailing space on "aws s3 " narrows into the s3 subtree.
        let q2 = parse_tree_line("aws s3 ", &aliases).expect("q2");
        let s2 = scope_tree_query(&q2, &top).expect("s2");
        assert_eq!(s2.display_cmd, "aws s3");
        assert_eq!(s2.alias_args, vec!["s3"]);
        assert_eq!(s2.initial_query, "");

        // Second word on "aws ec2 inst" narrows into ec2 with initial_query "inst".
        let q3 = parse_tree_line("aws ec2 inst", &aliases).expect("q3");
        let s3 = scope_tree_query(&q3, &top).expect("s3");
        assert_eq!(s3.display_cmd, "aws ec2");
        assert_eq!(s3.alias_args, vec!["ec2"]);
        assert_eq!(s3.initial_query, "inst");
    }
}

//! Multi-level subcommand tree discovery, caching, and `fzf` formatting for `Shift+Tab`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::subcommands::{
    builtin_nested_subcommands, builtin_subcommands, dynamic_local_subcommands,
};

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
    /// Text already typed after the command, passed as `fzf --query`.
    pub initial_query: String,
}

/// Meta-subcommands that add noise and should not be crawled or listed in the tree.
fn is_ignored_subcommand(name: &str) -> bool {
    matches!(
        name,
        "help" | "completion" | "completions" | "__complete" | "__completeNoDesc"
    )
}

fn is_valid_subcommand_token(tok: &str) -> bool {
    if tok.is_empty() || tok.len() > 32 {
        return false;
    }
    let bytes = tok.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
}

/// Returns `true` when a non-indented heading starts a subcommand section
/// (e.g. `Available Commands:`, `Commands:`, `CORE COMMANDS`, `Basic Commands (Beginner):`).
fn is_command_section_header(trimmed: &str) -> bool {
    let clean = trimmed.trim_end_matches(':');
    if clean.is_empty() || clean.len() > 64 {
        return false;
    }
    let lower = clean.to_ascii_lowercase();
    lower == "commands"
        || lower == "subcommands"
        || lower.ends_with(" commands")
        || lower.ends_with(" subcommands")
        || (lower.contains("commands (") && lower.ends_with(')'))
}

/// Parse immediate subcommands and their descriptions from a CLI's `--help` output.
pub fn parse_help_subcommands(help_text: &str) -> Vec<TreeEntry> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut in_section = false;
    let mut section_indent: Option<usize> = None;

    for raw_line in help_text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        if indent == 0 {
            in_section = is_command_section_header(trimmed);
            section_indent = None;
            continue;
        }

        if !in_section {
            continue;
        }

        // Skip deeply-indented wrapped description continuation lines.
        if let Some(base) = section_indent {
            if indent > base + 2 {
                continue;
            }
        } else if indent > 8 {
            continue;
        }

        if let Some((name, desc)) = parse_command_line(trimmed) {
            if section_indent.is_none() {
                section_indent = Some(indent);
            }
            if !is_ignored_subcommand(&name) && seen.insert(name.clone()) {
                entries.push(TreeEntry {
                    path: name,
                    description: desc,
                });
            }
        }
    }

    entries
}

/// Parse an indented command entry like:
/// - `reconcile     Reconcile sources and resources`
/// - `pr:           Manage pull requests`
/// - `ls, list      List resources`
fn parse_command_line(trimmed: &str) -> Option<(String, String)> {
    // Reject flag lines like `-h, --help` or `--flag`.
    if trimmed.starts_with('-') {
        return None;
    }

    // Split into the command column and description column on >=2 spaces, a tab, or `:` + space.
    let (cmd_col, desc_col) = split_command_and_desc(trimmed)?;

    // Take primary name before any `,` alias separator and strip trailing `:` (gh style).
    let primary = cmd_col
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches(':');

    // If the command column had spaces (like `get [flags]`), only accept when there is a single
    // command word or `cmd, alias` form.
    if primary.contains(char::is_whitespace) || !is_valid_subcommand_token(primary) {
        return None;
    }

    let desc = desc_col.split_whitespace().collect::<Vec<_>>().join(" ");
    Some((primary.to_string(), desc))
}

fn split_command_and_desc(trimmed: &str) -> Option<(&str, &str)> {
    let bytes = trimmed.as_bytes();

    // Case 1: `gh`-style `pr:  Manage pull requests` (single colon followed by whitespace).
    if let Some(colon) = bytes.iter().position(|&b| b == b':')
        && colon > 0
        && colon + 1 < bytes.len()
        && bytes[colon + 1].is_ascii_whitespace()
        && !trimmed[..colon].contains(char::is_whitespace)
    {
        return Some((&trimmed[..colon], trimmed[colon + 1..].trim()));
    }

    // Case 2: Separated by a tab or at least two consecutive spaces.
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\t' {
            return Some((trimmed[..i].trim(), trimmed[i + 1..].trim()));
        }
        if bytes[i] == b' ' && i + 1 < bytes.len() && bytes[i + 1] == b' ' {
            return Some((trimmed[..i].trim(), trimmed[i + 2..].trim()));
        }
        i += 1;
    }

    // Case 3: Bare single-word subcommand with no description.
    if is_valid_subcommand_token(trimmed) {
        return Some((trimmed, ""));
    }

    None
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
    if root_args.is_empty() || max_depth == 0 || max_calls == 0 {
        return Vec::new();
    }

    let mut entries = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut calls = 0usize;

    // Queue items: (subcommand path tokens relative to root_args, current depth).
    let mut queue: VecDeque<(Vec<String>, usize)> = VecDeque::new();
    queue.push_back((Vec::new(), 0));

    while let Some((rel_tokens, depth)) = queue.pop_front() {
        if depth >= max_depth || calls >= max_calls {
            continue;
        }
        calls += 1;

        let mut full_args: Vec<&str> = Vec::with_capacity(root_args.len() + rel_tokens.len());
        full_args.extend_from_slice(root_args);
        for tok in &rel_tokens {
            full_args.push(tok.as_str());
        }

        let Some(help_out) = run_help(&full_args) else {
            continue;
        };

        for child in parse_help_subcommands(&help_out) {
            // Avoid trivial self-loops if a subcommand echoes its own parent's help.
            if rel_tokens.iter().any(|t| t == &child.path) {
                continue;
            }
            let mut next_tokens = rel_tokens.clone();
            next_tokens.push(child.path);
            let full_path = next_tokens.join(" ");
            if seen_paths.insert(full_path.clone()) {
                entries.push(TreeEntry {
                    path: full_path,
                    description: child.description,
                });
                if depth + 1 < max_depth {
                    queue.push_back((next_tokens, depth + 1));
                }
            }
        }
    }

    entries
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

/// Serialize a cached command tree tagged with the executable's `(mtime_secs, size_bytes)`.
pub fn serialize_tree_cache(mtime_secs: u64, size_bytes: u64, entries: &[TreeEntry]) -> String {
    let mut out = format!("# mtime={mtime_secs} size={size_bytes}\n");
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
    let expected_header = format!("# mtime={expected_mtime_secs} size={expected_size_bytes}");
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
    })
}

/// Format entries into aligned `fzf --ansi --delimiter=\t` lines.
pub fn format_fzf_lines(display_cmd: &str, entries: &[TreeEntry]) -> Vec<String> {
    let max_width = entries
        .iter()
        .map(|e| display_cmd.len() + 1 + e.path.len())
        .max()
        .unwrap_or(0)
        .min(44);

    entries
        .iter()
        .map(|e| {
            let full = format!("{display_cmd} {}", e.path);
            if e.description.is_empty() {
                full
            } else {
                let pad = max_width.saturating_sub(full.len()) + 2;
                format!(
                    "{full}{}\t\x1b[38;5;242m{}\x1b[0m",
                    " ".repeat(pad),
                    e.description
                )
            }
        })
        .collect()
}

/// Strip the `\t<description>` column and padding from a line chosen in `fzf`.
pub fn extract_picked_command(selected: &str) -> String {
    selected
        .split_once('\t')
        .map_or(selected, |(cmd, _)| cmd)
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cobra_help_sections() {
        let help = "\
Command line utility for Flux.

Usage:
  flux [command]

Available Commands:
  get           Get Flux resources
  reconcile     Reconcile sources and resources
  suspend       Suspend reconciliation of Flux resources
  help          Help about any command
  completion    Generate autocompletion scripts

Flags:
  -h, --help      help for flux
  -n, --namespace string   the namespace scope
";
        let entries = parse_help_subcommands(help);
        assert_eq!(
            entries,
            vec![
                TreeEntry {
                    path: "get".into(),
                    description: "Get Flux resources".into(),
                },
                TreeEntry {
                    path: "reconcile".into(),
                    description: "Reconcile sources and resources".into(),
                },
                TreeEntry {
                    path: "suspend".into(),
                    description: "Suspend reconciliation of Flux resources".into(),
                },
            ]
        );
    }

    #[test]
    fn parses_gh_colon_and_multiple_command_sections() {
        let help = "\
Work seamlessly with GitHub from the command line.

USAGE
  gh <command> <subcommand> [flags]

CORE COMMANDS
  pr:          Manage pull requests
  issue:       Manage issues
  repo:        Manage repositories

GITHUB ACTIONS COMMANDS
  run:         View details about workflow runs
  workflow:    View details about GitHub Actions workflows

FLAGS
  --help       Show help for command
";
        let entries = parse_help_subcommands(help);
        assert_eq!(
            entries,
            vec![
                TreeEntry {
                    path: "pr".into(),
                    description: "Manage pull requests".into(),
                },
                TreeEntry {
                    path: "issue".into(),
                    description: "Manage issues".into(),
                },
                TreeEntry {
                    path: "repo".into(),
                    description: "Manage repositories".into(),
                },
                TreeEntry {
                    path: "run".into(),
                    description: "View details about workflow runs".into(),
                },
                TreeEntry {
                    path: "workflow".into(),
                    description: "View details about GitHub Actions workflows".into(),
                },
            ]
        );
    }

    #[test]
    fn parses_clap_and_comma_aliases_and_skips_wrapped_lines() {
        let help = "\
Usage: demo [COMMAND]

Commands:
  ls, list    List all items
              across all namespaces
  rm          Remove an item
  help        Print this message

Options:
  -h, --help  Print help
";
        let entries = parse_help_subcommands(help);
        assert_eq!(
            entries,
            vec![
                TreeEntry {
                    path: "ls".into(),
                    description: "List all items".into(),
                },
                TreeEntry {
                    path: "rm".into(),
                    description: "Remove an item".into(),
                },
            ]
        );
    }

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
            ["flux", "get"] => Some("Available Commands:\n  all            Get all resources\n".into()),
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
            })
        );
    }

    #[test]
    fn formats_fzf_lines_and_extracts_command() {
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
        let lines = format_fzf_lines("flux", &entries);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains('\t'));
        assert!(lines[0].contains("Reconcile a Kustomization"));
        assert_eq!(
            extract_picked_command(&lines[0]),
            "flux reconcile kustomization"
        );
        assert_eq!(extract_picked_command(&lines[1]), "flux get all");
    }
}

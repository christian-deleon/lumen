//! Parsing `--help` / man-style output into immediate subcommand entries.

use std::collections::HashSet;

use super::TreeEntry;

/// Strip ANSI CSI/SGR escape sequences and groff backspace-overstrike sequences (`x\bx`).
pub fn strip_ansi_and_overstrike(raw: &str) -> String {
    let mut no_overstrike = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\x08' {
            no_overstrike.pop();
        } else {
            no_overstrike.push(ch);
        }
    }

    let mut out = String::with_capacity(no_overstrike.len());
    let mut chars = no_overstrike.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Meta-subcommands that add noise and should not be crawled or listed in the tree.
fn is_ignored_subcommand(name: &str) -> bool {
    matches!(
        name,
        "help" | "completion" | "completions" | "__complete" | "__completeNoDesc"
    )
}

fn is_valid_subcommand_token(tok: &str) -> bool {
    if tok.is_empty() || tok.len() > 64 {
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
/// (e.g. `Available Commands:`, `Available Services`, `Commands:`, `CORE COMMANDS`, `Basic Commands (Beginner):`).
fn is_command_section_header(trimmed: &str) -> bool {
    let clean = trimmed.trim_end_matches(':');
    if clean.is_empty() || clean.len() > 64 {
        return false;
    }
    let lower = clean.to_ascii_lowercase();
    lower == "commands"
        || lower == "subcommands"
        || lower == "services"
        || lower.ends_with(" commands")
        || lower.ends_with(" subcommands")
        || lower.ends_with(" services")
        || (lower.contains("commands (") && lower.ends_with(')'))
}

/// Parse immediate subcommands and their descriptions from a CLI's `--help` or `help` output.
pub fn parse_help_subcommands(help_text: &str) -> Vec<TreeEntry> {
    let cleaned = strip_ansi_and_overstrike(help_text);
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut in_section = false;
    let mut section_indent: Option<usize> = None;

    for raw_line in cleaned.lines() {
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
/// - `* ec2` / `o ec2` (man/AWS CLI bullet style)
fn parse_command_line(trimmed: &str) -> Option<(String, String)> {
    // Reject flag lines like `-h, --help` or `--flag`.
    if trimmed.starts_with('-') {
        return None;
    }

    // Strip leading man/groff bullet (`* `, `o `, `• `) used by AWS CLI and similar tools.
    let trimmed = trimmed
        .strip_prefix("* ")
        .or_else(|| trimmed.strip_prefix("o "))
        .or_else(|| trimmed.strip_prefix("• "))
        .map_or(trimmed, str::trim_start);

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
    fn parses_aws_man_style_ansi_and_bullet_sections() {
        let help = "\
\x1b[1mAvailable Services\x1b[0m
     * ec2

     * s3

     * eks

\x1b[1mSee Also\x1b[0m
     * aws help topics
";
        let entries = parse_help_subcommands(help);
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["ec2", "s3", "eks"]);

        let s3_help = "\
A\x08Av\x08va\x08ai\x08il\x08la\x08ab\x08bl\x08le\x08e C\x08Co\x08om\x08mm\x08ma\x08an\x08nd\x08ds\x08s
     * cp
     * ls
     * sync
";
        let s3_entries = parse_help_subcommands(s3_help);
        let s3_paths: Vec<&str> = s3_entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(s3_paths, vec!["cp", "ls", "sync"]);
    }
}

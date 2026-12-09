//! Parsing `--help` / man-style output into immediate subcommand entries.

use std::collections::HashSet;

use crate::render::is_terminal_control_char;

use super::TreeEntry;

/// Strip ANSI/ECMA-48 escape sequences (CSI, OSC, DCS/SOS/PM/APC, 2-byte ESC), control/bidirectional
/// characters, and groff backspace-overstrike sequences (`x\bx`).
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
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    while let Some(&c) = chars.peek() {
                        chars.next();
                        if !(' '..='/').contains(&c) {
                            break;
                        }
                    }
                }
                None => {}
            }
        } else if ch == '\u{009b}' {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else if matches!(
            ch,
            '\u{009d}' | '\u{0090}' | '\u{0098}' | '\u{009e}' | '\u{009f}'
        ) {
            while let Some(c) = chars.next() {
                if c == '\x07' || c == '\u{009c}' {
                    break;
                }
                if c == '\x1b' && chars.peek() == Some(&'\\') {
                    chars.next();
                    break;
                }
            }
        } else if ch == '\n' || ch == '\t' || !is_terminal_control_char(ch) {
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
/// (e.g. `Available Commands:`, `Available Services`, `Commands:`, `Groups:`, `CORE COMMANDS`,
/// `Basic Commands (Beginner):`, or `Some common cargo commands are...:`).
fn is_command_section_header(trimmed: &str) -> bool {
    let has_colon = trimmed.ends_with(':');
    let clean = trimmed.trim_end_matches(':');
    if clean.is_empty() || clean.len() > 80 {
        return false;
    }
    let lower = clean.to_ascii_lowercase();
    if lower == "commands"
        || lower == "subcommands"
        || lower == "services"
        || lower == "groups"
        || lower == "actions"
        || lower.ends_with(" commands")
        || lower.ends_with(" subcommands")
        || lower.ends_with(" services")
        || lower.ends_with(" groups")
        || lower.ends_with(" actions")
        || (lower.contains("commands (") && lower.ends_with(')'))
    {
        return true;
    }
    has_colon
        && lower.contains("commands")
        && !lower.contains("option")
        && !lower.contains("flag")
        && !lower.starts_with("usage")
}

/// Inspect `--help` output to determine dynamically whether a CLI advertises a positional `help`
/// subcommand (e.g. `aws help`, `go help <command>`), avoiding any hardcoded CLI allowlist.
pub fn help_output_advertises_help_subcommand(cmd: &str, help_text: &str) -> bool {
    if cmd.is_empty() || help_text.is_empty() {
        return false;
    }
    let cleaned = strip_ansi_and_overstrike(help_text).to_ascii_lowercase();
    let cmd_lower = cmd.to_ascii_lowercase();
    let direct = format!("{cmd_lower} help");
    cleaned.contains(&direct)
        || cleaned.contains("help <command>")
        || cleaned.contains("help [command]")
        || cleaned.contains("help <subcommand>")
        || cleaned.contains("help [subcommand]")
        || cleaned.contains("help <topic>")
        || cleaned.contains("<command> help")
        || cleaned.contains("[command] help")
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
    let before_comma = cmd_col
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches(':');

    // Allow trailing arg placeholders like `dispatch <dispatcher> [args]` or `hyprpaper ...`.
    let mut words = before_comma.split_whitespace();
    let primary = words.next().unwrap_or("");
    let rest_are_placeholders = words.all(|w| {
        (w.starts_with('<') && w.ends_with('>'))
            || (w.starts_with('[') && w.ends_with(']'))
            || w == "..."
    });
    if !rest_are_placeholders || !is_valid_subcommand_token(primary) {
        return None;
    }

    let desc = desc_col
        .trim_start_matches('→')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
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

    // Case 2: Arrow-separated descriptions (`hyprctl`: `dispatch <arg> → Description`).
    if let Some((left, right)) = trimmed.split_once(" → ") {
        return Some((left.trim(), right.trim()));
    }

    // Case 3: Separated by a tab or at least two consecutive spaces.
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

    // Case 4: Bare single-word subcommand with no description.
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

    #[test]
    fn parses_groups_arrow_descriptions_and_positional_arg_placeholders() {
        let omarchy_help = "\
Omarchy command center

Groups:
  agent          AI coding agents
  theme          Theme and background controls
";
        let omarchy = parse_help_subcommands(omarchy_help);
        let omarchy_paths: Vec<&str> = omarchy.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(omarchy_paths, vec!["agent", "theme"]);

        let hyprctl_help = "\
usage: hyprctl [flags] <command> [args...|--help]

commands:
    activewindow        → Gets the active window name
    dispatch <dispatcher> [args] → Issue a dispatch
    keyword <name> <value> → Issue a keyword
";
        let hypr = parse_help_subcommands(hyprctl_help);
        let hypr_paths: Vec<&str> = hypr.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(hypr_paths, vec!["activewindow", "dispatch", "keyword"]);
        assert_eq!(hypr[1].description, "Issue a dispatch");
    }

    #[test]
    fn detects_when_help_output_advertises_a_help_subcommand() {
        assert!(help_output_advertises_help_subcommand(
            "aws",
            "To see help text, you can run:\n  aws help\n  aws <command> help\n"
        ));
        assert!(help_output_advertises_help_subcommand(
            "go",
            "Use \"go help <command>\" for more information about a command."
        ));
        assert!(!help_output_advertises_help_subcommand(
            "rm",
            "Usage: rm [OPTION]... [FILE]...\nRemove (unlink) the FILE(s).\n"
        ));
    }

    #[test]
    fn strip_ansi_removes_osc_dcs_esc_c1_and_bidi_controls() {
        let raw = "Commands:\n  run  \x1b]52;c;ZXZpbA==\x07\x1b]8;;https://x\x1b\\Run\x1bPtmux;x\x1b\\\x1bc\u{009b}1m\u{202e} safely\n";
        let cleaned = strip_ansi_and_overstrike(raw);
        assert!(!cleaned.contains('\x1b'));
        assert!(!cleaned.contains('\x07'));
        assert!(!cleaned.contains('\u{009b}'));
        assert!(!cleaned.contains('\u{202e}'));
        assert!(cleaned.contains("Run safely"));
    }
}

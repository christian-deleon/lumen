//! Enter-time command line expansions (aliases, dot paths, abbreviations) and alias preview.

use std::collections::HashMap;
use std::hash::BuildHasher;

use crate::config::{AliasExpandConfig, LumenConfig};

/// Result of running Enter-time expansions on a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandResult {
    pub line: String,
    pub changed: bool,
    pub expanded_alias: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Operator,
    Word { quoted_or_escaped: bool },
}

#[derive(Debug, Clone, Copy)]
struct Token {
    start: usize,
    end: usize,
    kind: TokenKind,
}

fn tokenize(line: &str) -> Vec<Token> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < len {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if matches!(bytes[i], b';' | b'|' | b'&') {
            let start = i;
            if i + 1 < len
                && ((bytes[i] == b'&' && bytes[i + 1] == b'&')
                    || (bytes[i] == b'|' && matches!(bytes[i + 1], b'|' | b'&')))
            {
                i += 2;
            } else {
                i += 1;
            }
            tokens.push(Token {
                start,
                end: i,
                kind: TokenKind::Operator,
            });
            continue;
        }

        let start = i;
        let mut quoted_or_escaped = false;
        let mut quote: Option<u8> = None;
        while i < len {
            let b = bytes[i];
            match quote {
                None => {
                    if b.is_ascii_whitespace() || matches!(b, b';' | b'|' | b'&') {
                        break;
                    }
                    if b == b'\\' {
                        quoted_or_escaped = true;
                        i = (i + 2).min(len);
                        continue;
                    }
                    if b == b'\'' || b == b'"' {
                        quoted_or_escaped = true;
                        quote = Some(b);
                    }
                    i += 1;
                }
                Some(b'\'') => {
                    if b == b'\'' {
                        quote = None;
                    }
                    i += 1;
                }
                Some(_) => {
                    if b == b'\\' {
                        i = (i + 2).min(len);
                        continue;
                    }
                    if b == b'"' {
                        quote = None;
                    }
                    i += 1;
                }
            }
        }
        tokens.push(Token {
            start,
            end: i,
            kind: TokenKind::Word { quoted_or_escaped },
        });
    }
    tokens
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn expandable_alias<'a, S: BuildHasher>(
    word: &str,
    aliases: &'a HashMap<String, String, S>,
    cfg: &AliasExpandConfig,
) -> Option<&'a str> {
    if !cfg.enabled {
        return None;
    }
    if cfg.ignore.iter().any(|ignored| ignored == word) {
        return None;
    }
    let raw = aliases.get(word)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if cfg.skip_self_wrapping && trimmed.split_whitespace().next() == Some(word) {
        return None;
    }
    Some(trimmed)
}

fn expand_dot_path(word: &str) -> Option<String> {
    let dots = word.bytes().take_while(|&b| b == b'.').count();
    if dots < 3 {
        return None;
    }
    let rest = &word[dots..];
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    let ups = dots - 1;
    let mut out = String::with_capacity(ups * 3 + rest.len());
    for idx in 0..ups {
        if idx > 0 {
            out.push('/');
        }
        out.push_str("..");
    }
    out.push_str(rest);
    Some(out)
}

/// Expand aliases (command position), dot paths (`...` -> `../..`), and standalone mid-line
/// abbreviations on `line` according to `config`.
pub fn expand_line<S: BuildHasher>(
    line: &str,
    aliases: &HashMap<String, String, S>,
    config: &LumenConfig,
) -> ExpandResult {
    let tokens = tokenize(line);
    if tokens.is_empty() {
        return ExpandResult {
            line: line.to_string(),
            changed: false,
            expanded_alias: false,
        };
    }

    let mut out = String::with_capacity(line.len() + 32);
    let mut last_copied = 0usize;
    let mut cmd_pos = true;
    let mut after_sudo = false;
    let mut changed = false;
    let mut expanded_alias = false;

    for tok in tokens {
        out.push_str(&line[last_copied..tok.start]);
        let word = &line[tok.start..tok.end];
        let mut replacement: Option<String> = None;

        match tok.kind {
            TokenKind::Operator => {
                cmd_pos = true;
                after_sudo = false;
            }
            TokenKind::Word {
                quoted_or_escaped: true,
            } => {
                cmd_pos = false;
                after_sudo = false;
            }
            TokenKind::Word {
                quoted_or_escaped: false,
            } => {
                if cmd_pos {
                    if is_env_assignment(word) {
                        // Stay in command position for `VAR=val cmd`.
                    } else if word == "sudo" {
                        after_sudo = true;
                    } else if after_sudo && word.starts_with('-') {
                        // Skip flags like `sudo -E` before the command.
                    } else {
                        cmd_pos = false;
                        after_sudo = false;
                        if let Some(exp) = expandable_alias(word, aliases, &config.alias_expand) {
                            replacement = Some(exp.to_string());
                            expanded_alias = true;
                        }
                    }
                } else if let Some(exp) = config.abbreviations.get(word) {
                    replacement = Some(exp.clone());
                } else if config.dot_expand.enabled
                    && let Some(exp) = expand_dot_path(word)
                {
                    replacement = Some(exp);
                }
            }
        }

        if let Some(rep) = replacement {
            out.push_str(&rep);
            changed = true;
        } else {
            out.push_str(word);
        }
        last_copied = tok.end;
    }

    out.push_str(&line[last_copied..]);
    ExpandResult {
        line: out,
        changed,
        expanded_alias,
    }
}

/// Return a display-only dim preview suffix (`" → <expansion>"` or `"→ <expansion>"`) when the
/// line ends on an expandable alias and preview is enabled.
pub fn preview_alias_expand<S: BuildHasher>(
    line: &str,
    aliases: &HashMap<String, String, S>,
    config: &AliasExpandConfig,
) -> Option<String> {
    if !config.enabled || !config.preview || line.trim().is_empty() {
        return None;
    }

    let tokens = tokenize(line);
    let mut cmd_pos = true;
    let mut after_sudo = false;
    let mut last_was_expandable: Option<&str> = None;

    for tok in tokens {
        last_was_expandable = None;
        let word = &line[tok.start..tok.end];
        match tok.kind {
            TokenKind::Operator => {
                cmd_pos = true;
                after_sudo = false;
            }
            TokenKind::Word {
                quoted_or_escaped: true,
            } => {
                cmd_pos = false;
                after_sudo = false;
            }
            TokenKind::Word {
                quoted_or_escaped: false,
            } => {
                if cmd_pos {
                    if is_env_assignment(word) {
                        // Stay in command position.
                    } else if word == "sudo" {
                        after_sudo = true;
                    } else if after_sudo && word.starts_with('-') {
                        // Stay in command position.
                    } else {
                        cmd_pos = false;
                        after_sudo = false;
                        last_was_expandable = expandable_alias(word, aliases, config);
                    }
                }
            }
        }
    }

    let exp = last_was_expandable?;
    let sep = if line.ends_with(char::is_whitespace) {
        "→ "
    } else {
        " → "
    };
    Some(format!("{sep}{exp}"))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn sample_aliases() -> HashMap<String, String> {
        HashMap::from([
            ("k".into(), "kubectl".into()),
            ("kp".into(), "kubectl get pods".into()),
            (
                "frk".into(),
                "flux reconcile kustomization --with-source".into(),
            ),
            ("mkdir".into(), "mkdir -pv".into()),
            ("diff".into(), "diff --color=auto".into()),
            ("assume".into(), "source assume".into()),
            ("la".into(), "ls -lAh".into()),
        ])
    }

    fn sample_config() -> LumenConfig {
        let mut cfg = LumenConfig::default();
        cfg.alias_expand.ignore = vec!["la".into(), "assume".into()];
        cfg.abbreviations = HashMap::from([
            ("L".into(), "| less".into()),
            ("J".into(), "| jq".into()),
            ("G".into(), "| grep".into()),
        ]);
        cfg
    }

    #[test]
    fn expands_command_position_aliases_including_after_operators_and_sudo() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        let res = expand_line("frk my-app", &aliases, &cfg);
        assert_eq!(
            res.line,
            "flux reconcile kustomization --with-source my-app"
        );
        assert!(res.changed);
        assert!(res.expanded_alias);

        let res = expand_line("kp -n kube-system && k get nodes", &aliases, &cfg);
        assert_eq!(
            res.line,
            "kubectl get pods -n kube-system && kubectl get nodes"
        );
        assert!(res.changed);
        assert!(res.expanded_alias);

        let res = expand_line("sudo kp", &aliases, &cfg);
        assert_eq!(res.line, "sudo kubectl get pods");
        assert!(res.changed);
        assert!(res.expanded_alias);

        // Leading env var assignment keeps next word in command position.
        let res = expand_line("KUBECONFIG=foo kp", &aliases, &cfg);
        assert_eq!(res.line, "KUBECONFIG=foo kubectl get pods");
        assert!(res.expanded_alias);
    }

    #[test]
    fn skips_self_wrapping_ignored_escaped_and_argument_position_aliases() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        // Self-wrapping aliases skipped by default.
        let res = expand_line("mkdir foo", &aliases, &cfg);
        assert_eq!(res.line, "mkdir foo");
        assert!(!res.changed);
        assert!(!res.expanded_alias);

        let res = expand_line("diff a b", &aliases, &cfg);
        assert_eq!(res.line, "diff a b");
        assert!(!res.changed);

        // Explicitly ignored aliases skipped.
        let res = expand_line("la /tmp", &aliases, &cfg);
        assert_eq!(res.line, "la /tmp");
        assert!(!res.changed);

        let res = expand_line("assume prod", &aliases, &cfg);
        assert_eq!(res.line, "assume prod");
        assert!(!res.changed);

        // Backslash-escaped alias bypasses expansion.
        let res = expand_line("\\kp -A", &aliases, &cfg);
        assert_eq!(res.line, "\\kp -A");
        assert!(!res.changed);

        // Alias name in argument position is not expanded.
        let res = expand_line("echo kp frk", &aliases, &cfg);
        assert_eq!(res.line, "echo kp frk");
        assert!(!res.changed);
    }

    #[test]
    fn expands_dot_paths_and_leaves_git_ranges_and_quotes_untouched() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        assert_eq!(expand_line("cd ...", &aliases, &cfg).line, "cd ../..");
        assert_eq!(expand_line("cd ....", &aliases, &cfg).line, "cd ../../..");
        assert_eq!(
            expand_line("cp .../foo/bar .", &aliases, &cfg).line,
            "cp ../../foo/bar ."
        );
        assert_eq!(expand_line("ls ..../", &aliases, &cfg).line, "ls ../../../");
        // Two dots unchanged.
        assert!(!expand_line("cd ..", &aliases, &cfg).changed);
        // Git range or non-slash suffix after dots unchanged.
        assert!(!expand_line("git log main...HEAD", &aliases, &cfg).changed);
        assert!(!expand_line("git log ...HEAD", &aliases, &cfg).changed);
        // Quoted dots unchanged.
        assert!(!expand_line("echo '...'", &aliases, &cfg).changed);
        assert!(!expand_line("echo \"....\"", &aliases, &cfg).changed);
        // Command-position dots must not expand when alias_expand is disabled (preserves `alias ...='cd ../..'`).
        let mut no_alias = cfg.clone();
        no_alias.alias_expand.enabled = false;
        assert!(!expand_line("...", &aliases, &no_alias).changed);
        assert!(!expand_line("....", &aliases, &no_alias).changed);
    }

    #[test]
    fn expands_mid_line_abbreviations_only_in_argument_position_and_unquoted() {
        let aliases = sample_aliases();
        let cfg = sample_config();

        let res = expand_line("kp -o json J", &aliases, &cfg);
        assert_eq!(res.line, "kubectl get pods -o json | jq");
        assert!(res.changed);
        assert!(res.expanded_alias);

        let res = expand_line("cat log.txt G error L", &aliases, &cfg);
        assert_eq!(res.line, "cat log.txt | grep error | less");
        assert!(res.changed);
        assert!(!res.expanded_alias);

        // Command position L is not expanded.
        assert!(!expand_line("L", &aliases, &cfg).changed);
        // Quoted L is not expanded.
        assert!(!expand_line("echo 'L' \"J\"", &aliases, &cfg).changed);
    }

    #[test]
    fn respects_disabled_flags_in_config() {
        let aliases = sample_aliases();
        let mut cfg = sample_config();
        cfg.alias_expand.enabled = false;
        cfg.dot_expand.enabled = false;
        cfg.abbreviations.clear();

        let res = expand_line("frk ... L", &aliases, &cfg);
        assert_eq!(res.line, "frk ... L");
        assert!(!res.changed);
    }

    #[test]
    fn preview_alias_expand_shows_dim_hint_for_expandable_alias_only() {
        let aliases = sample_aliases();
        let cfg = sample_config().alias_expand;

        assert_eq!(
            preview_alias_expand("frk", &aliases, &cfg),
            Some(" → flux reconcile kustomization --with-source".to_string())
        );
        assert_eq!(
            preview_alias_expand("frk ", &aliases, &cfg),
            Some("→ flux reconcile kustomization --with-source".to_string())
        );
        assert_eq!(
            preview_alias_expand("sudo kp", &aliases, &cfg),
            Some(" → kubectl get pods".to_string())
        );
        // Once arguments are typed, don't show the alias preview.
        assert_eq!(preview_alias_expand("frk my-app", &aliases, &cfg), None);
        // Self-wrapping and ignored aliases never preview.
        assert_eq!(preview_alias_expand("mkdir", &aliases, &cfg), None);
        assert_eq!(preview_alias_expand("la", &aliases, &cfg), None);
        // Disabled preview returns None.
        let mut disabled = cfg.clone();
        disabled.preview = false;
        assert_eq!(preview_alias_expand("frk", &aliases, &disabled), None);
    }
}

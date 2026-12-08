//! Line-editing helpers: quick `sudo` toggle and alias reminders.

/// Toggle a leading `sudo ` prefix on `line` while keeping `cursor_byte` anchored to the
/// same character in the command.
pub fn toggle_sudo(line: &str, cursor_byte: usize) -> (String, usize) {
    let cursor = cursor_byte.min(line.len());
    let indent_len = line
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    let indent = &line[..indent_len];
    let rest = &line[indent_len..];

    if rest == "sudo" || rest.starts_with("sudo ") {
        let strip_len = if rest.starts_with("sudo ") { 5 } else { 4 };
        let updated = format!("{indent}{}", &rest[strip_len..]);
        let new_cursor = if cursor <= indent_len {
            cursor
        } else if cursor <= indent_len + strip_len {
            indent_len
        } else {
            cursor - strip_len
        };
        (updated, new_cursor)
    } else {
        let updated = format!("{indent}sudo {rest}");
        let new_cursor = if cursor < indent_len {
            cursor
        } else {
            cursor + 5
        };
        (updated, new_cursor)
    }
}

/// Check whether `line` begins with an expansion of any `(alias_name, alias_expansion)` pair
/// at a word boundary, returning the best (longest expansion, shortest alias name) reminder.
pub fn find_alias_tip<'a>(
    line: &str,
    aliases: &'a [(&'a str, &'a str)],
) -> Option<(&'a str, &'a str)> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let first_word = trimmed.split_whitespace().next().unwrap_or("");

    let mut best: Option<(&'a str, &'a str)> = None;
    for &(name, exp) in aliases {
        let exp = exp.trim();
        if exp.is_empty() || name.len() >= exp.len() || name == first_word {
            continue;
        }
        let matches_boundary = trimmed == exp
            || (trimmed.starts_with(exp) && trimmed[exp.len()..].starts_with(char::is_whitespace));
        if !matches_boundary {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_name, best_exp)) => {
                exp.len() > best_exp.len()
                    || (exp.len() == best_exp.len() && name.len() < best_name.len())
            }
        };
        if replace {
            best = Some((name, exp));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn toggle_sudo_adds_and_removes_preserving_cursor_and_leading_indent() {
        assert_eq!(
            toggle_sudo("systemctl restart sshd", 10),
            ("sudo systemctl restart sshd".to_string(), 15)
        );
        assert_eq!(
            toggle_sudo("sudo systemctl restart sshd", 15),
            ("systemctl restart sshd".to_string(), 10)
        );
        // Cursor inside "sudo " clamps cleanly to start of command.
        assert_eq!(
            toggle_sudo("sudo apt update", 2),
            ("apt update".to_string(), 0)
        );
        // Empty line inserts "sudo " and places cursor after it.
        assert_eq!(toggle_sudo("", 0), ("sudo ".to_string(), 5));
        // Preserves leading space (HISTCONTROL=ignorespace).
        assert_eq!(
            toggle_sudo("  cat /etc/shadow", 6),
            ("  sudo cat /etc/shadow".to_string(), 11)
        );
        assert_eq!(
            toggle_sudo("  sudo cat /etc/shadow", 11),
            ("  cat /etc/shadow".to_string(), 6)
        );
    }

    #[test]
    fn alias_tip_prefers_longest_word_boundary_match_and_skips_self_expansions() {
        let aliases = [
            ("k", "kubectl"),
            ("kgp", "kubectl get pods"),
            ("ll", "eza -la --icons"),
            ("grep", "grep --color=auto"),
        ];

        assert_eq!(
            find_alias_tip("kubectl get pods -n kube-system", &aliases),
            Some(("kgp", "kubectl get pods"))
        );
        assert_eq!(
            find_alias_tip("kubectl describe pod x", &aliases),
            Some(("k", "kubectl"))
        );
        // Must respect word boundaries ("kubectllogs" does not start with "kubectl ").
        assert_eq!(find_alias_tip("kubectllogs foo", &aliases), None);
        // Never nag about self-wrapping flag aliases like alias grep='grep --color=auto'.
        assert_eq!(find_alias_tip("grep --color=auto foo file", &aliases), None);
    }
}

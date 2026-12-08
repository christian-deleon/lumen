//! History-backed inline ghost autosuggestions and prefix-filtered Up/Down navigation.

use std::collections::HashSet;

/// Find the ghost suffix for `line` when `cursor_byte == line.len()`, scanning `history`
/// from newest (end of slice) to oldest.
pub fn ghost_suffix<'a>(line: &str, cursor_byte: usize, history: &'a [&'a str]) -> Option<&'a str> {
    if line.is_empty() || cursor_byte != line.len() {
        return None;
    }
    history
        .iter()
        .rev()
        .find(|entry| entry.len() > line.len() && entry.starts_with(line))
        .map(|entry| &entry[line.len()..])
}

/// Extract the prefix of `ghost` accepted by a single "accept next word" action
/// (`Alt+Right` / `Alt+F` / `Ctrl+Right`): leading whitespace/delimiters plus one word.
pub fn next_suggestion_word(ghost: &str) -> &str {
    if ghost.is_empty() {
        return "";
    }
    let mut chars = ghost.char_indices().peekable();
    while let Some(&(_, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
        } else {
            break;
        }
    }
    if chars.peek().is_none() {
        return ghost;
    }
    let mut end = ghost.len();
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() {
            end = idx;
            break;
        }
        if ch == '/' {
            chars.next();
            end = chars.peek().map_or(ghost.len(), |&(next_idx, _)| next_idx);
            break;
        }
        chars.next();
    }
    &ghost[..end]
}

/// Stateful prefix-filtered `Up` / `Down` history navigator.
#[derive(Debug, Default, Clone)]
pub struct PrefixSearch {
    active: Option<ActiveSearch>,
}

#[derive(Debug, Clone)]
struct ActiveSearch {
    prefix: String,
    matches: Vec<String>,
    index: Option<usize>,
}

impl PrefixSearch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.active = None;
    }

    /// Step backward (older) through history entries starting with the user's initial line.
    pub fn step_up(&mut self, current_line: &str, history: &[&str]) -> Option<String> {
        let needs_init = match &self.active {
            None => true,
            Some(state) => {
                let expected = state
                    .index
                    .and_then(|i| state.matches.get(i))
                    .map_or(state.prefix.as_str(), String::as_str);
                expected != current_line
            }
        };

        if needs_init {
            let mut seen = HashSet::new();
            let mut matches = Vec::new();
            for &entry in history.iter().rev() {
                if entry.starts_with(current_line) && entry != current_line && seen.insert(entry) {
                    matches.push(entry.to_string());
                }
            }
            self.active = Some(ActiveSearch {
                prefix: current_line.to_string(),
                matches,
                index: None,
            });
        }

        let state = self.active.as_mut()?;
        let next_idx = match state.index {
            None => 0,
            Some(i) => i + 1,
        };
        let entry = state.matches.get(next_idx)?.clone();
        state.index = Some(next_idx);
        Some(entry)
    }

    /// Step forward (newer) through matching entries, returning to the original typed prefix
    /// once past the most recent match.
    pub fn step_down(&mut self, current_line: &str) -> Option<String> {
        let state = self.active.as_mut()?;
        let idx = state.index?;
        if state.matches.get(idx).map(String::as_str) != Some(current_line) {
            self.active = None;
            return None;
        }
        if idx == 0 {
            state.index = None;
            Some(state.prefix.clone())
        } else {
            state.index = Some(idx - 1);
            Some(state.matches[idx - 1].clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn ghost_picks_most_recent_longer_prefix_match_at_eol() {
        let history = [
            "kubectl get pods -A",
            "git status",
            "kubectl get nodes -o wide",
            "kubectl get",
        ];
        assert_eq!(ghost_suffix("kubectl g", 9, &history), Some("et"));
        assert_eq!(
            ghost_suffix("kubectl get ", 12, &history),
            Some("nodes -o wide")
        );
    }

    #[test]
    fn ghost_suppressed_when_empty_or_cursor_mid_line() {
        let history = ["git status --short"];
        assert_eq!(ghost_suffix("", 0, &history), None);
        assert_eq!(ghost_suffix("git", 2, &history), None);
        assert_eq!(ghost_suffix("git status --short", 18, &history), None);
    }

    #[test]
    fn next_word_consumes_leading_spaces_and_one_token() {
        assert_eq!(
            next_suggestion_word(" --namespace kube-system"),
            " --namespace"
        );
        assert_eq!(next_suggestion_word("status --short"), "status");
        assert_eq!(next_suggestion_word("path/to/file.rs arg2"), "path/");
        assert_eq!(next_suggestion_word("   "), "   ");
    }

    #[test]
    fn prefix_search_walks_unique_matching_entries_and_returns_to_prefix() {
        let history = [
            "kubectl get pods",
            "ls -la",
            "kubectl logs deploy/api",
            "kubectl logs deploy/api",
            "git status",
            "kubectl describe node n1",
        ];
        let mut nav = PrefixSearch::new();

        assert_eq!(
            nav.step_up("kubectl ", &history).as_deref(),
            Some("kubectl describe node n1")
        );
        assert_eq!(
            nav.step_up("kubectl describe node n1", &history).as_deref(),
            Some("kubectl logs deploy/api")
        );
        assert_eq!(
            nav.step_up("kubectl logs deploy/api", &history).as_deref(),
            Some("kubectl get pods")
        );
        // At oldest match: pressing Up again returns None (stays put).
        assert_eq!(nav.step_up("kubectl get pods", &history), None);

        // Down walks back toward newer matches, then back to original prefix.
        assert_eq!(
            nav.step_down("kubectl get pods").as_deref(),
            Some("kubectl logs deploy/api")
        );
        assert_eq!(
            nav.step_down("kubectl logs deploy/api").as_deref(),
            Some("kubectl describe node n1")
        );
        assert_eq!(
            nav.step_down("kubectl describe node n1").as_deref(),
            Some("kubectl ")
        );
        assert_eq!(nav.step_down("kubectl "), None);
    }

    #[test]
    fn prefix_search_resets_automatically_when_user_edits_line() {
        let history = ["git commit -m a", "cargo test", "git status"];
        let mut nav = PrefixSearch::new();

        assert_eq!(nav.step_up("git ", &history).as_deref(), Some("git status"));
        // User edits the recalled line to "cargo " and presses Up: starts a fresh search for "cargo ".
        assert_eq!(
            nav.step_up("cargo ", &history).as_deref(),
            Some("cargo test")
        );
    }
}

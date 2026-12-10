//! Stateful prefix-filtered `Up` / `Down` history navigator.

use std::collections::{HashMap, HashSet};

use super::expand_leading_alias_prefix;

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

    /// Returns `true` when `current_line` is the history entry currently shown by `Up`/`Down`.
    pub fn is_showing(&self, current_line: &str) -> bool {
        self.active
            .as_ref()
            .and_then(|state| state.index.and_then(|i| state.matches.get(i)))
            .is_some_and(|entry| entry == current_line)
    }

    /// Step backward (older) through history entries starting with the user's initial line
    /// or its leading alias expansion.
    pub fn step_up_with_aliases(
        &mut self,
        current_line: &str,
        history: &[&str],
        aliases: &HashMap<String, String>,
    ) -> Option<String> {
        self.step_up_with_session_and_aliases(current_line, &[], history, aliases)
    }

    /// Step backward (older) through current-session history first, then fall back to shared
    /// history, deduplicating entries while matching `current_line` or its leading alias expansion.
    pub fn step_up_with_session_and_aliases(
        &mut self,
        current_line: &str,
        session_history: &[&str],
        shared_history: &[&str],
        aliases: &HashMap<String, String>,
    ) -> Option<String> {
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
            let expanded_prefix = expand_leading_alias_prefix(current_line, aliases);
            let mut seen = HashSet::new();
            let mut matches = Vec::new();
            for &entry in session_history
                .iter()
                .rev()
                .chain(shared_history.iter().rev())
            {
                let direct_match = entry.starts_with(current_line) && entry != current_line;
                let alias_match = expanded_prefix
                    .as_deref()
                    .is_some_and(|exp| entry.starts_with(exp) && entry != exp);
                if (direct_match || alias_match) && seen.insert(entry) {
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

    /// Step backward (older) through history entries starting with the user's initial line.
    pub fn step_up(&mut self, current_line: &str, history: &[&str]) -> Option<String> {
        let empty = HashMap::new();
        self.step_up_with_aliases(current_line, history, &empty)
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
        assert!(nav.is_showing("kubectl describe node n1"));
        assert!(!nav.is_showing("kubectl describe node n1 --extra"));
        assert_eq!(
            nav.step_up("kubectl describe node n1", &history).as_deref(),
            Some("kubectl logs deploy/api")
        );
        assert_eq!(
            nav.step_up("kubectl logs deploy/api", &history).as_deref(),
            Some("kubectl get pods")
        );
        assert_eq!(nav.step_up("kubectl get pods", &history), None);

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
        assert!(!nav.is_showing("kubectl "));
        assert_eq!(nav.step_down("kubectl "), None);
    }

    #[test]
    fn prefix_search_resets_automatically_when_user_edits_line() {
        let history = ["git commit -m a", "cargo test", "git status"];
        let mut nav = PrefixSearch::new();

        assert_eq!(nav.step_up("git ", &history).as_deref(), Some("git status"));
        assert_eq!(
            nav.step_up("cargo ", &history).as_deref(),
            Some("cargo test")
        );
    }

    #[test]
    fn prefix_search_prefers_session_history_before_shared_fallback_and_dedups() {
        let session = ["git status", "git diff"];
        let shared = ["git log", "git diff", "git commit -m other_pane"];
        let aliases = HashMap::from([("g".to_string(), "git".to_string())]);
        let mut nav = PrefixSearch::new();

        assert_eq!(
            nav.step_up_with_session_and_aliases("g ", &session, &shared, &aliases)
                .as_deref(),
            Some("git diff")
        );
        assert_eq!(
            nav.step_up_with_session_and_aliases("git diff", &session, &shared, &aliases)
                .as_deref(),
            Some("git status")
        );
        assert_eq!(
            nav.step_up_with_session_and_aliases("git status", &session, &shared, &aliases)
                .as_deref(),
            Some("git commit -m other_pane")
        );
        assert_eq!(
            nav.step_up_with_session_and_aliases(
                "git commit -m other_pane",
                &session,
                &shared,
                &aliases
            )
            .as_deref(),
            Some("git log")
        );
        assert_eq!(
            nav.step_up_with_session_and_aliases("git log", &session, &shared, &aliases),
            None
        );

        assert_eq!(
            nav.step_down("git log").as_deref(),
            Some("git commit -m other_pane")
        );
        assert_eq!(
            nav.step_down("git commit -m other_pane").as_deref(),
            Some("git status")
        );
        assert_eq!(nav.step_down("git status").as_deref(), Some("git diff"));
        assert_eq!(nav.step_down("git diff").as_deref(), Some("g "));
        assert_eq!(nav.step_down("g "), None);
    }
}

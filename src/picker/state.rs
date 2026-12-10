//! Inline picker state, fuzzy filtering, ranking, and key-event transitions.

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::fuzzy::{FuzzyScratch, PreparedQuery};

use super::query::{QueryContext, parse_picker_query};
use super::{
    ItemScopes, ItemSource, PickerAction, PickerItem, PickerKey, ScopeLabels, ScopeMode, SortMode,
};

#[derive(Debug, Clone)]
pub(super) struct FilteredEntry {
    pub(super) item_idx: usize,
    pub(super) fuzzy_score: i32,
    pub(super) positions: Vec<usize>,
    pub(super) matched_timestamp: Option<u64>,
}

pub struct PickerState {
    pub history_items: Vec<PickerItem>,
    pub catalog_items: Vec<PickerItem>,
    pub aliases: HashMap<String, String>,
    pub cwd_pool: Vec<String>,
    pub current_cwd: Option<String>,
    pub home: Option<String>,
    pub tz_offset_secs: i64,
    pub query: String,
    pub cursor_byte: usize,
    pub sort_mode: SortMode,
    pub scope_mode: ScopeMode,
    pub source_mode: ItemSource,
    pub scope_labels: ScopeLabels,
    pub now: u64,
    pub selected: usize,
    pub scroll_offset: usize,
    pub loading: bool,
    pub status_notice: Option<String>,
    pub(super) filtered: Vec<FilteredEntry>,
}

impl PickerState {
    pub fn new(
        history_items: Vec<PickerItem>,
        catalog_items: Vec<PickerItem>,
        initial_query: &str,
        scope_labels: ScopeLabels,
        now: u64,
    ) -> Self {
        let query = initial_query.to_string();
        let cursor_byte = query.len();
        let mut st = Self {
            history_items,
            catalog_items,
            aliases: HashMap::new(),
            cwd_pool: Vec::new(),
            current_cwd: None,
            home: None,
            tz_offset_secs: 0,
            query,
            cursor_byte,
            sort_mode: SortMode::Recency,
            scope_mode: ScopeMode::Global,
            source_mode: ItemSource::History,
            scope_labels,
            now,
            selected: 0,
            scroll_offset: 0,
            loading: false,
            status_notice: None,
            filtered: Vec::new(),
        };
        st.refilter();
        st
    }

    /// Create a picker for `Tab` completion candidates.
    pub fn new_completions(candidates: Vec<String>) -> Self {
        let items = candidates
            .into_iter()
            .enumerate()
            .map(|(idx, text)| PickerItem {
                text,
                description: String::new(),
                recency_rank: idx,
                timestamp: None,
                frecency: 0.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::Completions,
            })
            .collect();
        Self::new_catalog_mode(items, "", ItemSource::Completions, false)
    }

    /// Create a picker for `Shift+Tab` multi-level subcommand trees (supports live streaming via [`Self::push_tree_items`]).
    pub fn new_subcommand_tree(items: Vec<PickerItem>, initial_query: &str, loading: bool) -> Self {
        Self::new_catalog_mode(items, initial_query, ItemSource::SubcommandTree, loading)
    }

    fn new_catalog_mode(
        items: Vec<PickerItem>,
        initial_query: &str,
        source_mode: ItemSource,
        loading: bool,
    ) -> Self {
        let query = initial_query.to_string();
        let cursor_byte = query.len();
        let mut st = Self {
            history_items: Vec::new(),
            catalog_items: items,
            aliases: HashMap::new(),
            cwd_pool: Vec::new(),
            current_cwd: None,
            home: None,
            tz_offset_secs: 0,
            query,
            cursor_byte,
            sort_mode: SortMode::Recency,
            scope_mode: ScopeMode::Global,
            source_mode,
            scope_labels: ScopeLabels::default(),
            now: 0,
            selected: 0,
            scroll_offset: 0,
            loading,
            status_notice: None,
            filtered: Vec::new(),
        };
        st.refilter();
        st
    }

    /// Attach shell aliases so History mode matches queries typed using an alias against
    /// expanded history entries.
    #[must_use]
    pub fn with_aliases(mut self, aliases: HashMap<String, String>) -> Self {
        self.aliases = aliases;
        self.refilter();
        self
    }

    /// Attach interned execution `cwd` paths, current shell directory, `$HOME`, and local UTC
    /// offset (seconds east of UTC) for structured `Ctrl+R` query filters.
    #[must_use]
    pub fn with_filter_context(
        mut self,
        cwd_pool: Vec<String>,
        current_cwd: Option<String>,
        home: Option<String>,
        tz_offset_secs: i64,
    ) -> Self {
        self.cwd_pool = cwd_pool;
        self.current_cwd = current_cwd;
        self.home = home;
        self.tz_offset_secs = tz_offset_secs;
        self.refilter();
        self
    }

    /// Append newly streamed subcommand-tree items and refilter while preserving the current query.
    pub fn push_tree_items(&mut self, incoming: Vec<PickerItem>) {
        if incoming.is_empty() {
            return;
        }
        self.catalog_items.extend(incoming);
        self.refilter();
    }

    pub fn active_items(&self) -> &[PickerItem] {
        match self.source_mode {
            ItemSource::History => &self.history_items,
            ItemSource::Catalog | ItemSource::Completions | ItemSource::SubcommandTree => {
                &self.catalog_items
            }
        }
    }

    pub fn filtered_len(&self) -> usize {
        self.filtered.len()
    }

    pub fn active_scope_total(&self) -> usize {
        if self.source_mode != ItemSource::History || self.scope_mode == ScopeMode::Global {
            return self.active_items().len();
        }
        self.history_items
            .iter()
            .filter(|item| item.in_scope(self.scope_mode))
            .count()
    }

    pub fn selected_item(&self) -> Option<&PickerItem> {
        let entry = self.filtered.get(self.selected)?;
        self.active_items().get(entry.item_idx)
    }

    pub fn refilter(&mut self) {
        let items = match self.source_mode {
            ItemSource::History => &self.history_items,
            ItemSource::Catalog | ItemSource::Completions | ItemSource::SubcommandTree => {
                &self.catalog_items
            }
        };
        let is_history = self.source_mode == ItemSource::History;
        let scope_mode = self.scope_mode;
        let filter_by_scope = is_history && scope_mode != ScopeMode::Global;

        let ctx = QueryContext {
            now: self.now,
            tz_offset_secs: self.tz_offset_secs,
            current_cwd: self.current_cwd.as_deref(),
            home: self.home.as_deref(),
        };
        let parsed = parse_picker_query(&self.query, ctx, is_history);
        let has_filters = is_history && parsed.has_filters();
        let has_positive_text = parsed.has_positive_text();
        let cwd_matches = has_filters
            .then(|| parsed.precompute_cwd_matches(&self.cwd_pool))
            .flatten();

        let prepared_query = (!parsed.text_query.is_empty()).then_some(&parsed.text_query);
        let prepared_expanded = (is_history && prepared_query.is_some())
            .then(|| parsed.expand_alias_query(&self.aliases))
            .flatten();
        let mut scratch = FuzzyScratch::new();

        let mut matched: Vec<FilteredEntry> = items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let matched_timestamp = if !is_history {
                    None
                } else if !has_filters {
                    if filter_by_scope && !item.in_scope(scope_mode) {
                        return None;
                    }
                    item.timestamp_for(scope_mode)
                } else if !item.executions.is_empty() {
                    let mut matched_any = false;
                    let mut newest_ts: Option<u64> = None;
                    for &exec in &item.executions {
                        if parsed.matches_execution(exec, scope_mode, cwd_matches.as_deref()) {
                            matched_any = true;
                            if exec.timestamp > 0 {
                                newest_ts = Some(
                                    newest_ts
                                        .map_or(exec.timestamp, |prev| prev.max(exec.timestamp)),
                                );
                            }
                        }
                    }
                    if !matched_any {
                        return None;
                    }
                    newest_ts
                } else {
                    if filter_by_scope && !item.in_scope(scope_mode) {
                        return None;
                    }
                    let ts = item.timestamp_for(scope_mode);
                    if !parsed.matches_fallback_timestamp(ts) {
                        return None;
                    }
                    ts
                };

                score_item(
                    idx,
                    item,
                    prepared_query,
                    prepared_expanded.as_ref(),
                    matched_timestamp,
                    &mut scratch,
                )
            })
            .collect();

        let sort_mode = self.sort_mode;
        let source_mode = self.source_mode;
        let use_matched_timestamp = has_filters || scope_mode != ScopeMode::Global;
        matched.sort_by(|a, b| {
            compare_entries(
                a,
                b,
                items,
                source_mode,
                sort_mode,
                scope_mode,
                has_positive_text,
                use_matched_timestamp,
            )
        });

        self.filtered = matched;
        if self.filtered.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
        } else if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len() - 1;
        }
        if self.scroll_offset > self.selected {
            self.scroll_offset = self.selected;
        }
    }

    /// Process a single [`PickerKey`] and return the resulting [`PickerAction`].
    pub fn handle_key(&mut self, key: PickerKey, page_size: usize) -> PickerAction {
        if key == PickerKey::Noop {
            return PickerAction::Continue;
        }
        self.status_notice = None;
        match key {
            PickerKey::Char(ch) => self.insert_char(ch),
            PickerKey::Backspace => self.backspace(),
            PickerKey::DeleteForward => self.delete_forward(),
            PickerKey::DeleteWord => self.delete_word(),
            PickerKey::ClearQuery => self.clear_query(),
            PickerKey::Left => {
                if self.cursor_byte > 0 {
                    self.cursor_byte = prev_char_boundary(&self.query, self.cursor_byte);
                }
                PickerAction::Continue
            }
            PickerKey::Right => {
                if self.cursor_byte < self.query.len() {
                    self.cursor_byte = next_char_boundary(&self.query, self.cursor_byte);
                }
                PickerAction::Continue
            }
            PickerKey::Home => {
                self.cursor_byte = 0;
                PickerAction::Continue
            }
            PickerKey::End => {
                self.cursor_byte = self.query.len();
                PickerAction::Continue
            }
            PickerKey::Up
            | PickerKey::Down
            | PickerKey::TabNext
            | PickerKey::TabPrev
            | PickerKey::PageUp
            | PickerKey::PageDown => {
                self.move_selection(key, page_size);
                PickerAction::Continue
            }
            PickerKey::CycleSort | PickerKey::ToggleScope | PickerKey::ToggleSource => {
                self.toggle_mode(key);
                PickerAction::Continue
            }
            PickerKey::DeleteEntry => self.delete_selected(),
            PickerKey::Enter => match self.selected_item() {
                Some(item) => PickerAction::Accept(item.text.clone()),
                None => PickerAction::Cancel,
            },
            PickerKey::Cancel => PickerAction::Cancel,
            PickerKey::Noop => PickerAction::Continue,
        }
    }

    fn reset_and_refilter(&mut self) {
        self.selected = 0;
        self.scroll_offset = 0;
        self.refilter();
    }

    fn insert_char(&mut self, ch: char) -> PickerAction {
        self.query.insert(self.cursor_byte, ch);
        self.cursor_byte += ch.len_utf8();
        self.reset_and_refilter();
        PickerAction::Continue
    }

    fn backspace(&mut self) -> PickerAction {
        if self.cursor_byte > 0 {
            let prev = prev_char_boundary(&self.query, self.cursor_byte);
            self.query.drain(prev..self.cursor_byte);
            self.cursor_byte = prev;
            self.reset_and_refilter();
        }
        PickerAction::Continue
    }

    fn delete_forward(&mut self) -> PickerAction {
        if self.cursor_byte < self.query.len() {
            let next = next_char_boundary(&self.query, self.cursor_byte);
            self.query.drain(self.cursor_byte..next);
            self.reset_and_refilter();
        }
        PickerAction::Continue
    }

    fn delete_word(&mut self) -> PickerAction {
        if self.cursor_byte > 0 {
            let prefix = &self.query[..self.cursor_byte];
            let trimmed = prefix.trim_end();
            let cut = trimmed.rfind(char::is_whitespace).map_or(0, |idx| idx + 1);
            self.query.drain(cut..self.cursor_byte);
            self.cursor_byte = cut;
            self.reset_and_refilter();
        }
        PickerAction::Continue
    }

    fn clear_query(&mut self) -> PickerAction {
        if !self.query.is_empty() {
            self.query.clear();
            self.cursor_byte = 0;
            self.reset_and_refilter();
        }
        PickerAction::Continue
    }

    fn move_selection(&mut self, key: PickerKey, page_size: usize) {
        match key {
            PickerKey::Up => self.selected = self.selected.saturating_sub(1),
            PickerKey::Down => {
                if self.selected + 1 < self.filtered.len() {
                    self.selected += 1;
                }
            }
            PickerKey::TabNext => {
                if !self.filtered.is_empty() {
                    self.selected = (self.selected + 1) % self.filtered.len();
                }
            }
            PickerKey::TabPrev => {
                if !self.filtered.is_empty() {
                    self.selected = if self.selected == 0 {
                        self.filtered.len() - 1
                    } else {
                        self.selected - 1
                    };
                }
            }
            PickerKey::PageUp => {
                self.selected = self.selected.saturating_sub(page_size.max(1));
            }
            PickerKey::PageDown if !self.filtered.is_empty() => {
                self.selected = (self.selected + page_size.max(1)).min(self.filtered.len() - 1);
            }
            _ => {}
        }
    }

    fn toggle_mode(&mut self, key: PickerKey) {
        match key {
            PickerKey::CycleSort if self.source_mode == ItemSource::History => {
                self.sort_mode = self.sort_mode.next();
                self.reset_and_refilter();
            }
            PickerKey::ToggleScope if self.source_mode == ItemSource::History => {
                self.scope_mode = self.scope_mode.next(&self.scope_labels);
                self.reset_and_refilter();
            }
            PickerKey::ToggleSource => match self.source_mode {
                ItemSource::History => {
                    self.source_mode = ItemSource::Catalog;
                    self.reset_and_refilter();
                }
                ItemSource::Catalog => {
                    self.source_mode = ItemSource::History;
                    self.reset_and_refilter();
                }
                ItemSource::Completions | ItemSource::SubcommandTree => {}
            },
            _ => {}
        }
    }

    fn delete_selected(&mut self) -> PickerAction {
        if self.source_mode != ItemSource::History {
            return PickerAction::Continue;
        }
        let Some(entry) = self.filtered.get(self.selected) else {
            return PickerAction::Continue;
        };
        let text = self.history_items[entry.item_idx].text.clone();
        self.history_items.retain(|it| it.text != text);
        self.refilter();
        self.status_notice = Some("deleted".to_string());
        PickerAction::Delete(text)
    }

    pub fn ensure_visible(&mut self, list_rows: usize) {
        if list_rows == 0 {
            self.scroll_offset = 0;
            return;
        }
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + list_rows {
            self.scroll_offset = self.selected + 1 - list_rows;
        }
    }
}

fn score_item(
    idx: usize,
    item: &PickerItem,
    query: Option<&PreparedQuery>,
    expanded_query: Option<&PreparedQuery>,
    matched_timestamp: Option<u64>,
    scratch: &mut FuzzyScratch,
) -> Option<FilteredEntry> {
    let Some(q) = query else {
        return Some(FilteredEntry {
            item_idx: idx,
            fuzzy_score: 0,
            positions: Vec::new(),
            matched_timestamp,
        });
    };

    let direct = q.match_candidate(&item.text, scratch);
    let via_alias = expanded_query.and_then(|eq| eq.match_candidate(&item.text, scratch));
    let best_text_match = match (direct, via_alias) {
        (Some(a), Some(b)) => Some(if b.score > a.score { b } else { a }),
        (a, b) => a.or(b),
    };

    if let Some(m) = best_text_match {
        return Some(FilteredEntry {
            item_idx: idx,
            fuzzy_score: m.score + 12,
            positions: m.positions,
            matched_timestamp,
        });
    }

    if !item.description.is_empty() {
        let combined = format!("{} {}", item.text, item.description);
        if let Some(m) = q.match_candidate(&combined, scratch) {
            let text_chars = item.text.chars().count();
            let pos = m
                .positions
                .into_iter()
                .filter(|&p| p < text_chars)
                .collect();
            return Some(FilteredEntry {
                item_idx: idx,
                fuzzy_score: m.score,
                positions: pos,
                matched_timestamp,
            });
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
fn compare_entries(
    a: &FilteredEntry,
    b: &FilteredEntry,
    items: &[PickerItem],
    source_mode: ItemSource,
    sort_mode: SortMode,
    scope_mode: ScopeMode,
    has_positive_text: bool,
    use_matched_timestamp: bool,
) -> Ordering {
    let ia = &items[a.item_idx];
    let ib = &items[b.item_idx];

    if source_mode != ItemSource::History {
        return b
            .fuzzy_score
            .cmp(&a.fuzzy_score)
            .then_with(|| ia.recency_rank.cmp(&ib.recency_rank))
            .then_with(|| ia.text.len().cmp(&ib.text.len()));
    }

    let recency_cmp = || {
        if use_matched_timestamp {
            let ta = a.matched_timestamp.unwrap_or(0);
            let tb = b.matched_timestamp.unwrap_or(0);
            tb.cmp(&ta)
                .then_with(|| ia.recency_rank.cmp(&ib.recency_rank))
        } else {
            ia.recency_rank.cmp(&ib.recency_rank)
        }
    };

    match sort_mode {
        SortMode::Recency => {
            if has_positive_text {
                let sa = a.fuzzy_score + i32::from(ia.is_local_priority(scope_mode)) * 10;
                let sb = b.fuzzy_score + i32::from(ib.is_local_priority(scope_mode)) * 10;
                sb.cmp(&sa).then_with(recency_cmp)
            } else {
                recency_cmp()
            }
        }
        SortMode::Frecency => {
            let fa = ia.frecency_for(scope_mode);
            let fb = ib.frecency_for(scope_mode);
            if has_positive_text {
                #[allow(clippy::cast_possible_truncation)]
                let sa = a.fuzzy_score + (fa.ln_1p() * 18.0).min(80.0) as i32;
                #[allow(clippy::cast_possible_truncation)]
                let sb = b.fuzzy_score + (fb.ln_1p() * 18.0).min(80.0) as i32;
                sb.cmp(&sa)
                    .then_with(|| fb.total_cmp(&fa))
                    .then_with(recency_cmp)
            } else {
                fb.total_cmp(&fa).then_with(recency_cmp)
            }
        }
        SortMode::DirFirst => ib
            .is_local_priority(scope_mode)
            .cmp(&ia.is_local_priority(scope_mode))
            .then_with(|| {
                if has_positive_text {
                    b.fuzzy_score.cmp(&a.fuzzy_score)
                } else {
                    Ordering::Equal
                }
            })
            .then_with(|| {
                ib.local_frecency(scope_mode)
                    .total_cmp(&ia.local_frecency(scope_mode))
            })
            .then_with(recency_cmp),
    }
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = (idx + 1).min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::ItemScopeEntry;
    use super::*;

    fn sample_labels() -> ScopeLabels {
        ScopeLabels {
            directory: Some("lumos".to_string()),
            git_repo: None,
            host: None,
        }
    }

    fn sample_history() -> Vec<PickerItem> {
        vec![
            PickerItem {
                text: "git status".to_string(),
                description: String::new(),
                recency_rank: 0,
                timestamp: Some(1_000_000),
                frecency: 4.0,
                dir_frecency: 4.0,
                in_current_scope: true,
                scopes: ItemScopes {
                    directory: Some(ItemScopeEntry {
                        timestamp: Some(1_000_000),
                        frecency: 4.0,
                    }),
                    ..ItemScopes::default()
                },
                executions: Vec::new(),
                source: ItemSource::History,
            },
            PickerItem {
                text: "kubectl get secrets -n prod".to_string(),
                description: String::new(),
                recency_rank: 1,
                timestamp: Some(996_400),
                frecency: 24.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::History,
            },
            PickerItem {
                text: "cargo nextest run".to_string(),
                description: String::new(),
                recency_rank: 2,
                timestamp: Some(900_000),
                frecency: 12.0,
                dir_frecency: 12.0,
                in_current_scope: true,
                scopes: ItemScopes {
                    directory: Some(ItemScopeEntry {
                        timestamp: Some(900_000),
                        frecency: 12.0,
                    }),
                    ..ItemScopes::default()
                },
                executions: Vec::new(),
                source: ItemSource::History,
            },
        ]
    }

    fn sample_catalog() -> Vec<PickerItem> {
        vec![
            PickerItem {
                text: "kubectl get secrets".to_string(),
                description: "List secrets".to_string(),
                recency_rank: 0,
                timestamp: None,
                frecency: 0.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::Catalog,
            },
            PickerItem {
                text: "flux reconcile kustomization".to_string(),
                description: "Reconcile a Kustomization".to_string(),
                recency_rank: 1,
                timestamp: None,
                frecency: 0.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::Catalog,
            },
        ]
    }

    #[test]
    fn picker_pre_fills_query_filters_and_toggles_modes() {
        let mut st = PickerState::new(
            sample_history(),
            sample_catalog(),
            "kugesec",
            sample_labels(),
            1_000_010,
        );
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("kubectl get secrets -n prod")
        );

        st.handle_key(PickerKey::ClearQuery, 10);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("git status")
        );

        st.handle_key(PickerKey::CycleSort, 10);
        assert_eq!(st.sort_mode, SortMode::Frecency);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("kubectl get secrets -n prod")
        );

        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::Session);
        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::Directory);
        assert_eq!(st.filtered_len(), 2);

        st.handle_key(PickerKey::ToggleSource, 10);
        assert_eq!(st.source_mode, ItemSource::Catalog);
        assert_eq!(st.filtered_len(), 2);
    }

    #[test]
    fn picker_delete_removes_selected_history_entry_immediately() {
        let mut st = PickerState::new(
            sample_history(),
            sample_catalog(),
            "",
            sample_labels(),
            1_000_010,
        );
        let action = st.handle_key(PickerKey::DeleteEntry, 10);
        assert_eq!(action, PickerAction::Delete("git status".to_string()));
        assert_eq!(st.history_items.len(), 2);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("kubectl get secrets -n prod")
        );
    }

    #[test]
    fn completions_picker_cycles_with_tab_and_filters() {
        let mut st = PickerState::new_completions(vec![
            "Cargo.toml".to_string(),
            "Cargo.lock".to_string(),
            "README.md".to_string(),
        ]);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("Cargo.toml")
        );
        st.handle_key(PickerKey::TabNext, 10);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("Cargo.lock")
        );
        st.handle_key(PickerKey::TabNext, 10);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("README.md")
        );
        st.handle_key(PickerKey::TabNext, 10);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("Cargo.toml")
        );
        st.handle_key(PickerKey::TabPrev, 10);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("README.md")
        );
    }

    #[test]
    fn subcommand_tree_picker_accepts_streamed_items_live() {
        let mut st = PickerState::new_subcommand_tree(Vec::new(), "rec", true);
        assert_eq!(st.filtered_len(), 0);
        st.push_tree_items(vec![
            PickerItem {
                text: "flux get kustomizations".to_string(),
                description: "Get kustomizations".to_string(),
                recency_rank: 0,
                timestamp: None,
                frecency: 0.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::SubcommandTree,
            },
            PickerItem {
                text: "flux reconcile kustomization".to_string(),
                description: "Reconcile a Kustomization".to_string(),
                recency_rank: 1,
                timestamp: None,
                frecency: 0.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::SubcommandTree,
            },
        ]);
        st.loading = false;
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("flux reconcile kustomization")
        );
    }

    #[test]
    fn history_picker_matches_alias_queries_against_expanded_commands() {
        let items = vec![
            PickerItem {
                text: "flux reconcile kustomization app-prod".to_string(),
                description: String::new(),
                recency_rank: 0,
                timestamp: Some(1_000),
                frecency: 4.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::History,
            },
            PickerItem {
                text: "git status".to_string(),
                description: String::new(),
                recency_rank: 1,
                timestamp: Some(900),
                frecency: 2.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::History,
            },
        ];
        let aliases = HashMap::from([(
            "xdeploy".to_string(),
            "flux reconcile kustomization".to_string(),
        )]);
        let st = PickerState::new(items, Vec::new(), "xdeploy prod", sample_labels(), 1_010)
            .with_aliases(aliases);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("flux reconcile kustomization app-prod")
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn cycles_through_all_five_scopes_and_skips_git_repo_when_outside_repo() {
        let items = vec![
            PickerItem {
                text: "cmd_session".to_string(),
                description: String::new(),
                recency_rank: 0,
                timestamp: Some(1000),
                frecency: 10.0,
                dir_frecency: 10.0,
                in_current_scope: true,
                scopes: ItemScopes {
                    session: Some(ItemScopeEntry {
                        timestamp: Some(1000),
                        frecency: 4.0,
                    }),
                    directory: Some(ItemScopeEntry {
                        timestamp: Some(1000),
                        frecency: 4.0,
                    }),
                    git_repo: Some(ItemScopeEntry {
                        timestamp: Some(1000),
                        frecency: 4.0,
                    }),
                    host: Some(ItemScopeEntry {
                        timestamp: Some(1000),
                        frecency: 4.0,
                    }),
                },
                executions: Vec::new(),
                source: ItemSource::History,
            },
            PickerItem {
                text: "cmd_repo_other_dir".to_string(),
                description: String::new(),
                recency_rank: 1,
                timestamp: Some(900),
                frecency: 8.0,
                dir_frecency: 8.0,
                in_current_scope: true,
                scopes: ItemScopes {
                    session: None,
                    directory: None,
                    git_repo: Some(ItemScopeEntry {
                        timestamp: Some(900),
                        frecency: 8.0,
                    }),
                    host: Some(ItemScopeEntry {
                        timestamp: Some(900),
                        frecency: 8.0,
                    }),
                },
                executions: Vec::new(),
                source: ItemSource::History,
            },
            PickerItem {
                text: "cmd_host_only".to_string(),
                description: String::new(),
                recency_rank: 2,
                timestamp: Some(800),
                frecency: 6.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes {
                    session: None,
                    directory: None,
                    git_repo: None,
                    host: Some(ItemScopeEntry {
                        timestamp: Some(800),
                        frecency: 6.0,
                    }),
                },
                executions: Vec::new(),
                source: ItemSource::History,
            },
            PickerItem {
                text: "cmd_other_host".to_string(),
                description: String::new(),
                recency_rank: 3,
                timestamp: Some(700),
                frecency: 2.0,
                dir_frecency: 0.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: Vec::new(),
                source: ItemSource::History,
            },
        ];

        let labels_in_repo = ScopeLabels {
            directory: Some("sub".to_string()),
            git_repo: Some("lumos".to_string()),
            host: Some("devbox".to_string()),
        };
        let mut st = PickerState::new(items.clone(), Vec::new(), "", labels_in_repo, 1_100);
        assert_eq!(st.scope_mode, ScopeMode::Global);
        assert_eq!(st.filtered_len(), 4);
        assert_eq!(st.active_scope_total(), 4);

        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::Session);
        assert_eq!(st.filtered_len(), 1);
        assert_eq!(st.active_scope_total(), 1);

        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::Directory);
        assert_eq!(st.filtered_len(), 1);

        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::GitRepo);
        assert_eq!(st.filtered_len(), 2);

        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::Host);
        assert_eq!(st.filtered_len(), 3);

        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::Global);
        assert_eq!(st.filtered_len(), 4);

        // Outside a git repository, Ctrl+D skips GitRepo: Global -> Session -> Directory -> Host -> Global.
        let labels_no_repo = ScopeLabels {
            directory: Some("tmp".to_string()),
            git_repo: None,
            host: Some("devbox".to_string()),
        };
        let mut st_no_repo = PickerState::new(items, Vec::new(), "", labels_no_repo, 1_100);
        st_no_repo.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st_no_repo.scope_mode, ScopeMode::Session);
        st_no_repo.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st_no_repo.scope_mode, ScopeMode::Directory);
        st_no_repo.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st_no_repo.scope_mode, ScopeMode::Host);
        st_no_repo.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st_no_repo.scope_mode, ScopeMode::Global);
    }

    #[test]
    fn uses_scope_specific_timestamps_and_frecency_for_sorting() {
        let items = vec![
            PickerItem {
                text: "globally_newest_dir_older".to_string(),
                description: String::new(),
                recency_rank: 0,
                timestamp: Some(5000),
                frecency: 50.0,
                dir_frecency: 2.0,
                in_current_scope: true,
                scopes: ItemScopes {
                    directory: Some(ItemScopeEntry {
                        timestamp: Some(1000),
                        frecency: 2.0,
                    }),
                    ..ItemScopes::default()
                },
                executions: Vec::new(),
                source: ItemSource::History,
            },
            PickerItem {
                text: "dir_newest_and_most_frequent".to_string(),
                description: String::new(),
                recency_rank: 1,
                timestamp: Some(3000),
                frecency: 10.0,
                dir_frecency: 20.0,
                in_current_scope: true,
                scopes: ItemScopes {
                    directory: Some(ItemScopeEntry {
                        timestamp: Some(3000),
                        frecency: 20.0,
                    }),
                    ..ItemScopes::default()
                },
                executions: Vec::new(),
                source: ItemSource::History,
            },
        ];
        let labels = ScopeLabels {
            directory: Some("app".to_string()),
            git_repo: None,
            host: None,
        };
        let mut st = PickerState::new(items, Vec::new(), "", labels, 6000);
        // Global recency puts recency_rank 0 first.
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("globally_newest_dir_older")
        );

        // Switch to Directory scope (Session -> Directory).
        st.handle_key(PickerKey::ToggleScope, 10);
        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::Directory);
        // Directory recency puts timestamp 3000 ahead of 1000.
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("dir_newest_and_most_frequent")
        );

        // Directory frecency puts 20.0 ahead of 2.0 even though global frecency is 10.0 vs 50.0.
        st.handle_key(PickerKey::CycleSort, 10);
        assert_eq!(st.sort_mode, SortMode::Frecency);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("dir_newest_and_most_frequent")
        );
    }

    #[test]
    fn structured_filters_correlate_same_execution_and_sort_by_matched_timestamp() {
        use super::super::PickerExecution;

        let cwd_pool = vec![
            "/home/alice/repo_a".to_string(),
            "/home/alice/repo_b".to_string(),
        ];
        let items = vec![
            // Ran ok in repo_a at t=10_000, failed in repo_b at t=8_000.
            // Must NOT match `cwd:~/repo_a exit:1`.
            PickerItem {
                text: "cargo check".to_string(),
                description: String::new(),
                recency_rank: 0,
                timestamp: Some(10_000),
                frecency: 50.0,
                dir_frecency: 10.0,
                in_current_scope: true,
                scopes: ItemScopes::default(),
                executions: vec![
                    PickerExecution {
                        timestamp: 10_000,
                        duration_ms: Some(1_000),
                        exit_code: Some(0),
                        cwd_id: Some(0),
                        scope_mask: 0,
                    },
                    PickerExecution {
                        timestamp: 8_000,
                        duration_ms: Some(2_000),
                        exit_code: Some(1),
                        cwd_id: Some(1),
                        scope_mask: 0,
                    },
                ],
                source: ItemSource::History,
            },
            // Succeeded at t=9_900, failed in repo_a at t=3_000.
            PickerItem {
                text: "cargo test".to_string(),
                description: String::new(),
                recency_rank: 1,
                timestamp: Some(9_900),
                frecency: 5.0,
                dir_frecency: 5.0,
                in_current_scope: true,
                scopes: ItemScopes::default(),
                executions: vec![
                    PickerExecution {
                        timestamp: 9_900,
                        duration_ms: Some(500),
                        exit_code: Some(0),
                        cwd_id: Some(0),
                        scope_mask: 0,
                    },
                    PickerExecution {
                        timestamp: 3_000,
                        duration_ms: Some(7_000),
                        exit_code: Some(1),
                        cwd_id: Some(0),
                        scope_mask: 0,
                    },
                ],
                source: ItemSource::History,
            },
            // Failed in repo_a at t=6_000 (more recent failure than `cargo test`).
            PickerItem {
                text: "cargo clippy".to_string(),
                description: String::new(),
                recency_rank: 2,
                timestamp: Some(6_000),
                frecency: 2.0,
                dir_frecency: 2.0,
                in_current_scope: false,
                scopes: ItemScopes::default(),
                executions: vec![PickerExecution {
                    timestamp: 6_000,
                    duration_ms: Some(6_000),
                    exit_code: Some(101),
                    cwd_id: Some(0),
                    scope_mask: 0,
                }],
                source: ItemSource::History,
            },
        ];

        let st = PickerState::new(
            items,
            sample_catalog(),
            "cwd:~/repo_a exit:!0 duration:>5s",
            sample_labels(),
            10_200,
        )
        .with_filter_context(
            cwd_pool,
            Some("/home/alice/repo_a".to_string()),
            Some("/home/alice".to_string()),
            0,
        );

        let texts: Vec<&str> = st
            .filtered
            .iter()
            .map(|e| st.history_items[e.item_idx].text.as_str())
            .collect();
        // `cargo check` excluded (no single run in repo_a with exit:!0).
        // `cargo clippy` (failed at 6_000) sorts ahead of `cargo test` (failed at 3_000)
        // even though `cargo test` has newer global timestamp 9_900 and is in_current_scope.
        assert_eq!(texts, vec!["cargo clippy", "cargo test"]);
    }

    #[test]
    fn filter_and_negation_only_queries_preserve_sort_modes_and_catalog_ignores_filters() {
        let mut st = PickerState::new(
            sample_history(),
            sample_catalog(),
            "!git",
            sample_labels(),
            1_000_010,
        );
        // Recency order without git: kubectl (rank 1) then cargo (rank 2).
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("kubectl get secrets -n prod")
        );

        // DirFirst preserves local priority (`cargo nextest run` is in_current_scope).
        st.handle_key(PickerKey::CycleSort, 10); // Frecency
        st.handle_key(PickerKey::CycleSort, 10); // DirFirst
        assert_eq!(st.sort_mode, SortMode::DirFirst);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("cargo nextest run")
        );

        // Toggle to Catalog with structured filters in query: filters ignored, text kept.
        st.query = "cwd:~/src exit:0 kubectl".to_string();
        st.cursor_byte = st.query.len();
        st.handle_key(PickerKey::ToggleSource, 10);
        assert_eq!(st.source_mode, ItemSource::Catalog);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("kubectl get secrets")
        );
    }

    #[test]
    fn empty_executions_fallback_supports_time_filters_and_rejects_missing_metadata() {
        let st_after = PickerState::new(
            sample_history(),
            Vec::new(),
            "after:995000",
            sample_labels(),
            1_000_000,
        );
        // Invalid time literal matches nothing.
        assert_eq!(st_after.filtered_len(), 0);

        let st_rel = PickerState::new(
            sample_history(),
            Vec::new(),
            "after:2h",
            sample_labels(),
            1_000_000,
        );
        // git status (1_000_000) and kubectl (996_400) are within 2h (7200s); cargo (900_000) is not.
        assert_eq!(st_rel.filtered_len(), 2);

        let st_exit = PickerState::new(
            sample_history(),
            Vec::new(),
            "exit:0",
            sample_labels(),
            1_000_000,
        );
        // No executions recorded -> exit:0 matches nothing.
        assert_eq!(st_exit.filtered_len(), 0);
    }
}

//! Pure-Rust native inline `Ctrl+R` fuzzy finder TUI (state, key parser, ranking, and ANSI frame renderer).
//!
//! Designed for zero terminal queries: the caller reserves `drawer_height` rows below the prompt
//! via relative newlines and cursor-up, then feeds raw bytes to [`parse_key`] and writes frames
//! from [`render_picker_frame`].

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use unicode_width::UnicodeWidthChar;

use crate::config::ColorsConfig;
use crate::fuzzy::fuzzy_match;
use crate::highlight::{HighlightEnv, highlight_line};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemSource {
    History,
    Catalog,
    Completions,
    SubcommandTree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    Recency,
    Frecency,
    DirFirst,
}

impl SortMode {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Recency => Self::Frecency,
            Self::Frecency => Self::DirFirst,
            Self::DirFirst => Self::Recency,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Recency => "RECENT",
            Self::Frecency => "FRECENCY",
            Self::DirFirst => "DIR-FIRST",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeMode {
    All,
    CurrentDir,
}

impl ScopeMode {
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::All => Self::CurrentDir,
            Self::CurrentDir => Self::All,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PickerItem {
    pub text: String,
    pub description: String,
    /// Lower means more recent (0 = most recent history entry).
    pub recency_rank: usize,
    pub timestamp: Option<u64>,
    pub frecency: f64,
    pub dir_frecency: f64,
    pub in_current_scope: bool,
    pub source: ItemSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKey {
    Char(char),
    Backspace,
    DeleteWord,
    ClearQuery,
    Left,
    Right,
    Home,
    End,
    Up,
    Down,
    TabNext,
    TabPrev,
    PageUp,
    PageDown,
    Enter,
    Cancel,
    CycleSort,
    ToggleScope,
    ToggleSource,
    DeleteEntry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    Continue,
    Accept(String),
    Cancel,
    Delete(String),
}

#[derive(Debug, Clone)]
struct FilteredEntry {
    item_idx: usize,
    fuzzy_score: i32,
    positions: Vec<usize>,
}

pub struct PickerState {
    pub history_items: Vec<PickerItem>,
    pub catalog_items: Vec<PickerItem>,
    pub aliases: HashMap<String, String>,
    pub query: String,
    pub cursor_byte: usize,
    pub sort_mode: SortMode,
    pub scope_mode: ScopeMode,
    pub source_mode: ItemSource,
    pub scope_label: String,
    pub now: u64,
    pub selected: usize,
    pub scroll_offset: usize,
    pub loading: bool,
    pub status_notice: Option<String>,
    filtered: Vec<FilteredEntry>,
}

impl PickerState {
    pub fn new(
        history_items: Vec<PickerItem>,
        catalog_items: Vec<PickerItem>,
        initial_query: &str,
        scope_label: String,
        now: u64,
    ) -> Self {
        let query = initial_query.to_string();
        let cursor_byte = query.len();
        let mut st = Self {
            history_items,
            catalog_items,
            aliases: HashMap::new(),
            query,
            cursor_byte,
            sort_mode: SortMode::Recency,
            scope_mode: ScopeMode::All,
            source_mode: ItemSource::History,
            scope_label,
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
                source: ItemSource::Completions,
            })
            .collect();
        let mut st = Self {
            history_items: Vec::new(),
            catalog_items: items,
            aliases: HashMap::new(),
            query: String::new(),
            cursor_byte: 0,
            sort_mode: SortMode::Recency,
            scope_mode: ScopeMode::All,
            source_mode: ItemSource::Completions,
            scope_label: String::new(),
            now: 0,
            selected: 0,
            scroll_offset: 0,
            loading: false,
            status_notice: None,
            filtered: Vec::new(),
        };
        st.refilter();
        st
    }

    /// Create a picker for `Shift+Tab` multi-level subcommand trees (supports live streaming via [`Self::push_tree_items`]).
    pub fn new_subcommand_tree(items: Vec<PickerItem>, initial_query: &str, loading: bool) -> Self {
        let query = initial_query.to_string();
        let cursor_byte = query.len();
        let mut st = Self {
            history_items: Vec::new(),
            catalog_items: items,
            aliases: HashMap::new(),
            query,
            cursor_byte,
            sort_mode: SortMode::Recency,
            scope_mode: ScopeMode::All,
            source_mode: ItemSource::SubcommandTree,
            scope_label: String::new(),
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

    pub fn selected_item(&self) -> Option<&PickerItem> {
        let entry = self.filtered.get(self.selected)?;
        self.active_items().get(entry.item_idx)
    }

    #[allow(clippy::too_many_lines)]
    pub fn refilter(&mut self) {
        let items = match self.source_mode {
            ItemSource::History => &self.history_items,
            ItemSource::Catalog | ItemSource::Completions | ItemSource::SubcommandTree => {
                &self.catalog_items
            }
        };
        let has_query = !self.query.trim().is_empty();
        let scope_only =
            self.source_mode == ItemSource::History && self.scope_mode == ScopeMode::CurrentDir;
        let expanded_query = if self.source_mode == ItemSource::History && has_query {
            expand_picker_alias_query(&self.query, &self.aliases)
        } else {
            None
        };

        let mut matched: Vec<FilteredEntry> = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            if scope_only && !item.in_current_scope {
                continue;
            }
            if !has_query {
                matched.push(FilteredEntry {
                    item_idx: idx,
                    fuzzy_score: 0,
                    positions: Vec::new(),
                });
                continue;
            }

            // Match directly against item text, or via leading-alias expansion in History mode.
            let direct = fuzzy_match(&self.query, &item.text);
            let via_alias = expanded_query
                .as_deref()
                .and_then(|eq| fuzzy_match(eq, &item.text));
            let best_text_match = match (direct, via_alias) {
                (Some(a), Some(b)) => Some(if b.score > a.score { b } else { a }),
                (a, b) => a.or(b),
            };

            if let Some(m) = best_text_match {
                matched.push(FilteredEntry {
                    item_idx: idx,
                    fuzzy_score: m.score + 12,
                    positions: m.positions,
                });
            } else if !item.description.is_empty() {
                let combined = format!("{} {}", item.text, item.description);
                if let Some(m) = fuzzy_match(&self.query, &combined) {
                    let text_chars = item.text.chars().count();
                    let pos = m
                        .positions
                        .into_iter()
                        .filter(|&p| p < text_chars)
                        .collect();
                    matched.push(FilteredEntry {
                        item_idx: idx,
                        fuzzy_score: m.score,
                        positions: pos,
                    });
                }
            }
        }

        let sort_mode = self.sort_mode;
        let source_mode = self.source_mode;
        matched.sort_by(|a, b| {
            let ia = &items[a.item_idx];
            let ib = &items[b.item_idx];

            if source_mode != ItemSource::History {
                return b
                    .fuzzy_score
                    .cmp(&a.fuzzy_score)
                    .then_with(|| ia.recency_rank.cmp(&ib.recency_rank))
                    .then_with(|| ia.text.len().cmp(&ib.text.len()));
            }

            match sort_mode {
                SortMode::Recency => {
                    if has_query {
                        let sa = a.fuzzy_score + i32::from(ia.in_current_scope) * 10;
                        let sb = b.fuzzy_score + i32::from(ib.in_current_scope) * 10;
                        sb.cmp(&sa)
                            .then_with(|| ia.recency_rank.cmp(&ib.recency_rank))
                    } else {
                        ia.recency_rank.cmp(&ib.recency_rank)
                    }
                }
                SortMode::Frecency => {
                    if has_query {
                        #[allow(clippy::cast_possible_truncation)]
                        let sa = a.fuzzy_score + (ia.frecency.ln_1p() * 18.0).min(80.0) as i32;
                        #[allow(clippy::cast_possible_truncation)]
                        let sb = b.fuzzy_score + (ib.frecency.ln_1p() * 18.0).min(80.0) as i32;
                        sb.cmp(&sa)
                            .then_with(|| ib.frecency.total_cmp(&ia.frecency))
                            .then_with(|| ia.recency_rank.cmp(&ib.recency_rank))
                    } else {
                        ib.frecency
                            .total_cmp(&ia.frecency)
                            .then_with(|| ia.recency_rank.cmp(&ib.recency_rank))
                    }
                }
                SortMode::DirFirst => ib
                    .in_current_scope
                    .cmp(&ia.in_current_scope)
                    .then_with(|| {
                        if has_query {
                            b.fuzzy_score.cmp(&a.fuzzy_score)
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .then_with(|| ib.dir_frecency.total_cmp(&ia.dir_frecency))
                    .then_with(|| ia.recency_rank.cmp(&ib.recency_rank)),
            }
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
    #[allow(clippy::too_many_lines)]
    pub fn handle_key(&mut self, key: PickerKey, page_size: usize) -> PickerAction {
        self.status_notice = None;
        match key {
            PickerKey::Char(ch) => {
                self.query.insert(self.cursor_byte, ch);
                self.cursor_byte += ch.len_utf8();
                self.selected = 0;
                self.scroll_offset = 0;
                self.refilter();
                PickerAction::Continue
            }
            PickerKey::Backspace => {
                if self.cursor_byte > 0 {
                    let prev = prev_char_boundary(&self.query, self.cursor_byte);
                    self.query.drain(prev..self.cursor_byte);
                    self.cursor_byte = prev;
                    self.selected = 0;
                    self.scroll_offset = 0;
                    self.refilter();
                }
                PickerAction::Continue
            }
            PickerKey::DeleteWord => {
                if self.cursor_byte > 0 {
                    let prefix = &self.query[..self.cursor_byte];
                    let trimmed = prefix.trim_end();
                    let cut = trimmed.rfind(char::is_whitespace).map_or(0, |idx| idx + 1);
                    self.query.drain(cut..self.cursor_byte);
                    self.cursor_byte = cut;
                    self.selected = 0;
                    self.scroll_offset = 0;
                    self.refilter();
                }
                PickerAction::Continue
            }
            PickerKey::ClearQuery => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.cursor_byte = 0;
                    self.selected = 0;
                    self.scroll_offset = 0;
                    self.refilter();
                }
                PickerAction::Continue
            }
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
            PickerKey::Up => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
                PickerAction::Continue
            }
            PickerKey::Down => {
                if self.selected + 1 < self.filtered.len() {
                    self.selected += 1;
                }
                PickerAction::Continue
            }
            PickerKey::TabNext => {
                if !self.filtered.is_empty() {
                    self.selected = (self.selected + 1) % self.filtered.len();
                }
                PickerAction::Continue
            }
            PickerKey::TabPrev => {
                if !self.filtered.is_empty() {
                    self.selected = if self.selected == 0 {
                        self.filtered.len() - 1
                    } else {
                        self.selected - 1
                    };
                }
                PickerAction::Continue
            }
            PickerKey::PageUp => {
                let step = page_size.max(1);
                self.selected = self.selected.saturating_sub(step);
                PickerAction::Continue
            }
            PickerKey::PageDown => {
                if !self.filtered.is_empty() {
                    let step = page_size.max(1);
                    self.selected = (self.selected + step).min(self.filtered.len() - 1);
                }
                PickerAction::Continue
            }
            PickerKey::CycleSort => {
                if self.source_mode == ItemSource::History {
                    self.sort_mode = self.sort_mode.next();
                    self.selected = 0;
                    self.scroll_offset = 0;
                    self.refilter();
                }
                PickerAction::Continue
            }
            PickerKey::ToggleScope => {
                if self.source_mode == ItemSource::History {
                    self.scope_mode = self.scope_mode.toggle();
                    self.selected = 0;
                    self.scroll_offset = 0;
                    self.refilter();
                }
                PickerAction::Continue
            }
            PickerKey::ToggleSource => {
                match self.source_mode {
                    ItemSource::History => {
                        self.source_mode = ItemSource::Catalog;
                        self.selected = 0;
                        self.scroll_offset = 0;
                        self.refilter();
                    }
                    ItemSource::Catalog => {
                        self.source_mode = ItemSource::History;
                        self.selected = 0;
                        self.scroll_offset = 0;
                        self.refilter();
                    }
                    ItemSource::Completions | ItemSource::SubcommandTree => {}
                }
                PickerAction::Continue
            }
            PickerKey::DeleteEntry => {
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
            PickerKey::Enter => match self.selected_item() {
                Some(item) => PickerAction::Accept(item.text.clone()),
                None => PickerAction::Cancel,
            },
            PickerKey::Cancel => PickerAction::Cancel,
        }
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

/// Parse one key event from a raw TTY input buffer, returning `(key, bytes_consumed)`.
pub fn parse_key(buf: &[u8]) -> Option<(PickerKey, usize)> {
    let &first = buf.first()?;
    match first {
        b'\r' => Some((PickerKey::Enter, 1)),
        b'\t' => Some((PickerKey::TabNext, 1)),
        0x03 | 0x07 => Some((PickerKey::Cancel, 1)), // Ctrl+C, Ctrl+G
        0x7f | 0x08 => Some((PickerKey::Backspace, 1)),
        0x17 => Some((PickerKey::DeleteWord, 1)), // Ctrl+W
        0x15 => Some((PickerKey::ClearQuery, 1)), // Ctrl+U
        0x01 => Some((PickerKey::Home, 1)),       // Ctrl+A
        0x05 => Some((PickerKey::End, 1)),        // Ctrl+E
        0x10 | 0x0b => Some((PickerKey::Up, 1)),  // Ctrl+P, Ctrl+K
        0x0e | 0x0a | 0x12 => Some((PickerKey::Down, 1)), // Ctrl+N, Ctrl+J, Ctrl+R
        0x13 => Some((PickerKey::CycleSort, 1)),  // Ctrl+S
        0x04 => Some((PickerKey::ToggleScope, 1)), // Ctrl+D
        0x14 => Some((PickerKey::ToggleSource, 1)), // Ctrl+T
        0x18 => Some((PickerKey::DeleteEntry, 1)), // Ctrl+X
        0x1b => parse_escape_seq(buf),
        b if b < 0x20 => Some((PickerKey::Cancel, 1)),
        _ => {
            let s = std::str::from_utf8(buf).ok().or_else(|| {
                // Handle partial UTF-8 tail: decode first valid char from prefix up to 4 bytes.
                let max_len = buf.len().min(4);
                (1..=max_len)
                    .rev()
                    .find_map(|len| std::str::from_utf8(&buf[..len]).ok())
            })?;
            let ch = s.chars().next()?;
            Some((PickerKey::Char(ch), ch.len_utf8()))
        }
    }
}

fn parse_escape_seq(buf: &[u8]) -> Option<(PickerKey, usize)> {
    if buf.len() == 1 {
        return Some((PickerKey::Cancel, 1));
    }
    match buf[1] {
        b'd' | b'D' => Some((PickerKey::DeleteEntry, 2)), // Alt+D
        b'[' => {
            let &code = buf.get(2)?;
            match code {
                b'A' => Some((PickerKey::Up, 3)),
                b'B' => Some((PickerKey::Down, 3)),
                b'C' => Some((PickerKey::Right, 3)),
                b'D' => Some((PickerKey::Left, 3)),
                b'H' => Some((PickerKey::Home, 3)),
                b'F' => Some((PickerKey::End, 3)),
                b'Z' => Some((PickerKey::TabPrev, 3)),
                b'1' if buf.get(3) == Some(&b'~') => Some((PickerKey::Home, 4)),
                b'3' if buf.get(3) == Some(&b'~') => Some((PickerKey::DeleteEntry, 4)),
                b'4' if buf.get(3) == Some(&b'~') => Some((PickerKey::End, 4)),
                b'5' if buf.get(3) == Some(&b'~') => Some((PickerKey::PageUp, 4)),
                b'6' if buf.get(3) == Some(&b'~') => Some((PickerKey::PageDown, 4)),
                _ => {
                    // Consume unknown CSI sequence up to final byte (0x40..=0x7E).
                    let end = buf
                        .iter()
                        .skip(2)
                        .position(|&b| (0x40..=0x7e).contains(&b))
                        .map_or(buf.len(), |p| p + 3);
                    Some((PickerKey::Cancel, end))
                }
            }
        }
        b'O' => match buf.get(2).copied() {
            Some(b'A') => Some((PickerKey::Up, 3)),
            Some(b'B') => Some((PickerKey::Down, 3)),
            Some(b'C') => Some((PickerKey::Right, 3)),
            Some(b'D') => Some((PickerKey::Left, 3)),
            Some(b'H') => Some((PickerKey::Home, 3)),
            Some(b'F') => Some((PickerKey::End, 3)),
            _ => Some((PickerKey::Cancel, buf.len().min(3))),
        },
        _ => Some((PickerKey::Cancel, 2)),
    }
}

/// Format a compact relative age string (e.g. `now`, `4m`, `2h`, `5d`, `3w`, `2mo`).
pub fn format_relative_age(ts: Option<u64>, now: u64) -> String {
    let Some(t) = ts.filter(|&v| v > 0) else {
        return String::new();
    };
    let delta = now.saturating_sub(t);
    if delta < 60 {
        "now".to_string()
    } else if delta < 3_600 {
        format!("{}m", delta / 60)
    } else if delta < 86_400 {
        format!("{}h", delta / 3_600)
    } else if delta < 604_800 {
        format!("{}d", delta / 86_400)
    } else if delta < 2_592_000 {
        format!("{}w", delta / 604_800)
    } else {
        format!("{}mo", delta / 2_592_000)
    }
}

/// Render the entire inline picker drawer (`drawer_height` rows, `cols` columns) wrapped in
/// synchronized output (`\x1b[?2026h...\x1b[?2026l`).
///
/// Assumes cursor begins at row 0, col 0 of the drawer and returns the cursor to the query
/// insertion column on row 0. Emits zero terminal queries.
#[allow(clippy::too_many_lines)]
pub fn render_picker_frame(
    state: &mut PickerState,
    cols: usize,
    drawer_height: usize,
    env: Option<&dyn HighlightEnv>,
    colors: Option<&ColorsConfig>,
) -> String {
    let width = cols.max(20);
    let height = drawer_height.max(5);

    // Reserve row 0 (query), row 1 (hints/separator), and optionally bottom 2 rows (preview).
    let selected_text = state
        .selected_item()
        .map(|it| it.text.clone())
        .unwrap_or_default();
    let show_preview =
        height >= 7 && (display_width(&selected_text) + 14 > width || selected_text.contains('\n'));
    let preview_rows = if show_preview { 2 } else { 0 };
    let list_rows = height.saturating_sub(2 + preview_rows);
    state.ensure_visible(list_rows);

    let mut out = String::with_capacity(width * height * 2);
    out.push_str("\x1b[?2026h");

    // Row 0: Query prompt + right-aligned status pills.
    let prompt_w = 2usize;
    let total = state.active_items().len();
    let matched = state.filtered.len();
    let source_pill = match state.source_mode {
        ItemSource::History => "HIST",
        ItemSource::Catalog => "CATALOG",
        ItemSource::Completions => "COMPLETE",
        ItemSource::SubcommandTree => "TREE",
    };
    let sort_pill = if state.source_mode == ItemSource::History {
        format!(" {}", state.sort_mode.label())
    } else {
        String::new()
    };
    let scope_pill =
        if state.source_mode == ItemSource::History && state.scope_mode == ScopeMode::CurrentDir {
            format!(" [{}]", truncate_plain(&state.scope_label, 14))
        } else {
            String::new()
        };
    let loading_pill = if state.loading { " …" } else { "" };
    let notice_pill = state
        .status_notice
        .as_deref()
        .map_or_else(String::new, |n| format!(" ({n})"));
    let right_plain = format!(
        "{matched}/{total} [{source_pill}{sort_pill}]{scope_pill}{loading_pill}{notice_pill}"
    );
    let right_w = display_width(&right_plain);

    let max_query_w = width.saturating_sub(prompt_w + right_w + 2);
    let visible_query = truncate_plain(&state.query, max_query_w);
    let query_w = display_width(&visible_query);
    let pad = width.saturating_sub(prompt_w + query_w + right_w);

    out.push('\r');
    out.push_str("\x1b[1;36m❯\x1b[0m ");
    out.push_str(&visible_query);
    for _ in 0..pad {
        out.push(' ');
    }
    if right_w < width {
        let _ = write!(out, "\x1b[38;5;244m{right_plain}\x1b[0m");
    }
    out.push_str("\x1b[K\r\n");

    // Row 1: Separator + compact key hints.
    let hints = match state.source_mode {
        ItemSource::History => "^S sort  ^D dir  ^T catalog  ^X del  ↵ pick  Esc cancel",
        ItemSource::Catalog => "^T history  ↵ pick  Esc cancel",
        ItemSource::Completions | ItemSource::SubcommandTree => "Tab/↑↓ move  ↵ pick  Esc cancel",
    };
    let hints_trunc = truncate_plain(hints, width.saturating_sub(2));
    let rem = width.saturating_sub(display_width(&hints_trunc) + 2);
    out.push_str("\x1b[38;5;239m─ ");
    out.push_str(&hints_trunc);
    out.push(' ');
    for _ in 0..rem.saturating_sub(1) {
        out.push('─');
    }
    out.push_str("\x1b[0m\x1b[K");

    // Rows 2 .. 2 + list_rows: Scrollable match list.
    let items = state.active_items();
    for row_idx in 0..list_rows {
        out.push_str("\r\n");
        let filt_idx = state.scroll_offset + row_idx;
        let Some(entry) = state.filtered.get(filt_idx) else {
            out.push_str("\x1b[K");
            continue;
        };
        let item = &items[entry.item_idx];
        let is_sel = filt_idx == state.selected;

        if is_sel {
            out.push_str("\x1b[48;5;236m\x1b[1;36m▸ \x1b[0;48;5;236m");
        } else {
            out.push_str("  ");
        }

        let mut used_cols = 2usize;

        // Metadata badge (scope dot + relative age) for History mode.
        if state.source_mode == ItemSource::History {
            if item.in_current_scope {
                out.push_str("\x1b[32m●\x1b[0m");
                if is_sel {
                    out.push_str("\x1b[48;5;236m");
                }
                out.push(' ');
            } else {
                out.push_str("  ");
            }
            used_cols += 2;

            let age = format_relative_age(item.timestamp, state.now);
            let age_col = format!("{age:>4} ");
            let _ = write!(out, "\x1b[38;5;242m{age_col}\x1b[0m");
            if is_sel {
                out.push_str("\x1b[48;5;236m");
            }
            used_cols += 5;
        }

        let avail = width.saturating_sub(used_cols + 1);
        let single_line = item.text.replace('\n', " ↵ ");
        let pos_set: HashSet<usize> = entry.positions.iter().copied().collect();

        if !item.description.is_empty() && avail > 20 {
            let cmd_budget = (avail / 2).max(16).min(avail);
            let rendered_cmd =
                render_styled_command(&single_line, &pos_set, cmd_budget, is_sel, env, colors);
            out.push_str(&rendered_cmd.0);
            let cmd_w = rendered_cmd.1;
            let desc_budget = avail.saturating_sub(cmd_w + 2);
            if desc_budget > 3 {
                out.push_str("  \x1b[38;5;242m");
                out.push_str(&truncate_plain(&item.description, desc_budget));
            }
        } else {
            let rendered_cmd =
                render_styled_command(&single_line, &pos_set, avail, is_sel, env, colors);
            out.push_str(&rendered_cmd.0);
        }

        out.push_str("\x1b[0m\x1b[K");
    }

    // Optional bottom preview strip for long commands.
    if show_preview {
        out.push_str("\r\n\x1b[38;5;239m");
        for _ in 0..width.saturating_sub(1) {
            out.push('─');
        }
        out.push_str("\x1b[0m\x1b[K\r\n");
        let preview_single = selected_text.replace('\n', " ↵ ");
        let preview_trunc = truncate_plain(&preview_single, width.saturating_sub(2));
        let _ = write!(out, "\x1b[38;5;250m {preview_trunc}\x1b[0m\x1b[K");
    }

    // Move cursor back up to row 0 at the query cursor column.
    let drawn_rows = 2 + list_rows + preview_rows;
    if drawn_rows > 1 {
        let up = drawn_rows - 1;
        let _ = write!(out, "\x1b[{up}A");
    }
    let cursor_prefix = &state.query[..state.cursor_byte.min(state.query.len())];
    let cursor_col = (prompt_w + display_width(cursor_prefix)).min(width.saturating_sub(1));
    out.push('\r');
    if cursor_col > 0 {
        let _ = write!(out, "\x1b[{cursor_col}C");
    }
    out.push_str("\x1b[?2026l");
    out
}

fn render_styled_command(
    text: &str,
    match_positions: &HashSet<usize>,
    max_cols: usize,
    selected: bool,
    env: Option<&dyn HighlightEnv>,
    colors: Option<&ColorsConfig>,
) -> (String, usize) {
    if max_cols == 0 {
        return (String::new(), 0);
    }
    let spans = env
        .map(|e| highlight_line(text, None, e))
        .unwrap_or_default();
    let total_w = display_width(text);
    let truncating = total_w > max_cols;
    let budget = if truncating {
        max_cols.saturating_sub(1)
    } else {
        max_cols
    };

    let mut out = String::with_capacity(text.len() + 32);
    let mut used = 0usize;
    let mut span_idx = 0usize;

    for (char_idx, (byte_idx, ch)) in text.char_indices().enumerate() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        while span_idx < spans.len() && spans[span_idx].range.end <= byte_idx {
            span_idx += 1;
        }
        let sgr = spans
            .get(span_idx)
            .filter(|s| s.range.start <= byte_idx && byte_idx < s.range.end)
            .and_then(|s| s.style.sgr_with(colors));

        if match_positions.contains(&char_idx) {
            if selected {
                out.push_str("\x1b[1;36;48;5;236m");
            } else {
                out.push_str("\x1b[1;36m");
            }
            out.push(ch);
            out.push_str(if selected {
                "\x1b[0;48;5;236m"
            } else {
                "\x1b[0m"
            });
        } else if let Some(code) = sgr {
            if selected {
                let _ = write!(out, "\x1b[0;{code};48;5;236m{ch}\x1b[0;48;5;236m");
            } else {
                let _ = write!(out, "\x1b[0;{code}m{ch}\x1b[0m");
            }
        } else {
            out.push(ch);
        }
        used += w;
    }

    if truncating && max_cols > 0 {
        out.push('…');
        used += 1;
    }
    (out, used)
}

fn expand_picker_alias_query(query: &str, aliases: &HashMap<String, String>) -> Option<String> {
    if aliases.is_empty() {
        return None;
    }
    let trimmed = query.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let (first, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };
    let expansion = aliases.get(first)?.trim();
    if expansion.is_empty() || expansion == first {
        return None;
    }
    Some(format!("{expansion}{rest}"))
}

fn display_width(s: &str) -> usize {
    s.chars()
        .map(|c| UnicodeWidthChar::width(c).unwrap_or(0))
        .sum()
}

fn truncate_plain(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if display_width(s) <= max_cols {
        return s.to_string();
    }
    if max_cols == 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut used = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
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

    use super::*;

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
                source: ItemSource::Catalog,
            },
        ]
    }

    #[test]
    fn parse_key_handles_ctrl_escape_and_utf8() {
        assert_eq!(parse_key(b"\x12"), Some((PickerKey::Down, 1)));
        assert_eq!(parse_key(b"\x13"), Some((PickerKey::CycleSort, 1)));
        assert_eq!(parse_key(b"\x04"), Some((PickerKey::ToggleScope, 1)));
        assert_eq!(parse_key(b"\x14"), Some((PickerKey::ToggleSource, 1)));
        assert_eq!(parse_key(b"\x18"), Some((PickerKey::DeleteEntry, 1)));
        assert_eq!(parse_key(b"\x1bd"), Some((PickerKey::DeleteEntry, 2)));
        assert_eq!(parse_key(b"\x1b[A"), Some((PickerKey::Up, 3)));
        assert_eq!(parse_key(b"\x1b[B"), Some((PickerKey::Down, 3)));
        assert_eq!(parse_key(b"\x1b"), Some((PickerKey::Cancel, 1)));
        assert_eq!(parse_key(b"\r"), Some((PickerKey::Enter, 1)));
        assert_eq!(parse_key("k".as_bytes()), Some((PickerKey::Char('k'), 1)));
    }

    #[test]
    fn picker_pre_fills_query_filters_and_toggles_modes() {
        let mut st = PickerState::new(
            sample_history(),
            sample_catalog(),
            "kugesec",
            "lumen".to_string(),
            1_000_010,
        );
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("kubectl get secrets -n prod")
        );

        // Clear query and cycle sort: Recency -> Frecency -> DirFirst.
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

        // Toggle scope to CurrentDir -> hides kubectl entry.
        st.handle_key(PickerKey::ToggleScope, 10);
        assert_eq!(st.scope_mode, ScopeMode::CurrentDir);
        assert_eq!(st.filtered_len(), 2);

        // Toggle source to Catalog.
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
            "lumen".to_string(),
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
    fn render_picker_frame_uses_sync_output_and_emits_no_terminal_queries() {
        let mut st = PickerState::new(
            sample_history(),
            sample_catalog(),
            "kube",
            "lumen".to_string(),
            1_000_010,
        );
        let frame = render_picker_frame(&mut st, 80, 10, None, None);
        assert!(frame.starts_with("\x1b[?2026h"));
        assert!(frame.ends_with("\x1b[?2026l"));
        assert!(!frame.contains("\x1b[6n")); // zero CPR queries
        assert!(!frame.contains("\x1b[c")); // zero DA1 queries
        assert!(frame.contains("HIST"));
        assert!(frame.contains("1/3"));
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
        // Wraps around cleanly.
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

        assert_eq!(parse_key(b"\t"), Some((PickerKey::TabNext, 1)));
        assert_eq!(parse_key(b"\x1b[Z"), Some((PickerKey::TabPrev, 3)));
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
                source: ItemSource::History,
            },
        ];
        let aliases = HashMap::from([(
            "xdeploy".to_string(),
            "flux reconcile kustomization".to_string(),
        )]);
        let st = PickerState::new(items, Vec::new(), "xdeploy prod", "repo".to_string(), 1_010)
            .with_aliases(aliases);
        assert_eq!(
            st.selected_item().map(|i| i.text.as_str()),
            Some("flux reconcile kustomization app-prod")
        );
    }
}

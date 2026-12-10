//! Pure-Rust native inline fuzzy finder TUI (state, key parser, ranking, and ANSI frame renderer).
//!
//! Designed for zero terminal queries: the caller reserves `drawer_height` rows below the prompt
//! via relative newlines and cursor-up, then feeds raw bytes to [`parse_key`] and writes frames
//! from [`render_picker_frame`].

mod input;
mod query;
mod render;
mod state;

pub use input::parse_key;
pub use render::{format_relative_age, render_picker_frame};
pub use state::PickerState;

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
    Global,
    Session,
    Directory,
    GitRepo,
    Host,
}

/// Human-readable labels for the active shell context used to render and filter `Ctrl+R` scopes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScopeLabels {
    pub directory: Option<String>,
    pub git_repo: Option<String>,
    pub host: Option<String>,
}

impl ScopeLabels {
    #[must_use]
    pub fn has_directory(&self) -> bool {
        self.directory.as_deref().is_some_and(|s| !s.is_empty())
    }

    #[must_use]
    pub fn has_git_repo(&self) -> bool {
        self.git_repo.as_deref().is_some_and(|s| !s.is_empty())
    }

    #[must_use]
    pub fn has_host(&self) -> bool {
        self.host.as_deref().is_some_and(|s| !s.is_empty())
    }
}

impl ScopeMode {
    const CYCLE: [Self; 5] = [
        Self::Global,
        Self::Session,
        Self::Directory,
        Self::GitRepo,
        Self::Host,
    ];

    #[must_use]
    pub fn is_available(self, labels: &ScopeLabels) -> bool {
        match self {
            Self::Global | Self::Session => true,
            Self::Directory => labels.has_directory(),
            Self::GitRepo => labels.has_git_repo(),
            Self::Host => labels.has_host(),
        }
    }

    #[must_use]
    pub fn next(self, labels: &ScopeLabels) -> Self {
        let start = Self::CYCLE.iter().position(|&m| m == self).unwrap_or(0);
        for offset in 1..=Self::CYCLE.len() {
            let candidate = Self::CYCLE[(start + offset) % Self::CYCLE.len()];
            if candidate.is_available(labels) {
                return candidate;
            }
        }
        Self::Global
    }
}

/// Bitmask flags on [`PickerExecution::scope_mask`] identifying which `Ctrl+D` scopes an
/// individual execution event belongs to.
pub const SCOPE_SESSION: u8 = 1 << 0;
pub const SCOPE_DIRECTORY: u8 = 1 << 1;
pub const SCOPE_GIT_REPO: u8 = 1 << 2;
pub const SCOPE_HOST: u8 = 1 << 3;

/// Compact per-run execution metadata attached to a history [`PickerItem`] for in-memory
/// structured filtering (`cwd:`, `exit:`, `after:`, `before:`, `duration:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerExecution {
    pub timestamp: u64,
    pub duration_ms: Option<u64>,
    pub exit_code: Option<i32>,
    /// Index into `PickerState::cwd_pool`, or `None` when the event had no recorded directory.
    pub cwd_id: Option<u32>,
    pub scope_mask: u8,
}

impl PickerExecution {
    #[must_use]
    pub const fn in_scope(self, mode: ScopeMode) -> bool {
        match mode {
            ScopeMode::Global => true,
            ScopeMode::Session => (self.scope_mask & SCOPE_SESSION) != 0,
            ScopeMode::Directory => (self.scope_mask & SCOPE_DIRECTORY) != 0,
            ScopeMode::GitRepo => (self.scope_mask & SCOPE_GIT_REPO) != 0,
            ScopeMode::Host => (self.scope_mask & SCOPE_HOST) != 0,
        }
    }
}

/// Per-scope recency timestamp and frecency score for a single history command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemScopeEntry {
    pub timestamp: Option<u64>,
    pub frecency: f64,
}

/// Per-scope membership and statistics attached to a history [`PickerItem`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ItemScopes {
    pub session: Option<ItemScopeEntry>,
    pub directory: Option<ItemScopeEntry>,
    pub git_repo: Option<ItemScopeEntry>,
    pub host: Option<ItemScopeEntry>,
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
    pub scopes: ItemScopes,
    pub executions: Vec<PickerExecution>,
    pub source: ItemSource,
}

impl PickerItem {
    #[must_use]
    pub const fn scope_entry(&self, mode: ScopeMode) -> Option<ItemScopeEntry> {
        match mode {
            ScopeMode::Global => None,
            ScopeMode::Session => self.scopes.session,
            ScopeMode::Directory => self.scopes.directory,
            ScopeMode::GitRepo => self.scopes.git_repo,
            ScopeMode::Host => self.scopes.host,
        }
    }

    #[must_use]
    pub const fn in_scope(&self, mode: ScopeMode) -> bool {
        match mode {
            ScopeMode::Global => true,
            _ => self.scope_entry(mode).is_some(),
        }
    }

    #[must_use]
    pub fn timestamp_for(&self, mode: ScopeMode) -> Option<u64> {
        match mode {
            ScopeMode::Global => self.timestamp,
            _ => self
                .scope_entry(mode)
                .and_then(|e| e.timestamp)
                .or(self.timestamp),
        }
    }

    #[must_use]
    pub fn frecency_for(&self, mode: ScopeMode) -> f64 {
        match mode {
            ScopeMode::Global => self.frecency,
            _ => self.scope_entry(mode).map_or(0.0, |e| e.frecency),
        }
    }

    #[must_use]
    pub const fn is_local_priority(&self, mode: ScopeMode) -> bool {
        match mode {
            ScopeMode::GitRepo => self.scopes.directory.is_some(),
            _ => self.in_current_scope,
        }
    }

    #[must_use]
    pub fn local_frecency(&self, mode: ScopeMode) -> f64 {
        match mode {
            ScopeMode::GitRepo => self.scopes.directory.map_or(0.0, |e| e.frecency),
            _ => self.dir_frecency,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKey {
    Char(char),
    Backspace,
    DeleteForward,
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
    Noop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    Continue,
    Accept(String),
    Cancel,
    Delete(String),
}

//! Pure-Rust native inline fuzzy finder TUI (state, key parser, ranking, and ANSI frame renderer).
//!
//! Designed for zero terminal queries: the caller reserves `drawer_height` rows below the prompt
//! via relative newlines and cursor-up, then feeds raw bytes to [`parse_key`] and writes frames
//! from [`render_picker_frame`].

mod input;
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

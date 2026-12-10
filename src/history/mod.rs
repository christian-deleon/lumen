//! Pure-Rust structured history store, automatic hygiene (secret scrubbing, whitespace
//! cleanup, `HISTIGNORE`/`HISTCONTROL`, retroactive alias expansion), and legacy `.bash_history`
//! deduplication helpers.

mod bash_histfile;
mod hygiene;
mod store;

pub(crate) use bash_histfile::is_timestamp_line;
pub use bash_histfile::{
    dedup_history_bytes, dedup_history_file, dedup_history_text, delete_history_entry_bytes,
    delete_history_entry_file, delete_history_entry_text,
};
pub use hygiene::{
    contains_secret, should_ignore_history_line, trim_trailing_unescaped_whitespace,
};
pub use store::{HistoryEntry, HistoryStore};

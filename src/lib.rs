//! Lumos: native Bash 5+ line-editor enhancer.

pub mod config;
pub mod db;
pub mod edit;
pub mod expand;
#[cfg(unix)]
pub mod ffi;
pub mod fs_util;
pub mod fuzzy;
pub mod highlight;
pub mod history;
pub mod keybindings;
pub mod path_cache;
pub mod picker;
pub mod render;
pub mod safety;
pub mod shell;
pub mod stats;
pub mod subcommands;
pub mod suggest;
pub mod tree;
pub mod typo;

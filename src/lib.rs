//! Lumen: native Bash 5+ line-editor enhancer.

pub mod config;
pub mod edit;
pub mod expand;
#[cfg(unix)]
pub mod ffi;
pub mod highlight;
pub mod history;
pub mod render;
pub mod stats;
pub mod subcommands;
pub mod suggest;
pub mod tree;

//! Zero-latency subcommand catalog for common CLIs plus local `justfile` / `Makefile` discovery.

mod catalog;
mod local;

pub use catalog::{
    BUILTIN_CATALOG_COMMANDS, builtin_command_paths, builtin_nested_subcommands,
    builtin_subcommands,
};
pub use local::dynamic_local_subcommands;

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn builtin_catalog_covers_core_clis() {
        assert!(builtin_subcommands("kubectl").contains(&"get"));
        assert!(builtin_subcommands("git").contains(&"status"));
        assert!(builtin_subcommands("cargo").contains(&"clippy"));
        assert!(builtin_subcommands("omarchy").contains(&"install"));
        assert!(builtin_nested_subcommands("omarchy", "theme").contains(&"set"));
        assert!(builtin_subcommands("hyprctl").contains(&"dispatch"));
        assert!(builtin_subcommands("mise").contains(&"use"));
        assert_eq!(builtin_subcommands("dot"), &[] as &[&str]);
        assert_eq!(builtin_subcommands("wto"), &[] as &[&str]);
        assert_eq!(builtin_subcommands("unknown-cli-xyz"), &[] as &[&str]);
    }
}

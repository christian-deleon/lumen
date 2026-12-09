//! TOML configuration file loader with environment-variable overrides.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct LumenConfig {
    pub features: FeaturesConfig,
    pub alias_expand: AliasExpandConfig,
    pub dot_expand: DotExpandConfig,
    pub abbreviations: HashMap<String, String>,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct FeaturesConfig {
    pub highlight: bool,
    pub suggest: bool,
    pub fuzzy_suggest: bool,
    pub frecency: bool,
    #[serde(alias = "fzf_tab")]
    pub tab_picker: bool,
    pub subcommand_tree: bool,
    pub history_search: bool,
    pub history_picker: bool,
    pub sudo_toggle: bool,
    pub alias_remind: bool,
}

impl Default for FeaturesConfig {
    fn default() -> Self {
        Self {
            highlight: true,
            suggest: true,
            fuzzy_suggest: true,
            frecency: true,
            tab_picker: true,
            subcommand_tree: true,
            history_search: true,
            history_picker: true,
            sudo_toggle: true,
            alias_remind: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct AliasExpandConfig {
    pub enabled: bool,
    pub preview: bool,
    pub skip_self_wrapping: bool,
    pub ignore: Vec<String>,
}

impl Default for AliasExpandConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            preview: true,
            skip_self_wrapping: true,
            ignore: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct DotExpandConfig {
    pub enabled: bool,
}

impl Default for DotExpandConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Resolve the default config file path (`LUMEN_CONFIG`, `XDG_CONFIG_HOME`, or `HOME`).
pub fn default_config_path(
    lumen_config: Option<&str>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(p) = lumen_config.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(xdg) = xdg_config_home.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("lumen").join("config.toml"));
    }
    home.filter(|s| !s.is_empty()).map(|h| {
        PathBuf::from(h)
            .join(".config")
            .join("lumen")
            .join("config.toml")
    })
}

/// Parse a TOML config string, falling back to defaults on invalid syntax.
pub fn parse_config(raw: &str) -> LumenConfig {
    toml::from_str(raw).unwrap_or_default()
}

/// Load config from `path` if present and valid; otherwise return defaults.
pub fn load_config_file(path: Option<&Path>) -> LumenConfig {
    let Some(path) = path else {
        return LumenConfig::default();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return LumenConfig::default();
    };
    parse_config(&raw)
}

fn parse_env_bool(val: &str) -> Option<bool> {
    match val {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

/// Apply `LUMEN_*` environment variable overrides onto `cfg` using the given lookup closure.
pub fn apply_env_overrides<F>(cfg: &mut LumenConfig, get: F)
where
    F: Fn(&str) -> Option<String>,
{
    let apply = |name: &str, target: &mut bool| {
        if let Some(raw) = get(name)
            && let Some(b) = parse_env_bool(raw.trim())
        {
            *target = b;
        }
    };

    apply("LUMEN_HIGHLIGHT", &mut cfg.features.highlight);
    apply("LUMEN_GHOST", &mut cfg.features.suggest);
    apply("LUMEN_FUZZY_SUGGEST", &mut cfg.features.fuzzy_suggest);
    apply("LUMEN_FRECENCY", &mut cfg.features.frecency);
    apply("LUMEN_FZF_TAB", &mut cfg.features.tab_picker);
    apply("LUMEN_TAB_PICKER", &mut cfg.features.tab_picker);
    apply("LUMEN_SUBCOMMAND_TREE", &mut cfg.features.subcommand_tree);
    apply("LUMEN_HISTORY_SEARCH", &mut cfg.features.history_search);
    apply("LUMEN_HISTORY_PICKER", &mut cfg.features.history_picker);
    apply("LUMEN_SUDO_TOGGLE", &mut cfg.features.sudo_toggle);
    apply("LUMEN_ALIAS_TIP", &mut cfg.features.alias_remind);
    apply("LUMEN_ALIAS_EXPAND", &mut cfg.alias_expand.enabled);
    apply("LUMEN_ALIAS_PREVIEW", &mut cfg.alias_expand.preview);
    apply("LUMEN_DOT_EXPAND", &mut cfg.dot_expand.enabled);
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn default_config_path_follows_precedence() {
        assert_eq!(
            default_config_path(Some("/tmp/custom.toml"), Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/tmp/custom.toml"))
        );
        assert_eq!(
            default_config_path(Some(""), Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/xdg/lumen/config.toml"))
        );
        assert_eq!(
            default_config_path(None, None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/lumen/config.toml"))
        );
        assert_eq!(default_config_path(None, None, None), None);
    }

    #[test]
    fn parse_config_loads_partial_toml_and_preserves_unspecified_defaults() {
        let raw = r#"
[features]
alias_remind = false

[alias_expand]
enabled = true
preview = false
ignore = ["ls", "la", "assume"]

[dot_expand]
enabled = false

[abbreviations]
L = "| less"
J = "| jq"
"#;
        let cfg = parse_config(raw);
        assert!(cfg.features.highlight);
        assert!(cfg.features.suggest);
        assert!(!cfg.features.alias_remind);
        assert!(cfg.alias_expand.enabled);
        assert!(!cfg.alias_expand.preview);
        assert!(cfg.alias_expand.skip_self_wrapping);
        assert_eq!(cfg.alias_expand.ignore, vec!["ls", "la", "assume"]);
        assert!(!cfg.dot_expand.enabled);
        assert_eq!(
            cfg.abbreviations.get("L").map(String::as_str),
            Some("| less")
        );
        assert_eq!(cfg.abbreviations.get("J").map(String::as_str), Some("| jq"));
    }

    #[test]
    fn parse_config_falls_back_to_defaults_on_malformed_toml() {
        let cfg = parse_config("[features\nnot valid toml ====");
        assert_eq!(cfg, LumenConfig::default());
    }

    #[test]
    fn env_overrides_take_precedence_over_file_values() {
        let mut cfg = parse_config(
            r"
[features]
highlight = true
suggest = true

[alias_expand]
enabled = false
preview = true

[dot_expand]
enabled = true
",
        );
        let env: HashMap<&str, &str> = HashMap::from([
            ("LUMEN_HIGHLIGHT", "0"),
            ("LUMEN_GHOST", "off"),
            ("LUMEN_ALIAS_EXPAND", "true"),
            ("LUMEN_ALIAS_PREVIEW", "false"),
            ("LUMEN_DOT_EXPAND", "0"),
        ]);
        apply_env_overrides(&mut cfg, |k| env.get(k).map(|v| (*v).to_string()));
        assert!(!cfg.features.highlight);
        assert!(!cfg.features.suggest);
        assert!(cfg.alias_expand.enabled);
        assert!(!cfg.alias_expand.preview);
        assert!(!cfg.dot_expand.enabled);
    }

    #[test]
    fn load_config_file_reads_from_disk_and_handles_missing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nope.toml");
        assert_eq!(load_config_file(Some(&missing)), LumenConfig::default());

        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dot_expand]\nenabled = false\n").expect("write");
        let loaded = load_config_file(Some(&path));
        assert!(!loaded.dot_expand.enabled);
    }
}

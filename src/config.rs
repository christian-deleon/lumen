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
    pub colors: ColorsConfig,
    pub history: HistoryConfig,
}

/// Configuration for Lumen's structured history store and automatic hygiene rules.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct HistoryConfig {
    pub enabled: bool,
    pub max_entries: usize,
    pub scrub_secrets: bool,
    pub drop_not_found: bool,
    pub expand_historical: bool,
    pub dedup_bash_histfile: bool,
    pub ignore: Vec<String>,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_entries: 25_000,
            scrub_secrets: true,
            drop_not_found: true,
            expand_historical: true,
            dedup_bash_histfile: true,
            ignore: Vec::new(),
        }
    }
}

/// Customizable ANSI SGR color palette for syntax highlighting and ghost text.
///
/// Each field accepts raw SGR parameters (`"1;36"`, `"38;5;208"`), `#RRGGBB` truecolor hex,
/// human-readable names (`"bold bright_cyan"`, `"underline bright blue"`), or `"none"` to disable
/// styling for that token class. Invalid or escape-containing strings fall back to defaults.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "RawColorsConfig")]
pub struct ColorsConfig {
    pub plain: Option<String>,
    pub command: Option<String>,
    pub builtin: Option<String>,
    pub alias: Option<String>,
    pub wrapper: Option<String>,
    pub keyword: Option<String>,
    pub subcommand: Option<String>,
    pub invalid: Option<String>,
    pub error: Option<String>,
    pub flag: Option<String>,
    pub variable: Option<String>,
    pub string: Option<String>,
    pub escape: Option<String>,
    pub operator: Option<String>,
    pub redirect: Option<String>,
    pub number: Option<String>,
    pub glob: Option<String>,
    pub url: Option<String>,
    pub comment: Option<String>,
    pub matching_bracket: Option<String>,
    pub ghost: Option<String>,
}

impl Default for ColorsConfig {
    fn default() -> Self {
        Self {
            plain: None,
            command: Some("32".to_string()),
            builtin: Some("92".to_string()),
            alias: Some("1;36".to_string()),
            wrapper: Some("1;32".to_string()),
            keyword: Some("1;35".to_string()),
            subcommand: Some("94".to_string()),
            invalid: Some("1;31".to_string()),
            error: Some("1;91".to_string()),
            flag: Some("36".to_string()),
            variable: Some("95".to_string()),
            string: Some("33".to_string()),
            escape: Some("1;93".to_string()),
            operator: Some("35".to_string()),
            redirect: Some("93".to_string()),
            number: Some("96".to_string()),
            glob: Some("1;95".to_string()),
            url: Some("4;94".to_string()),
            comment: Some("38;5;242".to_string()),
            matching_bracket: Some("1;93".to_string()),
            ghost: Some("38;5;242".to_string()),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawColorsConfig {
    plain: Option<String>,
    command: Option<String>,
    builtin: Option<String>,
    alias: Option<String>,
    wrapper: Option<String>,
    keyword: Option<String>,
    subcommand: Option<String>,
    invalid: Option<String>,
    error: Option<String>,
    flag: Option<String>,
    variable: Option<String>,
    string: Option<String>,
    escape: Option<String>,
    operator: Option<String>,
    redirect: Option<String>,
    number: Option<String>,
    glob: Option<String>,
    url: Option<String>,
    comment: Option<String>,
    matching_bracket: Option<String>,
    ghost: Option<String>,
}

impl From<RawColorsConfig> for ColorsConfig {
    fn from(raw: RawColorsConfig) -> Self {
        let mut out = Self::default();
        let apply = |slot: &mut Option<String>, val: Option<String>| {
            if let Some(s) = val
                && let Some(parsed) = parse_color_spec(&s)
            {
                *slot = parsed;
            }
        };
        apply(&mut out.plain, raw.plain);
        apply(&mut out.command, raw.command);
        apply(&mut out.builtin, raw.builtin);
        apply(&mut out.alias, raw.alias);
        apply(&mut out.wrapper, raw.wrapper);
        apply(&mut out.keyword, raw.keyword);
        apply(&mut out.subcommand, raw.subcommand);
        apply(&mut out.invalid, raw.invalid);
        apply(&mut out.error, raw.error);
        apply(&mut out.flag, raw.flag);
        apply(&mut out.variable, raw.variable);
        apply(&mut out.string, raw.string);
        apply(&mut out.escape, raw.escape);
        apply(&mut out.operator, raw.operator);
        apply(&mut out.redirect, raw.redirect);
        apply(&mut out.number, raw.number);
        apply(&mut out.glob, raw.glob);
        apply(&mut out.url, raw.url);
        apply(&mut out.comment, raw.comment);
        apply(&mut out.matching_bracket, raw.matching_bracket);
        apply(&mut out.ghost, raw.ghost);
        out
    }
}

/// Parse a user color specification into sanitized SGR parameters (`0-9` and `;` only).
/// Returns `None` for invalid/unsafe inputs, `Some(None)` for explicit `"none"`, and
/// `Some(Some(sgr))` for valid color specs.
pub fn parse_color_spec(raw: &str) -> Option<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(None);
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "none" | "off" | "plain" | "default") {
        return Some(None);
    }
    if let Some(hex) = lower.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some(Some(format!("38;2;{r};{g};{b}")));
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit() || b == b';') {
        let parts: Vec<&str> = trimmed.split(';').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return None;
        }
        return Some(Some(parts.join(";")));
    }

    let words: Vec<&str> = lower.split_whitespace().collect();
    let mut codes: Vec<&'static str> = Vec::with_capacity(words.len());
    let mut saw_fg = false;
    let mut pending_bright = false;

    for word in words {
        if pending_bright {
            pending_bright = false;
            if saw_fg {
                return None;
            }
            let code = base_color_code(word, true)?;
            codes.push(code);
            saw_fg = true;
            continue;
        }
        match word {
            "bold" => codes.push("1"),
            "dim" => codes.push("2"),
            "italic" => codes.push("3"),
            "underline" => codes.push("4"),
            "bright" => pending_bright = true,
            other => {
                if saw_fg {
                    return None;
                }
                let normalized = other.replace('-', "_");
                let (name, bright) = match normalized.strip_prefix("bright_") {
                    Some(rest) => (rest, true),
                    None => (normalized.as_str(), false),
                };
                let code = base_color_code(name, bright)?;
                codes.push(code);
                saw_fg = true;
            }
        }
    }

    if pending_bright || codes.is_empty() {
        return None;
    }
    Some(Some(codes.join(";")))
}

fn base_color_code(name: &str, bright: bool) -> Option<&'static str> {
    match (name, bright) {
        ("black", false) => Some("30"),
        ("red", false) => Some("31"),
        ("green", false) => Some("32"),
        ("yellow", false) => Some("33"),
        ("blue", false) => Some("34"),
        ("magenta" | "purple", false) => Some("35"),
        ("cyan", false) => Some("36"),
        ("white", false) => Some("37"),
        ("gray" | "grey", _) | ("black", true) => Some("90"),
        ("red", true) => Some("91"),
        ("green", true) => Some("92"),
        ("yellow", true) => Some("93"),
        ("blue", true) => Some("94"),
        ("magenta" | "purple", true) => Some("95"),
        ("cyan", true) => Some("96"),
        ("white", true) => Some("97"),
        _ => None,
    }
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
    apply("LUMEN_HISTORY_STORE", &mut cfg.history.enabled);
    apply(
        "LUMEN_HISTORY_SCRUB_SECRETS",
        &mut cfg.history.scrub_secrets,
    );
    apply(
        "LUMEN_HISTORY_DROP_NOT_FOUND",
        &mut cfg.history.drop_not_found,
    );
    apply(
        "LUMEN_HISTORY_EXPAND_HISTORICAL",
        &mut cfg.history.expand_historical,
    );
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

    #[test]
    fn colors_config_parses_sgr_hex_named_none_and_rejects_escape_injections() {
        let raw = r##"
[colors]
command = "#89b4fa"
alias = "bold bright_cyan"
subcommand = "underline bright blue"
flag = "none"
variable = "38;5;214"
invalid = "31m\u001b[6n"
error = "not-a-real-color"
"##;
        let cfg = parse_config(raw);
        assert_eq!(cfg.colors.command.as_deref(), Some("38;2;137;180;250"));
        assert_eq!(cfg.colors.alias.as_deref(), Some("1;96"));
        assert_eq!(cfg.colors.subcommand.as_deref(), Some("4;94"));
        assert_eq!(cfg.colors.flag, None);
        assert_eq!(cfg.colors.variable.as_deref(), Some("38;5;214"));
        // Unspecified styles preserve built-in defaults.
        assert_eq!(cfg.colors.builtin.as_deref(), Some("92"));
        assert_eq!(cfg.colors.ghost.as_deref(), Some("38;5;242"));
        // Malformed or escape-injected specs fall back safely to built-in defaults.
        assert_eq!(cfg.colors.invalid.as_deref(), Some("1;31"));
        assert_eq!(cfg.colors.error.as_deref(), Some("1;91"));
    }

    #[test]
    fn history_config_parses_toml_and_env_overrides() {
        let raw = r#"
[history]
max_entries = 12000
scrub_secrets = false
drop_not_found = true
ignore = ["secret-*", "tmp *"]
"#;
        let mut cfg = parse_config(raw);
        assert!(cfg.history.enabled);
        assert_eq!(cfg.history.max_entries, 12_000);
        assert!(!cfg.history.scrub_secrets);
        assert!(cfg.history.drop_not_found);
        assert!(cfg.history.expand_historical);
        assert_eq!(cfg.history.ignore, vec!["secret-*", "tmp *"]);

        let env: HashMap<&str, &str> = HashMap::from([
            ("LUMEN_HISTORY_SCRUB_SECRETS", "1"),
            ("LUMEN_HISTORY_DROP_NOT_FOUND", "0"),
        ]);
        apply_env_overrides(&mut cfg, |k| env.get(k).map(|v| (*v).to_string()));
        assert!(cfg.history.scrub_secrets);
        assert!(!cfg.history.drop_not_found);
    }
}

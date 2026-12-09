//! Safe in-process runtime state, config reload, command/catalog caches, and `LiveEnv`.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::config::{
    ColorsConfig, LumenConfig, ThemeMode, apply_env_overrides, default_config_path,
    default_omarchy_theme_path, load_config_file, parse_omarchy_colors_with_mode,
};
use crate::highlight::{CommandKind, HighlightEnv, LsColors};
use crate::history::HistoryStore;
use crate::stats::StatsStore;
use crate::subcommands::dynamic_local_subcommands;
use crate::tree::{TreeIndex, load_all_cached_tree_commands};

use super::help_probe::{maybe_spawn_background_probe, take_tree_cache_dirty};
use super::symbols::{Symbols, shell_var};

const BASH_BUILTINS: &[&str] = &[
    "alias", "bg", "bind", "builtin", "cd", "command", "compgen", "complete", "declare", "dirs",
    "disown", "echo", "enable", "eval", "exec", "exit", "export", "fg", "hash", "help", "history",
    "jobs", "kill", "local", "popd", "printf", "pushd", "pwd", "read", "readonly", "return", "set",
    "shopt", "source", "trap", "type", "ulimit", "umask", "unalias", "unset", "wait",
];

#[allow(clippy::struct_excessive_bools)]
#[derive(Default)]
pub(super) struct RuntimeState {
    pub(super) attached: bool,
    pub(super) suppress_ghost: bool,
    pub(super) last_ghost: String,
    pub(super) fuzzy_query: String,
    pub(super) fuzzy_matches: Vec<String>,
    pub(super) fuzzy_index: usize,
    pub(super) last_had_display_ghost: bool,
    pub(super) prefix_search: crate::suggest::PrefixSearch,
    pub(super) cached_path_raw: String,
    pub(super) cached_path_at: Option<Instant>,
    pub(super) path_bins: HashSet<String>,
    pub(super) all_commands: HashSet<String>,
    pub(super) aliases_map: HashMap<String, String>,
    pub(super) catalog_cache: Vec<(String, String)>,
    pub(super) catalog_paths: Vec<String>,
    pub(super) tree_index: TreeIndex,
    pub(super) probed_commands: HashSet<String>,
    pub(super) cached_ls_raw: String,
    pub(super) ls_colors: LsColors,
    pub(super) stats: StatsStore,
    pub(super) stats_path: Option<PathBuf>,
    pub(super) stats_seeded: bool,
    pub(super) history: HistoryStore,
    pub(super) history_path: Option<PathBuf>,
    pub(super) history_lines_cache: Vec<String>,
    pub(super) history_cache_dirty: bool,
    pub(super) last_submitted_cmd: Option<String>,
    pub(super) config: LumenConfig,
    pub(super) config_path: Option<PathBuf>,
    pub(super) config_mtime: Option<SystemTime>,
    pub(super) config_checked_at: Option<Instant>,
    pub(super) omarchy_theme_path: Option<PathBuf>,
    pub(super) omarchy_theme_mtime: Option<SystemTime>,
    pub(super) omarchy_palette: Option<ColorsConfig>,
    pub(super) omarchy_theme_mode: Option<String>,
    pub(super) last_expanded_prefix: Option<String>,
}

impl RuntimeState {
    pub(super) fn clear_suggestions(&mut self) {
        self.last_ghost.clear();
        self.fuzzy_query.clear();
        self.fuzzy_matches.clear();
        self.fuzzy_index = 0;
        self.prefix_search.reset();
    }

    pub(super) fn invalidate_history_cache(&mut self) {
        self.history_cache_dirty = true;
    }
}

static STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();

pub(super) fn lock_state() -> MutexGuard<'static, RuntimeState> {
    STATE
        .get_or_init(|| Mutex::new(RuntimeState::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn reload_config(st: &mut RuntimeState, force: bool) {
    if !force
        && st
            .config_checked_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
    {
        return;
    }
    st.config_checked_at = Some(Instant::now());
    let lumen_config = shell_var(c"LUMEN_CONFIG");
    let xdg_config_home = shell_var(c"XDG_CONFIG_HOME");
    let xdg_state_home = shell_var(c"XDG_STATE_HOME");
    let home = shell_var(c"HOME");
    let path = default_config_path(
        lumen_config.as_deref(),
        xdg_config_home.as_deref(),
        home.as_deref(),
    );
    let mtime = path
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    if force || path != st.config_path || mtime != st.config_mtime {
        st.config = load_config_file(path.as_deref());
        st.config_path = path;
        st.config_mtime = mtime;
    }

    let theme_path = default_omarchy_theme_path(xdg_state_home.as_deref(), home.as_deref());
    let theme_mtime = theme_path
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    if force || theme_path != st.omarchy_theme_path || theme_mtime != st.omarchy_theme_mtime {
        let parsed = theme_path
            .as_deref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|raw| parse_omarchy_colors_with_mode(&raw));
        if let Some((palette, mode)) = parsed {
            st.omarchy_palette = Some(palette);
            st.omarchy_theme_mode = mode;
        } else {
            st.omarchy_palette = None;
            st.omarchy_theme_mode = None;
        }
        st.omarchy_theme_path = theme_path;
        st.omarchy_theme_mtime = theme_mtime;
    }
}

pub(super) fn effective_config(st: &RuntimeState) -> LumenConfig {
    let mut cfg = st.config.clone();
    apply_env_overrides(&mut cfg, |name| {
        CString::new(name).ok().and_then(|cs| shell_var(&cs))
    });
    if matches!(cfg.theme, ThemeMode::Auto | ThemeMode::Omarchy)
        && let Some(ref base) = st.omarchy_palette
    {
        cfg.apply_base_palette(base);
    }
    cfg
}

pub(super) fn current_effective_config() -> LumenConfig {
    let st = lock_state();
    effective_config(&st)
}

pub(super) fn refresh_caches(sym: &Symbols, st: &mut RuntimeState, force_path: bool) {
    reload_config(st, false);
    if take_tree_cache_dirty() {
        refresh_catalog_cache(st);
    }

    let path_raw = sym.get_var(c"PATH");
    let expired = st
        .cached_path_at
        .is_none_or(|t| t.elapsed() > Duration::from_secs(15));
    if force_path || path_raw != st.cached_path_raw || expired {
        let mut bins = HashSet::with_capacity(2048);
        for dir in std::env::split_paths(&path_raw) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let is_shared_lib = path.extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("so") || ext.eq_ignore_ascii_case("dylib")
                    });
                    if let Some(name) = entry.file_name().to_str()
                        && !is_shared_lib
                        && is_executable_file(&path)
                    {
                        bins.insert(name.to_string());
                    }
                }
            }
        }
        st.cached_path_raw = path_raw;
        st.cached_path_at = Some(Instant::now());
        st.path_bins = bins;

        refresh_aliases_map(sym, st);
        refresh_catalog_cache(st);
    }

    let ls_raw = sym.get_var(c"LS_COLORS");
    if ls_raw != st.cached_ls_raw {
        st.ls_colors = LsColors::from_env_str(&ls_raw);
        st.cached_ls_raw = ls_raw;
    }
}

pub(super) fn refresh_aliases_map(sym: &Symbols, st: &mut RuntimeState) {
    let aliases_map = sym.collect_aliases_map();
    let aliases_changed = aliases_map != st.aliases_map;
    if aliases_changed || st.all_commands.is_empty() {
        let mut all_commands = st.path_bins.clone();
        for &builtin in BASH_BUILTINS {
            all_commands.insert(builtin.to_string());
        }
        for alias_name in aliases_map.keys() {
            all_commands.insert(alias_name.clone());
        }
        st.aliases_map = aliases_map;
        st.all_commands = all_commands;

        if aliases_changed && st.attached {
            let cfg = effective_config(st);
            if cfg.history.enabled
                && cfg.history.expand_historical
                && let Some(hpath) = st.history_path.clone()
            {
                let aliases_snapshot = st.aliases_map.clone();
                let _ = st.history.sync_from_disk(&hpath);
                if st
                    .history
                    .expand_all(Some(&hpath), &aliases_snapshot, &cfg)
                    .unwrap_or(0)
                    > 0
                {
                    st.invalidate_history_cache();
                }
            }
        }
    }
}

pub(super) fn refresh_catalog_cache(st: &mut RuntimeState) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut entries: Vec<(String, String)> = Vec::new();

    if let Some(state_dir) = st.stats_path.as_deref().and_then(Path::parent) {
        for (cmd, desc) in load_all_cached_tree_commands(state_dir) {
            if seen.insert(cmd.clone()) {
                entries.push((cmd, desc));
            }
        }
    }
    st.catalog_paths = entries.iter().map(|(c, _)| c.clone()).collect();
    st.tree_index = TreeIndex::from_command_paths(st.catalog_paths.iter().map(String::as_str));
    st.catalog_cache = entries;
}

/// Trigger a safe, non-blocking background `--help` probe once per session when the user types
/// `<cmd> ` for an external `$PATH` binary whose subcommand tree isn't cached yet.
pub(super) fn maybe_trigger_background_probe(st: &mut RuntimeState, line: &str) {
    let trimmed = line.trim_start();
    let Some(ws_idx) = trimmed.find(char::is_whitespace) else {
        return;
    };
    let first = &trimmed[..ws_idx];
    let resolved = st
        .aliases_map
        .get(first)
        .and_then(|v| v.split_whitespace().next())
        .unwrap_or(first);
    if resolved.is_empty()
        || !st.path_bins.contains(resolved)
        || !st.probed_commands.insert(resolved.to_string())
    {
        return;
    }
    if let Some(state_dir) = st.stats_path.as_deref().and_then(Path::parent) {
        maybe_spawn_background_probe(resolved, state_dir);
    }
}

/// Ensure `st.history_lines_cache` is up to date (oldest-to-newest) without resorting or
/// cloning all entries on every keystroke.
pub(super) fn ensure_history_lines_cache(sym: &Symbols, st: &mut RuntimeState, cfg: &LumenConfig) {
    if cfg.history.enabled
        && let Some(hpath) = st.history_path.clone()
    {
        if st.history.sync_from_disk(&hpath).unwrap_or(false) {
            st.history_cache_dirty = true;
        }
        if !st.history.is_empty() {
            if st.history_cache_dirty || st.history_lines_cache.is_empty() {
                st.history_lines_cache = st
                    .history
                    .entries_newest_first()
                    .into_iter()
                    .rev()
                    .map(|e| e.cmd.clone())
                    .collect();
                st.history_cache_dirty = false;
            }
            return;
        }
    }
    st.history_lines_cache = sym.collect_history();
    st.history_cache_dirty = true;
}

pub(super) struct LiveEnv<'a> {
    pub(super) sym: &'a Symbols,
    pub(super) path_bins: &'a HashSet<String>,
    pub(super) aliases: &'a HashMap<String, String>,
    pub(super) ls_colors: &'a LsColors,
    pub(super) stats: Option<&'a StatsStore>,
    pub(super) trees: Option<&'a TreeIndex>,
    pub(super) cwd: Option<&'a Path>,
    pub(super) home: Option<String>,
}

impl HighlightEnv for LiveEnv<'_> {
    fn is_valid_command(&self, word: &str) -> bool {
        self.classify_command(word) != CommandKind::Invalid
    }

    fn classify_command(&self, word: &str) -> CommandKind {
        if word.is_empty() {
            return CommandKind::Invalid;
        }
        if word.contains('/') {
            let expanded = if let Some(rest) = word.strip_prefix("~/")
                && let Some(h) = &self.home
            {
                PathBuf::from(h).join(rest)
            } else {
                PathBuf::from(word)
            };
            if let Ok(meta) = fs::metadata(&expanded) {
                use std::os::unix::fs::PermissionsExt;
                if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
                    return CommandKind::External;
                }
            }
            return CommandKind::Invalid;
        }
        if self.aliases.contains_key(word) {
            return CommandKind::Alias;
        }
        if let Ok(cword) = CString::new(word) {
            if self.sym.has_alias(&cword) {
                return CommandKind::Alias;
            }
            if self.sym.has_function(&cword) {
                return CommandKind::Function;
            }
            if self.sym.has_builtin(&cword) {
                return CommandKind::Builtin;
            }
        }
        if self.path_bins.contains(word) {
            return CommandKind::External;
        }
        CommandKind::Invalid
    }

    fn resolve_alias(&self, word: &str) -> Option<&str> {
        self.aliases.get(word).map(String::as_str)
    }

    fn is_subcommand(&self, resolved_cmd: &str, word: &str) -> bool {
        if self
            .trees
            .is_some_and(|t| t.subcommands(resolved_cmd).iter().any(|s| s == word))
        {
            return true;
        }
        if let Some(dir) = self.cwd
            && matches!(resolved_cmd, "just" | "make")
            && dynamic_local_subcommands(resolved_cmd, dir)
                .iter()
                .any(|s| s == word)
        {
            return true;
        }
        self.stats
            .is_some_and(|stats| stats.learned_subcommands(resolved_cmd).contains(&word))
    }

    fn is_nested_subcommand(&self, resolved_cmd: &str, sub: &str, word: &str) -> bool {
        self.trees.is_some_and(|t| {
            t.nested_subcommands(resolved_cmd, sub)
                .iter()
                .any(|s| s == word)
        }) || self.stats.is_some_and(|stats| {
            stats
                .learned_nested_subcommands(resolved_cmd, sub)
                .contains(&word)
        })
    }

    fn classify_path(&self, word: &str) -> Option<String> {
        self.ls_colors.style_for_fs_path(word, self.home.as_deref())
    }
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

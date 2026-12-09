//! Safe in-process runtime state, config reload, command/catalog caches, and `LiveEnv`.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::config::{
    ColorsConfig, LumosConfig, ThemeMode, apply_env_overrides, default_config_path,
    default_omarchy_theme_path, load_config_file, parse_omarchy_colors_with_mode,
};
use crate::highlight::{CommandKind, HighlightEnv, LsColors};
use crate::history::HistoryStore;
use crate::path_cache::{PathDirCache, split_unique_path_dirs};
use crate::stats::StatsStore;
use crate::subcommands::dynamic_local_subcommands;
use crate::tree::{TreeIndex, load_all_cached_tree_commands};

use super::help_probe::{maybe_spawn_background_probe, take_tree_cache_dirty};
use super::symbols::{Symbols, shell_var};

const PATH_REFRESH_TTL: Duration = Duration::from_secs(300);

struct PathScanSnapshot {
    path_raw: String,
    bins: HashSet<String>,
    is_final: bool,
}

static PATH_SCAN_ACTIVE: AtomicBool = AtomicBool::new(false);
static PATH_SCAN_RESCAN_REQUESTED: AtomicBool = AtomicBool::new(false);
static PATH_SCAN_RESULT: OnceLock<Mutex<Option<PathScanSnapshot>>> = OnceLock::new();
static PATH_DIR_CACHE: OnceLock<Mutex<PathDirCache>> = OnceLock::new();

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
    pub(super) last_ghost_line: String,
    pub(super) fuzzy_query: String,
    pub(super) fuzzy_matches: Vec<String>,
    pub(super) fuzzy_index: usize,
    pub(super) last_had_display_ghost: bool,
    pub(super) prefix_search: crate::suggest::PrefixSearch,
    pub(super) cached_path_raw: String,
    pub(super) path_scan_requested_raw: String,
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
    pub(super) config: LumosConfig,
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
        self.last_ghost_line.clear();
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
    let lumos_config = shell_var(c"LUMOS_CONFIG");
    let xdg_config_home = shell_var(c"XDG_CONFIG_HOME");
    let xdg_state_home = shell_var(c"XDG_STATE_HOME");
    let home = shell_var(c"HOME");
    let path = default_config_path(
        lumos_config.as_deref(),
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

pub(super) fn effective_config(st: &RuntimeState) -> LumosConfig {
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

pub(super) fn current_effective_config() -> LumosConfig {
    let st = lock_state();
    effective_config(&st)
}

pub(super) fn refresh_caches(sym: &Symbols, st: &mut RuntimeState, force_path: bool) {
    reload_config(st, false);
    if take_tree_cache_dirty() {
        refresh_catalog_cache(st);
    }

    apply_pending_path_scan(st);
    if st.all_commands.is_empty() {
        refresh_aliases_map(sym, st);
    }

    let path_raw = sym.get_var(c"PATH");
    maybe_spawn_path_scan(st, path_raw, force_path);

    let ls_raw = sym.get_var(c"LS_COLORS");
    if ls_raw != st.cached_ls_raw {
        st.ls_colors = LsColors::from_env_str(&ls_raw);
        st.cached_ls_raw = ls_raw;
    }
}

fn rebuild_all_commands(st: &mut RuntimeState) {
    let mut all_commands = st.path_bins.clone();
    for &builtin in BASH_BUILTINS {
        all_commands.insert(builtin.to_string());
    }
    for alias_name in st.aliases_map.keys() {
        all_commands.insert(alias_name.clone());
    }
    st.all_commands = all_commands;
}

fn apply_pending_path_scan(st: &mut RuntimeState) {
    let slot = PATH_SCAN_RESULT.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = slot.try_lock() else {
        return;
    };
    let Some(snapshot) = guard.take() else {
        return;
    };
    st.path_bins = snapshot.bins;
    st.cached_path_raw = snapshot.path_raw;
    if snapshot.is_final {
        st.cached_path_at = Some(Instant::now());
    }
    rebuild_all_commands(st);
}

fn publish_path_snapshot(snapshot: PathScanSnapshot) {
    let slot = PATH_SCAN_RESULT.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(snapshot);
}

fn maybe_spawn_path_scan(st: &mut RuntimeState, path_raw: String, force: bool) {
    let path_changed = path_raw != st.path_scan_requested_raw;
    let expired = st
        .cached_path_at
        .is_some_and(|t| t.elapsed() > PATH_REFRESH_TTL);
    let never_started = st.path_scan_requested_raw.is_empty() && st.cached_path_at.is_none();
    let rescan_pending = PATH_SCAN_RESCAN_REQUESTED.load(Ordering::Acquire);
    if !(force || rescan_pending || path_changed || expired || never_started) {
        return;
    }
    if PATH_SCAN_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        if force {
            PATH_SCAN_RESCAN_REQUESTED.store(true, Ordering::Release);
        }
        return;
    }
    PATH_SCAN_RESCAN_REQUESTED.store(false, Ordering::Release);
    st.path_scan_requested_raw.clone_from(&path_raw);

    let spawned = std::thread::Builder::new()
        .name("lumos-path-scan".to_string())
        .spawn(move || {
            struct ActiveGuard;
            impl Drop for ActiveGuard {
                fn drop(&mut self) {
                    PATH_SCAN_ACTIVE.store(false, Ordering::Release);
                }
            }
            let _guard = ActiveGuard;

            let (fast_dirs, slow_dirs) = split_unique_path_dirs(&path_raw);
            let cache_mutex = PATH_DIR_CACHE.get_or_init(|| Mutex::new(PathDirCache::new()));
            let mut cache = cache_mutex
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            let fast_bins = cache.scan_dirs(&fast_dirs);
            if slow_dirs.is_empty() {
                cache.retain_dirs(&fast_dirs);
                publish_path_snapshot(PathScanSnapshot {
                    path_raw,
                    bins: fast_bins,
                    is_final: true,
                });
                return;
            }

            // Publish native Linux commands right away so highlighting and suggestions work
            // immediately while slow cross-boundary mounts (e.g. WSL `/mnt/c`) scan.
            publish_path_snapshot(PathScanSnapshot {
                path_raw: path_raw.clone(),
                bins: fast_bins.clone(),
                is_final: false,
            });

            let slow_bins = cache.scan_dirs(&slow_dirs);
            let mut all_bins = fast_bins;
            all_bins.extend(slow_bins);

            let mut active_dirs = fast_dirs;
            active_dirs.extend(slow_dirs);
            cache.retain_dirs(&active_dirs);

            publish_path_snapshot(PathScanSnapshot {
                path_raw,
                bins: all_bins,
                is_final: true,
            });
        });

    if spawned.is_err() {
        PATH_SCAN_ACTIVE.store(false, Ordering::Release);
    }
}

pub(super) fn refresh_aliases_map(sym: &Symbols, st: &mut RuntimeState) {
    let aliases_map = sym.collect_aliases_map();
    let aliases_changed = aliases_map != st.aliases_map;
    if aliases_changed || st.all_commands.is_empty() {
        st.aliases_map = aliases_map;
        rebuild_all_commands(st);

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
        || st.probed_commands.contains(resolved)
    {
        return;
    }
    let path_raw = if st.cached_path_raw.is_empty() {
        st.path_scan_requested_raw.as_str()
    } else {
        st.cached_path_raw.as_str()
    };
    if let Some(state_dir) = st.stats_path.as_deref().and_then(Path::parent)
        && maybe_spawn_background_probe(resolved, path_raw, state_dir)
    {
        st.probed_commands.insert(resolved.to_string());
    }
}

/// Ensure `st.history_lines_cache` is up to date (oldest-to-newest) without resorting or
/// cloning all entries on every keystroke.
pub(super) fn ensure_history_lines_cache(sym: &Symbols, st: &mut RuntimeState, cfg: &LumosConfig) {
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

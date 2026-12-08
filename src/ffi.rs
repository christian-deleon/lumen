//! Bash 5+ dynamically loadable builtin (`enable -f`) and GNU Readline hooks.
//!
//! All Bash and Readline symbols are resolved at runtime via `dlsym(RTLD_DEFAULT, ...)` so one
//! shared object works across distros that link `libreadline.so` dynamically (Arch, Homebrew) and
//! distros that bundle Readline statically inside `/bin/bash` (Debian, Ubuntu, Amazon Linux 2023).

#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::config::{LumenConfig, apply_env_overrides, default_config_path, load_config_file};
use crate::edit::{find_alias_tip, toggle_sudo};
use crate::expand::{expand_line, preview_alias_expand};
use crate::highlight::{HighlightEnv, LsColors, highlight_line};
use crate::history::dedup_history_file;
use crate::render::{FrameParams, compose_frame, prompt_last_line_cols};
use crate::stats::{StatsStore, default_stats_path, now_epoch};
use crate::suggest::{PrefixSearch, SuggestContext, next_suggestion_word, suggest_ghost};
use crate::tree::{
    MAX_FANOUT_FOR_DEEP_CRAWL, TreeQuery, cache_file_path, deserialize_tree_cache,
    extract_picked_command, format_fzf_line, format_fzf_lines, merge_tree_entries,
    parse_help_subcommands, parse_tree_line, scope_tree_query, serialize_tree_cache,
    walk_command_tree_batched,
};

const BUILTIN_ENABLED: c_int = 0x01;
const EXECUTION_SUCCESS: c_int = 0;
const EXECUTION_FAILURE: c_int = 1;

// Readline state flags that own the prompt/message area; skip overpainting while active.
const RL_STATE_ISEARCH: libc::c_ulong = 0x0000_0080;
const RL_STATE_NSEARCH: libc::c_ulong = 0x0000_0100;
const RL_STATE_SEARCH: libc::c_ulong = 0x0000_0200;
const RL_STATE_NUMERICARG: libc::c_ulong = 0x0000_0400;
const RL_STATE_MOREINPUT: libc::c_ulong = 0x0002_0000;

#[repr(C)]
pub struct WordDesc {
    pub word: *mut c_char,
    pub flags: c_int,
}

#[repr(C)]
pub struct WordList {
    pub next: *mut Self,
    pub word: *mut WordDesc,
}

#[repr(C)]
struct HistEntry {
    line: *const c_char,
    timestamp: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct AliasEntry {
    name: *const c_char,
    value: *const c_char,
    flags: c_char,
}

type BuiltinFn = unsafe extern "C" fn(*mut WordList) -> c_int;
type VoidFn = unsafe extern "C" fn();
type VIntFn = unsafe extern "C" fn(c_int);
type RlCommandFn = unsafe extern "C" fn(c_int, c_int) -> c_int;
type DisplayMatchesFn = unsafe extern "C" fn(*mut *mut c_char, c_int, c_int);

#[repr(C)]
pub struct BashBuiltin {
    pub name: *const c_char,
    pub function: BuiltinFn,
    pub flags: c_int,
    pub long_doc: *const *const c_char,
    pub short_doc: *const c_char,
    pub handle: *const c_char,
}

unsafe impl Sync for BashBuiltin {}

#[repr(C)]
struct NullTermDocs([*const c_char; 5]);
unsafe impl Sync for NullTermDocs {}

static LONG_DOC: NullTermDocs = NullTermDocs([
    c"Attach native ghost autosuggestions, syntax highlighting, prefix history".as_ptr(),
    c"search, and fzf Tab completion to GNU Readline.".as_ptr(),
    c"".as_ptr(),
    c"Subcommands: init | reload | status | dedup-history [PATH]".as_ptr(),
    ptr::null(),
]);

#[unsafe(no_mangle)]
pub static mut lumen_struct: BashBuiltin = BashBuiltin {
    name: c"lumen".as_ptr(),
    function: lumen_builtin,
    flags: BUILTIN_ENABLED,
    long_doc: LONG_DOC.0.as_ptr(),
    short_doc: c"lumen [init | reload | status | dedup-history [PATH]]".as_ptr(),
    handle: ptr::null(),
};

struct Symbols {
    rl_redisplay_function: *mut Option<VoidFn>,
    rl_redisplay: VoidFn,
    rl_forced_update_display: unsafe extern "C" fn() -> c_int,
    rl_on_new_line: unsafe extern "C" fn() -> c_int,
    rl_line_buffer: *mut *mut c_char,
    rl_point: *mut c_int,
    rl_end: *mut c_int,
    rl_prompt: *mut *const c_char,
    rl_display_prompt: *mut *const c_char,
    rl_readline_state: *mut libc::c_ulong,
    rl_outstream: *mut *mut libc::FILE,
    rl_screenwidth: *mut c_int,
    rl_insert_text: unsafe extern "C" fn(*const c_char) -> c_int,
    rl_delete_text: unsafe extern "C" fn(c_int, c_int) -> c_int,
    rl_replace_line: unsafe extern "C" fn(*const c_char, c_int),
    rl_bind_keyseq: unsafe extern "C" fn(*const c_char, RlCommandFn) -> c_int,
    rl_forward_char: RlCommandFn,
    rl_forward_word: RlCommandFn,
    rl_end_of_line: RlCommandFn,
    rl_newline: RlCommandFn,
    rl_get_previous_history: RlCommandFn,
    rl_get_next_history: RlCommandFn,
    rl_complete: RlCommandFn,
    rl_last_func: Option<*mut Option<RlCommandFn>>,
    rl_completion_display_matches_hook: *mut Option<DisplayMatchesFn>,
    rl_display_match_list: DisplayMatchesFn,
    rl_filename_completion_desired: *mut c_int,
    rl_deprep_term_function: *mut Option<VoidFn>,
    rl_deprep_terminal: VoidFn,
    rl_prep_term_function: *mut Option<VIntFn>,
    rl_prep_terminal: VIntFn,
    history_list: unsafe extern "C" fn() -> *const *const HistEntry,
    bash_readline_initialized: *mut c_int,
    initialize_readline: VoidFn,
    find_shell_builtin: unsafe extern "C" fn(*const c_char) -> *const c_void,
    find_function: unsafe extern "C" fn(*const c_char) -> *const c_void,
    find_alias: unsafe extern "C" fn(*const c_char) -> *const AliasEntry,
    all_aliases: Option<unsafe extern "C" fn() -> *mut *const AliasEntry>,
    get_string_value: unsafe extern "C" fn(*const c_char) -> *const c_char,
}

unsafe impl Send for Symbols {}
unsafe impl Sync for Symbols {}

const BASH_BUILTINS: &[&str] = &[
    "alias", "bg", "bind", "builtin", "cd", "command", "compgen", "complete", "declare", "dirs",
    "disown", "echo", "enable", "eval", "exec", "exit", "export", "fg", "hash", "help", "history",
    "jobs", "kill", "local", "popd", "printf", "pushd", "pwd", "read", "readonly", "return", "set",
    "shopt", "source", "trap", "type", "ulimit", "umask", "unalias", "unset", "wait",
];

#[allow(clippy::struct_excessive_bools)]
struct RuntimeState {
    attached: bool,
    suppress_ghost: bool,
    last_ghost: String,
    last_had_display_ghost: bool,
    prefix_search: PrefixSearch,
    cached_path_raw: String,
    cached_path_at: Option<Instant>,
    path_bins: HashSet<String>,
    all_commands: HashSet<String>,
    aliases_map: HashMap<String, String>,
    cached_ls_raw: String,
    ls_colors: LsColors,
    stats: StatsStore,
    stats_path: Option<PathBuf>,
    stats_seeded: bool,
    config: LumenConfig,
    config_path: Option<PathBuf>,
    config_mtime: Option<SystemTime>,
    last_expanded_prefix: Option<String>,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            attached: false,
            suppress_ghost: false,
            last_ghost: String::new(),
            last_had_display_ghost: false,
            prefix_search: PrefixSearch::new(),
            cached_path_raw: String::new(),
            cached_path_at: None,
            path_bins: HashSet::new(),
            all_commands: HashSet::new(),
            aliases_map: HashMap::new(),
            cached_ls_raw: String::new(),
            ls_colors: LsColors::default(),
            stats: StatsStore::new(),
            stats_path: None,
            stats_seeded: false,
            config: LumenConfig::default(),
            config_path: None,
            config_mtime: None,
            last_expanded_prefix: None,
        }
    }
}

static SYMBOLS: OnceLock<Option<Symbols>> = OnceLock::new();
static STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();

fn state() -> &'static Mutex<RuntimeState> {
    STATE.get_or_init(|| Mutex::new(RuntimeState::default()))
}

fn symbols() -> Option<&'static Symbols> {
    SYMBOLS
        .get_or_init(|| unsafe { resolve_symbols() })
        .as_ref()
}

unsafe fn lookup(name: &CStr) -> Option<*mut c_void> {
    let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!ptr.is_null()).then_some(ptr)
}

unsafe fn resolve_symbols() -> Option<Symbols> {
    macro_rules! sym_ptr {
        ($cstr:literal, $ty:ty) => {
            unsafe { lookup($cstr)?.cast::<$ty>() }
        };
    }
    macro_rules! sym_fn {
        ($cstr:literal, $ty:ty) => {
            unsafe { std::mem::transmute::<*mut c_void, $ty>(lookup($cstr)?) }
        };
    }

    let all_aliases = unsafe {
        lookup(c"all_aliases").map(|p| {
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> *mut *const AliasEntry>(p)
        })
    };
    let rl_last_func =
        unsafe { lookup(c"rl_last_func").map(<*mut c_void>::cast::<Option<RlCommandFn>>) };

    Some(Symbols {
        rl_redisplay_function: sym_ptr!(c"rl_redisplay_function", Option<VoidFn>),
        rl_redisplay: sym_fn!(c"rl_redisplay", VoidFn),
        rl_forced_update_display: sym_fn!(
            c"rl_forced_update_display",
            unsafe extern "C" fn() -> c_int
        ),
        rl_on_new_line: sym_fn!(c"rl_on_new_line", unsafe extern "C" fn() -> c_int),
        rl_line_buffer: sym_ptr!(c"rl_line_buffer", *mut c_char),
        rl_point: sym_ptr!(c"rl_point", c_int),
        rl_end: sym_ptr!(c"rl_end", c_int),
        rl_prompt: sym_ptr!(c"rl_prompt", *const c_char),
        rl_display_prompt: sym_ptr!(c"rl_display_prompt", *const c_char),
        rl_readline_state: sym_ptr!(c"rl_readline_state", libc::c_ulong),
        rl_outstream: sym_ptr!(c"rl_outstream", *mut libc::FILE),
        rl_screenwidth: sym_ptr!(c"_rl_screenwidth", c_int),
        rl_insert_text: sym_fn!(
            c"rl_insert_text",
            unsafe extern "C" fn(*const c_char) -> c_int
        ),
        rl_delete_text: sym_fn!(
            c"rl_delete_text",
            unsafe extern "C" fn(c_int, c_int) -> c_int
        ),
        rl_replace_line: sym_fn!(
            c"rl_replace_line",
            unsafe extern "C" fn(*const c_char, c_int)
        ),
        rl_bind_keyseq: sym_fn!(
            c"rl_bind_keyseq",
            unsafe extern "C" fn(*const c_char, RlCommandFn) -> c_int
        ),
        rl_forward_char: sym_fn!(c"rl_forward_char", RlCommandFn),
        rl_forward_word: sym_fn!(c"rl_forward_word", RlCommandFn),
        rl_end_of_line: sym_fn!(c"rl_end_of_line", RlCommandFn),
        rl_newline: sym_fn!(c"rl_newline", RlCommandFn),
        rl_get_previous_history: sym_fn!(c"rl_get_previous_history", RlCommandFn),
        rl_get_next_history: sym_fn!(c"rl_get_next_history", RlCommandFn),
        rl_complete: sym_fn!(c"rl_complete", RlCommandFn),
        rl_last_func,
        rl_completion_display_matches_hook: sym_ptr!(
            c"rl_completion_display_matches_hook",
            Option<DisplayMatchesFn>
        ),
        rl_display_match_list: sym_fn!(c"rl_display_match_list", DisplayMatchesFn),
        rl_filename_completion_desired: sym_ptr!(c"rl_filename_completion_desired", c_int),
        rl_deprep_term_function: sym_ptr!(c"rl_deprep_term_function", Option<VoidFn>),
        rl_deprep_terminal: sym_fn!(c"rl_deprep_terminal", VoidFn),
        rl_prep_term_function: sym_ptr!(c"rl_prep_term_function", Option<VIntFn>),
        rl_prep_terminal: sym_fn!(c"rl_prep_terminal", VIntFn),
        history_list: sym_fn!(
            c"history_list",
            unsafe extern "C" fn() -> *const *const HistEntry
        ),
        bash_readline_initialized: sym_ptr!(c"bash_readline_initialized", c_int),
        initialize_readline: sym_fn!(c"initialize_readline", VoidFn),
        find_shell_builtin: sym_fn!(
            c"find_shell_builtin",
            unsafe extern "C" fn(*const c_char) -> *const c_void
        ),
        find_function: sym_fn!(
            c"find_function",
            unsafe extern "C" fn(*const c_char) -> *const c_void
        ),
        find_alias: sym_fn!(
            c"find_alias",
            unsafe extern "C" fn(*const c_char) -> *const AliasEntry
        ),
        all_aliases,
        get_string_value: sym_fn!(
            c"get_string_value",
            unsafe extern "C" fn(*const c_char) -> *const c_char
        ),
    })
}

/// Entry point invoked by Bash when `lumen` runs after `enable -f`.
///
/// # Safety
///
/// `list` must be either null or a valid Bash `WORD_LIST` linked list for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_builtin(list: *mut WordList) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe { run_builtin(list) })).unwrap_or(EXECUTION_FAILURE)
}

unsafe fn run_builtin(mut list: *mut WordList) -> c_int {
    let mut args = Vec::new();
    while !list.is_null() {
        let desc = unsafe { (*list).word };
        if !desc.is_null() && unsafe { !(*desc).word.is_null() } {
            let s = unsafe { CStr::from_ptr((*desc).word) }
                .to_string_lossy()
                .into_owned();
            args.push(s);
        }
        list = unsafe { (*list).next };
    }

    match args.first().map(String::as_str) {
        None | Some("init") => cmd_init(),
        Some("reload") => cmd_reload(),
        Some("status") => cmd_status(),
        Some("dedup-history") => cmd_dedup_history(args.get(1).map(String::as_str)),
        Some(other) => {
            eprintln!(
                "lumen: unknown subcommand '{other}' (expected: init, reload, status, dedup-history)"
            );
            EXECUTION_FAILURE
        }
    }
}

fn cmd_init() -> c_int {
    let Some(sym) = symbols() else {
        return EXECUTION_FAILURE;
    };

    let mut st = state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reload_config(&mut st, true);
    let cfg = effective_config(&st);

    unsafe {
        if *sym.bash_readline_initialized == 0 {
            (sym.initialize_readline)();
        }

        *sym.rl_redisplay_function = Some(on_redisplay);
        *sym.rl_completion_display_matches_hook = Some(on_display_matches);

        // Right arrow / Ctrl+F / End accept full ghost suggestion at EOL.
        for seq in [c"\x1b[C", c"\x1bOC", c"\x06"] {
            (sym.rl_bind_keyseq)(seq.as_ptr(), on_forward_or_accept);
        }
        for seq in [c"\x1b[F", c"\x1bOF", c"\x1b[4~"] {
            (sym.rl_bind_keyseq)(seq.as_ptr(), on_end_or_accept);
        }
        // Alt+F / Alt+Right / Ctrl+Right accept one ghost word at EOL.
        for seq in [c"\x1bf", c"\x1b[1;3C", c"\x1b[1;5C"] {
            (sym.rl_bind_keyseq)(seq.as_ptr(), on_forward_word_or_accept);
        }
        // Up / Down prefix-aware history search.
        for seq in [c"\x1b[A", c"\x1bOA"] {
            (sym.rl_bind_keyseq)(seq.as_ptr(), on_history_up);
        }
        for seq in [c"\x1b[B", c"\x1bOB"] {
            (sym.rl_bind_keyseq)(seq.as_ptr(), on_history_down);
        }
        // Alt+S quick sudo toggle; Alt+E in-place alias/dot-path/abbreviation expansion.
        (sym.rl_bind_keyseq)(c"\x1bs".as_ptr(), on_toggle_sudo);
        (sym.rl_bind_keyseq)(c"\x1be".as_ptr(), on_expand_line);
        // Shift+Tab fuzzy-searches the full multi-level subcommand tree for the current command.
        (sym.rl_bind_keyseq)(c"\x1b[Z".as_ptr(), on_subcommand_tree);
        // Ensure Tab uses standard `complete` (not `menu-complete`, which caches cycle state
        // across Tab presses and clobbers fzf's inserted selection on chained Tabs).
        if cfg.features.fzf_tab {
            (sym.rl_bind_keyseq)(c"\t".as_ptr(), sym.rl_complete);
        }
        // Enter runs configured expansions, clears unaccepted ghost text, and prints optional alias tip.
        for seq in [c"\r", c"\n"] {
            (sym.rl_bind_keyseq)(seq.as_ptr(), on_accept_line);
        }
    }

    refresh_caches(sym, &mut st, true);

    let lumen_state_dir = shell_var(c"LUMEN_STATE_DIR");
    let xdg_state_home = shell_var(c"XDG_STATE_HOME");
    let home = shell_var(c"HOME");
    st.stats_path = default_stats_path(
        lumen_state_dir.as_deref(),
        xdg_state_home.as_deref(),
        home.as_deref(),
    );
    if let Some(ref path) = st.stats_path {
        st.stats = StatsStore::load_file(path);
    }
    st.stats_seeded = st.stats.total_entries() > 0;

    st.attached = true;
    EXECUTION_SUCCESS
}

fn cmd_reload() -> c_int {
    let mut st = state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reload_config(&mut st, true);
    EXECUTION_SUCCESS
}

fn cmd_status() -> c_int {
    let (attached, stats_count, cfg, cfg_path) = {
        let mut st = state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reload_config(&mut st, false);
        let path_str = st
            .config_path
            .as_ref()
            .filter(|p| p.exists())
            .map_or_else(|| "default".to_string(), |p| p.display().to_string());
        (
            st.attached,
            st.stats.total_entries(),
            effective_config(&st),
            path_str,
        )
    };
    let sym_ok = symbols().is_some();
    println!(
        "lumen {} (symbols={}, attached={}, config={}, ghost={}, frecency={}, stats={}, highlight={}, fzf_tab={}, subcommand_tree={}, alias_tip={}, alias_expand={}, alias_preview={}, dot_expand={}, abbrs={})",
        env!("CARGO_PKG_VERSION"),
        sym_ok,
        attached,
        cfg_path,
        cfg.features.suggest,
        cfg.features.frecency,
        stats_count,
        cfg.features.highlight,
        cfg.features.fzf_tab,
        cfg.features.subcommand_tree,
        cfg.features.alias_remind,
        cfg.alias_expand.enabled,
        cfg.alias_expand.preview,
        cfg.dot_expand.enabled,
        cfg.abbreviations.len(),
    );
    EXECUTION_SUCCESS
}

fn cmd_dedup_history(explicit_path: Option<&str>) -> c_int {
    let path = explicit_path
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HISTFILE").map(PathBuf::from))
        .or_else(|| shell_var(c"HOME").map(|h| PathBuf::from(h).join(".bash_history")));
    let Some(hist_path) = path else {
        return EXECUTION_SUCCESS;
    };
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();
    let force = explicit_path.is_some();
    match dedup_history_file(&hist_path, &histignore, force) {
        Ok(_) => EXECUTION_SUCCESS,
        Err(_) => EXECUTION_FAILURE,
    }
}

fn shell_var(name: &CStr) -> Option<String> {
    if let Some(sym) = symbols() {
        let ptr = unsafe { (sym.get_string_value)(name.as_ptr()) };
        if !ptr.is_null() {
            return Some(
                unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    name.to_str().ok().and_then(|k| std::env::var(k).ok())
}

fn reload_config(st: &mut RuntimeState, force: bool) {
    let lumen_config = shell_var(c"LUMEN_CONFIG");
    let xdg_config_home = shell_var(c"XDG_CONFIG_HOME");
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
}

fn effective_config(st: &RuntimeState) -> LumenConfig {
    let mut cfg = st.config.clone();
    apply_env_overrides(&mut cfg, |name| {
        CString::new(name).ok().and_then(|cs| shell_var(&cs))
    });
    cfg
}

fn current_effective_config() -> LumenConfig {
    let st = state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    effective_config(&st)
}

fn refresh_caches(sym: &Symbols, st: &mut RuntimeState, force_path: bool) {
    let path_raw = unsafe {
        let p = (sym.get_string_value)(c"PATH".as_ptr());
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    };
    let expired = st
        .cached_path_at
        .is_none_or(|t| t.elapsed() > Duration::from_secs(15));
    if force_path || path_raw != st.cached_path_raw || expired {
        let mut bins = HashSet::with_capacity(2048);
        for dir in std::env::split_paths(&path_raw) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        bins.insert(name.to_string());
                    }
                }
            }
        }
        st.cached_path_raw = path_raw;
        st.cached_path_at = Some(Instant::now());
        st.path_bins = bins;

        let aliases_map = unsafe { collect_aliases_map(sym) };
        let mut all_commands = st.path_bins.clone();
        for &builtin in BASH_BUILTINS {
            all_commands.insert(builtin.to_string());
        }
        for alias_name in aliases_map.keys() {
            all_commands.insert(alias_name.clone());
        }
        st.aliases_map = aliases_map;
        st.all_commands = all_commands;
        reload_config(st, false);
    }

    let ls_raw = unsafe {
        let p = (sym.get_string_value)(c"LS_COLORS".as_ptr());
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    };
    if ls_raw != st.cached_ls_raw {
        st.ls_colors = LsColors::from_env_str(&ls_raw);
        st.cached_ls_raw = ls_raw;
    }
}

struct LiveEnv<'a> {
    sym: &'a Symbols,
    path_bins: &'a HashSet<String>,
    ls_colors: &'a LsColors,
    home: Option<String>,
}

impl HighlightEnv for LiveEnv<'_> {
    fn is_valid_command(&self, word: &str) -> bool {
        if word.is_empty() {
            return false;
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
                return meta.is_file() && (meta.permissions().mode() & 0o111 != 0);
            }
            return false;
        }
        if self.path_bins.contains(word) {
            return true;
        }
        let Ok(cword) = CString::new(word) else {
            return false;
        };
        unsafe {
            !(self.sym.find_shell_builtin)(cword.as_ptr()).is_null()
                || !(self.sym.find_function)(cword.as_ptr()).is_null()
                || !(self.sym.find_alias)(cword.as_ptr()).is_null()
        }
    }

    fn classify_path(&self, word: &str) -> Option<String> {
        self.ls_colors.style_for_fs_path(word, self.home.as_deref())
    }
}

unsafe fn current_buffer(sym: &Symbols) -> Option<(String, usize)> {
    let buf_ptr = unsafe { *sym.rl_line_buffer };
    if buf_ptr.is_null() {
        return None;
    }
    let end = usize::try_from(unsafe { (*sym.rl_end).max(0) }).unwrap_or(0);
    let point = usize::try_from(unsafe { (*sym.rl_point).max(0) })
        .unwrap_or(0)
        .min(end);
    let slice = unsafe { std::slice::from_raw_parts(buf_ptr.cast::<u8>(), end) };
    let line = std::str::from_utf8(slice).ok()?.to_string();
    if !line.is_char_boundary(point) {
        return None;
    }
    Some((line, point))
}

unsafe fn collect_history(sym: &Symbols) -> Vec<String> {
    let list_ptr = unsafe { (sym.history_list)() };
    if list_ptr.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut idx = 0usize;
    loop {
        let entry_ptr = unsafe { *list_ptr.add(idx) };
        if entry_ptr.is_null() {
            break;
        }
        let line_ptr = unsafe { (*entry_ptr).line };
        if !line_ptr.is_null()
            && let Ok(s) = unsafe { CStr::from_ptr(line_ptr) }.to_str()
        {
            out.push(s.to_string());
        }
        idx += 1;
    }
    out
}

#[allow(clippy::too_many_lines)]
unsafe extern "C" fn on_redisplay() {
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return;
        };
        let outstream = *sym.rl_outstream;
        if !outstream.is_null() {
            let _ = libc::fwrite(c"\x1b[?2026h".as_ptr().cast(), 1, 8, outstream);
        }

        (sym.rl_redisplay)();

        let special_mask = RL_STATE_ISEARCH
            | RL_STATE_NSEARCH
            | RL_STATE_SEARCH
            | RL_STATE_NUMERICARG
            | RL_STATE_MOREINPUT;
        let rl_state = *sym.rl_readline_state;
        let prompt_ptr = *sym.rl_prompt;
        let disp_ptr = *sym.rl_display_prompt;
        let custom_prompt = !prompt_ptr.is_null()
            && !disp_ptr.is_null()
            && CStr::from_ptr(prompt_ptr) != CStr::from_ptr(disp_ptr);

        if (rl_state & special_mask) == 0
            && !custom_prompt
            && let Some((line, cursor_byte)) = current_buffer(sym)
        {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            refresh_caches(sym, &mut st, false);

            let cfg = effective_config(&st);
            let want_ghost = !st.suppress_ghost && cfg.features.suggest;
            let want_frecency = cfg.features.frecency;
            let want_hl = cfg.features.highlight;
            let home = shell_var(c"HOME");

            // Display-only alias preview takes precedence when sitting on an exact expandable
            // alias so partial command-name matches (e.g. `k` -> `kmod`) don't hide the preview.
            // It never populates `st.last_ghost`, so RightArrow won't insert it.
            let preview_opt = if !st.suppress_ghost
                && cfg.alias_expand.enabled
                && cfg.alias_expand.preview
                && !line.is_empty()
                && cursor_byte == line.len()
            {
                let live_aliases = collect_aliases_map(sym);
                st.aliases_map = live_aliases;
                preview_alias_expand(&line, &st.aliases_map, &cfg.alias_expand)
            } else {
                None
            };

            let ghost_opt = if preview_opt.is_none()
                && want_ghost
                && !line.is_empty()
                && cursor_byte == line.len()
            {
                let history = collect_history(sym);
                let hist_refs: Vec<&str> = history.iter().map(String::as_str).collect();
                let now = now_epoch();
                if want_frecency && !st.stats_seeded && !hist_refs.is_empty() {
                    st.stats.seed_from_history(&hist_refs, now);
                    st.stats_seeded = true;
                }
                let cwd = std::env::current_dir().ok();
                suggest_ghost(&SuggestContext {
                    line: &line,
                    cursor_byte,
                    history: &hist_refs,
                    stats: want_frecency.then_some(&st.stats),
                    now,
                    commands: &st.all_commands,
                    aliases: &st.aliases_map,
                    cwd: cwd.as_deref(),
                    home: home.as_deref(),
                })
            } else {
                None
            };
            st.last_ghost = ghost_opt.clone().unwrap_or_default();

            let display_ghost = preview_opt.or(ghost_opt);
            let prev_had_ghost = st.last_had_display_ghost;
            st.last_had_display_ghost = display_ghost.is_some();

            let spans = if want_hl {
                let env = LiveEnv {
                    sym,
                    path_bins: &st.path_bins,
                    ls_colors: &st.ls_colors,
                    home,
                };
                highlight_line(&line, Some(cursor_byte), &env)
            } else {
                Vec::new()
            };

            let active_prompt_ptr = if disp_ptr.is_null() {
                prompt_ptr
            } else {
                disp_ptr
            };
            let prompt_text = if active_prompt_ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(active_prompt_ptr)
                    .to_string_lossy()
                    .into_owned()
            };
            let prompt_cols = prompt_last_line_cols(&prompt_text);
            let screen_width = usize::try_from((*sym.rl_screenwidth).max(0)).unwrap_or(80);

            if (!line.is_empty() || display_ghost.is_some() || prev_had_ghost)
                && let Some(frame) = compose_frame(&FrameParams {
                    prompt_cols,
                    screen_width,
                    line: &line,
                    cursor_byte,
                    spans: &spans,
                    ghost: display_ghost.as_deref(),
                })
                && !outstream.is_null()
            {
                let _ = libc::fwrite(frame.as_ptr().cast(), 1, frame.len(), outstream);
            }
        }

        if !outstream.is_null() {
            let _ = libc::fwrite(c"\x1b[?2026l".as_ptr().cast(), 1, 8, outstream);
            let _ = libc::fflush(outstream);
        }
    }));
}

unsafe extern "C" fn on_forward_or_accept(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if try_accept_ghost(sym, false) {
            0
        } else {
            (sym.rl_forward_char)(count, key)
        }
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn on_end_or_accept(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if try_accept_ghost(sym, false) {
            0
        } else {
            (sym.rl_end_of_line)(count, key)
        }
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn on_forward_word_or_accept(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if try_accept_ghost(sym, true) {
            0
        } else {
            (sym.rl_forward_word)(count, key)
        }
    }))
    .unwrap_or(0)
}

unsafe fn try_accept_ghost(sym: &Symbols, word_only: bool) -> bool {
    let Some((line, point)) = (unsafe { current_buffer(sym) }) else {
        return false;
    };
    if line.is_empty() || point != line.len() || !current_effective_config().features.suggest {
        return false;
    }
    let ghost = {
        let mut st = state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.last_ghost.is_empty() {
            return false;
        }
        let chunk = if word_only {
            next_suggestion_word(&st.last_ghost).to_string()
        } else {
            std::mem::take(&mut st.last_ghost)
        };
        st.prefix_search.reset();
        chunk
    };
    if ghost.is_empty() {
        return false;
    }
    let Ok(c_ghost) = CString::new(ghost) else {
        return false;
    };
    unsafe {
        (sym.rl_insert_text)(c_ghost.as_ptr());
    }
    true
}

unsafe extern "C" fn on_history_up(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if !current_effective_config().features.history_search {
            return (sym.rl_get_previous_history)(count, key);
        }
        let Some((line, _)) = current_buffer(sym) else {
            return (sym.rl_get_previous_history)(count, key);
        };
        let history = collect_history(sym);
        let refs: Vec<&str> = history.iter().map(String::as_str).collect();
        let replacement = {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prefix_search.step_up(&line, &refs)
        };
        if let Some(new_line) = replacement
            && let Ok(c_line) = CString::new(new_line.as_str())
        {
            (sym.rl_replace_line)(c_line.as_ptr(), 0);
            *sym.rl_point = *sym.rl_end;
        }
        0
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn on_history_down(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if !current_effective_config().features.history_search {
            return (sym.rl_get_next_history)(count, key);
        }
        let Some((line, _)) = current_buffer(sym) else {
            return (sym.rl_get_next_history)(count, key);
        };
        let replacement = {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prefix_search.step_down(&line)
        };
        if let Some(new_line) = replacement {
            if let Ok(c_line) = CString::new(new_line.as_str()) {
                (sym.rl_replace_line)(c_line.as_ptr(), 0);
                *sym.rl_point = *sym.rl_end;
            }
            0
        } else {
            (sym.rl_get_next_history)(count, key)
        }
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn on_toggle_sudo(_count: c_int, _key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if !current_effective_config().features.sudo_toggle {
            return 0;
        }
        let Some((line, point)) = current_buffer(sym) else {
            return 0;
        };
        let (updated, new_point) = toggle_sudo(&line, point);
        if let Ok(c_updated) = CString::new(updated) {
            (sym.rl_replace_line)(c_updated.as_ptr(), 0);
            *sym.rl_point = c_int::try_from(new_point).unwrap_or(*sym.rl_end);
        }
        0
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn on_expand_line(_count: c_int, _key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let Some((line, _)) = current_buffer(sym) else {
            return 0;
        };
        let cfg = current_effective_config();
        let live_aliases = collect_aliases_map(sym);
        let expanded = expand_line(&line, &live_aliases, &cfg);
        if expanded.changed
            && let Ok(c_expanded) = CString::new(expanded.line.as_str())
        {
            (sym.rl_replace_line)(c_expanded.as_ptr(), 0);
            *sym.rl_point = *sym.rl_end;
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.last_ghost.clear();
            st.prefix_search.reset();
            if expanded.expanded_alias {
                st.last_expanded_prefix = Some(expanded.line);
            }
        }
        0
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn on_subcommand_tree(_count: c_int, _key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        if !current_effective_config().features.subcommand_tree || !has_fzf() {
            return 0;
        }
        let Some((line, _)) = current_buffer(sym) else {
            return 0;
        };
        let live_aliases = collect_aliases_map(sym);
        let Some(mut query) = parse_tree_line(&line, &live_aliases) else {
            return 0;
        };

        let state_dir = {
            let st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.stats_path
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        };
        let cwd = std::env::current_dir().ok();
        let bin_meta = resolve_binary_meta(&query.resolved_cmd);
        let mut cache_path = state_dir
            .as_deref()
            .map(|dir| cache_file_path(dir, &query.resolved_cmd, &query.alias_args));

        let mut cached_entries = bin_meta.and_then(|(mtime, size)| {
            let path = cache_path.as_ref()?;
            let raw = fs::read_to_string(path).ok()?;
            deserialize_tree_cache(&raw, mtime, size)
        });

        // For wide CLIs whose root tree stopped at depth 1 (e.g. `aws` with ~380 services),
        // typing `aws ec2 ` or `aws ec2 inst` scopes Shift+Tab directly into that service's subcommands.
        if let Some(ref root_entries) = cached_entries
            && root_entries.len() > MAX_FANOUT_FOR_DEEP_CRAWL
            && let Some(scoped) = scope_tree_query(&query, root_entries)
        {
            query = scoped;
            cache_path = state_dir
                .as_deref()
                .map(|dir| cache_file_path(dir, &query.resolved_cmd, &query.alias_args));
            cached_entries = bin_meta.and_then(|(mtime, size)| {
                let path = cache_path.as_ref()?;
                let raw = fs::read_to_string(path).ok()?;
                deserialize_tree_cache(&raw, mtime, size)
            });
        }

        // If the binary isn't on PATH and there are no built-in/local entries, don't flash fzf.
        if bin_meta.is_none()
            && merge_tree_entries(
                Vec::new(),
                &query.resolved_cmd,
                &query.alias_args,
                cwd.as_deref(),
            )
            .is_empty()
        {
            return 0;
        }

        {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.suppress_ghost = true;
        }
        on_redisplay();
        {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.suppress_ghost = false;
        }

        let deprep = (*sym.rl_deprep_term_function).unwrap_or(sym.rl_deprep_terminal);
        deprep();

        let chosen = pick_subcommand_tree(
            &query,
            cached_entries,
            bin_meta,
            cache_path.as_deref(),
            cwd.as_deref(),
        );

        let prep = (*sym.rl_prep_term_function).unwrap_or(sym.rl_prep_terminal);
        prep(1);

        if let Some(choice) = chosen {
            let picked = extract_picked_command(&choice);
            let new_line = format!("{}{} ", query.leading_prefix, picked);
            if let Ok(c_line) = CString::new(new_line.as_str()) {
                (sym.rl_replace_line)(c_line.as_ptr(), 0);
                *sym.rl_point = *sym.rl_end;
                let mut st = state()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.last_ghost.clear();
                st.prefix_search.reset();
            }
        }

        let _ = (sym.rl_on_new_line)();
        let _ = (sym.rl_forced_update_display)();
        0
    }))
    .unwrap_or(0)
}

fn pick_subcommand_tree(
    query: &TreeQuery,
    cached_entries: Option<Vec<crate::tree::TreeEntry>>,
    bin_meta: Option<(u64, u64)>,
    cache_path: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<String> {
    if let Some(cached) = cached_entries {
        let entries = merge_tree_entries(cached, &query.resolved_cmd, &query.alias_args, cwd);
        if entries.is_empty() {
            return None;
        }
        let lines = format_fzf_lines(&query.display_cmd, &entries);
        run_fzf_tree_picker(&query.initial_query, |stdin| {
            for item in &lines {
                if stdin.write_all(item.as_bytes()).is_err() || stdin.write_all(b"\0").is_err() {
                    break;
                }
            }
        })
    } else {
        run_fzf_tree_picker(&query.initial_query, |stdin| {
            stream_and_cache_tree(query, bin_meta, cache_path, cwd, stdin);
        })
    }
}

fn resolve_binary_meta(cmd: &str) -> Option<(u64, u64)> {
    let candidate = if cmd.contains('/') {
        PathBuf::from(cmd)
    } else {
        let path_var = shell_var(c"PATH")?;
        std::env::split_paths(&path_var)
            .map(|dir| dir.join(cmd))
            .find(|p| p.is_file())?
    };
    let meta = fs::metadata(&candidate).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some((mtime, meta.len()))
}

fn stream_and_cache_tree(
    query: &TreeQuery,
    bin_meta: Option<(u64, u64)>,
    cache_path: Option<&Path>,
    cwd: Option<&Path>,
    stdin: &mut impl Write,
) {
    const STREAM_PAD_WIDTH: usize = 36;
    let mut streamed_paths = HashSet::new();
    let mut broken_pipe = false;

    let discovered = if bin_meta.is_some() {
        let mut root_args: Vec<&str> = Vec::with_capacity(1 + query.alias_args.len());
        root_args.push(query.resolved_cmd.as_str());
        for arg in &query.alias_args {
            root_args.push(arg.as_str());
        }
        let deadline = Instant::now() + Duration::from_millis(2500);
        walk_command_tree_batched(
            &root_args,
            3,
            45,
            |batch| run_help_batch_parallel(batch, deadline),
            |entry| {
                streamed_paths.insert(entry.path.clone());
                let line = format_fzf_line(&query.display_cmd, entry, STREAM_PAD_WIDTH);
                if stdin.write_all(line.as_bytes()).is_err() || stdin.write_all(b"\0").is_err() {
                    broken_pipe = true;
                    return false;
                }
                let _ = stdin.flush();
                true
            },
        )
    } else {
        Vec::new()
    };

    if !broken_pipe {
        let fallback = merge_tree_entries(Vec::new(), &query.resolved_cmd, &query.alias_args, cwd);
        for entry in fallback {
            if streamed_paths.insert(entry.path.clone()) {
                let line = format_fzf_line(&query.display_cmd, &entry, STREAM_PAD_WIDTH);
                if stdin.write_all(line.as_bytes()).is_err() || stdin.write_all(b"\0").is_err() {
                    break;
                }
            }
        }
        let _ = stdin.flush();
    }

    // Only persist the cache if the walk completed without early user interruption.
    if !broken_pipe
        && let Some((mtime, size)) = bin_meta
        && let Some(path) = cache_path
        && let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_ok()
    {
        let payload = serialize_tree_cache(mtime, size, &discovered);
        let tmp = path.with_extension("tsv.tmp");
        if fs::write(&tmp, payload).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

fn run_help_batch_parallel(batch: &[Vec<String>], deadline: Instant) -> Vec<Option<String>> {
    const MAX_WORKERS: usize = 6;
    if batch.is_empty() || Instant::now() >= deadline {
        return vec![None; batch.len()];
    }
    if batch.len() == 1 {
        let refs: Vec<&str> = batch[0].iter().map(String::as_str).collect();
        return vec![run_help_probe(&refs, deadline)];
    }

    let mut results = Vec::with_capacity(batch.len());
    for chunk in batch.chunks(MAX_WORKERS) {
        if Instant::now() >= deadline {
            results.resize(batch.len(), None);
            break;
        }
        let chunk_out: Vec<Option<String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|args| {
                    scope.spawn(move || {
                        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        run_help_probe(&refs, deadline)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().ok().flatten())
                .collect()
        });
        results.extend(chunk_out);
    }
    results
}

fn run_help_probe(args: &[&str], overall_deadline: Instant) -> Option<String> {
    let first = run_help_once(args, "--help", overall_deadline);
    if let Some(ref text) = first
        && !parse_help_subcommands(text).is_empty()
    {
        return first;
    }
    // Fall back to `<cmd> [sub...] help` for CLIs like `aws` that use a `help` subcommand.
    if first
        .as_deref()
        .is_none_or(|t| t.contains(" help") || args.len() == 1)
    {
        let fallback = run_help_once(args, "help", overall_deadline);
        if fallback
            .as_deref()
            .is_some_and(|t| !parse_help_subcommands(t).is_empty())
        {
            return fallback;
        }
    }
    first
}

fn run_help_once(args: &[&str], help_arg: &str, overall_deadline: Instant) -> Option<String> {
    let (cmd, rest) = args.split_first()?;
    let mut child = Command::new(cmd)
        .args(rest)
        .arg(help_arg)
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("PAGER", "cat")
        .env("AWS_PAGER", "")
        .env("MANPAGER", "cat")
        .env("GIT_PAGER", "cat")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let per_call_deadline = (Instant::now() + Duration::from_millis(800)).min(overall_deadline);
    let mut stdout_buf = String::new();
    let mut stderr_buf = String::new();

    std::thread::scope(|scope| {
        let out_handle = child.stdout.take().map(|mut s| {
            scope.spawn(move || {
                let mut buf = String::new();
                let _ = s.read_to_string(&mut buf);
                buf
            })
        });
        let err_handle = child.stderr.take().map(|mut s| {
            scope.spawn(move || {
                let mut buf = String::new();
                let _ = s.read_to_string(&mut buf);
                buf
            })
        });

        // Exited, reaped by Bash's SIGCHLD handler (ECHILD), or wait error all exit the loop.
        while let Ok(None) = child.try_wait() {
            if Instant::now() >= per_call_deadline {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        if let Some(h) = out_handle
            && let Ok(s) = h.join()
        {
            stdout_buf = s;
        }
        if let Some(h) = err_handle
            && let Ok(s) = h.join()
        {
            stderr_buf = s;
        }
    });

    if !stdout_buf.trim().is_empty() {
        Some(stdout_buf)
    } else if !stderr_buf.trim().is_empty() {
        Some(stderr_buf)
    } else {
        None
    }
}

fn run_fzf_tree_picker<F>(initial_query: &str, feed: F) -> Option<String>
where
    F: FnOnce(&mut std::process::ChildStdin) + Send,
{
    let tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    let mut cmd = Command::new("fzf");
    cmd.args([
        "--read0",
        "--ansi",
        "--delimiter=\t",
        "--with-nth=1,2",
        "--tiebreak=begin,length,index",
        "--height=~15",
        "--layout=reverse",
        "--cycle",
        "--exit-0",
        "--prompt=❯ ",
    ]);
    if !initial_query.is_empty() {
        cmd.arg(format!("--query={initial_query}"));
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(tty))
        .spawn()
        .ok()?;

    let mut out = String::new();
    std::thread::scope(|scope| {
        if let Some(mut stdin) = child.stdin.take() {
            scope.spawn(move || {
                feed(&mut stdin);
            });
        }
        if let Some(mut stdout) = child.stdout.take() {
            let _ = stdout.read_to_string(&mut out);
        }
    });
    match child.wait() {
        Ok(status) if !status.success() => return None,
        Ok(_) => {}
        Err(err) if err.raw_os_error() == Some(libc::ECHILD) => {}
        Err(_) => return None,
    }
    let picked = out.trim_end_matches(['\r', '\n']);
    (!picked.is_empty()).then(|| picked.to_string())
}

unsafe extern "C" fn on_accept_line(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let cfg = current_effective_config();
        let mut line_opt = current_buffer(sym).map(|(l, _)| l);
        let live_aliases = collect_aliases_map(sym);
        let mut expanded_alias = false;

        if let Some(ref line) = line_opt {
            let expanded = expand_line(line, &live_aliases, &cfg);
            if expanded.changed
                && let Ok(c_expanded) = CString::new(expanded.line.as_str())
            {
                (sym.rl_replace_line)(c_expanded.as_ptr(), 0);
                *sym.rl_point = *sym.rl_end;
                line_opt = Some(expanded.line);
                expanded_alias = expanded.expanded_alias;
            }
        }

        // Repaint once with ghost suppressed so the expanded line renders cleanly with no ghost residue.
        let prev_expanded_prefix = {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.suppress_ghost = true;
            st.last_ghost.clear();
            st.prefix_search.reset();
            st.last_expanded_prefix.take()
        };
        if prev_expanded_prefix
            .as_deref()
            .is_some_and(|p| line_opt.as_deref().is_some_and(|l| l.starts_with(p)))
        {
            expanded_alias = true;
        }
        on_redisplay();
        {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.suppress_ghost = false;
        }

        let tip = if cfg.features.alias_remind
            && !expanded_alias
            && let Some(ref line) = line_opt
        {
            let pairs: Vec<(&str, &str)> = live_aliases
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .collect();
            find_alias_tip(line, &pairs).map(|(n, v)| (n.to_string(), v.to_string()))
        } else {
            None
        };

        let rc = (sym.rl_newline)(count, key);

        if cfg.features.frecency
            && let Some(ref line) = line_opt
            && !line.is_empty()
        {
            let now = now_epoch();
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.stats.record(line, now);
            st.stats_seeded = true;
            if let Some(path) = st.stats_path.clone() {
                let _ = st.stats.flush_to_file(&path, now);
            }
        }

        if let Some((alias_name, alias_val)) = tip {
            let outstream = *sym.rl_outstream;
            let msg = format!("\x1b[38;5;242m💡 alias: {alias_name}='{alias_val}'\x1b[0m\r\n");
            if !outstream.is_null() {
                let _ = libc::fwrite(msg.as_ptr().cast(), 1, msg.len(), outstream);
                let _ = libc::fflush(outstream);
            }
        }
        rc
    }))
    .unwrap_or(0)
}

unsafe fn collect_aliases_map(sym: &Symbols) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(all_fn) = sym.all_aliases else {
        return map;
    };
    let arr = unsafe { all_fn() };
    if arr.is_null() {
        return map;
    }
    let mut i = 0usize;
    loop {
        let entry = unsafe { *arr.add(i) };
        if entry.is_null() {
            break;
        }
        let name_ptr = unsafe { (*entry).name };
        let val_ptr = unsafe { (*entry).value };
        if !name_ptr.is_null() && !val_ptr.is_null() {
            let name = unsafe { CStr::from_ptr(name_ptr) }
                .to_string_lossy()
                .into_owned();
            let val = unsafe { CStr::from_ptr(val_ptr) }
                .to_string_lossy()
                .into_owned();
            map.insert(name, val);
        }
        i += 1;
    }
    unsafe {
        libc::free(arr.cast());
    }
    map
}

unsafe extern "C" fn on_display_matches(
    matches: *mut *mut c_char,
    num_matches: c_int,
    max_length: c_int,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return;
        };
        if num_matches < 2
            || matches.is_null()
            || !current_effective_config().features.fzf_tab
            || !has_fzf()
        {
            (sym.rl_display_match_list)(matches, num_matches, max_length);
            let _ = (sym.rl_forced_update_display)();
            return;
        }

        let common = ptr_to_str(*matches).unwrap_or_default();
        let total = usize::try_from(num_matches).unwrap_or(0);
        let mut candidates = Vec::with_capacity(total);
        let mut seen = HashSet::with_capacity(total);
        for idx in 1..=total {
            if let Some(item) = ptr_to_str(*matches.add(idx))
                && !item.is_empty()
                && seen.insert(item.clone())
            {
                candidates.push(item);
            }
        }
        if candidates.is_empty() {
            return;
        }

        // Wipe ghost suffix and restore cooked terminal state before fzf opens /dev/tty.
        {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.suppress_ghost = true;
        }
        on_redisplay();
        {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.suppress_ghost = false;
        }

        let deprep = (*sym.rl_deprep_term_function).unwrap_or(sym.rl_deprep_terminal);
        deprep();

        let chosen = run_fzf_picker(&candidates);

        let prep = (*sym.rl_prep_term_function).unwrap_or(sym.rl_prep_terminal);
        prep(1);

        if let Some(choice) = chosen {
            apply_completion_choice(sym, &common, &choice);
        }
        if let Some(last_func) = sym.rl_last_func {
            *last_func = None;
        }

        let _ = (sym.rl_on_new_line)();
        let _ = (sym.rl_forced_update_display)();
    }));
}

unsafe fn ptr_to_str(p: *mut c_char) -> Option<String> {
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

fn has_fzf() -> bool {
    state().lock().is_ok_and(|s| s.path_bins.contains("fzf"))
}

fn run_fzf_picker(candidates: &[String]) -> Option<String> {
    let tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    let mut child = Command::new("fzf")
        .args([
            "--read0",
            "--height=~12",
            "--layout=reverse",
            "--cycle",
            "--no-sort",
            "--select-1",
            "--exit-0",
            "--prompt=❯ ",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(tty))
        .spawn()
        .ok()?;

    let mut out = String::new();
    std::thread::scope(|scope| {
        if let Some(mut stdin) = child.stdin.take() {
            scope.spawn(move || {
                for item in candidates {
                    if stdin.write_all(item.as_bytes()).is_err() || stdin.write_all(b"\0").is_err()
                    {
                        break;
                    }
                }
            });
        }
        if let Some(mut stdout) = child.stdout.take() {
            let _ = stdout.read_to_string(&mut out);
        }
    });
    match child.wait() {
        Ok(status) if !status.success() => return None,
        Ok(_) => {}
        // Bash's SIGCHLD handler can reap fzf before waitpid runs (ECHILD).
        // fzf only writes to stdout on acceptance (empty on Esc / Ctrl+C).
        Err(err) if err.raw_os_error() == Some(libc::ECHILD) => {}
        Err(_) => return None,
    }
    let picked = out.trim_end_matches(['\r', '\n']);
    (!picked.is_empty()).then(|| picked.to_string())
}

unsafe fn apply_completion_choice(sym: &Symbols, common: &str, choice: &str) {
    let is_filename = unsafe { *sym.rl_filename_completion_desired != 0 };
    let in_quote =
        unsafe { current_buffer(sym) }.is_some_and(|(line, pt)| is_inside_open_quote(&line[..pt]));

    let mut suffix = if let Some(rest) = choice.strip_prefix(common) {
        rest.to_string()
    } else {
        if let Some((line, pt)) = unsafe { current_buffer(sym) }
            && pt >= common.len()
            && line[pt - common.len()..pt].eq_ignore_ascii_case(common)
        {
            let start = c_int::try_from(pt - common.len()).unwrap_or(0);
            let end = c_int::try_from(pt).unwrap_or(0);
            unsafe {
                (sym.rl_delete_text)(start, end);
                *sym.rl_point = start;
            }
        }
        choice.to_string()
    };

    if is_filename && !in_quote {
        suffix = escape_filename_chars(&suffix);
    }

    if is_filename && Path::new(choice).is_dir() {
        if !choice.ends_with('/') {
            suffix.push('/');
        }
    } else if !in_quote && !choice.ends_with('/') && !choice.ends_with('=') {
        suffix.push(' ');
    }

    if let Ok(c_text) = CString::new(suffix) {
        unsafe {
            (sym.rl_insert_text)(c_text.as_ptr());
        }
    }
}

fn is_inside_open_quote(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            None => match b {
                b'\\' => i += 1,
                b'\'' | b'"' => quote = Some(b),
                _ => {}
            },
            Some(b'\'') => {
                if b == b'\'' {
                    quote = None;
                }
            }
            Some(_) => match b {
                b'\\' => i += 1,
                b'"' => quote = None,
                _ => {}
            },
        }
        i += 1;
    }
    quote.is_some()
}

fn escape_filename_chars(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if matches!(
            ch,
            ' ' | '\t' | '(' | ')' | '[' | ']' | '&' | ';' | '\'' | '"'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

//! Bash 5+ dynamically loadable builtin (`enable -f`) and GNU Readline hooks.
//!
//! All Bash and Readline symbols are resolved at runtime via `dlsym(RTLD_DEFAULT, ...)` so one
//! shared object works across distros that link `libreadline.so` dynamically (Arch, Homebrew) and
//! distros that bundle Readline statically inside `/bin/bash` (Debian, Ubuntu, Amazon Linux 2023).

#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::config::{
    ColorsConfig, LumenConfig, apply_env_overrides, default_config_path, load_config_file,
};
use crate::edit::{find_alias_tip, toggle_sudo};
use crate::expand::{expand_line, preview_alias_expand};
use crate::highlight::{CommandKind, HighlightEnv, LsColors, highlight_line};
use crate::history::{
    HistoryStore, contains_secret, dedup_history_file, default_history_path,
    delete_history_entry_file, should_ignore_history_line, trim_trailing_unescaped_whitespace,
};
use crate::picker::{
    ItemSource, PickerAction, PickerItem, PickerState, parse_key, render_picker_frame,
};
use crate::render::{FrameParams, compose_frame, prompt_last_line_cols};
use crate::stats::{StatsStore, default_stats_path, now_epoch, resolve_scope, scope_label};
use crate::subcommands::{
    builtin_command_paths, builtin_nested_subcommands, builtin_subcommands,
    dynamic_local_subcommands,
};
use crate::suggest::{
    FuzzySuggestContext, PrefixSearch, SuggestContext, next_suggestion_word, suggest_fuzzy,
    suggest_ghost,
};
use crate::tree::{
    MAX_FANOUT_FOR_DEEP_CRAWL, TreeEntry, TreeQuery, cache_file_path, deserialize_tree_cache,
    load_all_cached_tree_commands, merge_tree_entries, parse_help_subcommands, parse_tree_line,
    scope_tree_query, serialize_tree_cache, walk_command_tree_batched,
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
    c"Attach native ghost autosuggestions, inline fuzzy suggestions, syntax".as_ptr(),
    c"highlighting, and native fuzzy pickers (Ctrl+R, Tab, Shift+Tab) to Readline.".as_ptr(),
    c"".as_ptr(),
    c"Subcommands: init | reload | status | import-history [PATH] | dedup-history [PATH]".as_ptr(),
    ptr::null(),
]);

#[unsafe(no_mangle)]
pub static mut lumen_struct: BashBuiltin = BashBuiltin {
    name: c"lumen".as_ptr(),
    function: lumen_builtin,
    flags: BUILTIN_ENABLED,
    long_doc: LONG_DOC.0.as_ptr(),
    short_doc: c"lumen [init | reload | status | import-history [PATH] | dedup-history [PATH]]"
        .as_ptr(),
    handle: ptr::null(),
};

struct Symbols {
    rl_redisplay_function: *mut Option<VoidFn>,
    rl_redisplay: VoidFn,
    rl_forced_update_display: unsafe extern "C" fn() -> c_int,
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
    rl_reverse_search_history: Option<RlCommandFn>,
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
    remove_history: Option<unsafe extern "C" fn(c_int) -> *mut HistEntry>,
    free_history_entry: Option<unsafe extern "C" fn(*mut HistEntry) -> *mut c_void>,
    bash_readline_initialized: *mut c_int,
    initialize_readline: VoidFn,
    find_shell_builtin: unsafe extern "C" fn(*const c_char) -> *const c_void,
    find_function: unsafe extern "C" fn(*const c_char) -> *const c_void,
    find_alias: unsafe extern "C" fn(*const c_char) -> *const AliasEntry,
    all_aliases: Option<unsafe extern "C" fn() -> *mut *const AliasEntry>,
    get_string_value: unsafe extern "C" fn(*const c_char) -> *const c_char,
    last_command_exit_value: Option<*mut c_int>,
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
    fuzzy_query: String,
    fuzzy_matches: Vec<String>,
    fuzzy_index: usize,
    last_had_display_ghost: bool,
    prefix_search: PrefixSearch,
    cached_path_raw: String,
    cached_path_at: Option<Instant>,
    path_bins: HashSet<String>,
    all_commands: HashSet<String>,
    aliases_map: HashMap<String, String>,
    catalog_cache: Vec<(String, String)>,
    catalog_paths: Vec<String>,
    cached_ls_raw: String,
    ls_colors: LsColors,
    stats: StatsStore,
    stats_path: Option<PathBuf>,
    stats_seeded: bool,
    history: HistoryStore,
    history_path: Option<PathBuf>,
    last_submitted_cmd: Option<String>,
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
            fuzzy_query: String::new(),
            fuzzy_matches: Vec::new(),
            fuzzy_index: 0,
            last_had_display_ghost: false,
            prefix_search: PrefixSearch::new(),
            cached_path_raw: String::new(),
            cached_path_at: None,
            path_bins: HashSet::new(),
            all_commands: HashSet::new(),
            aliases_map: HashMap::new(),
            catalog_cache: Vec::new(),
            catalog_paths: Vec::new(),
            cached_ls_raw: String::new(),
            ls_colors: LsColors::default(),
            stats: StatsStore::new(),
            stats_path: None,
            stats_seeded: false,
            history: HistoryStore::new(),
            history_path: None,
            last_submitted_cmd: None,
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

#[allow(clippy::too_many_lines)]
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
    let rl_reverse_search_history = unsafe {
        lookup(c"rl_reverse_search_history")
            .map(|p| std::mem::transmute::<*mut c_void, RlCommandFn>(p))
    };
    let remove_history = unsafe {
        lookup(c"remove_history").map(|p| {
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(c_int) -> *mut HistEntry>(p)
        })
    };
    let free_history_entry = unsafe {
        lookup(c"free_history_entry").map(|p| {
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut HistEntry) -> *mut c_void>(
                p,
            )
        })
    };
    let last_command_exit_value =
        unsafe { lookup(c"last_command_exit_value").map(<*mut c_void>::cast::<c_int>) };

    Some(Symbols {
        rl_redisplay_function: sym_ptr!(c"rl_redisplay_function", Option<VoidFn>),
        rl_redisplay: sym_fn!(c"rl_redisplay", VoidFn),
        rl_forced_update_display: sym_fn!(
            c"rl_forced_update_display",
            unsafe extern "C" fn() -> c_int
        ),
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
        rl_reverse_search_history,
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
        remove_history,
        free_history_entry,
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
        last_command_exit_value,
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
        Some("import-history") => cmd_import_history(args.get(1).map(String::as_str)),
        Some("dedup-history") => cmd_dedup_history(args.get(1).map(String::as_str)),
        Some(other) => {
            eprintln!(
                "lumen: unknown subcommand '{other}' (expected: init, reload, status, import-history, dedup-history)"
            );
            EXECUTION_FAILURE
        }
    }
}

#[allow(clippy::too_many_lines)]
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
        // Alt+N / Alt+P cycle inline fuzzy replacement suggestions.
        (sym.rl_bind_keyseq)(c"\x1bn".as_ptr(), on_fuzzy_next);
        (sym.rl_bind_keyseq)(c"\x1bp".as_ptr(), on_fuzzy_prev);
        // Ctrl+R opens Lumen's native inline fuzzy history & catalog picker.
        if cfg.features.history_picker {
            (sym.rl_bind_keyseq)(c"\x12".as_ptr(), on_history_picker);
        }
        // Shift+Tab fuzzy-searches the full multi-level subcommand tree for the current command.
        (sym.rl_bind_keyseq)(c"\x1b[Z".as_ptr(), on_subcommand_tree);
        // Ensure Tab uses standard `complete` (not `menu-complete`, which caches cycle state
        // across Tab presses and clobbers the picker's inserted selection on chained Tabs).
        if cfg.features.tab_picker {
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

    st.history_path = default_history_path(
        lumen_state_dir.as_deref(),
        xdg_state_home.as_deref(),
        home.as_deref(),
    );
    let histfile_path = shell_var(c"HISTFILE").map(PathBuf::from).or_else(|| {
        home.as_deref()
            .map(|h| PathBuf::from(h).join(".bash_history"))
    });
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();

    if cfg.history.enabled
        && let Some(hpath) = st.history_path.clone()
    {
        if hpath.exists() {
            st.history = HistoryStore::load_or_init(&hpath);
        } else {
            let mut imported = HistoryStore::new();
            if let Some(ref hf) = histfile_path
                && let Ok(bytes) = fs::read(hf)
            {
                let raw = String::from_utf8_lossy(&bytes);
                imported.import_bash_history(&raw, &st.aliases_map, &cfg, &histignore);
            }
            // Fold in any in-memory Readline history (e.g. loaded via `history -r`).
            let mem_hist = unsafe { collect_history_with_timestamps(sym) };
            if !mem_hist.is_empty() {
                let mut buf = String::new();
                for (line, ts_opt) in mem_hist {
                    if let Some(ts) = ts_opt {
                        let _ = writeln!(buf, "#{ts}");
                    }
                    buf.push_str(&line);
                    buf.push('\n');
                }
                imported.import_bash_history(&buf, &st.aliases_map, &cfg, &histignore);
            }
            let _ = imported.compact_to_file(&hpath, cfg.history.max_entries);
            st.history = imported;
        }
        if cfg.history.expand_historical {
            let aliases_snapshot = st.aliases_map.clone();
            let _ = st.history.expand_all(Some(&hpath), &aliases_snapshot, &cfg);
        }
    }

    if cfg.history.dedup_bash_histfile
        && let Some(ref hf) = histfile_path
    {
        let _ = dedup_history_file(hf, &histignore, false);
    }

    st.attached = true;
    EXECUTION_SUCCESS
}

fn cmd_reload() -> c_int {
    let mut st = state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reload_config(&mut st, true);
    let cfg = effective_config(&st);
    if cfg.history.enabled
        && cfg.history.expand_historical
        && let Some(hpath) = st.history_path.clone()
    {
        let aliases_snapshot = st.aliases_map.clone();
        let _ = st.history.sync_from_disk(&hpath);
        let _ = st.history.expand_all(Some(&hpath), &aliases_snapshot, &cfg);
    }
    EXECUTION_SUCCESS
}

fn cmd_status() -> c_int {
    let (attached, stats_count, history_count, cfg, cfg_path) = {
        let mut st = state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reload_config(&mut st, false);
        let cfg = effective_config(&st);
        if cfg.history.enabled
            && let Some(hpath) = st.history_path.clone()
        {
            let _ = st.history.sync_from_disk(&hpath);
        }
        let path_str = st
            .config_path
            .as_ref()
            .filter(|p| p.exists())
            .map_or_else(|| "default".to_string(), |p| p.display().to_string());
        (
            st.attached,
            st.stats.total_entries(),
            st.history.len(),
            cfg,
            path_str,
        )
    };
    let sym_ok = symbols().is_some();
    println!(
        "lumen {} (symbols={}, attached={}, config={}, ghost={}, fuzzy={}, history_picker={}, history={}, frecency={}, stats={}, highlight={}, tab_picker={}, subcommand_tree={}, alias_tip={}, alias_expand={}, alias_preview={}, dot_expand={}, abbrs={})",
        env!("CARGO_PKG_VERSION"),
        sym_ok,
        attached,
        cfg_path,
        cfg.features.suggest,
        cfg.features.fuzzy_suggest,
        cfg.features.history_picker,
        history_count,
        cfg.features.frecency,
        stats_count,
        cfg.features.highlight,
        cfg.features.tab_picker,
        cfg.features.subcommand_tree,
        cfg.features.alias_remind,
        cfg.alias_expand.enabled,
        cfg.alias_expand.preview,
        cfg.dot_expand.enabled,
        cfg.abbreviations.len(),
    );
    EXECUTION_SUCCESS
}

fn cmd_import_history(explicit_path: Option<&str>) -> c_int {
    let Some(sym) = symbols() else {
        return EXECUTION_FAILURE;
    };
    let home = shell_var(c"HOME");
    let source_path = explicit_path
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HISTFILE").map(PathBuf::from))
        .or_else(|| {
            home.as_deref()
                .map(|h| PathBuf::from(h).join(".bash_history"))
        });
    let Some(src) = source_path else {
        eprintln!("lumen: could not resolve source history path");
        return EXECUTION_FAILURE;
    };
    let Ok(bytes) = fs::read(&src) else {
        eprintln!("lumen: could not read {}", src.display());
        return EXECUTION_FAILURE;
    };
    let raw = String::from_utf8_lossy(&bytes);
    let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();
    let live_aliases = unsafe { collect_aliases_map(sym) };

    let (added, total) = {
        let mut st = state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reload_config(&mut st, false);
        let cfg = effective_config(&st);
        if st.history_path.is_none() {
            let lumen_state_dir = shell_var(c"LUMEN_STATE_DIR");
            let xdg_state_home = shell_var(c"XDG_STATE_HOME");
            st.history_path = default_history_path(
                lumen_state_dir.as_deref(),
                xdg_state_home.as_deref(),
                home.as_deref(),
            );
        }
        let Some(hpath) = st.history_path.clone() else {
            eprintln!("lumen: could not resolve Lumen history store path");
            return EXECUTION_FAILURE;
        };
        let _ = st.history.sync_from_disk(&hpath);
        let added = st
            .history
            .import_bash_history(&raw, &live_aliases, &cfg, &histignore);
        if cfg.history.expand_historical {
            let _ = st.history.expand_all(None, &live_aliases, &cfg);
        }
        if let Err(err) = st.history.compact_to_file(&hpath, cfg.history.max_entries) {
            eprintln!("lumen: failed to write {}: {err}", hpath.display());
            return EXECUTION_FAILURE;
        }
        (added, st.history.len())
    };
    println!(
        "lumen: imported {added} new entries from {} ({total} total in history store)",
        src.display()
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
        let aliases_changed = aliases_map != st.aliases_map;
        let mut all_commands = st.path_bins.clone();
        for &builtin in BASH_BUILTINS {
            all_commands.insert(builtin.to_string());
        }
        for alias_name in aliases_map.keys() {
            all_commands.insert(alias_name.clone());
        }
        st.aliases_map = aliases_map;
        st.all_commands = all_commands;
        refresh_catalog_cache(st);
        reload_config(st, false);

        if aliases_changed && st.attached {
            let cfg = effective_config(st);
            if cfg.history.enabled
                && cfg.history.expand_historical
                && let Some(hpath) = st.history_path.clone()
            {
                let aliases_snapshot = st.aliases_map.clone();
                let _ = st.history.sync_from_disk(&hpath);
                let _ = st.history.expand_all(Some(&hpath), &aliases_snapshot, &cfg);
            }
        }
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
    aliases: &'a HashMap<String, String>,
    ls_colors: &'a LsColors,
    stats: Option<&'a StatsStore>,
    cwd: Option<&'a Path>,
    home: Option<String>,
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
            unsafe {
                if !(self.sym.find_alias)(cword.as_ptr()).is_null() {
                    return CommandKind::Alias;
                }
                if !(self.sym.find_function)(cword.as_ptr()).is_null() {
                    return CommandKind::Function;
                }
                if !(self.sym.find_shell_builtin)(cword.as_ptr()).is_null() {
                    return CommandKind::Builtin;
                }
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
        if builtin_subcommands(resolved_cmd).contains(&word) {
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
        if let Some(stats) = self.stats
            && stats.learned_subcommands(resolved_cmd).contains(&word)
        {
            return true;
        }
        false
    }

    fn is_nested_subcommand(&self, resolved_cmd: &str, sub: &str, word: &str) -> bool {
        if builtin_nested_subcommands(resolved_cmd, sub).contains(&word) {
            return true;
        }
        if let Some(stats) = self.stats
            && stats
                .learned_nested_subcommands(resolved_cmd, sub)
                .contains(&word)
        {
            return true;
        }
        false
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

fn refresh_catalog_cache(st: &mut RuntimeState) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut entries: Vec<(String, String)> = Vec::new();

    if let Some(state_dir) = st.stats_path.as_deref().and_then(Path::parent) {
        for (cmd, desc) in load_all_cached_tree_commands(state_dir) {
            if seen.insert(cmd.clone()) {
                entries.push((cmd, desc));
            }
        }
    }
    for cmd in builtin_command_paths() {
        if seen.insert(cmd.clone()) {
            entries.push((cmd, String::new()));
        }
    }
    st.catalog_paths = entries.iter().map(|(c, _)| c.clone()).collect();
    st.catalog_cache = entries;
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

unsafe fn merged_history_lines(
    sym: &Symbols,
    st: &mut RuntimeState,
    cfg: &LumenConfig,
) -> Vec<String> {
    if cfg.history.enabled
        && let Some(hpath) = st.history_path.clone()
    {
        let _ = st.history.sync_from_disk(&hpath);
        if !st.history.is_empty() {
            // Return oldest-to-newest so `.iter().rev()` scans newest-first.
            return st
                .history
                .entries_newest_first()
                .into_iter()
                .rev()
                .map(|e| e.cmd.clone())
                .collect();
        }
    }
    unsafe { collect_history(sym) }
}

unsafe fn remove_from_bash_history_list(sym: &Symbols, needle: &str) {
    let Some(remove_fn) = sym.remove_history else {
        return;
    };
    let list_ptr = unsafe { (sym.history_list)() };
    if list_ptr.is_null() {
        return;
    }
    let mut indices = Vec::new();
    let mut idx = 0usize;
    loop {
        let entry_ptr = unsafe { *list_ptr.add(idx) };
        if entry_ptr.is_null() {
            break;
        }
        let line_ptr = unsafe { (*entry_ptr).line };
        if !line_ptr.is_null()
            && let Ok(s) = unsafe { CStr::from_ptr(line_ptr) }.to_str()
            && s.trim_end_matches([' ', '\t']) == needle
        {
            indices.push(idx);
        }
        idx += 1;
    }
    for del_idx in indices.into_iter().rev() {
        if let Ok(pos) = c_int::try_from(del_idx) {
            let removed = unsafe { remove_fn(pos) };
            if !removed.is_null()
                && let Some(free_fn) = sym.free_history_entry
            {
                unsafe {
                    let _ = free_fn(removed);
                }
            }
        }
    }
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

            // Finalize the previous command's exit status once Bash returns to the next prompt.
            if !st.suppress_ghost
                && let Some(prev_cmd) = st.last_submitted_cmd.take()
            {
                let exit_code = sym.last_command_exit_value.map_or(0, |ptr| *ptr);
                if exit_code == 127 && cfg.history.drop_not_found {
                    if let Some(hpath) = st.history_path.clone() {
                        let _ = st.history.delete(Some(&hpath), &prev_cmd);
                    }
                    st.stats.remove_line(&prev_cmd);
                    if let Some(spath) = st.stats_path.clone() {
                        let _ = st.stats.flush_to_file(&spath, now_epoch());
                    }
                    remove_from_bash_history_list(sym, &prev_cmd);
                } else if exit_code != 0
                    && cfg.history.enabled
                    && let Some(hpath) = st.history_path.clone()
                {
                    let _ = st.history.update_exit_code(
                        Some(&hpath),
                        &prev_cmd,
                        now_epoch(),
                        exit_code,
                    );
                }
            }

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
                let history = merged_history_lines(sym, &mut st, &cfg);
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

            let fuzzy_preview = if preview_opt.is_none()
                && ghost_opt.is_none()
                && want_ghost
                && cfg.features.fuzzy_suggest
                && !line.is_empty()
                && cursor_byte == line.len()
            {
                if st.fuzzy_query != line {
                    let history = merged_history_lines(sym, &mut st, &cfg);
                    let hist_refs: Vec<&str> = history.iter().map(String::as_str).collect();
                    let now = now_epoch();
                    st.fuzzy_matches = suggest_fuzzy(&FuzzySuggestContext {
                        line: &line,
                        cursor_byte,
                        history: &hist_refs,
                        stats: want_frecency.then_some(&st.stats),
                        now,
                        commands: &st.all_commands,
                        aliases: &st.aliases_map,
                        catalog: &st.catalog_paths,
                        limit: 8,
                    });
                    st.fuzzy_query.clone_from(&line);
                    st.fuzzy_index = 0;
                }
                st.fuzzy_matches.get(st.fuzzy_index).map(|cand| {
                    if st.fuzzy_matches.len() > 1 && st.fuzzy_index > 0 {
                        format!(
                            " → {cand} [{}/{}]",
                            st.fuzzy_index + 1,
                            st.fuzzy_matches.len()
                        )
                    } else {
                        format!(" → {cand}")
                    }
                })
            } else {
                st.fuzzy_query.clear();
                st.fuzzy_matches.clear();
                st.fuzzy_index = 0;
                None
            };

            let display_ghost = preview_opt.or(ghost_opt).or(fuzzy_preview);
            let prev_had_ghost = st.last_had_display_ghost;
            st.last_had_display_ghost = display_ghost.is_some();

            let cwd = std::env::current_dir().ok();
            let spans = if want_hl {
                let env = LiveEnv {
                    sym,
                    path_bins: &st.path_bins,
                    aliases: &st.aliases_map,
                    ls_colors: &st.ls_colors,
                    stats: want_frecency.then_some(&st.stats),
                    cwd: cwd.as_deref(),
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
                    colors: Some(&cfg.colors),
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
    let (ghost_suffix, fuzzy_replacement) = {
        let mut st = state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !st.last_ghost.is_empty() {
            let chunk = if word_only {
                next_suggestion_word(&st.last_ghost).to_string()
            } else {
                std::mem::take(&mut st.last_ghost)
            };
            st.prefix_search.reset();
            (Some(chunk), None)
        } else if !word_only && let Some(cand) = st.fuzzy_matches.get(st.fuzzy_index).cloned() {
            st.fuzzy_query.clear();
            st.fuzzy_matches.clear();
            st.fuzzy_index = 0;
            st.prefix_search.reset();
            (None, Some(cand))
        } else {
            return false;
        }
    };
    if let Some(replacement) = fuzzy_replacement {
        let Ok(c_line) = CString::new(replacement) else {
            return false;
        };
        unsafe {
            (sym.rl_replace_line)(c_line.as_ptr(), 0);
            *sym.rl_point = *sym.rl_end;
        }
        return true;
    }
    let Some(ghost) = ghost_suffix.filter(|g| !g.is_empty()) else {
        return false;
    };
    let Ok(c_ghost) = CString::new(ghost) else {
        return false;
    };
    unsafe {
        (sym.rl_insert_text)(c_ghost.as_ptr());
    }
    true
}

unsafe extern "C" fn on_fuzzy_next(_count: c_int, _key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        cycle_fuzzy(1);
        0
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn on_fuzzy_prev(_count: c_int, _key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        cycle_fuzzy(-1);
        0
    }))
    .unwrap_or(0)
}

unsafe fn cycle_fuzzy(delta: isize) {
    let changed = {
        let mut st = state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let len = st.fuzzy_matches.len();
        if len > 1 {
            let cur = isize::try_from(st.fuzzy_index).unwrap_or(0);
            let n = isize::try_from(len).unwrap_or(1);
            let next = (cur + delta).rem_euclid(n);
            st.fuzzy_index = usize::try_from(next).unwrap_or(0);
            true
        } else {
            false
        }
    };
    if changed {
        unsafe {
            on_redisplay();
        }
    }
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
        let replacement = {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let cfg = effective_config(&st);
            let history = merged_history_lines(sym, &mut st, &cfg);
            let refs: Vec<&str> = history.iter().map(String::as_str).collect();
            let aliases = st.aliases_map.clone();
            st.prefix_search
                .step_up_with_aliases(&line, &refs, &aliases)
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

#[allow(clippy::too_many_lines)]
unsafe extern "C" fn on_history_picker(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let cfg = current_effective_config();
        if !cfg.features.history_picker {
            if let Some(fallback) = sym.rl_reverse_search_history {
                return fallback(count, key);
            }
            return 0;
        }

        let initial_query = current_buffer(sym).map(|(l, _)| l).unwrap_or_default();
        let now = now_epoch();
        let cwd = std::env::current_dir().ok();
        let scope = cwd.as_deref().map(resolve_scope).unwrap_or_default();
        let label = scope_label(&scope).to_string();

        let raw_history = collect_history_with_timestamps(sym);
        let (history_items, catalog_items, path_bins, aliases_map, ls_colors) = {
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            refresh_caches(sym, &mut st, false);
            if st.catalog_cache.is_empty() {
                refresh_catalog_cache(&mut st);
            }
            if cfg.history.enabled
                && let Some(hpath) = st.history_path.clone()
            {
                let _ = st.history.sync_from_disk(&hpath);
            }

            let mut seen = HashSet::with_capacity(st.history.len().max(raw_history.len()));
            let mut hist_items = Vec::with_capacity(st.history.len().max(raw_history.len()));
            let mut rank = 0usize;

            // Primary source: Lumen's structured history store (synced across all tmux panes).
            if cfg.history.enabled && !st.history.is_empty() {
                for entry in st.history.entries_newest_first() {
                    if !seen.insert(entry.cmd.clone()) {
                        continue;
                    }
                    let (frec, stat_ts) = st.stats.line_score(&entry.cmd, now).unwrap_or((0.0, 0));
                    let dir_opt = if scope.is_empty() {
                        None
                    } else {
                        st.stats.dir_line_score(&scope, &entry.cmd, now)
                    };
                    let in_scope =
                        (!scope.is_empty() && entry.scopes.contains(&scope)) || dir_opt.is_some();
                    let timestamp = (entry.timestamp > 0)
                        .then_some(entry.timestamp)
                        .or((stat_ts > 0).then_some(stat_ts));
                    hist_items.push(PickerItem {
                        text: entry.cmd.clone(),
                        description: String::new(),
                        recency_rank: rank,
                        timestamp,
                        frecency: frec.max(
                            #[allow(clippy::cast_precision_loss)]
                            (entry.count as f64),
                        ),
                        dir_frecency: dir_opt.map_or(0.0, |(s, _)| s),
                        in_current_scope: in_scope,
                        source: ItemSource::History,
                    });
                    rank += 1;
                }
            } else {
                // Fallback when structured history store is disabled: live Bash history + stats.
                for (line, ts_opt) in raw_history.into_iter().rev() {
                    let trimmed = line.trim_end();
                    if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
                        continue;
                    }
                    let (frec, stat_ts) = st.stats.line_score(trimmed, now).unwrap_or((0.0, 0));
                    let dir_opt = if scope.is_empty() {
                        None
                    } else {
                        st.stats.dir_line_score(&scope, trimmed, now)
                    };
                    let timestamp = ts_opt.or((stat_ts > 0).then_some(stat_ts));
                    hist_items.push(PickerItem {
                        text: trimmed.to_string(),
                        description: String::new(),
                        recency_rank: rank,
                        timestamp,
                        frecency: frec,
                        dir_frecency: dir_opt.map_or(0.0, |(s, _)| s),
                        in_current_scope: dir_opt.is_some(),
                        source: ItemSource::History,
                    });
                    rank += 1;
                }

                let mut extra_stats: Vec<(&str, crate::stats::StatEntry)> = st
                    .stats
                    .iter_lines()
                    .filter(|(line, _)| !line.is_empty() && !seen.contains(*line))
                    .collect();
                extra_stats.sort_by_key(|a| std::cmp::Reverse(a.1.last_seen));
                for (line, stat) in extra_stats {
                    if !seen.insert(line.to_string()) {
                        continue;
                    }
                    let dir_opt = if scope.is_empty() {
                        None
                    } else {
                        st.stats.dir_line_score(&scope, line, now)
                    };
                    hist_items.push(PickerItem {
                        text: line.to_string(),
                        description: String::new(),
                        recency_rank: rank,
                        timestamp: (stat.last_seen > 0).then_some(stat.last_seen),
                        frecency: stat.frecency(now),
                        dir_frecency: dir_opt.map_or(0.0, |(s, _)| s),
                        in_current_scope: dir_opt.is_some(),
                        source: ItemSource::History,
                    });
                    rank += 1;
                }
            }

            let cat_items: Vec<PickerItem> = st
                .catalog_cache
                .iter()
                .filter(|(cmd, _)| {
                    let root = cmd.split_whitespace().next().unwrap_or("");
                    st.all_commands.contains(root)
                })
                .enumerate()
                .map(|(idx, (cmd, desc))| PickerItem {
                    text: cmd.clone(),
                    description: desc.clone(),
                    recency_rank: idx,
                    timestamp: None,
                    frecency: 0.0,
                    dir_frecency: 0.0,
                    in_current_scope: false,
                    source: ItemSource::Catalog,
                })
                .collect();

            (
                hist_items,
                cat_items,
                st.path_bins.clone(),
                st.aliases_map.clone(),
                st.ls_colors.clone(),
            )
        };

        // Suppress ghost and repaint cleanly before taking over /dev/tty.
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

        let home = shell_var(c"HOME");
        let env = LiveEnv {
            sym,
            path_bins: &path_bins,
            aliases: &aliases_map,
            ls_colors: &ls_colors,
            stats: None,
            cwd: cwd.as_deref(),
            home,
        };
        let mut picker = PickerState::new(history_items, catalog_items, &initial_query, label, now)
            .with_aliases(aliases_map.clone());
        let chosen = run_native_picker(
            &mut picker,
            cfg.features.highlight.then_some(&env),
            Some(&cfg.colors),
            None,
            |cmd| {
                delete_history_everywhere(sym, cmd);
            },
        );

        let prep = (*sym.rl_prep_term_function).unwrap_or(sym.rl_prep_terminal);
        prep(1);

        if let Some(choice) = chosen
            && let Ok(c_line) = CString::new(choice.as_str())
        {
            (sym.rl_replace_line)(c_line.as_ptr(), 0);
            *sym.rl_point = *sym.rl_end;
            let mut st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.last_ghost.clear();
            st.fuzzy_query.clear();
            st.fuzzy_matches.clear();
            st.fuzzy_index = 0;
            st.prefix_search.reset();
        }

        let _ = (sym.rl_forced_update_display)();
        0
    }))
    .unwrap_or(0)
}

unsafe fn collect_history_with_timestamps(sym: &Symbols) -> Vec<(String, Option<u64>)> {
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
            let ts_ptr = unsafe { (*entry_ptr).timestamp };
            let ts = if ts_ptr.is_null() {
                None
            } else {
                unsafe { CStr::from_ptr(ts_ptr) }
                    .to_str()
                    .ok()
                    .and_then(|raw| {
                        raw.strip_prefix('#')
                            .unwrap_or(raw)
                            .trim()
                            .parse::<u64>()
                            .ok()
                    })
            };
            out.push((s.to_string(), ts));
        }
        idx += 1;
    }
    out
}

unsafe fn delete_history_everywhere(sym: &Symbols, target_cmd: &str) {
    let needle = target_cmd.trim_end_matches([' ', '\t']);
    if needle.is_empty() {
        return;
    }
    // 1. Remove all matching entries from live in-memory Readline history.
    unsafe {
        remove_from_bash_history_list(sym, needle);
    }

    // 2. Remove from HISTFILE on disk.
    let hist_path = shell_var(c"HISTFILE")
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HOME").map(|h| PathBuf::from(h).join(".bash_history")));
    if let Some(path) = hist_path {
        let _ = delete_history_entry_file(&path, needle);
    }

    // 3. Remove from Lumen's structured history store (tombstone) and stats store.
    let now = now_epoch();
    let mut st = state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(hpath) = st.history_path.clone() {
        let _ = st.history.delete(Some(&hpath), needle);
    }
    st.stats.remove_line(needle);
    if let Some(path) = st.stats_path.clone() {
        let _ = st.stats.flush_to_file(&path, now);
    }
}

struct RawModeGuard {
    fd: c_int,
    orig: libc::termios,
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSAFLUSH, &raw const self.orig);
        }
    }
}

fn tty_winsize(fd: c_int) -> (usize, usize) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_col >= 20 && ws.ws_row >= 6 {
        (usize::from(ws.ws_col), usize::from(ws.ws_row))
    } else {
        (80, 24)
    }
}

#[allow(clippy::too_many_lines)]
fn run_native_picker<F>(
    picker: &mut PickerState,
    env: Option<&dyn HighlightEnv>,
    colors: Option<&ColorsConfig>,
    incoming: Option<&Receiver<PickerItem>>,
    mut on_delete: F,
) -> Option<String>
where
    F: FnMut(&str),
{
    let mut tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    let fd = tty.as_raw_fd();

    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &raw mut orig) } != 0 {
        return None;
    }
    let mut raw = orig;
    unsafe {
        libc::cfmakeraw(&raw mut raw);
    }
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &raw const raw) } != 0 {
        return None;
    }
    let _guard = RawModeGuard { fd, orig };

    let (_, init_rows) = tty_winsize(fd);
    let drawer_height = init_rows.saturating_sub(3).clamp(6, 16);

    // Reserve `drawer_height` rows directly below the current prompt using pure relative moves.
    let mut reserve = String::with_capacity(drawer_height * 2 + 16);
    for _ in 0..drawer_height {
        reserve.push_str("\r\n");
    }
    if drawer_height > 1 {
        let up = drawer_height - 1;
        let _ = write!(reserve, "\x1b[{up}A\r");
    } else {
        reserve.push('\r');
    }
    let _ = tty.write_all(reserve.as_bytes());
    let _ = tty.flush();

    let mut result = None;
    let mut read_buf = [0u8; 64];

    'event_loop: loop {
        // Drain any newly streamed items from a background discovery channel.
        if let Some(rx) = incoming
            && picker.loading
        {
            let mut batch = Vec::new();
            loop {
                match rx.try_recv() {
                    Ok(item) => batch.push(item),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        picker.loading = false;
                        break;
                    }
                }
            }
            if !batch.is_empty() {
                picker.push_tree_items(batch);
            }
        }

        let (cols, rows) = tty_winsize(fd);
        let cur_height = drawer_height.min(rows.saturating_sub(2).max(5));
        let frame = render_picker_frame(picker, cols, cur_height, env, colors);
        if tty.write_all(frame.as_bytes()).is_err() || tty.flush().is_err() {
            break;
        }

        // While background discovery is still running, poll with a short timeout so streamed
        // items repaint live; once discovery finishes, block on read.
        if incoming.is_some() && picker.loading {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let prc = unsafe { libc::poll(&raw mut pfd, 1, 50) };
            if prc == 0 {
                continue;
            }
            if prc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break 'event_loop;
            }
        }

        let n = loop {
            let r = unsafe { libc::read(fd, read_buf.as_mut_ptr().cast(), read_buf.len()) };
            if r < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break 'event_loop;
            }
            break usize::try_from(r).unwrap_or(0);
        };
        if n == 0 {
            break;
        }

        let page_size = cur_height.saturating_sub(4).max(1);
        let mut offset = 0usize;
        while offset < n {
            let Some((key, consumed)) = parse_key(&read_buf[offset..n]) else {
                break;
            };
            offset += consumed.max(1);
            match picker.handle_key(key, page_size) {
                PickerAction::Continue => {}
                PickerAction::Delete(cmd) => on_delete(&cmd),
                PickerAction::Accept(cmd) => {
                    result = Some(cmd);
                    break 'event_loop;
                }
                PickerAction::Cancel => {
                    result = None;
                    break 'event_loop;
                }
            }
        }
    }

    // Erase the inline drawer and return cursor to the prompt line directly above row 0.
    let _ = tty.write_all(b"\r\x1b[J\x1b[1A\r");
    let _ = tty.flush();
    result
}

#[allow(clippy::too_many_lines)]
unsafe extern "C" fn on_subcommand_tree(_count: c_int, _key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let cfg = current_effective_config();
        if !cfg.features.subcommand_tree {
            return 0;
        }
        let Some((line, _)) = current_buffer(sym) else {
            return 0;
        };
        let live_aliases = collect_aliases_map(sym);
        let Some(mut query) = parse_tree_line(&line, &live_aliases) else {
            return 0;
        };

        let (state_dir, path_bins, ls_colors) = {
            let st = state()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                st.stats_path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf),
                st.path_bins.clone(),
                st.ls_colors.clone(),
            )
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

        // If the binary isn't on PATH and there are no built-in/local entries, don't open the picker.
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

        let home = shell_var(c"HOME");
        let env = LiveEnv {
            sym,
            path_bins: &path_bins,
            aliases: &live_aliases,
            ls_colors: &ls_colors,
            stats: None,
            cwd: cwd.as_deref(),
            home,
        };
        let chosen = pick_subcommand_tree(
            &query,
            cached_entries,
            bin_meta,
            cache_path.as_deref(),
            cwd.as_deref(),
            cfg.features.highlight.then_some(&env),
            Some(&cfg.colors),
        );

        let prep = (*sym.rl_prep_term_function).unwrap_or(sym.rl_prep_terminal);
        prep(1);

        if let Some(picked) = chosen {
            let new_line = format!("{}{} ", query.leading_prefix, picked);
            if let Ok(c_line) = CString::new(new_line.as_str()) {
                (sym.rl_replace_line)(c_line.as_ptr(), 0);
                *sym.rl_point = *sym.rl_end;
                let mut st = state()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.last_ghost.clear();
                st.fuzzy_query.clear();
                st.fuzzy_matches.clear();
                st.fuzzy_index = 0;
                st.prefix_search.reset();
            }
        }

        let _ = (sym.rl_forced_update_display)();
        0
    }))
    .unwrap_or(0)
}

fn tree_entry_to_picker_item(display_cmd: &str, entry: &TreeEntry, rank: usize) -> PickerItem {
    PickerItem {
        text: format!("{display_cmd} {}", entry.path),
        description: entry.description.clone(),
        recency_rank: rank,
        timestamp: None,
        frecency: 0.0,
        dir_frecency: 0.0,
        in_current_scope: false,
        source: ItemSource::SubcommandTree,
    }
}

fn pick_subcommand_tree(
    query: &TreeQuery,
    cached_entries: Option<Vec<TreeEntry>>,
    bin_meta: Option<(u64, u64)>,
    cache_path: Option<&Path>,
    cwd: Option<&Path>,
    env: Option<&dyn HighlightEnv>,
    colors: Option<&ColorsConfig>,
) -> Option<String> {
    if let Some(cached) = cached_entries {
        let entries = merge_tree_entries(cached, &query.resolved_cmd, &query.alias_args, cwd);
        if entries.is_empty() {
            return None;
        }
        let items: Vec<PickerItem> = entries
            .iter()
            .enumerate()
            .map(|(idx, e)| tree_entry_to_picker_item(&query.display_cmd, e, idx))
            .collect();
        let mut picker = PickerState::new_subcommand_tree(items, &query.initial_query, false);
        return run_native_picker(&mut picker, env, colors, None, |_| {});
    }

    let (tx, rx) = mpsc::channel::<PickerItem>();
    let mut picker = PickerState::new_subcommand_tree(Vec::new(), &query.initial_query, true);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            stream_and_cache_tree(query, bin_meta, cache_path, cwd, &tx);
        });
        run_native_picker(&mut picker, env, colors, Some(&rx), |_| {})
    })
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
    tx: &mpsc::Sender<PickerItem>,
) {
    let mut streamed_paths = HashSet::new();
    let mut disconnected = false;
    let mut next_rank = 0usize;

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
                let item = tree_entry_to_picker_item(&query.display_cmd, entry, next_rank);
                next_rank += 1;
                if tx.send(item).is_err() {
                    disconnected = true;
                    return false;
                }
                true
            },
        )
    } else {
        Vec::new()
    };

    if !disconnected {
        let fallback = merge_tree_entries(Vec::new(), &query.resolved_cmd, &query.alias_args, cwd);
        for entry in fallback {
            if streamed_paths.insert(entry.path.clone()) {
                let item = tree_entry_to_picker_item(&query.display_cmd, &entry, next_rank);
                next_rank += 1;
                if tx.send(item).is_err() {
                    break;
                }
            }
        }
    }

    // Only persist the cache if the walk completed without early user interruption.
    if !disconnected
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

#[allow(clippy::too_many_lines)]
unsafe extern "C" fn on_accept_line(count: c_int, key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let cfg = current_effective_config();
        let raw_line_opt = current_buffer(sym).map(|(l, _)| l);
        let mut line_opt = raw_line_opt.clone();
        let live_aliases = collect_aliases_map(sym);
        let mut expanded_alias = false;

        if let Some(ref line) = line_opt {
            let trimmed = trim_trailing_unescaped_whitespace(line);
            let expanded = expand_line(trimmed, &live_aliases, &cfg);
            let updated = if expanded.changed {
                Some(expanded.line)
            } else if trimmed.len() != line.len() {
                Some(trimmed.to_string())
            } else {
                None
            };
            if let Some(new_line) = updated
                && let Ok(c_expanded) = CString::new(new_line.as_str())
            {
                (sym.rl_replace_line)(c_expanded.as_ptr(), 0);
                *sym.rl_point = *sym.rl_end;
                line_opt = Some(new_line);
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
            st.fuzzy_query.clear();
            st.fuzzy_matches.clear();
            st.fuzzy_index = 0;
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

        if let Some(ref line) = line_opt
            && !line.is_empty()
        {
            let raw_line = raw_line_opt.as_deref().unwrap_or(line.as_str());
            let histcontrol = shell_var(c"HISTCONTROL").unwrap_or_default();
            let histignore = shell_var(c"HISTIGNORE").unwrap_or_default();
            let ignored = should_ignore_history_line(
                raw_line,
                line,
                &histcontrol,
                &histignore,
                &cfg.history.ignore,
            );
            let secret =
                cfg.history.scrub_secrets && (contains_secret(raw_line) || contains_secret(line));

            if !ignored && !secret {
                let now = now_epoch();
                let scope = std::env::current_dir()
                    .ok()
                    .map(|d| resolve_scope(&d))
                    .unwrap_or_default();
                let mut st = state()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if cfg.history.enabled {
                    let hpath = st.history_path.clone();
                    let raw_if_different = (raw_line.trim_end_matches([' ', '\t'])
                        != line.as_str())
                    .then_some(raw_line);
                    let _ = st.history.record(
                        hpath.as_deref(),
                        line,
                        raw_if_different,
                        &scope,
                        now,
                        0,
                        cfg.history.max_entries,
                    );
                }
                if cfg.features.frecency {
                    st.stats.record_with_scope(
                        line,
                        (!scope.is_empty()).then_some(scope.as_str()),
                        now,
                    );
                    st.stats_seeded = true;
                    if let Some(path) = st.stats_path.clone() {
                        let _ = st.stats.flush_to_file(&path, now);
                    }
                }
                st.last_submitted_cmd = Some(line.clone());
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
        if num_matches < 2 || matches.is_null() || !current_effective_config().features.tab_picker {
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

        // Wipe ghost suffix and restore cooked terminal state before opening our native picker.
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

        let mut picker = PickerState::new_completions(candidates);
        let chosen = run_native_picker(&mut picker, None, None, None, |_| {});

        let prep = (*sym.rl_prep_term_function).unwrap_or(sym.rl_prep_terminal);
        prep(1);

        if let Some(choice) = chosen {
            apply_completion_choice(sym, &common, &choice);
        }
        if let Some(last_func) = sym.rl_last_func {
            *last_func = None;
        }

        let _ = (sym.rl_forced_update_display)();
    }));
}

unsafe fn ptr_to_str(p: *mut c_char) -> Option<String> {
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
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

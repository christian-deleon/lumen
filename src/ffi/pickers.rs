//! Native inline picker hooks: `Ctrl+R` history/catalog, `Shift+Tab` subcommand tree,
//! and `Tab` multi-match completion.

#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crate::config::{ColorsConfig, LumosConfig};
use crate::highlight::{HighlightEnv, LsColors};
use crate::history::delete_history_entry_file;
use crate::picker::{ItemSource, PickerItem, PickerState};
use crate::stats::{now_epoch, scope_label};
use crate::tree::{
    MAX_FANOUT_FOR_DEEP_CRAWL, TreeEntry, TreeQuery, cache_file_path, deserialize_tree_cache,
    merge_tree_entries, parse_tree_line, scope_tree_query,
};

use super::help_probe::{
    is_windows_interop_binary, resolve_binary_meta, stream_and_cache_tree,
    tree_entry_to_picker_item,
};
use super::state::{
    LiveEnv, RuntimeState, current_effective_config, lock_state, refresh_caches,
    refresh_catalog_cache,
};
use super::symbols::{Symbols, shell_var, symbols};
use super::tty::{run_native_picker, with_cooked_tty};

pub(super) unsafe extern "C" fn on_history_picker(count: c_int, key: c_int) -> c_int {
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

        let initial_query = sym.current_buffer().map(|(l, _)| l).unwrap_or_default();
        let now = now_epoch();
        let cwd = std::env::current_dir().ok();
        let scope = cwd
            .as_deref()
            .map(|d| lock_state().cached_scope_for(d))
            .unwrap_or_default();
        let label = scope_label(&scope).to_string();

        let (history_items, catalog_items, path_bins, aliases_map, ls_colors) =
            collect_history_picker_snapshot(sym, &cfg, &scope, now);

        let home = shell_var(c"HOME");
        let env = LiveEnv {
            sym,
            path_bins: &path_bins,
            aliases: &aliases_map,
            ls_colors: &ls_colors,
            stats: None,
            trees: None,
            cwd: cwd.as_deref(),
            home,
            path_style_cache: None,
            local_subcmds_cache: None,
        };
        let mut picker = PickerState::new(history_items, catalog_items, &initial_query, label, now)
            .with_aliases(aliases_map.clone());
        let chosen = with_cooked_tty(sym, || {
            run_native_picker(
                &mut picker,
                cfg.features.highlight.then_some(&env),
                Some(&cfg.colors),
                None,
                |cmd| delete_history_everywhere(sym, cmd),
            )
        });

        if let Some(choice) = chosen
            && sym.replace_line_to_end(&choice)
        {
            lock_state().clear_suggestions();
        }

        let _ = (sym.rl_forced_update_display)();
        0
    }))
    .unwrap_or(0)
}

type HistoryPickerSnapshot = (
    Vec<PickerItem>,
    Vec<PickerItem>,
    HashSet<String>,
    HashMap<String, String>,
    LsColors,
);

fn collect_history_picker_snapshot(
    sym: &Symbols,
    cfg: &LumosConfig,
    scope: &str,
    now: u64,
) -> HistoryPickerSnapshot {
    let raw_history = sym.collect_history_with_timestamps();
    let mut st = lock_state();
    refresh_caches(sym, &mut st, false);
    if st.catalog_cache.is_empty() {
        refresh_catalog_cache(&mut st);
    }
    if cfg.history.enabled
        && let Some(hpath) = st.history_path.clone()
    {
        let _ = st.history.sync_from_disk(&hpath);
    }

    let hist_items = build_history_items(&st, cfg, raw_history, scope, now);
    let cat_items = build_catalog_items(&st);
    (
        hist_items,
        cat_items,
        st.path_bins.clone(),
        st.aliases_map.clone(),
        st.ls_colors.clone(),
    )
}

fn build_history_items(
    st: &RuntimeState,
    cfg: &LumosConfig,
    raw_history: Vec<(String, Option<u64>)>,
    scope: &str,
    now: u64,
) -> Vec<PickerItem> {
    let mut seen = HashSet::with_capacity(st.history.len().max(raw_history.len()));
    let mut hist_items = Vec::with_capacity(st.history.len().max(raw_history.len()));
    let mut rank = 0usize;

    if cfg.history.enabled && !st.history.is_empty() {
        for entry in st.history.entries_newest_first() {
            if !seen.insert(entry.cmd.clone()) {
                continue;
            }
            let (frec, stat_ts) = st.stats.line_score(&entry.cmd, now).unwrap_or((0.0, 0));
            let dir_opt = (!scope.is_empty())
                .then(|| st.stats.dir_line_score(scope, &entry.cmd, now))
                .flatten();
            let in_scope = (!scope.is_empty() && entry.scopes.contains(scope)) || dir_opt.is_some();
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
        return hist_items;
    }

    for (line, ts_opt) in raw_history.into_iter().rev() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            continue;
        }
        let (frec, stat_ts) = st.stats.line_score(trimmed, now).unwrap_or((0.0, 0));
        let dir_opt = (!scope.is_empty())
            .then(|| st.stats.dir_line_score(scope, trimmed, now))
            .flatten();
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
        let dir_opt = (!scope.is_empty())
            .then(|| st.stats.dir_line_score(scope, line, now))
            .flatten();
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

    hist_items
}

fn build_catalog_items(st: &RuntimeState) -> Vec<PickerItem> {
    st.catalog_cache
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
        .collect()
}

fn delete_history_everywhere(sym: &Symbols, target_cmd: &str) {
    let needle = target_cmd.trim_end_matches([' ', '\t']);
    if needle.is_empty() {
        return;
    }
    sym.remove_from_bash_history_list(needle);

    let hist_path = shell_var(c"HISTFILE")
        .map(PathBuf::from)
        .or_else(|| shell_var(c"HOME").map(|h| PathBuf::from(h).join(".bash_history")));
    if let Some(path) = hist_path {
        let _ = delete_history_entry_file(&path, needle);
    }

    let now = now_epoch();
    let mut st = lock_state();
    if let Some(hpath) = st.history_path.clone() {
        let _ = st.history.delete(Some(&hpath), needle);
        st.invalidate_history_cache();
    }
    st.stats.remove_line(needle);
    if let Some(path) = st.stats_path.clone() {
        let _ = st.stats.flush_to_file(&path, now);
    }
}

pub(super) unsafe extern "C" fn on_subcommand_tree(_count: c_int, _key: c_int) -> c_int {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return 0;
        };
        let cfg = current_effective_config();
        if !cfg.features.subcommand_tree {
            return 0;
        }
        let Some((line, _)) = sym.current_buffer() else {
            return 0;
        };
        let live_aliases = sym.collect_aliases_map();
        let Some(initial_query) = parse_tree_line(&line, &live_aliases) else {
            return 0;
        };
        if is_windows_interop_binary(&initial_query.resolved_cmd) {
            return 0;
        }

        let (state_dir, path_bins, ls_colors) = {
            let st = lock_state();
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
        let bin_meta = resolve_binary_meta(&initial_query.resolved_cmd);
        let (query, cache_path, cached_entries) =
            resolve_scoped_tree_cache(initial_query, state_dir.as_deref(), bin_meta);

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

        let home = shell_var(c"HOME");
        let env = LiveEnv {
            sym,
            path_bins: &path_bins,
            aliases: &live_aliases,
            ls_colors: &ls_colors,
            stats: None,
            trees: None,
            cwd: cwd.as_deref(),
            home,
            path_style_cache: None,
            local_subcmds_cache: None,
        };
        let chosen = with_cooked_tty(sym, || {
            pick_subcommand_tree(
                &query,
                cached_entries,
                bin_meta,
                cache_path.as_deref(),
                cwd.as_deref(),
                cfg.features.highlight.then_some(&env),
                Some(&cfg.colors),
            )
        });

        if let Some(picked) = chosen {
            let new_line = format!("{}{} ", query.leading_prefix, picked);
            if sym.replace_line_to_end(&new_line) {
                lock_state().clear_suggestions();
            }
        }

        let _ = (sym.rl_forced_update_display)();
        0
    }))
    .unwrap_or(0)
}

fn load_tree_cache(
    cache_path: Option<&Path>,
    bin_meta: Option<(u64, u64)>,
) -> Option<Vec<TreeEntry>> {
    let (mtime, size) = bin_meta?;
    let raw = fs::read_to_string(cache_path?).ok()?;
    deserialize_tree_cache(&raw, mtime, size)
}

fn resolve_scoped_tree_cache(
    mut query: TreeQuery,
    state_dir: Option<&Path>,
    bin_meta: Option<(u64, u64)>,
) -> (TreeQuery, Option<PathBuf>, Option<Vec<TreeEntry>>) {
    let mut cache_path =
        state_dir.map(|dir| cache_file_path(dir, &query.resolved_cmd, &query.alias_args));
    let mut cached_entries = load_tree_cache(cache_path.as_deref(), bin_meta);

    // For wide CLIs whose root tree stopped at depth 1 (e.g. `aws` with ~380 services),
    // typing `aws ec2 ` or `aws ec2 inst` scopes Shift+Tab directly into that service's subcommands.
    if let Some(ref root_entries) = cached_entries
        && root_entries.len() > MAX_FANOUT_FOR_DEEP_CRAWL
        && let Some(scoped) = scope_tree_query(&query, root_entries)
    {
        query = scoped;
        cache_path =
            state_dir.map(|dir| cache_file_path(dir, &query.resolved_cmd, &query.alias_args));
        cached_entries = load_tree_cache(cache_path.as_deref(), bin_meta);
    }

    (query, cache_path, cached_entries)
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

pub(super) unsafe extern "C" fn on_display_matches(
    matches: *mut *mut c_char,
    num_matches: c_int,
    max_length: c_int,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(sym) = symbols() else {
            return;
        };
        let cfg = current_effective_config();
        if num_matches < 2 || matches.is_null() || !cfg.features.tab_picker {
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

        let mut picker = PickerState::new_completions(candidates);
        let chosen = with_cooked_tty(sym, || {
            run_native_picker(&mut picker, None, Some(&cfg.colors), None, |_| {})
        });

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
    let in_quote = sym
        .current_buffer()
        .is_some_and(|(line, pt)| is_inside_open_quote(&line[..pt]));

    let mut suffix = if let Some(rest) = choice.strip_prefix(common) {
        rest.to_string()
    } else {
        if let Some((line, pt)) = sym.current_buffer()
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

    let home = shell_var(c"HOME");
    if is_filename && resolve_completion_path(choice, home.as_deref()).is_dir() {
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

fn resolve_completion_path(choice: &str, home: Option<&str>) -> PathBuf {
    if let Some(rest) = choice.strip_prefix("~/")
        && let Some(h) = home
    {
        return PathBuf::from(h).join(rest);
    }
    if choice == "~"
        && let Some(h) = home
    {
        return PathBuf::from(h);
    }
    PathBuf::from(choice)
}

fn escape_filename_chars(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if matches!(
            ch,
            ' ' | '\t'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '&'
                | ';'
                | '\''
                | '"'
                | '$'
                | '`'
                | '\\'
                | '|'
                | '*'
                | '?'
                | '<'
                | '>'
                | '!'
                | '#'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_shell_metacharacters_and_expands_tilde_paths() {
        assert_eq!(
            escape_filename_chars("cost $100|a*b?`id`\\x.txt"),
            r"cost\ \$100\|a\*b\?\`id\`\\x.txt"
        );
        assert_eq!(
            resolve_completion_path("~/Documents", Some("/home/alice")),
            PathBuf::from("/home/alice/Documents")
        );
    }
}

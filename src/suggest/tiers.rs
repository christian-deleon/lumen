//! Individual ghost-suggestion tiers and cursor-position classification.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::edit::{QuoteContext, quote_filename_for_shell};
use crate::path_cache::is_slow_path_dir;
use crate::stats::{StatEntry, StatsStore};
use crate::subcommands::dynamic_local_subcommands;
use crate::tree::TreeIndex;

use super::{SuggestScopeStats, expand_leading_alias_prefix};

const MAX_DIR_ENTRIES: usize = 500;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CursorRole<'a> {
    Command(&'a str),
    Subcommand {
        cmd: &'a str,
        sub_prefix: &'a str,
    },
    NestedSubcommand {
        cmd: &'a str,
        sub: &'a str,
        sub2_prefix: &'a str,
    },
    Argument {
        cmd: &'a str,
        arg_prefix: &'a str,
    },
    None,
}

fn history_suffix<'a>(
    entry: &'a str,
    line: &str,
    expanded_prefix: Option<&str>,
) -> Option<&'a str> {
    if entry.len() > line.len() && entry.starts_with(line) {
        return Some(&entry[line.len()..]);
    }
    if let Some(exp) = expanded_prefix
        && entry.len() > exp.len()
        && entry.starts_with(exp)
    {
        return Some(&entry[exp.len()..]);
    }
    None
}

pub(super) fn match_history_frecency(
    line: &str,
    history: &[&str],
    stats: Option<&StatsStore>,
    aliases: &HashMap<String, String>,
    scope_stats: Option<SuggestScopeStats<'_>>,
    now: u64,
) -> Option<String> {
    let expanded_prefix = expand_leading_alias_prefix(line, aliases);
    let use_frecency = stats.is_some();

    if let Some(scopes) = scope_stats {
        if let Some(git_repo) = scopes.git_repo
            && let Some(suffix) = match_scoped_history(
                line,
                expanded_prefix.as_deref(),
                git_repo,
                scopes.directory,
                use_frecency,
                now,
            )
        {
            return Some(suffix);
        }
        if let Some(directory) = scopes.directory
            && let Some(suffix) = match_scoped_history(
                line,
                expanded_prefix.as_deref(),
                directory,
                None,
                use_frecency,
                now,
            )
        {
            return Some(suffix);
        }
    }

    let Some(stats_store) = stats else {
        return history
            .iter()
            .rev()
            .find_map(|&entry| history_suffix(entry, line, expanded_prefix.as_deref()))
            .map(str::to_string);
    };

    let mut best: Option<(&str, f64, u64, usize)> = None;
    let mut seen: HashSet<&str> = HashSet::new();

    for (rev_idx, &entry) in history.iter().rev().enumerate() {
        let Some(suffix) = history_suffix(entry, line, expanded_prefix.as_deref()) else {
            continue;
        };
        if !seen.insert(entry) {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        let fallback_score = 1.0 / (rev_idx as f64 + 2.0);
        let (score, last_seen) = stats_store
            .line_score(entry, now)
            .unwrap_or((fallback_score, 0));
        let rank = (suffix, score, last_seen, usize::MAX - rev_idx);
        if best.is_none_or(|b| is_better_history(rank, b)) {
            best = Some(rank);
        }
    }

    for (entry, stat) in stats_store.iter_lines() {
        let Some(suffix) = history_suffix(entry, line, expanded_prefix.as_deref()) else {
            continue;
        };
        if !seen.insert(entry) {
            continue;
        }
        let rank = (suffix, stat.frecency(now), stat.last_seen, 0);
        if best.is_none_or(|b| is_better_history(rank, b)) {
            best = Some(rank);
        }
    }

    best.map(|(suffix, _, _, _)| suffix.to_string())
}

fn match_scoped_history(
    line: &str,
    expanded_prefix: Option<&str>,
    scope_map: &HashMap<String, StatEntry>,
    dir_tiebreak: Option<&HashMap<String, StatEntry>>,
    use_frecency: bool,
    now: u64,
) -> Option<String> {
    // Tuple: (entry, suffix, score, last_seen, count, in_dir_tiebreak)
    let mut best: Option<(&str, &str, f64, u64, u64, bool)> = None;
    for (entry, &stat) in scope_map {
        let Some(suffix) = history_suffix(entry, line, expanded_prefix) else {
            continue;
        };
        let score = if use_frecency {
            stat.frecency(now)
        } else {
            0.0
        };
        let in_dir = dir_tiebreak.is_some_and(|d| d.contains_key(entry));
        let cand = (
            entry.as_str(),
            suffix,
            score,
            stat.last_seen,
            stat.count,
            in_dir,
        );
        let is_better = match best {
            None => true,
            Some(cur) => {
                if use_frecency {
                    match cand.2.total_cmp(&cur.2) {
                        Ordering::Greater => true,
                        Ordering::Less => false,
                        Ordering::Equal => match (cand.3, cand.5).cmp(&(cur.3, cur.5)) {
                            Ordering::Greater => true,
                            Ordering::Less => false,
                            Ordering::Equal => cand.0 < cur.0,
                        },
                    }
                } else {
                    match (cand.3, cand.4, cand.5).cmp(&(cur.3, cur.4, cur.5)) {
                        Ordering::Greater => true,
                        Ordering::Less => false,
                        Ordering::Equal => cand.0 < cur.0,
                    }
                }
            }
        };
        if is_better {
            best = Some(cand);
        }
    }
    best.map(|(_, suffix, _, _, _, _)| suffix.to_string())
}

fn is_better_history(a: (&str, f64, u64, usize), b: (&str, f64, u64, usize)) -> bool {
    match a.1.total_cmp(&b.1) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => (a.2, a.3) > (b.2, b.3),
    }
}

pub(super) fn match_command(
    prefix: &str,
    commands: &HashSet<String>,
    stats: Option<&StatsStore>,
    now: u64,
) -> Option<String> {
    if prefix.is_empty() || prefix.contains('/') {
        return None;
    }

    let mut best: Option<(&str, f64, u64)> = None;
    for cmd in commands {
        if cmd.len() <= prefix.len() || !cmd.starts_with(prefix) {
            continue;
        }
        let (score, last_seen) = stats
            .and_then(|s| s.command_score(cmd, now))
            .unwrap_or((0.0, 0));
        let cand = (cmd.as_str(), score, last_seen);
        let is_better = match best {
            None => true,
            Some(cur) => match cand.1.total_cmp(&cur.1) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => match cand.2.cmp(&cur.2) {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => (cand.0.len(), cand.0) < (cur.0.len(), cur.0),
                },
            },
        };
        if is_better {
            best = Some(cand);
        }
    }

    best.map(|(cmd, _, _)| cmd[prefix.len()..].to_string())
}

fn pick_best_ranked<'a, F>(candidates: &'a [(String, usize)], mut score_fn: F) -> Option<&'a str>
where
    F: FnMut(&str) -> (f64, u64),
{
    let mut best: Option<(&'a str, f64, u64, usize)> = None;
    for (cand, order) in candidates {
        let (score, last_seen) = score_fn(cand);
        let rank = (cand.as_str(), score, last_seen, *order);
        let is_better = match best {
            None => true,
            Some(cur) => match rank.1.total_cmp(&cur.1) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => match rank.2.cmp(&cur.2) {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => (rank.3, rank.0.len(), rank.0) < (cur.3, cur.0.len(), cur.0),
                },
            },
        };
        if is_better {
            best = Some(rank);
        }
    }
    best.map(|(name, _, _, _)| name)
}

pub(super) fn match_subcommand(
    cmd: &str,
    sub_prefix: &str,
    trees: Option<&TreeIndex>,
    stats: Option<&StatsStore>,
    now: u64,
    cwd: Option<&Path>,
) -> Option<String> {
    if cmd.is_empty() || sub_prefix.is_empty() {
        return None;
    }

    let mut candidates: Vec<(String, usize)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(dir) = cwd {
        for (idx, item) in dynamic_local_subcommands(cmd, dir).into_iter().enumerate() {
            if item.len() > sub_prefix.len()
                && item.starts_with(sub_prefix)
                && seen.insert(item.clone())
            {
                candidates.push((item, idx));
            }
        }
    }

    let base_offset = candidates.len();
    if let Some(index) = trees {
        for (idx, item) in index.subcommands(cmd).iter().enumerate() {
            if item.len() > sub_prefix.len()
                && item.starts_with(sub_prefix)
                && seen.insert(item.clone())
            {
                candidates.push((item.clone(), base_offset + idx));
            }
        }
    }

    let learned_offset = candidates.len();
    if let Some(store) = stats {
        for (idx, item) in store.learned_subcommands(cmd).into_iter().enumerate() {
            if item.len() > sub_prefix.len()
                && item.starts_with(sub_prefix)
                && seen.insert(item.to_string())
            {
                candidates.push((item.to_string(), learned_offset + idx));
            }
        }
    }

    pick_best_ranked(&candidates, |cand| {
        stats
            .and_then(|s| s.subcommand_score(cmd, cand, now))
            .unwrap_or((0.0, 0))
    })
    .map(|sub| sub[sub_prefix.len()..].to_string())
}

pub(super) fn match_nested_subcommand(
    cmd: &str,
    sub: &str,
    sub2_prefix: &str,
    trees: Option<&TreeIndex>,
    stats: Option<&StatsStore>,
    now: u64,
) -> Option<String> {
    if cmd.is_empty() || sub.is_empty() || sub2_prefix.is_empty() {
        return None;
    }

    let mut candidates: Vec<(String, usize)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(index) = trees {
        for (idx, item) in index.nested_subcommands(cmd, sub).iter().enumerate() {
            if item.len() > sub2_prefix.len()
                && item.starts_with(sub2_prefix)
                && seen.insert(item.clone())
            {
                candidates.push((item.clone(), idx));
            }
        }
    }

    let learned_offset = candidates.len();
    if let Some(store) = stats {
        for (idx, item) in store
            .learned_nested_subcommands(cmd, sub)
            .into_iter()
            .enumerate()
        {
            if item.len() > sub2_prefix.len()
                && item.starts_with(sub2_prefix)
                && seen.insert(item.to_string())
            {
                candidates.push((item.to_string(), learned_offset + idx));
            }
        }
    }

    pick_best_ranked(&candidates, |cand| {
        stats
            .and_then(|s| s.nested_subcommand_score(cmd, sub, cand, now))
            .unwrap_or((0.0, 0))
    })
    .map(|sub2| sub2[sub2_prefix.len()..].to_string())
}

pub(super) fn match_path(
    raw_prefix: &str,
    dirs_only: bool,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<String> {
    if raw_prefix.is_empty() || raw_prefix.contains(['*', '?', '\'', '"']) {
        return None;
    }

    let (dir_path, file_prefix) = split_path_prefix(raw_prefix, cwd, home)?;
    if is_slow_path_dir(&dir_path) {
        return None;
    }
    let show_hidden = file_prefix.starts_with('.');
    let entries = fs::read_dir(&dir_path).ok()?;

    let mut best: Option<(String, bool)> = None;
    for entry in entries.take(MAX_DIR_ENTRIES).flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        if name.len() <= file_prefix.len() || !name.starts_with(file_prefix) {
            continue;
        }
        let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
        if dirs_only && !is_dir {
            continue;
        }
        let is_better = match &best {
            None => true,
            Some((cur_name, _)) => {
                (name.len(), name.as_str()) < (cur_name.len(), cur_name.as_str())
            }
        };
        if is_better {
            best = Some((name, is_dir));
        }
    }

    best.map(|(name, is_dir)| {
        let raw_suffix = &name[file_prefix.len()..];
        let mut suffix =
            quote_filename_for_shell(raw_suffix, QuoteContext::Unquoted, raw_prefix.is_empty());
        if is_dir {
            suffix.push('/');
        }
        suffix
    })
}

fn split_path_prefix<'a>(
    raw: &'a str,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<(PathBuf, &'a str)> {
    if let Some(rest) = raw.strip_prefix("~/") {
        let home_dir = PathBuf::from(home?);
        if let Some((dir_part, file_part)) = rest.rsplit_once('/') {
            Some((home_dir.join(dir_part), file_part))
        } else {
            Some((home_dir, rest))
        }
    } else if let Some((dir_part, file_part)) = raw.rsplit_once('/') {
        let dir = if dir_part.is_empty() {
            PathBuf::from("/")
        } else if dir_part.starts_with('/') {
            PathBuf::from(dir_part)
        } else {
            cwd?.join(dir_part)
        };
        Some((dir, file_part))
    } else {
        Some((cwd?.to_path_buf(), raw))
    }
}

pub(super) fn resolve_alias_cmd<'a>(cmd: &'a str, aliases: &'a HashMap<String, String>) -> &'a str {
    let Some(val) = aliases.get(cmd) else {
        return cmd;
    };
    let mut parts = val.split_whitespace();
    let Some(first) = parts.next() else {
        return cmd;
    };
    if first == "sudo" {
        parts.next().unwrap_or(cmd)
    } else {
        first
    }
}

/// Slice the buffer after the last unquoted command separator (`;`, `|`, `&&`, `||`).
pub(super) fn active_segment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut seg_start = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            None => match b {
                b'\\' => i += 1,
                b'\'' | b'"' => quote = Some(b),
                b';' => seg_start = i + 1,
                b'|' => {
                    if bytes.get(i + 1) == Some(&b'|') {
                        i += 1;
                    }
                    seg_start = i + 1;
                }
                b'&' if bytes.get(i + 1) == Some(&b'&') => {
                    i += 1;
                    seg_start = i + 1;
                }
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

    if quote.is_some() {
        return "";
    }
    line[seg_start..].trim_start()
}

pub(super) fn classify_position(segment: &str) -> CursorRole<'_> {
    if segment.is_empty() || segment.ends_with(char::is_whitespace) {
        return CursorRole::None;
    }

    let tokens: Vec<&str> = segment.split_whitespace().collect();
    if tokens.is_empty() {
        return CursorRole::None;
    }

    let mut idx = 0usize;
    while idx + 1 < tokens.len() && is_env_assignment(tokens[idx]) {
        idx += 1;
    }
    if idx + 1 < tokens.len() && tokens[idx] == "sudo" {
        idx += 1;
        while idx + 1 < tokens.len()
            && (tokens[idx].starts_with('-') || is_env_assignment(tokens[idx]))
        {
            idx += 1;
        }
    }

    let rest = &tokens[idx..];
    match rest.len() {
        0 => CursorRole::None,
        1 => {
            if is_env_assignment(rest[0]) {
                CursorRole::None
            } else {
                CursorRole::Command(rest[0])
            }
        }
        2 => CursorRole::Subcommand {
            cmd: rest[0],
            sub_prefix: rest[1],
        },
        3 => CursorRole::NestedSubcommand {
            cmd: rest[0],
            sub: rest[1],
            sub2_prefix: rest[2],
        },
        _ => CursorRole::Argument {
            cmd: rest[0],
            arg_prefix: rest[rest.len() - 1],
        },
    }
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

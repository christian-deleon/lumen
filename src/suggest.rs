//! Multi-tier inline ghost autosuggestions (frecency history, commands, subcommands, paths)
//! and prefix-filtered Up/Down history navigation.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::fuzzy::fuzzy_match_inline;
use crate::stats::StatsStore;
use crate::subcommands::{
    builtin_nested_subcommands, builtin_subcommands, dynamic_local_subcommands,
};

const MAX_DIR_ENTRIES: usize = 500;

/// Inputs needed to compute the best inline ghost suggestion for the current buffer.
pub struct SuggestContext<'a> {
    pub line: &'a str,
    pub cursor_byte: usize,
    pub history: &'a [&'a str],
    pub stats: Option<&'a StatsStore>,
    pub now: u64,
    pub commands: &'a HashSet<String>,
    pub aliases: &'a HashMap<String, String>,
    pub cwd: Option<&'a Path>,
    pub home: Option<&'a str>,
}

/// Compute the ghost suffix for `ctx.line` using a 4-tier fallback:
/// 1. Frecency-ranked history / stats match (or pure recency when `stats` is `None`).
/// 2. Installed command / alias / function / builtin name match (ranked by frecency).
/// 3. Subcommand match (learned + local `justfile`/`Makefile` + built-in catalog, ranked by frecency).
/// 4. Local filesystem path match.
pub fn suggest_ghost(ctx: &SuggestContext<'_>) -> Option<String> {
    if ctx.line.is_empty() || ctx.cursor_byte != ctx.line.len() {
        return None;
    }

    // Tier 1: History + persisted stats lines (including leading-alias prefix expansion).
    if let Some(suffix) =
        match_history_frecency(ctx.line, ctx.history, ctx.stats, ctx.aliases, ctx.now)
    {
        return Some(suffix);
    }

    // Analyze the active command segment (after the last unquoted `;`, `|`, `&&`, `||`).
    let segment = active_segment(ctx.line);
    if segment.is_empty() {
        return None;
    }

    match classify_position(segment) {
        CursorRole::Command(prefix) => {
            if let Some(suffix) = match_command(prefix, ctx.commands, ctx.stats, ctx.now) {
                return Some(suffix);
            }
            if prefix.contains('/') || prefix.starts_with('.') || prefix.starts_with('~') {
                return match_path(prefix, false, ctx.cwd, ctx.home);
            }
            None
        }
        CursorRole::Subcommand { cmd, sub_prefix } => {
            if !sub_prefix.starts_with('-') && !sub_prefix.contains('/') {
                let resolved = resolve_alias_cmd(cmd, ctx.aliases);
                if let Some(suffix) =
                    match_subcommand(resolved, sub_prefix, ctx.stats, ctx.now, ctx.cwd)
                {
                    return Some(suffix);
                }
            }
            if !sub_prefix.starts_with('-') {
                let dirs_only = cmd == "cd" || cmd == "pushd";
                return match_path(sub_prefix, dirs_only, ctx.cwd, ctx.home);
            }
            None
        }
        CursorRole::NestedSubcommand {
            cmd,
            sub,
            sub2_prefix,
        } => {
            if !sub2_prefix.starts_with('-') && !sub2_prefix.contains('/') {
                let resolved = resolve_alias_cmd(cmd, ctx.aliases);
                if let Some(suffix) =
                    match_nested_subcommand(resolved, sub, sub2_prefix, ctx.stats, ctx.now)
                {
                    return Some(suffix);
                }
            }
            if !sub2_prefix.starts_with('-') {
                let dirs_only = cmd == "cd" || cmd == "pushd";
                return match_path(sub2_prefix, dirs_only, ctx.cwd, ctx.home);
            }
            None
        }
        CursorRole::Argument { cmd, arg_prefix } => {
            if arg_prefix.starts_with('-') {
                return None;
            }
            let dirs_only = cmd == "cd" || cmd == "pushd";
            match_path(arg_prefix, dirs_only, ctx.cwd, ctx.home)
        }
        CursorRole::None => None,
    }
}

/// Find the most recent history ghost suffix for `line` when `cursor_byte == line.len()`.
pub fn ghost_suffix<'a>(line: &str, cursor_byte: usize, history: &'a [&'a str]) -> Option<&'a str> {
    if line.is_empty() || cursor_byte != line.len() {
        return None;
    }
    history
        .iter()
        .rev()
        .find(|entry| entry.len() > line.len() && entry.starts_with(line))
        .map(|entry| &entry[line.len()..])
}

/// Expand a leading alias token followed by whitespace (e.g. `"kp -"` -> `"kubectl get pods -"`),
/// preserving any leading `sudo ` wrapper and exact trailing characters.
fn expand_leading_alias_prefix(line: &str, aliases: &HashMap<String, String>) -> Option<String> {
    if aliases.is_empty() {
        return None;
    }
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }

    // Skip optional leading `sudo ` prefix.
    if let Some(after_sudo) = line[pos..].strip_prefix("sudo")
        && after_sudo.starts_with([' ', '\t'])
    {
        pos += 4;
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
    }

    let word_start = pos;
    while pos < bytes.len() && !matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    // Require whitespace after the alias token so partial command prefixes aren't mis-expanded.
    if pos >= bytes.len() {
        return None;
    }

    let word = &line[word_start..pos];
    let expansion = aliases.get(word)?.trim();
    if expansion.is_empty() || expansion == word {
        return None;
    }
    let mut out = String::with_capacity(line.len() + expansion.len());
    out.push_str(&line[..word_start]);
    out.push_str(expansion);
    out.push_str(&line[pos..]);
    Some(out)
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

fn match_history_frecency(
    line: &str,
    history: &[&str],
    stats: Option<&StatsStore>,
    aliases: &HashMap<String, String>,
    now: u64,
) -> Option<String> {
    let expanded_prefix = expand_leading_alias_prefix(line, aliases);
    let Some(stats_store) = stats else {
        return history
            .iter()
            .rev()
            .find_map(|&entry| history_suffix(entry, line, expanded_prefix.as_deref()))
            .map(str::to_string);
    };

    let mut best: Option<(&str, f64, u64, usize)> = None;
    let mut seen: HashSet<&str> = HashSet::new();

    // Scan live Bash history newest-first so brand-new commands from this session are included.
    for (rev_idx, &entry) in history.iter().rev().enumerate() {
        let Some(suffix) = history_suffix(entry, line, expanded_prefix.as_deref()) else {
            continue;
        };
        if !seen.insert(entry) {
            continue;
        }
        // Recency position fallback gives unseen history entries a small decaying score.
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

    // Also scan persisted stats lines (covers commands deduplicated or from other panes).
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

fn is_better_history(a: (&str, f64, u64, usize), b: (&str, f64, u64, usize)) -> bool {
    match a.1.total_cmp(&b.1) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => (a.2, a.3) > (b.2, b.3),
    }
}

fn match_command(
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
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Equal => match cand.2.cmp(&cur.2) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Less => false,
                    std::cmp::Ordering::Equal => (cand.0.len(), cand.0) < (cur.0.len(), cur.0),
                },
            },
        };
        if is_better {
            best = Some(cand);
        }
    }

    best.map(|(cmd, _, _)| cmd[prefix.len()..].to_string())
}

fn match_subcommand(
    cmd: &str,
    sub_prefix: &str,
    stats: Option<&StatsStore>,
    now: u64,
    cwd: Option<&Path>,
) -> Option<String> {
    if cmd.is_empty() || sub_prefix.is_empty() {
        return None;
    }

    // Collect candidates with a static priority index (lower = more common in catalog).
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
    for (idx, &item) in builtin_subcommands(cmd).iter().enumerate() {
        if item.len() > sub_prefix.len()
            && item.starts_with(sub_prefix)
            && seen.insert(item.to_string())
        {
            candidates.push((item.to_string(), base_offset + idx));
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

    let mut best: Option<(&str, f64, u64, usize)> = None;
    for (cand, order) in &candidates {
        let (score, last_seen) = stats
            .and_then(|s| s.subcommand_score(cmd, cand, now))
            .unwrap_or((0.0, 0));
        let rank = (cand.as_str(), score, last_seen, *order);
        let is_better = match best {
            None => true,
            Some(cur) => match rank.1.total_cmp(&cur.1) {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Equal => match rank.2.cmp(&cur.2) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Less => false,
                    std::cmp::Ordering::Equal => {
                        (rank.3, rank.0.len(), rank.0) < (cur.3, cur.0.len(), cur.0)
                    }
                },
            },
        };
        if is_better {
            best = Some(rank);
        }
    }

    best.map(|(sub, _, _, _)| sub[sub_prefix.len()..].to_string())
}

fn match_nested_subcommand(
    cmd: &str,
    sub: &str,
    sub2_prefix: &str,
    stats: Option<&StatsStore>,
    now: u64,
) -> Option<String> {
    if cmd.is_empty() || sub.is_empty() || sub2_prefix.is_empty() {
        return None;
    }

    let mut candidates: Vec<(String, usize)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (idx, &item) in builtin_nested_subcommands(cmd, sub).iter().enumerate() {
        if item.len() > sub2_prefix.len()
            && item.starts_with(sub2_prefix)
            && seen.insert(item.to_string())
        {
            candidates.push((item.to_string(), idx));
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

    let mut best: Option<(&str, f64, u64, usize)> = None;
    for (cand, order) in &candidates {
        let (score, last_seen) = stats
            .and_then(|s| s.nested_subcommand_score(cmd, sub, cand, now))
            .unwrap_or((0.0, 0));
        let rank = (cand.as_str(), score, last_seen, *order);
        let is_better = match best {
            None => true,
            Some(cur) => match rank.1.total_cmp(&cur.1) {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Equal => match rank.2.cmp(&cur.2) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Less => false,
                    std::cmp::Ordering::Equal => {
                        (rank.3, rank.0.len(), rank.0) < (cur.3, cur.0.len(), cur.0)
                    }
                },
            },
        };
        if is_better {
            best = Some(rank);
        }
    }

    best.map(|(sub2, _, _, _)| sub2[sub2_prefix.len()..].to_string())
}

fn match_path(
    raw_prefix: &str,
    dirs_only: bool,
    cwd: Option<&Path>,
    home: Option<&str>,
) -> Option<String> {
    if raw_prefix.is_empty() || raw_prefix.contains(['*', '?', '\'', '"']) {
        return None;
    }

    let (dir_path, file_prefix) = split_path_prefix(raw_prefix, cwd, home)?;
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
        let mut suffix = name[file_prefix.len()..].to_string();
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

fn resolve_alias_cmd<'a>(cmd: &'a str, aliases: &'a HashMap<String, String>) -> &'a str {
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

#[derive(Debug, PartialEq, Eq)]
enum CursorRole<'a> {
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

/// Slice the buffer after the last unquoted command separator (`;`, `|`, `&&`, `||`).
fn active_segment(line: &str) -> &str {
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

fn classify_position(segment: &str) -> CursorRole<'_> {
    if segment.is_empty() || segment.ends_with(char::is_whitespace) {
        return CursorRole::None;
    }

    let tokens: Vec<&str> = segment.split_whitespace().collect();
    if tokens.is_empty() {
        return CursorRole::None;
    }

    // Skip leading env assignments (`FOO=1`) and `sudo` (with flags).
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

/// Extract the prefix of `ghost` accepted by a single "accept next word" action
/// (`Alt+Right` / `Alt+F` / `Ctrl+Right`): leading whitespace/delimiters plus one word.
pub fn next_suggestion_word(ghost: &str) -> &str {
    if ghost.is_empty() {
        return "";
    }
    let mut chars = ghost.char_indices().peekable();
    while let Some(&(_, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
        } else {
            break;
        }
    }
    if chars.peek().is_none() {
        return ghost;
    }
    let mut end = ghost.len();
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() {
            end = idx;
            break;
        }
        if ch == '/' {
            chars.next();
            end = chars.peek().map_or(ghost.len(), |&(next_idx, _)| next_idx);
            break;
        }
        chars.next();
    }
    &ghost[..end]
}

/// Stateful prefix-filtered `Up` / `Down` history navigator.
#[derive(Debug, Default, Clone)]
pub struct PrefixSearch {
    active: Option<ActiveSearch>,
}

#[derive(Debug, Clone)]
struct ActiveSearch {
    prefix: String,
    matches: Vec<String>,
    index: Option<usize>,
}

impl PrefixSearch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.active = None;
    }

    /// Step backward (older) through history entries starting with the user's initial line
    /// or its leading alias expansion.
    pub fn step_up_with_aliases(
        &mut self,
        current_line: &str,
        history: &[&str],
        aliases: &HashMap<String, String>,
    ) -> Option<String> {
        let needs_init = match &self.active {
            None => true,
            Some(state) => {
                let expected = state
                    .index
                    .and_then(|i| state.matches.get(i))
                    .map_or(state.prefix.as_str(), String::as_str);
                expected != current_line
            }
        };

        if needs_init {
            let expanded_prefix = expand_leading_alias_prefix(current_line, aliases);
            let mut seen = HashSet::new();
            let mut matches = Vec::new();
            for &entry in history.iter().rev() {
                let direct_match = entry.starts_with(current_line) && entry != current_line;
                let alias_match = expanded_prefix
                    .as_deref()
                    .is_some_and(|exp| entry.starts_with(exp) && entry != exp);
                if (direct_match || alias_match) && seen.insert(entry) {
                    matches.push(entry.to_string());
                }
            }
            self.active = Some(ActiveSearch {
                prefix: current_line.to_string(),
                matches,
                index: None,
            });
        }

        let state = self.active.as_mut()?;
        let next_idx = match state.index {
            None => 0,
            Some(i) => i + 1,
        };
        let entry = state.matches.get(next_idx)?.clone();
        state.index = Some(next_idx);
        Some(entry)
    }

    /// Step backward (older) through history entries starting with the user's initial line.
    pub fn step_up(&mut self, current_line: &str, history: &[&str]) -> Option<String> {
        let empty = HashMap::new();
        self.step_up_with_aliases(current_line, history, &empty)
    }

    /// Step forward (newer) through matching entries, returning to the original typed prefix
    /// once past the most recent match.
    pub fn step_down(&mut self, current_line: &str) -> Option<String> {
        let state = self.active.as_mut()?;
        let idx = state.index?;
        if state.matches.get(idx).map(String::as_str) != Some(current_line) {
            self.active = None;
            return None;
        }
        if idx == 0 {
            state.index = None;
            Some(state.prefix.clone())
        } else {
            state.index = Some(idx - 1);
            Some(state.matches[idx - 1].clone())
        }
    }
}

/// Inputs for computing ranked inline fuzzy replacement suggestions (e.g. `kugesec` -> `kubectl get secrets`).
pub struct FuzzySuggestContext<'a> {
    pub line: &'a str,
    pub cursor_byte: usize,
    pub history: &'a [&'a str],
    pub stats: Option<&'a StatsStore>,
    pub now: u64,
    pub commands: &'a HashSet<String>,
    pub aliases: &'a HashMap<String, String>,
    pub catalog: &'a [String],
    pub limit: usize,
}

/// Compute top-`limit` fuzzy replacement candidates across history, persisted stats,
/// subcommand catalog/cached trees, and installed commands.
#[allow(clippy::too_many_lines)]
pub fn suggest_fuzzy(ctx: &FuzzySuggestContext<'_>) -> Vec<String> {
    if ctx.limit == 0 || ctx.cursor_byte != ctx.line.len() {
        return Vec::new();
    }
    let trimmed = ctx.line.trim();
    if trimmed.chars().filter(|c| !c.is_whitespace()).count() < 3 {
        return Vec::new();
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with('.')
        || trimmed.starts_with('~')
        || trimmed.contains(['|', ';', '&', '>', '<', '$', '`', '\'', '"'])
    {
        return Vec::new();
    }
    // Don't fuzzy-replace a valid standalone command name the user just finished typing.
    if !trimmed.contains(char::is_whitespace) && ctx.commands.contains(trimmed) {
        return Vec::new();
    }

    let expanded_query = expand_leading_alias_prefix(trimmed, ctx.aliases);
    let best_inline = |entry: &str| {
        let direct = fuzzy_match_inline(trimmed, entry);
        let via_alias = expanded_query
            .as_deref()
            .and_then(|eq| fuzzy_match_inline(eq, entry));
        match (direct, via_alias) {
            (Some(a), Some(b)) => Some(if b.score > a.score { b } else { a }),
            (a, b) => a.or(b),
        }
    };

    let mut seen: HashSet<&str> = HashSet::new();
    // (candidate, combined_score, is_history, frecency_bits)
    let mut scored: Vec<(&str, i32, bool, u64)> = Vec::new();

    // 1. Live Bash history (newest first).
    for (rev_idx, &entry) in ctx.history.iter().rev().enumerate() {
        let entry = entry.trim();
        if entry.is_empty() || !seen.insert(entry) {
            continue;
        }
        if let Some(m) = best_inline(entry) {
            let frec = ctx
                .stats
                .and_then(|s| s.line_score(entry, ctx.now))
                .map_or(0.0, |(sc, _)| sc);
            #[allow(clippy::cast_possible_truncation)]
            let frec_bonus = (frec.ln_1p() * 14.0).min(45.0) as i32;
            let recency_bonus = if rev_idx < 25 {
                12
            } else if rev_idx < 100 {
                6
            } else {
                0
            };
            scored.push((
                entry,
                m.score + 20 + frec_bonus + recency_bonus,
                true,
                frec.to_bits(),
            ));
        }
    }

    // 2. Persisted stats lines (covers commands from other tmux panes).
    if let Some(stats) = ctx.stats {
        for (entry, stat) in stats.iter_lines() {
            if entry.is_empty() || !seen.insert(entry) {
                continue;
            }
            if let Some(m) = best_inline(entry) {
                let frec = stat.frecency(ctx.now);
                #[allow(clippy::cast_possible_truncation)]
                let frec_bonus = (frec.ln_1p() * 14.0).min(45.0) as i32;
                scored.push((entry, m.score + 18 + frec_bonus, true, frec.to_bits()));
            }
        }
    }

    // 3. Built-in subcommand catalog + cached CLI help trees (unseen commands).
    for entry in ctx.catalog {
        let entry = entry.as_str();
        let root_cmd = entry.split_whitespace().next().unwrap_or("");
        if !ctx.commands.is_empty() && !ctx.commands.contains(root_cmd) {
            continue;
        }
        if !seen.insert(entry) {
            continue;
        }
        if let Some(m) = best_inline(entry) {
            let cmd_frec = ctx
                .stats
                .and_then(|s| s.command_score(root_cmd, ctx.now))
                .map_or(0.0, |(sc, _)| sc);
            #[allow(clippy::cast_possible_truncation)]
            let cmd_bonus = (cmd_frec.ln_1p() * 6.0).min(20.0) as i32;
            scored.push((entry, m.score + cmd_bonus, false, cmd_frec.to_bits()));
        }
    }

    // 4. Installed single-word commands (only when query has no spaces).
    if !trimmed.contains(char::is_whitespace) {
        for cmd in ctx.commands {
            let entry = cmd.as_str();
            if !seen.insert(entry) {
                continue;
            }
            if let Some(m) = fuzzy_match_inline(trimmed, entry) {
                let cmd_frec = ctx
                    .stats
                    .and_then(|s| s.command_score(entry, ctx.now))
                    .map_or(0.0, |(sc, _)| sc);
                #[allow(clippy::cast_possible_truncation)]
                let cmd_bonus = (cmd_frec.ln_1p() * 8.0).min(24.0) as i32;
                scored.push((entry, m.score - 4 + cmd_bonus, false, cmd_frec.to_bits()));
            }
        }
    }

    scored.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| a.0.len().cmp(&b.0.len()))
            .then_with(|| a.0.cmp(b.0))
    });

    scored
        .into_iter()
        .take(ctx.limit)
        .map(|(s, _, _, _)| s.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use tempfile::tempdir;

    use super::*;

    fn cmd_set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn ghost_picks_most_recent_longer_prefix_match_at_eol() {
        let history = [
            "kubectl get pods -A",
            "git status",
            "kubectl get nodes -o wide",
            "kubectl get",
        ];
        assert_eq!(ghost_suffix("kubectl g", 9, &history), Some("et"));
        assert_eq!(
            ghost_suffix("kubectl get ", 12, &history),
            Some("nodes -o wide")
        );
    }

    #[test]
    fn ghost_suppressed_when_empty_or_cursor_mid_line() {
        let history = ["git status --short"];
        assert_eq!(ghost_suffix("", 0, &history), None);
        assert_eq!(ghost_suffix("git", 2, &history), None);
        assert_eq!(ghost_suffix("git status --short", 18, &history), None);
    }

    #[test]
    fn suggest_ghost_falls_back_to_installed_commands_and_ranks_by_frecency() {
        let now = 1_700_000_000;
        let commands = cmd_set(&["kubectl", "kubectx", "kubens", "kubectl-convert"]);
        let aliases = HashMap::new();

        // Cold start (no history, no stats): shortest command wins ("kubens" vs "kubectl" -> "kube" -> "kubens" len 6).
        let ctx = SuggestContext {
            line: "kube",
            cursor_byte: 4,
            history: &[],
            stats: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx).as_deref(), Some("ns"));

        // With frecency stats where `kubectl` is used frequently, `kube` suggests `ctl`.
        let mut stats = StatsStore::new();
        for _ in 0..10 {
            stats.record("kubectl get pods", now - 100);
        }
        let ctx_ranked = SuggestContext {
            line: "kube",
            cursor_byte: 4,
            history: &[],
            stats: Some(&stats),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        // Tier 1 matches the persisted line `kubectl get pods`!
        assert_eq!(suggest_ghost(&ctx_ranked).as_deref(), Some("ctl get pods"));

        // Chained after `sudo `, Tier 1 has no `sudo kube*`, so Tier 2 picks `kubectl` by frecency!
        let ctx_sudo = SuggestContext {
            line: "sudo kube",
            cursor_byte: 9,
            history: &[],
            stats: Some(&stats),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx_sudo).as_deref(), Some("ctl"));
    }

    #[test]
    fn suggest_ghost_ranks_history_by_frecency_over_one_off_recent() {
        let now = 1_700_000_000;
        let mut stats = StatsStore::new();
        for i in 0..20 {
            stats.record("git status", now - 3_600 - i);
        }
        stats.record("git stash", now - 10);

        let history = ["git status", "git stash"];
        let commands = HashSet::new();
        let aliases = HashMap::new();

        let ctx = SuggestContext {
            line: "git st",
            cursor_byte: 6,
            history: &history,
            stats: Some(&stats),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx).as_deref(), Some("atus"));
    }

    #[test]
    fn suggest_ghost_completes_subcommands_including_aliases_and_frecency() {
        let now = 1_700_000_000;
        let commands = cmd_set(&["kubectl", "k"]);
        let mut aliases = HashMap::new();
        aliases.insert("k".to_string(), "kubectl".to_string());

        // Cold start: `kubectl g` -> `et` from built-in catalog.
        let ctx = SuggestContext {
            line: "kubectl g",
            cursor_byte: 9,
            history: &[],
            stats: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx).as_deref(), Some("et"));

        // Alias `k d` -> resolves to `kubectl`, suggests `escribe` (catalog order).
        let ctx_alias = SuggestContext {
            line: "k d",
            cursor_byte: 3,
            history: &[],
            stats: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx_alias).as_deref(), Some("escribe"));

        // Alias-aware history frecency: if user runs `kubectl delete pod foo` often, `k d`
        // matches the expanded history entry and suggests the full suffix `elete pod foo`.
        let mut stats = StatsStore::new();
        for _ in 0..5 {
            stats.record("kubectl delete pod foo", now - 60);
        }
        let ctx_freq = SuggestContext {
            line: "k d",
            cursor_byte: 3,
            history: &[],
            stats: Some(&stats),
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx_freq).as_deref(), Some("elete pod foo"));

        // Nested subcommands: `flux resume kus` -> `tomization`, `k get po` -> `ds`.
        let ctx_flux = SuggestContext {
            line: "flux resume kus",
            cursor_byte: 15,
            history: &[],
            stats: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx_flux).as_deref(), Some("tomization"));

        let ctx_k_pods = SuggestContext {
            line: "k get po",
            cursor_byte: 8,
            history: &[],
            stats: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx_k_pods).as_deref(), Some("ds"));
    }

    #[test]
    fn suggest_ghost_discovers_local_justfile_recipes_and_paths() {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("justfile"), "deploy:\n    echo ok\n").expect("write");
        fs::create_dir(dir.path().join("manifests")).expect("mkdir");
        fs::write(dir.path().join("main.rs"), "").expect("write");

        let now = 1_700_000_000;
        let commands = cmd_set(&["just", "cd", "cat"]);
        let aliases = HashMap::new();

        let ctx_just = SuggestContext {
            line: "just dep",
            cursor_byte: 8,
            history: &[],
            stats: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx_just).as_deref(), Some("loy"));

        // `cd ma` prefers directories (`manifests/`) over `main.rs`.
        let ctx_cd = SuggestContext {
            line: "cd ma",
            cursor_byte: 5,
            history: &[],
            stats: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx_cd).as_deref(), Some("nifests/"));

        // `cat ma` picks shortest match (`main.rs`).
        let ctx_cat = SuggestContext {
            line: "cat ma",
            cursor_byte: 6,
            history: &[],
            stats: None,
            now,
            commands: &commands,
            aliases: &aliases,
            cwd: Some(dir.path()),
            home: None,
        };
        assert_eq!(suggest_ghost(&ctx_cat).as_deref(), Some("in.rs"));
    }

    #[test]
    fn next_word_consumes_leading_spaces_and_one_token() {
        assert_eq!(
            next_suggestion_word(" --namespace kube-system"),
            " --namespace"
        );
        assert_eq!(next_suggestion_word("status --short"), "status");
        assert_eq!(next_suggestion_word("path/to/file.rs arg2"), "path/");
        assert_eq!(next_suggestion_word("   "), "   ");
    }

    #[test]
    fn prefix_search_walks_unique_matching_entries_and_returns_to_prefix() {
        let history = [
            "kubectl get pods",
            "ls -la",
            "kubectl logs deploy/api",
            "kubectl logs deploy/api",
            "git status",
            "kubectl describe node n1",
        ];
        let mut nav = PrefixSearch::new();

        assert_eq!(
            nav.step_up("kubectl ", &history).as_deref(),
            Some("kubectl describe node n1")
        );
        assert_eq!(
            nav.step_up("kubectl describe node n1", &history).as_deref(),
            Some("kubectl logs deploy/api")
        );
        assert_eq!(
            nav.step_up("kubectl logs deploy/api", &history).as_deref(),
            Some("kubectl get pods")
        );
        assert_eq!(nav.step_up("kubectl get pods", &history), None);

        assert_eq!(
            nav.step_down("kubectl get pods").as_deref(),
            Some("kubectl logs deploy/api")
        );
        assert_eq!(
            nav.step_down("kubectl logs deploy/api").as_deref(),
            Some("kubectl describe node n1")
        );
        assert_eq!(
            nav.step_down("kubectl describe node n1").as_deref(),
            Some("kubectl ")
        );
        assert_eq!(nav.step_down("kubectl "), None);
    }

    #[test]
    fn prefix_search_resets_automatically_when_user_edits_line() {
        let history = ["git commit -m a", "cargo test", "git status"];
        let mut nav = PrefixSearch::new();

        assert_eq!(nav.step_up("git ", &history).as_deref(), Some("git status"));
        assert_eq!(
            nav.step_up("cargo ", &history).as_deref(),
            Some("cargo test")
        );
    }

    #[test]
    fn suggest_fuzzy_matches_unseen_catalog_command_for_kugesec() {
        let commands = HashSet::from(["kubectl".to_string(), "git".to_string()]);
        let catalog = crate::subcommands::builtin_command_paths();
        let empty_aliases = HashMap::new();
        let results = suggest_fuzzy(&FuzzySuggestContext {
            line: "kugesec",
            cursor_byte: 7,
            history: &["git status", "cargo check"],
            stats: None,
            now: 1_000_000,
            commands: &commands,
            aliases: &empty_aliases,
            catalog: &catalog,
            limit: 5,
        });
        assert_eq!(
            results.first().map(String::as_str),
            Some("kubectl get secrets")
        );
    }

    #[test]
    fn suggest_fuzzy_matches_spaced_fragments_and_prefers_history_with_frecency() {
        let mut stats = StatsStore::new();
        stats.record("kubectl get secrets -n prod", 1_000_000);
        stats.record("kubectl get secrets -n prod", 1_000_010);
        let commands = HashSet::from(["kubectl".to_string()]);
        let catalog = crate::subcommands::builtin_command_paths();
        let empty_aliases = HashMap::new();
        let results = suggest_fuzzy(&FuzzySuggestContext {
            line: "ku g sec",
            cursor_byte: 8,
            history: &["kubectl get secrets -n prod", "kubectl get services"],
            stats: Some(&stats),
            now: 1_000_020,
            commands: &commands,
            aliases: &empty_aliases,
            catalog: &catalog,
            limit: 5,
        });
        assert_eq!(
            results.first().map(String::as_str),
            Some("kubectl get secrets -n prod")
        );
    }

    #[test]
    fn suggest_fuzzy_skips_paths_pipes_and_exact_single_commands() {
        let commands = HashSet::from(["kubectl".to_string(), "echo".to_string()]);
        let catalog = crate::subcommands::builtin_command_paths();
        let empty_aliases = HashMap::new();
        for line in ["./script", "/usr/bin/env", "echo hi | grep h", "kubectl"] {
            let results = suggest_fuzzy(&FuzzySuggestContext {
                line,
                cursor_byte: line.len(),
                history: &["kubectl get secrets"],
                stats: None,
                now: 1_000_000,
                commands: &commands,
                aliases: &empty_aliases,
                catalog: &catalog,
                limit: 5,
            });
            assert!(
                results.is_empty(),
                "expected empty for '{line}', got {results:?}"
            );
        }
    }

    #[test]
    fn alias_aware_ghost_fuzzy_and_prefix_search_match_expanded_history() {
        let aliases = HashMap::from([
            ("kp".to_string(), "kubectl get pods".to_string()),
            ("k".to_string(), "kubectl".to_string()),
        ]);
        let commands = HashSet::from(["kubectl".to_string(), "kp".to_string(), "k".to_string()]);
        let history = &["kubectl get pods -n kube-system", "git status"];

        // Ghost suggestion: typing `kp -` suggests `n kube-system` from expanded history.
        let ghost = suggest_ghost(&SuggestContext {
            line: "kp -",
            cursor_byte: 4,
            history,
            stats: None,
            now: 1_000,
            commands: &commands,
            aliases: &aliases,
            cwd: None,
            home: None,
        });
        assert_eq!(ghost.as_deref(), Some("n kube-system"));

        // Prefix Up search: pressing Up on `kp -n` recalls `kubectl get pods -n kube-system`.
        let mut nav = PrefixSearch::new();
        assert_eq!(
            nav.step_up_with_aliases("kp -n", history, &aliases)
                .as_deref(),
            Some("kubectl get pods -n kube-system")
        );

        // Fuzzy suggestion: typing `kp kube` matches `kubectl get pods -n kube-system`.
        let fuzzy = suggest_fuzzy(&FuzzySuggestContext {
            line: "kp kube",
            cursor_byte: 7,
            history,
            stats: None,
            now: 1_000,
            commands: &commands,
            aliases: &aliases,
            catalog: &[],
            limit: 5,
        });
        assert_eq!(
            fuzzy.first().map(String::as_str),
            Some("kubectl get pods -n kube-system")
        );
    }
}

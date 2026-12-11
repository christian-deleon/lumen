//! Offline command and subcommand typo detection and correction.
//!
//! Uses restricted Damerau-Levenshtein (Optimal String Alignment) with length-adaptive
//! cutoffs, QWERTY/transposition weighting, and frecency tie-breaking — completely offline
//! with zero network calls, subprocesses, or SQLite I/O on the keystroke path.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use crate::path_cache::is_slow_path_dir;
use crate::shell::{
    ArgKind, CommandSegment, find_subcommand_slots, is_glob, is_number, is_plain_subcommand_token,
    is_url, is_wrapper_command, parse as parse_shell, replace_spans, resolve_alias_target,
};
use crate::stats::StatsStore;
use crate::subcommands::dynamic_local_subcommands;
use crate::suggest::SuggestScopeStats;
use crate::tree::TreeIndex;

/// Inputs for computing an offline typo correction for a command line.
pub struct TypoContext<'a> {
    pub line: &'a str,
    /// `Some(byte_offset)` while typing interactively (enables prefix grace at cursor);
    /// `None` for post-failure analysis after a command exits non-zero.
    pub cursor_byte: Option<usize>,
    /// Valid command names (`$PATH` binaries, shell builtins, shell functions).
    pub commands: &'a HashSet<String>,
    /// Active Bash aliases.
    pub aliases: &'a HashMap<String, String>,
    /// Cached `--help` subcommand trees.
    pub trees: Option<&'a TreeIndex>,
    /// In-memory frecency and learned-subcommand stats.
    pub stats: Option<&'a StatsStore>,
    /// Per-scope (git repo / directory) command stats for tie-breaking.
    pub scope_stats: SuggestScopeStats<'a>,
    /// Recent command history (oldest-to-newest).
    pub history: &'a [&'a str],
    /// Current working directory for local `justfile` / `Makefile` discovery.
    pub cwd: Option<&'a Path>,
    /// Current epoch seconds for frecency decay.
    pub now: u64,
}

/// A suggested typo correction with the patched line and individual token replacements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypoFix {
    pub fixed_line: String,
    pub changed_tokens: Vec<(Range<usize>, String)>,
}

/// Reusable DP scratch buffers for zero-allocation edit-distance scanning.
#[derive(Default)]
pub struct TypoScratch {
    prev2: Vec<usize>,
    prev1: Vec<usize>,
    curr: Vec<usize>,
}

/// Compute an offline typo correction for `ctx.line`, or `None` if no confident fix exists.
#[must_use]
pub fn suggest_typo_fix(ctx: &TypoContext<'_>, scratch: &mut TypoScratch) -> Option<TypoFix> {
    if ctx.line.trim().is_empty() {
        return None;
    }

    let parsed = parse_shell(ctx.line);
    if parsed.unclosed_quote {
        return None;
    }

    let mut edits: Vec<(Range<usize>, String)> = Vec::new();

    for seg in &parsed.segments {
        fix_segment(ctx, seg, scratch, &mut edits);
    }

    if edits.is_empty() {
        return None;
    }

    let fixed_line = replace_spans(ctx.line, edits.clone());
    if fixed_line == ctx.line {
        return None;
    }

    Some(TypoFix {
        fixed_line,
        changed_tokens: edits,
    })
}

fn fix_segment(
    ctx: &TypoContext<'_>,
    seg: &CommandSegment,
    scratch: &mut TypoScratch,
    edits: &mut Vec<(Range<usize>, String)>,
) {
    let Some((effective_cmd, arg_start_idx)) = fix_command_token(ctx, seg, scratch, edits) else {
        return;
    };
    fix_subcommand_tokens(ctx, seg, &effective_cmd, arg_start_idx, scratch, edits);
}

fn fix_command_token(
    ctx: &TypoContext<'_>,
    seg: &CommandSegment,
    scratch: &mut TypoScratch,
    edits: &mut Vec<(Range<usize>, String)>,
) -> Option<(String, usize)> {
    let cmd = seg.command.as_ref()?;
    if cmd.quoted_or_escaped || cmd.text.is_empty() || cmd.text.contains('/') {
        return None;
    }

    let is_known_cmd = ctx.commands.contains(&cmd.text)
        || (!seg.bypasses_aliases() && ctx.aliases.contains_key(&cmd.text));
    if is_known_cmd {
        return Some((cmd.text.clone(), 0));
    }

    if is_active_command_prefix(ctx, &cmd.text, cmd.range.end) {
        return None;
    }
    let fixed_cmd = find_best_command(ctx, &cmd.text, !seg.bypasses_aliases(), scratch)?;
    edits.push((cmd.range.clone(), fixed_cmd.clone()));

    if !is_wrapper_command(&fixed_cmd) {
        return Some((fixed_cmd, 0));
    }

    // Chained wrapper typo (e.g. `suod gti status`): inspect first plain arg as command.
    let mut idx = 0usize;
    while idx < seg.args.len()
        && matches!(seg.args[idx].kind, ArgKind::Flag | ArgKind::FlagWithValue)
    {
        idx += 1;
    }
    let next_arg = seg.args.get(idx)?;
    if next_arg.kind != ArgKind::Plain {
        return None;
    }
    let next_word = &ctx.line[next_arg.range.clone()];
    let next_known = ctx.commands.contains(next_word) || ctx.aliases.contains_key(next_word);
    if next_known {
        return Some((next_word.to_string(), idx + 1));
    }
    if is_active_command_prefix(ctx, next_word, next_arg.range.end) {
        return None;
    }
    let fixed_next = find_best_command(ctx, next_word, true, scratch)?;
    edits.push((next_arg.range.clone(), fixed_next.clone()));
    Some((fixed_next, idx + 1))
}

fn fix_subcommand_tokens(
    ctx: &TypoContext<'_>,
    seg: &CommandSegment,
    effective_cmd: &str,
    arg_start_idx: usize,
    scratch: &mut TypoScratch,
    edits: &mut Vec<(Range<usize>, String)>,
) {
    let alias_val = if seg.bypasses_aliases() {
        None
    } else {
        ctx.aliases.get(effective_cmd).map(String::as_str)
    };
    let resolved = resolve_alias_target(effective_cmd, alias_val);
    let root = resolved.resolved.as_str();

    let candidates = collect_subcommand_candidates(ctx, root);
    if candidates.auth.is_empty() && candidates.learned.is_empty() {
        return;
    }

    let sub_seg = if arg_start_idx == 0 {
        seg.clone()
    } else {
        let mut s = seg.clone();
        s.args = seg.args[arg_start_idx..].to_vec();
        s
    };

    let is_valid_sub = |word: &str| {
        candidates.auth.iter().any(|s| s == word)
            || (!candidates.has_authoritative_tree
                && candidates.learned.iter().any(|(s, _)| s == word))
            || ctx.commands.contains(&format!("{root}-{word}"))
    };
    let is_valid_nested = |sub: &str, word: &str| {
        let auth_nested = ctx
            .trees
            .map_or(&[][..], |t| t.nested_subcommands(root, sub));
        if auth_nested.is_empty() {
            ctx.stats
                .is_some_and(|s| s.has_nested_subcommand(root, sub, word))
        } else {
            auth_nested.iter().any(|s| s == word)
        }
    };

    let slots = find_subcommand_slots(
        ctx.line,
        &sub_seg,
        &resolved.baked_subcommands,
        is_valid_sub,
        is_valid_nested,
    );

    let mut active_sub = resolved.baked_subcommands.first().cloned();

    if let Some(ref prim_range) = slots.primary {
        let word = &ctx.line[prim_range.clone()];
        if is_valid_sub(word) {
            active_sub = Some(word.to_string());
        } else if is_subcommand_typo_eligible(word)
            && !is_active_sub_prefix(ctx, root, word, prim_range.end, &candidates)
            && let Some(fixed_sub) = find_best_subcommand(ctx, root, word, &candidates, scratch)
        {
            edits.push((prim_range.clone(), fixed_sub.clone()));
            active_sub = Some(fixed_sub);
        } else {
            return;
        }
    }

    if let (Some(sub_name), Some(nested_range)) = (active_sub.as_deref(), slots.nested.as_ref()) {
        let word = &ctx.line[nested_range.clone()];
        let auth_nested: Vec<String> = ctx
            .trees
            .map(|t| t.nested_subcommands(root, sub_name).to_vec())
            .unwrap_or_default();
        if auth_nested.is_empty()
            || is_valid_nested(sub_name, word)
            || !is_subcommand_typo_eligible(word)
        {
            return;
        }
        if ctx.cursor_byte == Some(nested_range.end)
            && auth_nested.iter().any(|s| s.starts_with(word))
        {
            return;
        }
        if let Some(fixed_nested) =
            find_best_nested_subcommand(ctx, root, sub_name, word, &auth_nested, scratch)
        {
            edits.push((nested_range.clone(), fixed_nested));
        }
    }
}

fn is_subcommand_typo_eligible(word: &str) -> bool {
    word.len() >= 2
        && is_plain_subcommand_token(word)
        && !is_url(word)
        && !is_glob(word)
        && !is_number(word)
}

fn is_active_command_prefix(ctx: &TypoContext<'_>, word: &str, token_end: usize) -> bool {
    if ctx.cursor_byte != Some(token_end) {
        return false;
    }
    ctx.commands.iter().any(|c| c.starts_with(word))
        || ctx.aliases.keys().any(|a| a.starts_with(word))
}

struct SubcommandCandidates {
    auth: Vec<String>,
    has_authoritative_tree: bool,
    learned: Vec<(String, u64)>,
}

fn is_active_sub_prefix(
    ctx: &TypoContext<'_>,
    root: &str,
    word: &str,
    token_end: usize,
    candidates: &SubcommandCandidates,
) -> bool {
    if ctx.cursor_byte != Some(token_end) {
        return false;
    }
    if candidates.auth.iter().any(|s| s.starts_with(word))
        || (!candidates.has_authoritative_tree
            && candidates.learned.iter().any(|(s, _)| s.starts_with(word)))
    {
        return true;
    }
    let plugin_prefix = format!("{root}-{word}");
    ctx.commands.iter().any(|b| b.starts_with(&plugin_prefix))
}

fn collect_subcommand_candidates(ctx: &TypoContext<'_>, root: &str) -> SubcommandCandidates {
    let mut auth = Vec::new();
    let mut seen = HashSet::new();
    let mut has_authoritative_tree = false;

    if let Some(trees) = ctx.trees {
        for sub in trees.subcommands(root) {
            has_authoritative_tree = true;
            if seen.insert(sub.clone()) {
                auth.push(sub.clone());
            }
        }
    }
    if let Some(dir) = ctx.cwd
        && matches!(root, "just" | "make")
        && !is_slow_path_dir(dir)
    {
        for sub in dynamic_local_subcommands(root, dir) {
            has_authoritative_tree = true;
            if seen.insert(sub.clone()) {
                auth.push(sub);
            }
        }
    }
    let plugin_prefix = format!("{root}-");
    for bin in ctx.commands {
        if let Some(sub) = bin.strip_prefix(&plugin_prefix)
            && !sub.is_empty()
            && is_plain_subcommand_token(sub)
            && seen.insert(sub.to_string())
        {
            auth.push(sub.to_string());
        }
    }

    let mut learned: Vec<(String, u64)> = Vec::new();
    if !has_authoritative_tree && let Some(stats) = ctx.stats {
        for sub in stats.learned_subcommands(root) {
            if seen.insert(sub.to_string()) {
                let count = stats.subcommand_count(root, sub);
                if count >= 2 {
                    learned.push((sub.to_string(), count));
                }
            }
        }
    }

    SubcommandCandidates {
        auth,
        has_authoritative_tree,
        learned,
    }
}

fn find_best_command<'a>(
    ctx: &TypoContext<'a>,
    word: &str,
    include_aliases: bool,
    scratch: &mut TypoScratch,
) -> Option<String> {
    let max_dist = max_edit_distance(word.len());
    if max_dist == 0 {
        return None;
    }

    let mut best: Option<(i32, &'a str)> = None;
    let mut consider = |cand: &'a str, is_alias: bool| {
        if cand.len() < 2 || cand.eq_ignore_ascii_case(word) {
            return;
        }
        let Some(dist) = osa_distance(word, cand, max_dist, scratch) else {
            return;
        };
        if dist == 0 {
            return;
        }
        let frec = command_frecency(ctx, cand);
        if word.len() == 2 && (!is_pure_transposition(word, cand) || frec <= 0.0) {
            return;
        }
        let mut score = rank_candidate(word, cand, dist, frec);
        if is_alias {
            score -= 60;
        }
        if best.is_none_or(|(b_score, b_cand)| (score, cand) < (b_score, b_cand)) {
            best = Some((score, cand));
        }
    };

    for cmd in ctx.commands {
        consider(cmd, false);
    }
    if include_aliases {
        for alias in ctx.aliases.keys() {
            consider(alias, true);
        }
    }

    best.map(|(_, s)| s.to_string())
}

fn find_best_subcommand(
    ctx: &TypoContext<'_>,
    root: &str,
    word: &str,
    candidates: &SubcommandCandidates,
    scratch: &mut TypoScratch,
) -> Option<String> {
    let max_dist = max_edit_distance(word.len());
    if max_dist == 0 {
        return None;
    }

    let mut best: Option<(i32, &str)> = None;

    for cand in &candidates.auth {
        if cand.len() < 2 || cand.eq_ignore_ascii_case(word) {
            continue;
        }
        let Some(dist) = osa_distance(word, cand, max_dist, scratch) else {
            continue;
        };
        if dist == 0 {
            continue;
        }
        let frec = ctx
            .stats
            .and_then(|s| s.subcommand_score(root, cand, ctx.now))
            .map_or(0.0, |(f, _)| f);
        if word.len() == 2 && (!is_pure_transposition(word, cand) || frec <= 0.0) {
            continue;
        }
        let score = rank_candidate(word, cand, dist, frec);
        if best.is_none_or(|(b_score, b_cand)| (score, cand.as_str()) < (b_score, b_cand)) {
            best = Some((score, cand.as_str()));
        }
    }

    // Also consider learned subcommands with repeated usage (>= 2) when no authoritative
    // TreeIndex / local recipe exists for `root`.
    let learned_max = max_dist.min(if word.len() >= 5 { 2 } else { 1 });
    for (cand, count) in &candidates.learned {
        if *count < 2 || cand.len() < 2 || cand.eq_ignore_ascii_case(word) {
            continue;
        }
        let Some(dist) = osa_distance(word, cand, learned_max, scratch) else {
            continue;
        };
        if dist == 0 || (word.len() == 2 && !is_pure_transposition(word, cand)) {
            continue;
        }
        let frec = ctx
            .stats
            .and_then(|s| s.subcommand_score(root, cand, ctx.now))
            .map_or(0.0, |(f, _)| f);
        let score = rank_candidate(word, cand, dist, frec);
        if best.is_none_or(|(b_score, b_cand)| (score, cand.as_str()) < (b_score, b_cand)) {
            best = Some((score, cand.as_str()));
        }
    }

    best.map(|(_, s)| s.to_string())
}

fn find_best_nested_subcommand(
    ctx: &TypoContext<'_>,
    root: &str,
    sub: &str,
    word: &str,
    auth_nested: &[String],
    scratch: &mut TypoScratch,
) -> Option<String> {
    let max_dist = max_edit_distance(word.len());
    if max_dist == 0 {
        return None;
    }

    let mut best: Option<(i32, &str)> = None;
    for cand in auth_nested {
        if cand.len() < 2 || cand.eq_ignore_ascii_case(word) {
            continue;
        }
        let Some(dist) = osa_distance(word, cand, max_dist, scratch) else {
            continue;
        };
        if dist == 0 {
            continue;
        }
        let frec = ctx
            .stats
            .and_then(|s| s.nested_subcommand_score(root, sub, cand, ctx.now))
            .map_or(0.0, |(f, _)| f);
        if word.len() == 2 && (!is_pure_transposition(word, cand) || frec <= 0.0) {
            continue;
        }
        let score = rank_candidate(word, cand, dist, frec);
        if best.is_none_or(|(b_score, b_cand)| (score, cand.as_str()) < (b_score, b_cand)) {
            best = Some((score, cand.as_str()));
        }
    }
    best.map(|(_, s)| s.to_string())
}

#[allow(clippy::cast_precision_loss)]
fn command_frecency(ctx: &TypoContext<'_>, cmd: &str) -> f64 {
    let mut best = ctx
        .stats
        .and_then(|s| s.command_score(cmd, ctx.now))
        .map_or(0.0, |(f, _)| f);

    // Boost commands seen in the current git repo or directory scope.
    let scope_hits = [ctx.scope_stats.directory, ctx.scope_stats.git_repo]
        .into_iter()
        .flatten()
        .flat_map(|map| map.iter())
        .filter(|(line, _)| line.split_whitespace().next() == Some(cmd))
        .map(|(_, entry)| entry.count as f64)
        .sum::<f64>();
    if scope_hits > 0.0 {
        best += scope_hits * 2.0;
    }

    if best <= 0.0
        && ctx
            .history
            .iter()
            .any(|h| h.split_whitespace().next() == Some(cmd))
    {
        best = 1.0;
    }
    best
}

const fn max_edit_distance(len: usize) -> usize {
    match len {
        0..=1 => 0,
        2..=4 => 1,
        5..=8 => 2,
        _ => 3,
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn rank_candidate(typed: &str, cand: &str, dist: usize, frecency: f64) -> i32 {
    let mut score = (dist as i32) * 1000;
    if dist == 1 && is_pure_transposition(typed, cand) {
        score -= 250;
    } else if dist == 1 && is_qwerty_adjacent_sub(typed, cand) {
        score -= 120;
    }

    let tb = typed.as_bytes();
    let cb = cand.as_bytes();
    if !tb.is_empty() && !cb.is_empty() && tb[0].eq_ignore_ascii_case(&cb[0]) {
        score -= 80;
    }
    let common_prefix = tb
        .iter()
        .zip(cb.iter())
        .take(4)
        .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
        .count();
    score -= (common_prefix as i32) * 20;

    if frecency > 0.0 {
        let boost = (frecency.ln_1p() * 140.0).min(450.0) as i32;
        score -= boost;
    }
    score
}

/// Restricted Damerau-Levenshtein (Optimal String Alignment) distance with `max_dist` pruning.
fn osa_distance(a: &str, b: &str, max_dist: usize, scratch: &mut TypoScratch) -> Option<usize> {
    if a.is_ascii() && b.is_ascii() {
        return osa_distance_bytes(a.as_bytes(), b.as_bytes(), max_dist, scratch);
    }
    let ac: Vec<char> = a.chars().flat_map(char::to_lowercase).collect();
    let bc: Vec<char> = b.chars().flat_map(char::to_lowercase).collect();
    osa_distance_slice(&ac, &bc, max_dist, scratch)
}

fn osa_distance_bytes(
    a: &[u8],
    b: &[u8],
    max_dist: usize,
    scratch: &mut TypoScratch,
) -> Option<usize> {
    let la = a.len();
    let lb = b.len();
    if la.abs_diff(lb) > max_dist {
        return None;
    }

    let cols = lb + 1;
    scratch.prev2.resize(cols, 0);
    scratch.prev1.resize(cols, 0);
    scratch.curr.resize(cols, 0);

    for (j, slot) in scratch.prev1.iter_mut().enumerate() {
        *slot = j;
    }

    for i in 1..=la {
        scratch.curr[0] = i;
        let ai = a[i - 1].to_ascii_lowercase();
        let mut row_min = i;

        for j in 1..=lb {
            let bj = b[j - 1].to_ascii_lowercase();
            let cost = usize::from(ai != bj);
            let mut val = (scratch.prev1[j] + 1)
                .min(scratch.curr[j - 1] + 1)
                .min(scratch.prev1[j - 1] + cost);

            if i > 1
                && j > 1
                && ai == b[j - 2].to_ascii_lowercase()
                && a[i - 2].to_ascii_lowercase() == bj
            {
                val = val.min(scratch.prev2[j - 2] + 1);
            }

            scratch.curr[j] = val;
            if val < row_min {
                row_min = val;
            }
        }

        if row_min > max_dist {
            return None;
        }

        std::mem::swap(&mut scratch.prev2, &mut scratch.prev1);
        std::mem::swap(&mut scratch.prev1, &mut scratch.curr);
    }

    let dist = scratch.prev1[lb];
    (dist <= max_dist).then_some(dist)
}

fn osa_distance_slice(
    a: &[char],
    b: &[char],
    max_dist: usize,
    scratch: &mut TypoScratch,
) -> Option<usize> {
    let la = a.len();
    let lb = b.len();
    if la.abs_diff(lb) > max_dist {
        return None;
    }

    let cols = lb + 1;
    scratch.prev2.resize(cols, 0);
    scratch.prev1.resize(cols, 0);
    scratch.curr.resize(cols, 0);

    for (j, slot) in scratch.prev1.iter_mut().enumerate() {
        *slot = j;
    }

    for i in 1..=la {
        scratch.curr[0] = i;
        let mut row_min = i;

        for j in 1..=lb {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut val = (scratch.prev1[j] + 1)
                .min(scratch.curr[j - 1] + 1)
                .min(scratch.prev1[j - 1] + cost);

            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                val = val.min(scratch.prev2[j - 2] + 1);
            }

            scratch.curr[j] = val;
            if val < row_min {
                row_min = val;
            }
        }

        if row_min > max_dist {
            return None;
        }

        std::mem::swap(&mut scratch.prev2, &mut scratch.prev1);
        std::mem::swap(&mut scratch.prev1, &mut scratch.curr);
    }

    let dist = scratch.prev1[lb];
    (dist <= max_dist).then_some(dist)
}

fn is_pure_transposition(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() || ab.len() < 2 {
        return false;
    }
    let mut diff_idx = None;
    let mut i = 0;
    while i < ab.len() {
        if !ab[i].eq_ignore_ascii_case(&bb[i]) {
            if diff_idx.is_some() || i + 1 >= ab.len() {
                return false;
            }
            if ab[i].eq_ignore_ascii_case(&bb[i + 1]) && ab[i + 1].eq_ignore_ascii_case(&bb[i]) {
                diff_idx = Some(i);
                i += 2;
                continue;
            }
            return false;
        }
        i += 1;
    }
    diff_idx.is_some()
}

fn is_qwerty_adjacent_sub(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = None;
    for i in 0..ab.len() {
        if !ab[i].eq_ignore_ascii_case(&bb[i]) {
            if diff.is_some() {
                return false;
            }
            diff = Some((ab[i].to_ascii_lowercase(), bb[i].to_ascii_lowercase()));
        }
    }
    let Some((x, y)) = diff else {
        return false;
    };
    let Some((rx, cx)) = qwerty_pos(x) else {
        return false;
    };
    let Some((ry, cy)) = qwerty_pos(y) else {
        return false;
    };
    rx.abs_diff(ry) <= 1 && cx.abs_diff(cy) <= 1
}

const fn qwerty_pos(ch: u8) -> Option<(u8, u8)> {
    match ch {
        b'1' => Some((0, 0)),
        b'2' => Some((0, 1)),
        b'3' => Some((0, 2)),
        b'4' => Some((0, 3)),
        b'5' => Some((0, 4)),
        b'6' => Some((0, 5)),
        b'7' => Some((0, 6)),
        b'8' => Some((0, 7)),
        b'9' => Some((0, 8)),
        b'0' => Some((0, 9)),
        b'-' => Some((0, 10)),
        b'q' => Some((1, 0)),
        b'w' => Some((1, 1)),
        b'e' => Some((1, 2)),
        b'r' => Some((1, 3)),
        b't' => Some((1, 4)),
        b'y' => Some((1, 5)),
        b'u' => Some((1, 6)),
        b'i' => Some((1, 7)),
        b'o' => Some((1, 8)),
        b'p' => Some((1, 9)),
        b'a' => Some((2, 0)),
        b's' => Some((2, 1)),
        b'd' => Some((2, 2)),
        b'f' => Some((2, 3)),
        b'g' => Some((2, 4)),
        b'h' => Some((2, 5)),
        b'j' => Some((2, 6)),
        b'k' => Some((2, 7)),
        b'l' => Some((2, 8)),
        b'z' => Some((3, 0)),
        b'x' => Some((3, 1)),
        b'c' => Some((3, 2)),
        b'v' => Some((3, 3)),
        b'b' => Some((3, 4)),
        b'n' => Some((3, 5)),
        b'm' => Some((3, 6)),
        _ => None,
    }
}

/// Split a single-segment command line around its subcommand slot as
/// `(before, subcommand, after)`, so two lines that differ only in that word share
/// `before` and `after`. Free-form arguments are never treated as the slot.
#[must_use]
pub fn split_subcommand_slot(line: &str) -> Option<(&str, &str, &str)> {
    let parsed = parse_shell(line);
    if parsed.unclosed_quote || parsed.comment_range.is_some() {
        return None;
    }
    let [seg] = parsed.segments.as_slice() else {
        return None;
    };
    if seg.command.as_ref().is_none_or(|c| c.quoted_or_escaped) {
        return None;
    }
    let slot = find_subcommand_slots(line, seg, &[], |_| false, |_, _| false).primary?;
    Some((&line[..slot.start], &line[slot.clone()], &line[slot.end..]))
}

/// `true` if `word` is long enough and digit-free enough to be judged as a misspelling:
/// `web1`/`web2` are distinct names, not typos.
#[must_use]
pub fn is_typo_comparable(word: &str) -> bool {
    word.chars().count() >= 3 && !word.bytes().any(|b| b.is_ascii_digit())
}

/// `true` if `typed` is a one-edit misspelling of `intended` (insert, delete, substitute, or
/// adjacent swap).
#[must_use]
pub fn is_one_edit_typo(typed: &str, intended: &str) -> bool {
    typed != intended
        && is_typo_comparable(typed)
        && is_typo_comparable(intended)
        && osa_distance(typed, intended, 1, &mut TypoScratch::default()).is_some()
}

/// Lowercased `word` plus every single-character deletion of it. Two words are within one
/// edit of each other only if their key sets intersect, so this indexes typo neighbors
/// without pairwise comparison.
#[must_use]
pub fn one_edit_keys(word: &str) -> Vec<String> {
    let chars: Vec<char> = word.chars().flat_map(char::to_lowercase).collect();
    let mut keys = Vec::with_capacity(chars.len() + 1);
    keys.push(chars.iter().collect::<String>());
    for skip in 0..chars.len() {
        let key: String = chars
            .iter()
            .enumerate()
            .filter_map(|(i, c)| (i != skip).then_some(*c))
            .collect();
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// Call `found` with each one-edit spelling of an ASCII `word` until it returns `true`.
/// Inserted and substituted characters come from the subcommand-word alphabet; digits are
/// skipped because digit-bearing words are never typo twins.
pub fn any_one_edit_variant(word: &str, mut found: impl FnMut(&str) -> bool) -> bool {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-_.:+@%,";
    if !word.is_ascii() {
        return false;
    }
    let bytes = word.as_bytes();
    let mut buf: Vec<u8> = Vec::with_capacity(bytes.len() + 1);
    let mut check = |buf: &[u8]| std::str::from_utf8(buf).is_ok_and(&mut found);
    for i in 0..bytes.len() {
        buf.clear();
        buf.extend_from_slice(&bytes[..i]);
        buf.extend_from_slice(&bytes[i + 1..]);
        if check(&buf) {
            return true;
        }
        if i + 1 < bytes.len() {
            buf.clear();
            buf.extend_from_slice(bytes);
            buf.swap(i, i + 1);
            if check(&buf) {
                return true;
            }
        }
        for &c in ALPHABET {
            if c == bytes[i] {
                continue;
            }
            buf.clear();
            buf.extend_from_slice(bytes);
            buf[i] = c;
            if check(&buf) {
                return true;
            }
        }
    }
    for i in 0..=bytes.len() {
        for &c in ALPHABET {
            buf.clear();
            buf.extend_from_slice(&bytes[..i]);
            buf.push(c);
            buf.extend_from_slice(&bytes[i..]);
            if check(&buf) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn base_commands() -> HashSet<String> {
        [
            "git",
            "kubectl",
            "flux",
            "cargo",
            "sudo",
            "ls",
            "cd",
            "grep",
            "cat",
            "echo",
            "docker",
            "just",
            "make",
            "cargo-nextest",
            "git-lfs",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }

    fn base_trees() -> TreeIndex {
        TreeIndex::from_command_paths([
            "git status",
            "git stash",
            "git commit",
            "git checkout",
            "kubectl get",
            "kubectl get pods",
            "kubectl get nodes",
            "kubectl apply",
        ])
    }

    #[test]
    fn fixes_command_and_subcommand_typos_and_chains_both_tokens() {
        let cmds = base_commands();
        let aliases = HashMap::from([("k".into(), "kubectl".into())]);
        let trees = base_trees();
        let mut stats = StatsStore::default();
        stats.record("git status", 1000);
        stats.record("git status", 1001);
        stats.record("ls -la", 1002);
        let mut scratch = TypoScratch::default();

        // Single command typo (transposition).
        let ctx = TypoContext {
            line: "gti status",
            cursor_byte: None,
            commands: &cmds,
            aliases: &aliases,
            trees: Some(&trees),
            stats: Some(&stats),
            scope_stats: SuggestScopeStats::default(),
            history: &[],
            cwd: None,
            now: 1010,
        };
        assert_eq!(
            suggest_typo_fix(&ctx, &mut scratch).map(|f| f.fixed_line),
            Some("git status".to_string())
        );

        // Chained command + subcommand typo preserving flags and spacing.
        let ctx2 = TypoContext {
            line: "sudo  gti  stauts  -s",
            cursor_byte: None,
            ..ctx
        };
        assert_eq!(
            suggest_typo_fix(&ctx2, &mut scratch).map(|f| f.fixed_line),
            Some("sudo  git  status  -s".to_string())
        );

        // Alias + nested subcommand typo.
        let ctx3 = TypoContext {
            line: "k get pdos -n prod",
            cursor_byte: None,
            ..ctx
        };
        assert_eq!(
            suggest_typo_fix(&ctx3, &mut scratch).map(|f| f.fixed_line),
            Some("k get pods -n prod".to_string())
        );

        // Two-letter transposition with usage (`sl` -> `ls`).
        let ctx4 = TypoContext {
            line: "sl -la",
            cursor_byte: None,
            ..ctx
        };
        assert_eq!(
            suggest_typo_fix(&ctx4, &mut scratch).map(|f| f.fixed_line),
            Some("ls -la".to_string())
        );
    }

    #[test]
    fn respects_prefix_grace_while_typing_and_recognizes_path_plugins() {
        let cmds = base_commands();
        let aliases = HashMap::new();
        let trees = base_trees();
        let mut scratch = TypoScratch::default();

        // Actively typing a valid prefix (`gi` -> `git`, `git st` -> `git status`) must not trigger typo fix.
        let typing_cmd = TypoContext {
            line: "gi",
            cursor_byte: Some(2),
            commands: &cmds,
            aliases: &aliases,
            trees: Some(&trees),
            stats: None,
            scope_stats: SuggestScopeStats::default(),
            history: &[],
            cwd: None,
            now: 1000,
        };
        assert_eq!(suggest_typo_fix(&typing_cmd, &mut scratch), None);

        let typing_sub = TypoContext {
            line: "git st",
            cursor_byte: Some(6),
            ..typing_cmd
        };
        assert_eq!(suggest_typo_fix(&typing_sub, &mut scratch), None);

        // Once the typed prefix cannot match any subcommand (`git stauts`), typo fix fires live.
        let broken_sub = TypoContext {
            line: "git stauts",
            cursor_byte: Some(10),
            ..typing_cmd
        };
        assert_eq!(
            suggest_typo_fix(&broken_sub, &mut scratch).map(|f| f.fixed_line),
            Some("git status".to_string())
        );

        // `<cmd>-<word>` plugin on $PATH (`git-lfs`) is recognized as valid (no false positive).
        let plugin = TypoContext {
            line: "git lfs pull",
            cursor_byte: None,
            ..typing_cmd
        };
        assert_eq!(suggest_typo_fix(&plugin, &mut scratch), None);
    }

    #[test]
    fn fixes_wrapper_typo_and_pipelines_and_uses_history_when_tree_uncached() {
        let cmds = base_commands();
        let aliases = HashMap::new();
        let mut stats = StatsStore::default();
        stats.record("git status", 1000);
        stats.record("git status", 1005);
        let mut scratch = TypoScratch::default();

        // Wrapper typo chained with command typo.
        let ctx = TypoContext {
            line: "suod gti status | grpe foo",
            cursor_byte: None,
            commands: &cmds,
            aliases: &aliases,
            trees: None,
            stats: Some(&stats),
            scope_stats: SuggestScopeStats::default(),
            history: &[],
            cwd: None,
            now: 1010,
        };
        assert_eq!(
            suggest_typo_fix(&ctx, &mut scratch).map(|f| f.fixed_line),
            Some("sudo git status | grep foo".to_string())
        );

        // Subcommand typo resolved from stats/history even when TreeIndex is None.
        let ctx2 = TypoContext {
            line: "git stauts",
            cursor_byte: None,
            ..ctx
        };
        assert_eq!(
            suggest_typo_fix(&ctx2, &mut scratch).map(|f| f.fixed_line),
            Some("git status".to_string())
        );
    }

    #[test]
    fn stats_recorded_failed_subcommand_does_not_suppress_typo_fix() {
        let mut cmds = base_commands();
        cmds.insert("tofu".to_string());
        let aliases = HashMap::new();
        let trees = TreeIndex::from_command_paths(["tofu apply", "tofu plan", "kubectl get pods"]);
        let mut stats = StatsStore::default();
        // `on_accept_line` records commands before execution, so a mistyped subcommand
        // that exits non-zero (not 127) is already present in `StatsStore` when
        // post-failure `did you mean:` runs—and even across repeated typos.
        stats.record("tofu appyl", 1000);
        stats.record("tofu appyl", 1005);
        stats.record("kubectl get pdos", 1006);
        stats.record("git status", 1000);
        stats.record("git status", 1002);
        stats.record("git stauts", 1008);
        let mut scratch = TypoScratch::default();

        // 1. Authoritative TreeIndex exists for `tofu`: learned stats must not mark `appyl` valid.
        let tofu_ctx = TypoContext {
            line: "tofu appyl",
            cursor_byte: None,
            commands: &cmds,
            aliases: &aliases,
            trees: Some(&trees),
            stats: Some(&stats),
            scope_stats: SuggestScopeStats::default(),
            history: &[],
            cwd: None,
            now: 1010,
        };
        assert_eq!(
            suggest_typo_fix(&tofu_ctx, &mut scratch).map(|f| f.fixed_line),
            Some("tofu apply".to_string())
        );

        // 2. Authoritative nested TreeIndex exists for `kubectl get`: learned stats must not
        //    mark `pdos` valid.
        let nested_ctx = TypoContext {
            line: "kubectl get pdos",
            ..tofu_ctx
        };
        assert_eq!(
            suggest_typo_fix(&nested_ctx, &mut scratch).map(|f| f.fixed_line),
            Some("kubectl get pods".to_string())
        );

        // 3. No TreeIndex for `git`: a single-use learned subcommand (`git stauts`, count=1)
        //    must not be treated as valid, so `git status` (count=2) is suggested.
        let uncached_ctx = TypoContext {
            line: "git stauts",
            trees: None,
            ..tofu_ctx
        };
        assert_eq!(
            suggest_typo_fix(&uncached_ctx, &mut scratch).map(|f| f.fixed_line),
            Some("git status".to_string())
        );
    }
}

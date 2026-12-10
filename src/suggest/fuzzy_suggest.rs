//! Inline fuzzy replacement suggestions across history, persisted stats, catalog, and commands.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::fuzzy::{FuzzyMatch, FuzzyScratch, PreparedQuery};
use crate::stats::StatsStore;
use crate::subcommands::dynamic_local_subcommands;
use crate::tree::TreeIndex;

use super::expand_leading_alias_prefix;
use super::tiers::resolve_alias_cmd;

/// Inputs for computing ranked inline fuzzy replacement suggestions (e.g. `kugesec` -> `kubectl get secrets`).
pub struct FuzzySuggestContext<'a> {
    pub line: &'a str,
    pub cursor_byte: usize,
    pub history: &'a [&'a str],
    pub stats: Option<&'a StatsStore>,
    pub trees: Option<&'a TreeIndex>,
    pub now: u64,
    pub commands: &'a HashSet<String>,
    pub aliases: &'a HashMap<String, String>,
    pub catalog: &'a [String],
    pub cwd: Option<&'a Path>,
    pub first_word_valid: bool,
    pub limit: usize,
}

type ScoredCandidate<'a> = (&'a str, i32, bool, u64);

/// Compute top-`limit` fuzzy replacement candidates across history, persisted stats,
/// subcommand catalog/cached trees, and installed commands.
pub fn suggest_fuzzy(ctx: &FuzzySuggestContext<'_>) -> Vec<String> {
    if ctx.limit == 0 || ctx.cursor_byte != ctx.line.len() {
        return Vec::new();
    }
    let trimmed = ctx.line.trim();
    if !is_eligible_fuzzy_query(trimmed, ctx) {
        return Vec::new();
    }

    let expanded_query = expand_leading_alias_prefix(trimmed, ctx.aliases);
    let required_heads = required_leading_commands(trimmed, expanded_query.as_deref(), ctx);
    let prepared_direct = PreparedQuery::new(trimmed);
    let prepared_expanded = expanded_query.as_deref().map(PreparedQuery::new);
    let mut scratch = FuzzyScratch::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut scored: Vec<ScoredCandidate<'_>> = Vec::new();

    collect_history_candidates(
        ctx,
        &prepared_direct,
        prepared_expanded.as_ref(),
        required_heads,
        &mut scratch,
        &mut seen,
        &mut scored,
    );
    collect_stats_candidates(
        ctx,
        &prepared_direct,
        prepared_expanded.as_ref(),
        required_heads,
        &mut scratch,
        &mut seen,
        &mut scored,
    );
    collect_catalog_candidates(
        ctx,
        &prepared_direct,
        prepared_expanded.as_ref(),
        required_heads,
        &mut scratch,
        &mut seen,
        &mut scored,
    );
    if !trimmed.contains(char::is_whitespace) {
        collect_command_candidates(ctx, &prepared_direct, &mut scratch, &mut seen, &mut scored);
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

fn is_eligible_fuzzy_query(trimmed: &str, ctx: &FuzzySuggestContext<'_>) -> bool {
    if trimmed.chars().filter(|c| !c.is_whitespace()).count() < 3 {
        return false;
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with('.')
        || trimmed.starts_with('~')
        || trimmed.contains(['|', ';', '&', '>', '<', '$', '`', '\'', '"'])
    {
        return false;
    }
    if is_exact_known_history(trimmed, ctx) {
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    let first_is_valid =
        ctx.first_word_valid || ctx.commands.contains(first) || ctx.aliases.contains_key(first);
    match (parts.next(), parts.next()) {
        // Don't fuzzy-replace a valid standalone command name (including shell functions/builtins).
        (None, _) => !first_is_valid,
        // Don't fuzzy-replace a valid `<cmd> <subcommand>` (e.g. `just release` in a repo with `release`).
        (Some(sub), None) if first_is_valid => !is_valid_subcommand(first, sub, ctx),
        _ => true,
    }
}

fn is_exact_known_history(trimmed: &str, ctx: &FuzzySuggestContext<'_>) -> bool {
    ctx.history.iter().any(|h| h.trim() == trimmed)
        || ctx
            .stats
            .is_some_and(|s| s.line_score(trimmed, ctx.now).is_some())
}

fn is_valid_subcommand(cmd: &str, sub: &str, ctx: &FuzzySuggestContext<'_>) -> bool {
    let resolved = resolve_alias_cmd(cmd, ctx.aliases);
    if ctx
        .trees
        .is_some_and(|t| t.subcommands(&resolved).iter().any(|s| s == sub))
    {
        return true;
    }
    if let Some(dir) = ctx.cwd
        && matches!(resolved.as_str(), "just" | "make")
        && dynamic_local_subcommands(&resolved, dir)
            .iter()
            .any(|s| s == sub)
    {
        return true;
    }
    false
}

/// When the user typed a multi-word line whose first word is already a valid command (e.g. `man nice`),
/// require fuzzy candidates to keep that command (or its alias expansion) rather than replacing `man` with `mv`.
fn required_leading_commands<'a>(
    trimmed: &'a str,
    expanded: Option<&'a str>,
    ctx: &FuzzySuggestContext<'_>,
) -> Option<(&'a str, Option<&'a str>)> {
    let mut parts = trimmed.split_whitespace();
    let first = parts.next()?;
    parts.next()?;
    let first_is_valid =
        ctx.first_word_valid || ctx.commands.contains(first) || ctx.aliases.contains_key(first);
    if !first_is_valid {
        return None;
    }
    let expanded_first = expanded.and_then(|e| e.split_whitespace().next());
    Some((first, expanded_first))
}

fn matches_required_head(entry: &str, required: Option<(&str, Option<&str>)>) -> bool {
    let Some((first, expanded_first)) = required else {
        return true;
    };
    let Some(cand_first) = entry.split_whitespace().next() else {
        return false;
    };
    cand_first == first || expanded_first.is_some_and(|ef| cand_first == ef)
}

fn best_inline_match(
    query: &PreparedQuery,
    expanded: Option<&PreparedQuery>,
    entry: &str,
    scratch: &mut FuzzyScratch,
) -> Option<FuzzyMatch> {
    let direct = query.match_inline(entry, scratch);
    let via_alias = expanded.and_then(|eq| eq.match_inline(entry, scratch));
    match (direct, via_alias) {
        (Some(a), Some(b)) => Some(if b.score > a.score { b } else { a }),
        (a, b) => a.or(b),
    }
}

fn frecency_bonus(frec: f64, scale: f64, cap: f64) -> i32 {
    #[allow(clippy::cast_possible_truncation)]
    {
        (frec.ln_1p() * scale).min(cap) as i32
    }
}

fn collect_history_candidates<'a>(
    ctx: &FuzzySuggestContext<'a>,
    query: &PreparedQuery,
    expanded: Option<&PreparedQuery>,
    required_heads: Option<(&str, Option<&str>)>,
    scratch: &mut FuzzyScratch,
    seen: &mut HashSet<&'a str>,
    scored: &mut Vec<ScoredCandidate<'a>>,
) {
    for (rev_idx, &entry) in ctx.history.iter().rev().enumerate() {
        let entry = entry.trim();
        if entry.is_empty() || !matches_required_head(entry, required_heads) || !seen.insert(entry)
        {
            continue;
        }
        if let Some(m) = best_inline_match(query, expanded, entry, scratch) {
            let frec = ctx
                .stats
                .and_then(|s| s.line_score(entry, ctx.now))
                .map_or(0.0, |(sc, _)| sc);
            let frec_bonus = frecency_bonus(frec, 14.0, 45.0);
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
}

fn collect_stats_candidates<'a>(
    ctx: &FuzzySuggestContext<'a>,
    query: &PreparedQuery,
    expanded: Option<&PreparedQuery>,
    required_heads: Option<(&str, Option<&str>)>,
    scratch: &mut FuzzyScratch,
    seen: &mut HashSet<&'a str>,
    scored: &mut Vec<ScoredCandidate<'a>>,
) {
    let Some(stats) = ctx.stats else {
        return;
    };
    for (entry, stat) in stats.iter_lines() {
        if entry.is_empty() || !matches_required_head(entry, required_heads) || !seen.insert(entry)
        {
            continue;
        }
        if let Some(m) = best_inline_match(query, expanded, entry, scratch) {
            let frec = stat.frecency(ctx.now);
            let frec_bonus = frecency_bonus(frec, 14.0, 45.0);
            scored.push((entry, m.score + 18 + frec_bonus, true, frec.to_bits()));
        }
    }
}

fn collect_catalog_candidates<'a>(
    ctx: &FuzzySuggestContext<'a>,
    query: &PreparedQuery,
    expanded: Option<&PreparedQuery>,
    required_heads: Option<(&str, Option<&str>)>,
    scratch: &mut FuzzyScratch,
    seen: &mut HashSet<&'a str>,
    scored: &mut Vec<ScoredCandidate<'a>>,
) {
    for entry in ctx.catalog {
        let entry = entry.as_str();
        let root_cmd = entry.split_whitespace().next().unwrap_or("");
        if !ctx.commands.is_empty() && !ctx.commands.contains(root_cmd) {
            continue;
        }
        if !matches_required_head(entry, required_heads) || !seen.insert(entry) {
            continue;
        }
        if let Some(m) = best_inline_match(query, expanded, entry, scratch) {
            let cmd_frec = ctx
                .stats
                .and_then(|s| s.command_score(root_cmd, ctx.now))
                .map_or(0.0, |(sc, _)| sc);
            let cmd_bonus = frecency_bonus(cmd_frec, 6.0, 20.0);
            scored.push((entry, m.score + cmd_bonus, false, cmd_frec.to_bits()));
        }
    }
}

fn collect_command_candidates<'a>(
    ctx: &FuzzySuggestContext<'a>,
    query: &PreparedQuery,
    scratch: &mut FuzzyScratch,
    seen: &mut HashSet<&'a str>,
    scored: &mut Vec<ScoredCandidate<'a>>,
) {
    for cmd in ctx.commands {
        let entry = cmd.as_str();
        if !seen.insert(entry) {
            continue;
        }
        if let Some(m) = query.match_inline(entry, scratch) {
            let cmd_frec = ctx
                .stats
                .and_then(|s| s.command_score(entry, ctx.now))
                .map_or(0.0, |(sc, _)| sc);
            let cmd_bonus = frecency_bonus(cmd_frec, 8.0, 24.0);
            scored.push((entry, m.score - 4 + cmd_bonus, false, cmd_frec.to_bits()));
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn suggest_fuzzy_matches_unseen_catalog_command_for_kugesec() {
        let commands = HashSet::from(["kubectl".to_string(), "git".to_string()]);
        let catalog = vec![
            "kubectl get secrets".to_string(),
            "kubectl get pods".to_string(),
            "git status".to_string(),
        ];
        let empty_aliases = HashMap::new();
        let results = suggest_fuzzy(&FuzzySuggestContext {
            line: "kugesec",
            cursor_byte: 7,
            history: &["git status", "cargo check"],
            stats: None,
            trees: None,
            now: 1_000_000,
            commands: &commands,
            aliases: &empty_aliases,
            catalog: &catalog,
            cwd: None,
            first_word_valid: false,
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
        let catalog = vec!["kubectl get secrets".to_string()];
        let empty_aliases = HashMap::new();
        let results = suggest_fuzzy(&FuzzySuggestContext {
            line: "ku g sec",
            cursor_byte: 8,
            history: &["kubectl get secrets -n prod", "kubectl get services"],
            stats: Some(&stats),
            trees: None,
            now: 1_000_020,
            commands: &commands,
            aliases: &empty_aliases,
            catalog: &catalog,
            cwd: None,
            first_word_valid: false,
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
        let catalog = vec!["kubectl get secrets".to_string()];
        let empty_aliases = HashMap::new();
        for line in ["./script", "/usr/bin/env", "echo hi | grep h", "kubectl"] {
            let results = suggest_fuzzy(&FuzzySuggestContext {
                line,
                cursor_byte: line.len(),
                history: &["kubectl get secrets"],
                stats: None,
                trees: None,
                now: 1_000_000,
                commands: &commands,
                aliases: &empty_aliases,
                catalog: &catalog,
                cwd: None,
                first_word_valid: false,
                limit: 5,
            });
            assert!(
                results.is_empty(),
                "expected empty for '{line}', got {results:?}"
            );
        }
    }

    #[test]
    fn suggest_fuzzy_skips_valid_local_just_recipe() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("justfile"), "release bump:\n    echo hi\n")
            .expect("write justfile");
        let commands = HashSet::from(["just".to_string()]);
        let empty_aliases = HashMap::new();
        let results = suggest_fuzzy(&FuzzySuggestContext {
            line: "just release",
            cursor_byte: "just release".len(),
            history: &["just charts release-all"],
            stats: None,
            trees: None,
            now: 1_000_000,
            commands: &commands,
            aliases: &empty_aliases,
            catalog: &[],
            cwd: Some(tmp.path()),
            first_word_valid: true,
            limit: 5,
        });
        assert!(results.is_empty(), "expected empty, got {results:?}");
    }

    #[test]
    fn suggest_fuzzy_skips_shell_function_and_exact_history_commands() {
        let commands = HashSet::from(["cld".to_string()]);
        let empty_aliases = HashMap::new();
        let by_fn = suggest_fuzzy(&FuzzySuggestContext {
            line: "clocg",
            cursor_byte: 5,
            history: &["cld mcp remove claude.ai Gmail", "cloc --git"],
            stats: None,
            trees: None,
            now: 1_000_000,
            commands: &commands,
            aliases: &empty_aliases,
            catalog: &[],
            cwd: None,
            first_word_valid: true,
            limit: 5,
        });
        assert!(
            by_fn.is_empty(),
            "expected empty for shell function, got {by_fn:?}"
        );

        let by_hist = suggest_fuzzy(&FuzzySuggestContext {
            line: "clocg",
            cursor_byte: 5,
            history: &["clocg", "cloc --git"],
            stats: None,
            trees: None,
            now: 1_000_000,
            commands: &commands,
            aliases: &empty_aliases,
            catalog: &[],
            cwd: None,
            first_word_valid: false,
            limit: 5,
        });
        assert!(
            by_hist.is_empty(),
            "expected empty for exact history entry, got {by_hist:?}"
        );
    }

    #[test]
    fn suggest_fuzzy_does_not_replace_valid_leading_command_with_another_command() {
        let commands = HashSet::from(["man".to_string(), "mv".to_string()]);
        let empty_aliases = HashMap::new();
        let results = suggest_fuzzy(&FuzzySuggestContext {
            line: "man nice",
            cursor_byte: "man nice".len(),
            history: &["mv repos/acme/widgets archive/", "manage-nice-things"],
            stats: None,
            trees: None,
            now: 1_000_000,
            commands: &commands,
            aliases: &empty_aliases,
            catalog: &[],
            cwd: None,
            first_word_valid: true,
            limit: 5,
        });
        assert!(results.is_empty(), "expected empty, got {results:?}");
    }
}

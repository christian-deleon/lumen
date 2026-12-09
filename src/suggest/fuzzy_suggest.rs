//! Inline fuzzy replacement suggestions across history, persisted stats, catalog, and commands.

use std::collections::{HashMap, HashSet};

use crate::fuzzy::{FuzzyMatch, fuzzy_match_inline};
use crate::stats::StatsStore;

use super::expand_leading_alias_prefix;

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

type ScoredCandidate<'a> = (&'a str, i32, bool, u64);

/// Compute top-`limit` fuzzy replacement candidates across history, persisted stats,
/// subcommand catalog/cached trees, and installed commands.
pub fn suggest_fuzzy(ctx: &FuzzySuggestContext<'_>) -> Vec<String> {
    if ctx.limit == 0 || ctx.cursor_byte != ctx.line.len() {
        return Vec::new();
    }
    let trimmed = ctx.line.trim();
    if !is_eligible_fuzzy_query(trimmed, ctx.commands) {
        return Vec::new();
    }

    let expanded_query = expand_leading_alias_prefix(trimmed, ctx.aliases);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut scored: Vec<ScoredCandidate<'_>> = Vec::new();

    collect_history_candidates(
        ctx,
        trimmed,
        expanded_query.as_deref(),
        &mut seen,
        &mut scored,
    );
    collect_stats_candidates(
        ctx,
        trimmed,
        expanded_query.as_deref(),
        &mut seen,
        &mut scored,
    );
    collect_catalog_candidates(
        ctx,
        trimmed,
        expanded_query.as_deref(),
        &mut seen,
        &mut scored,
    );
    if !trimmed.contains(char::is_whitespace) {
        collect_command_candidates(ctx, trimmed, &mut seen, &mut scored);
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

fn is_eligible_fuzzy_query(trimmed: &str, commands: &HashSet<String>) -> bool {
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
    // Don't fuzzy-replace a valid standalone command name the user just finished typing.
    trimmed.contains(char::is_whitespace) || !commands.contains(trimmed)
}

fn best_inline_match(query: &str, expanded: Option<&str>, entry: &str) -> Option<FuzzyMatch> {
    let direct = fuzzy_match_inline(query, entry);
    let via_alias = expanded.and_then(|eq| fuzzy_match_inline(eq, entry));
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
    trimmed: &str,
    expanded: Option<&str>,
    seen: &mut HashSet<&'a str>,
    scored: &mut Vec<ScoredCandidate<'a>>,
) {
    for (rev_idx, &entry) in ctx.history.iter().rev().enumerate() {
        let entry = entry.trim();
        if entry.is_empty() || !seen.insert(entry) {
            continue;
        }
        if let Some(m) = best_inline_match(trimmed, expanded, entry) {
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
    trimmed: &str,
    expanded: Option<&str>,
    seen: &mut HashSet<&'a str>,
    scored: &mut Vec<ScoredCandidate<'a>>,
) {
    let Some(stats) = ctx.stats else {
        return;
    };
    for (entry, stat) in stats.iter_lines() {
        if entry.is_empty() || !seen.insert(entry) {
            continue;
        }
        if let Some(m) = best_inline_match(trimmed, expanded, entry) {
            let frec = stat.frecency(ctx.now);
            let frec_bonus = frecency_bonus(frec, 14.0, 45.0);
            scored.push((entry, m.score + 18 + frec_bonus, true, frec.to_bits()));
        }
    }
}

fn collect_catalog_candidates<'a>(
    ctx: &FuzzySuggestContext<'a>,
    trimmed: &str,
    expanded: Option<&str>,
    seen: &mut HashSet<&'a str>,
    scored: &mut Vec<ScoredCandidate<'a>>,
) {
    for entry in ctx.catalog {
        let entry = entry.as_str();
        let root_cmd = entry.split_whitespace().next().unwrap_or("");
        if !ctx.commands.is_empty() && !ctx.commands.contains(root_cmd) {
            continue;
        }
        if !seen.insert(entry) {
            continue;
        }
        if let Some(m) = best_inline_match(trimmed, expanded, entry) {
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
    trimmed: &str,
    seen: &mut HashSet<&'a str>,
    scored: &mut Vec<ScoredCandidate<'a>>,
) {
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
}

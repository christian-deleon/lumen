//! Local history-transition prediction for empty-prompt next-command suggestions.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::config::SuggestConfig;
use crate::render::has_terminal_control_chars;
use crate::stats::{StatEntry, extract_cmd_and_subs};

use super::SuggestScopeStats;

const MAX_TRANSITION_GAP_SECS: u64 = 1_800;
const MIN_EXACT_TRIGGER_SAMPLES: usize = 2;
const MIN_GROUP_COUNT: u64 = 2;
const MIN_GROUP_SHARE: f64 = 0.40;
const MIN_RUNNER_UP_RATIO: f64 = 2.0;
const EXACT_CMD_DOMINANCE_SHARE: f64 = 0.60;
const CWD_BOOST: f64 = 1.5;

/// A single historical consecutive command pair `(prev -> next)` from one human shell session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionSample {
    pub prev_cmd: String,
    pub prev_exit_code: Option<i32>,
    pub prev_timestamp: u64,
    pub prev_duration_ms: Option<u64>,
    pub next_cmd: String,
    pub next_exit_code: Option<i32>,
    pub next_timestamp: u64,
    pub next_cwd: String,
    pub next_git_root: Option<String>,
}

/// Local (current repo/directory) and global transition slices loaded at a prompt boundary.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TransitionSamples {
    pub local: Vec<TransitionSample>,
    pub global: Vec<TransitionSample>,
}

/// Inputs for predicting the most likely next command on an empty prompt.
pub struct PredictContext<'a> {
    pub prev_cmd: &'a str,
    pub prev_exit_code: i32,
    pub cwd: Option<&'a str>,
    pub git_root: Option<&'a str>,
    pub now: u64,
    pub samples: &'a TransitionSamples,
    pub scope_stats: Option<SuggestScopeStats<'a>>,
    pub aliases: Option<&'a HashMap<String, String>>,
    pub suggest_cfg: Option<&'a SuggestConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitBucket {
    Pass,
    Fail,
}

fn classify_exit_code(code: i32) -> Option<ExitBucket> {
    if code == 0 {
        Some(ExitBucket::Pass)
    } else if (1..=126).contains(&code) {
        Some(ExitBucket::Fail)
    } else {
        None
    }
}

/// Predict the next command to suggest on an empty prompt after `ctx.prev_cmd` finishes.
pub fn predict_next_command(ctx: &PredictContext<'_>) -> Option<String> {
    let prev_cmd = ctx.prev_cmd.trim();
    if prev_cmd.is_empty() {
        return None;
    }
    let bucket = classify_exit_code(ctx.prev_exit_code)?;
    let prev_head = command_head(prev_cmd);
    let prev_base = base_command(prev_cmd);
    let default_cfg = SuggestConfig::default();
    let suggest_cfg = ctx.suggest_cfg.unwrap_or(&default_cfg);
    let empty_aliases = HashMap::new();
    let aliases = ctx.aliases.unwrap_or(&empty_aliases);

    let is_allowed_next = |next_cmd: &str| {
        !suggest_cfg.gate_destructive
            || crate::safety::classify_command(next_cmd, aliases, suggest_cfg).is_none()
    };
    let next_exit_weight = |s: &TransitionSample| {
        if suggest_cfg.failure_ranking && s.next_exit_code.is_some_and(|c| (1..=127).contains(&c)) {
            0.25
        } else {
            1.0
        }
    };

    // Tier 1: local repo / directory transitions.
    if ctx.git_root.is_some() || ctx.cwd.is_some() {
        let local_weighted: Vec<(&TransitionSample, f64)> = ctx
            .samples
            .local
            .iter()
            .filter(|s| is_valid_sample(s, bucket, ctx.cwd) && is_allowed_next(&s.next_cmd))
            .filter_map(|s| {
                let scope_boost = if let Some(root) = ctx.git_root {
                    if s.next_git_root.as_deref() != Some(root) {
                        return None;
                    }
                    if ctx.cwd == Some(s.next_cwd.as_str()) {
                        CWD_BOOST
                    } else {
                        1.0
                    }
                } else if ctx.cwd == Some(s.next_cwd.as_str()) {
                    1.0
                } else {
                    return None;
                };
                let recency = StatEntry {
                    count: 1,
                    last_seen: s.next_timestamp,
                }
                .frecency(ctx.now);
                Some((s, recency * scope_boost * next_exit_weight(s)))
            })
            .collect();

        if let Some(pred) = rank_tier(&local_weighted, prev_cmd, prev_head.as_deref()) {
            return Some(pred);
        }
    }

    // Tier 2: safe global fallback (same base tool or already known in current scope).
    let global_weighted: Vec<(&TransitionSample, f64)> = ctx
        .samples
        .global
        .iter()
        .filter(|s| is_valid_sample(s, bucket, ctx.cwd) && is_allowed_next(&s.next_cmd))
        .filter(|s| is_globally_safe(&s.next_cmd, prev_base, ctx.scope_stats))
        .map(|s| {
            let recency = StatEntry {
                count: 1,
                last_seen: s.next_timestamp,
            }
            .frecency(ctx.now);
            (s, recency * next_exit_weight(s))
        })
        .collect();

    rank_tier(&global_weighted, prev_cmd, prev_head.as_deref())
}

fn is_valid_sample(sample: &TransitionSample, bucket: ExitBucket, cwd: Option<&str>) -> bool {
    let Some(prev_exit) = sample.prev_exit_code else {
        return false;
    };
    if classify_exit_code(prev_exit) != Some(bucket) {
        return false;
    }
    if sample.next_timestamp < sample.prev_timestamp {
        return false;
    }
    let prev_end = sample
        .prev_timestamp
        .saturating_add(sample.prev_duration_ms.unwrap_or(0) / 1_000);
    if sample.next_timestamp.saturating_sub(prev_end) > MAX_TRANSITION_GAP_SECS {
        return false;
    }
    let next_cmd = sample.next_cmd.trim();
    !next_cmd.is_empty() && !has_terminal_control_chars(next_cmd) && !is_redundant_cd(next_cmd, cwd)
}

fn is_globally_safe(
    next_cmd: &str,
    prev_base: Option<&str>,
    scope_stats: Option<SuggestScopeStats<'_>>,
) -> bool {
    let trimmed = next_cmd.trim();
    if let Some(p_base) = prev_base
        && base_command(trimmed) == Some(p_base)
    {
        return true;
    }
    scope_stats.is_some_and(|stats| {
        stats.git_repo.is_some_and(|m| m.contains_key(trimmed))
            || stats.directory.is_some_and(|m| m.contains_key(trimmed))
    })
}

struct VariantAgg<'a> {
    cmd: &'a str,
    count: u64,
    score: f64,
    last_seen: u64,
}

struct GroupAgg<'a> {
    head: String,
    count: u64,
    score: f64,
    last_seen: u64,
    variants: HashMap<&'a str, VariantAgg<'a>>,
}

fn rank_tier(
    weighted: &[(&TransitionSample, f64)],
    prev_cmd: &str,
    prev_head: Option<&str>,
) -> Option<String> {
    if weighted.is_empty() {
        return None;
    }

    let exact: Vec<(&TransitionSample, f64)> = weighted
        .iter()
        .copied()
        .filter(|(s, _)| s.prev_cmd.trim() == prev_cmd)
        .collect();

    let matched = if exact.len() >= MIN_EXACT_TRIGGER_SAMPLES {
        exact
    } else if let Some(head) = prev_head {
        weighted
            .iter()
            .copied()
            .filter(|(s, _)| command_head(s.prev_cmd.trim()).as_deref() == Some(head))
            .collect()
    } else {
        exact
    };

    if matched.len() < usize::try_from(MIN_GROUP_COUNT).unwrap_or(2) {
        return None;
    }

    let mut groups: HashMap<String, GroupAgg<'_>> = HashMap::new();
    let mut total_score = 0.0_f64;

    for (s, weight) in matched {
        let next_cmd = s.next_cmd.trim();
        let head = command_head(next_cmd).unwrap_or_else(|| next_cmd.to_string());
        total_score += weight;

        let group = groups.entry(head.clone()).or_insert_with(|| GroupAgg {
            head,
            count: 0,
            score: 0.0,
            last_seen: 0,
            variants: HashMap::new(),
        });
        group.count = group.count.saturating_add(1);
        group.score += weight;
        group.last_seen = group.last_seen.max(s.next_timestamp);

        group
            .variants
            .entry(next_cmd)
            .and_modify(|v| {
                v.count = v.count.saturating_add(1);
                v.score += weight;
                v.last_seen = v.last_seen.max(s.next_timestamp);
            })
            .or_insert(VariantAgg {
                cmd: next_cmd,
                count: 1,
                score: weight,
                last_seen: s.next_timestamp,
            });
    }

    if total_score <= 0.0 || groups.is_empty() {
        return None;
    }

    let mut ranked_groups: Vec<GroupAgg<'_>> = groups.into_values().collect();
    ranked_groups.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.last_seen.cmp(&a.last_seen))
            .then_with(|| a.head.cmp(&b.head))
    });

    let top = &ranked_groups[0];
    if top.count < MIN_GROUP_COUNT || (top.score / total_score) < MIN_GROUP_SHARE {
        return None;
    }
    if let Some(runner_up) = ranked_groups.get(1)
        && top.score < MIN_RUNNER_UP_RATIO * runner_up.score
    {
        return None;
    }

    let mut variants: Vec<&VariantAgg<'_>> = top.variants.values().collect();
    variants.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.last_seen.cmp(&a.last_seen))
            .then_with(|| a.cmd.cmp(b.cmd))
    });

    let best = variants[0];
    if variants.len() == 1
        || (best.count >= MIN_GROUP_COUNT && (best.score / top.score) >= EXACT_CMD_DOMINANCE_SHARE)
    {
        return Some(best.cmd.to_string());
    }

    let distinct_cmds: Vec<&str> = variants.iter().map(|v| v.cmd).collect();
    shared_token_prefix(&distinct_cmds)
}

fn base_command(cmd: &str) -> Option<&str> {
    extract_cmd_and_subs(cmd).map(|(c, _, _)| c)
}

fn command_head(cmd: &str) -> Option<String> {
    let (c, sub, _) = extract_cmd_and_subs(cmd)?;
    match sub {
        Some(s) => Some(format!("{c} {s}")),
        None => Some(c.to_string()),
    }
}

fn split_shell_tokens(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let start = i;
        let mut quote: Option<u8> = None;
        while i < len {
            let b = bytes[i];
            match quote {
                None => match b {
                    b'\\' => {
                        let step = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                        i += 1 + step;
                    }
                    b'\'' | b'"' => {
                        quote = Some(b);
                        i += 1;
                    }
                    _ if b.is_ascii_whitespace() => break,
                    _ => {
                        let step = line[i..].chars().next().map_or(1, char::len_utf8);
                        i += step;
                    }
                },
                Some(q) => {
                    if q == b'"' && b == b'\\' {
                        let step = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                        i += 1 + step;
                    } else {
                        if b == q {
                            quote = None;
                        }
                        i += 1;
                    }
                }
            }
        }
        tokens.push(&line[start..i]);
    }
    tokens
}

fn shared_token_prefix(cmds: &[&str]) -> Option<String> {
    let first = *cmds.first()?;
    let mut prefix = split_shell_tokens(first);
    for &cmd in &cmds[1..] {
        let tokens = split_shell_tokens(cmd);
        let common = prefix
            .iter()
            .zip(tokens.iter())
            .take_while(|(a, b)| a == b)
            .count();
        prefix.truncate(common);
        if prefix.len() < 2 {
            return None;
        }
    }
    if prefix.len() < 2 {
        return None;
    }
    let mut out = prefix.join(" ");
    out.push(' ');
    Some(out)
}

fn is_redundant_cd(cmd: &str, cwd: Option<&str>) -> bool {
    let tokens = split_shell_tokens(cmd);
    if tokens.len() != 2 || tokens[0] != "cd" {
        return false;
    }
    let raw_target = tokens[1];
    let target = raw_target
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            raw_target
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(raw_target);
    if target.is_empty() || target == "." || target == "./" {
        return true;
    }
    let Some(cur) = cwd else {
        return false;
    };
    let cur_norm = normalize_lexical(Path::new(cur));
    let target_path = Path::new(target);
    let resolved = if target_path.is_absolute() {
        normalize_lexical(target_path)
    } else {
        normalize_lexical(&cur_norm.join(target_path))
    };
    resolved == cur_norm
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !path.is_absolute() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::stats::StatEntry;

    #[allow(clippy::too_many_arguments)]
    fn sample(
        prev_cmd: &str,
        prev_exit_code: Option<i32>,
        prev_timestamp: u64,
        prev_duration_ms: Option<u64>,
        next_cmd: &str,
        next_timestamp: u64,
        dir: &str,
        next_git_root: Option<&str>,
    ) -> TransitionSample {
        TransitionSample {
            prev_cmd: prev_cmd.to_string(),
            prev_exit_code,
            prev_timestamp,
            prev_duration_ms,
            next_cmd: next_cmd.to_string(),
            next_exit_code: Some(0),
            next_timestamp,
            next_cwd: dir.to_string(),
            next_git_root: next_git_root.map(str::to_string),
        }
    }

    #[test]
    fn predicts_exact_dominant_command_after_repeated_local_transition() {
        let now = 1_700_000_000;
        let samples = TransitionSamples {
            local: vec![
                sample(
                    "git add -p",
                    Some(0),
                    now - 200,
                    Some(500),
                    "git commit",
                    now - 190,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git add -p",
                    Some(0),
                    now - 100,
                    Some(500),
                    "git commit",
                    now - 90,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };

        let pred = predict_next_command(&PredictContext {
            prev_cmd: "git add -p",
            prev_exit_code: 0,
            cwd: Some("/repos/app"),
            git_root: Some("/repos/app"),
            now,
            samples: &samples,
            scope_stats: None,
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(pred.as_deref(), Some("git commit"));
    }

    #[test]
    fn separates_pass_and_fail_exit_buckets() {
        let now = 1_700_000_000;
        let samples = TransitionSamples {
            local: vec![
                sample(
                    "cargo nextest run",
                    Some(0),
                    now - 400,
                    Some(2_000),
                    "git status",
                    now - 390,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "cargo nextest run",
                    Some(0),
                    now - 300,
                    Some(2_000),
                    "git status",
                    now - 290,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "cargo nextest run",
                    Some(101),
                    now - 200,
                    Some(2_000),
                    "cargo nextest run",
                    now - 180,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "cargo nextest run",
                    Some(1),
                    now - 100,
                    Some(2_000),
                    "cargo nextest run",
                    now - 80,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };

        let after_pass = predict_next_command(&PredictContext {
            prev_cmd: "cargo nextest run",
            prev_exit_code: 0,
            cwd: Some("/repos/app"),
            git_root: Some("/repos/app"),
            now,
            samples: &samples,
            scope_stats: None,
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(after_pass.as_deref(), Some("git status"));

        let after_fail = predict_next_command(&PredictContext {
            prev_cmd: "cargo nextest run",
            prev_exit_code: 101,
            cwd: Some("/repos/app"),
            git_root: Some("/repos/app"),
            now,
            samples: &samples,
            scope_stats: None,
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(after_fail.as_deref(), Some("cargo nextest run"));
    }

    #[test]
    fn suppresses_prediction_on_not_found_and_signal_exit_codes() {
        let now = 1_700_000_000;
        let samples = TransitionSamples {
            local: vec![
                sample(
                    "cargo test",
                    Some(130),
                    now - 200,
                    Some(1_000),
                    "git status",
                    now - 190,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "cargo test",
                    Some(130),
                    now - 100,
                    Some(1_000),
                    "git status",
                    now - 90,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "cargo test",
                    Some(127),
                    now - 80,
                    Some(10),
                    "git status",
                    now - 70,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "cargo test",
                    Some(127),
                    now - 60,
                    Some(10),
                    "git status",
                    now - 50,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };

        for exit_code in [127, 128, 130, 137, 143] {
            let pred = predict_next_command(&PredictContext {
                prev_cmd: "cargo test",
                prev_exit_code: exit_code,
                cwd: Some("/repos/app"),
                git_root: Some("/repos/app"),
                now,
                samples: &samples,
                scope_stats: None,
                aliases: None,
                suggest_cfg: None,
            });
            assert_eq!(pred, None, "exit code {exit_code} must not predict");
        }
    }

    #[test]
    fn groups_varying_arguments_and_emits_shared_token_prefix_with_trailing_space() {
        let now = 1_700_000_000;
        let samples = TransitionSamples {
            local: vec![
                sample(
                    "git add src/a.rs",
                    Some(0),
                    now - 300,
                    Some(100),
                    "git commit -m \"feat: add a\"",
                    now - 290,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git add src/b.rs",
                    Some(0),
                    now - 200,
                    Some(100),
                    "git commit -m \"fix: handle b\"",
                    now - 190,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git add src/c.rs",
                    Some(0),
                    now - 100,
                    Some(100),
                    "git commit -m \"refactor: tidy c\"",
                    now - 90,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };

        let pred = predict_next_command(&PredictContext {
            prev_cmd: "git add src/new_file.rs",
            prev_exit_code: 0,
            cwd: Some("/repos/app"),
            git_root: Some("/repos/app"),
            now,
            samples: &samples,
            scope_stats: None,
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(pred.as_deref(), Some("git commit -m "));
    }

    #[test]
    fn refuses_single_word_stub_when_shared_prefix_has_fewer_than_two_tokens() {
        let now = 1_700_000_000;
        let samples = TransitionSamples {
            local: vec![
                sample(
                    "git status",
                    Some(0),
                    now - 300,
                    Some(50),
                    "nvim src/a.rs",
                    now - 290,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 200,
                    Some(50),
                    "nvim src/b.rs",
                    now - 190,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 100,
                    Some(50),
                    "nvim src/c.rs",
                    now - 90,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };

        let pred = predict_next_command(&PredictContext {
            prev_cmd: "git status",
            prev_exit_code: 0,
            cwd: Some("/repos/app"),
            git_root: Some("/repos/app"),
            now,
            samples: &samples,
            scope_stats: None,
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(pred, None);
    }

    #[test]
    fn measures_idle_gap_from_prev_completion_so_long_builds_still_pair() {
        let now = 1_700_000_000;
        // Command started 45 minutes before the next command, but ran for 44 minutes,
        // so the idle gap after completion is only 60 seconds (well under 30 minutes).
        let long_build_ms = 44 * 60 * 1_000;
        let samples = TransitionSamples {
            local: vec![
                sample(
                    "cargo build --release",
                    Some(0),
                    now - 10_000,
                    Some(long_build_ms),
                    "just install-local",
                    now - 10_000 + 45 * 60,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "cargo build --release",
                    Some(0),
                    now - 3_000,
                    Some(long_build_ms),
                    "just install-local",
                    now - 3_000 + 45 * 60,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };

        let pred = predict_next_command(&PredictContext {
            prev_cmd: "cargo build --release",
            prev_exit_code: 0,
            cwd: Some("/repos/app"),
            git_root: Some("/repos/app"),
            now,
            samples: &samples,
            scope_stats: None,
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(pred.as_deref(), Some("just install-local"));

        // Conversely, a fast command followed 31 minutes later must be excluded.
        let stale_samples = TransitionSamples {
            local: vec![
                sample(
                    "ls",
                    Some(0),
                    now - 5_000,
                    Some(10),
                    "git status",
                    now - 5_000 + 1_860,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "ls",
                    Some(0),
                    now - 2_000,
                    Some(10),
                    "git status",
                    now - 2_000 + 1_860,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };
        let stale_pred = predict_next_command(&PredictContext {
            prev_cmd: "ls",
            prev_exit_code: 0,
            cwd: Some("/repos/app"),
            git_root: Some("/repos/app"),
            now,
            samples: &stale_samples,
            scope_stats: None,
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(stale_pred, None);
    }

    #[test]
    fn enforces_confidence_gate_requiring_clear_lead_over_runner_up() {
        let now = 1_700_000_000;
        // 3x git diff vs 2x git log -> 60% share, but only 1.5x runner-up (< 2.0x) -> silent.
        let close_race = TransitionSamples {
            local: vec![
                sample(
                    "git status",
                    Some(0),
                    now - 500,
                    Some(20),
                    "git diff",
                    now - 495,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 400,
                    Some(20),
                    "git diff",
                    now - 395,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 300,
                    Some(20),
                    "git diff",
                    now - 295,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 200,
                    Some(20),
                    "git log",
                    now - 195,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 100,
                    Some(20),
                    "git log",
                    now - 95,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };
        assert_eq!(
            predict_next_command(&PredictContext {
                prev_cmd: "git status",
                prev_exit_code: 0,
                cwd: Some("/repos/app"),
                git_root: Some("/repos/app"),
                now,
                samples: &close_race,
                scope_stats: None,
                aliases: None,
                suggest_cfg: None,
            }),
            None
        );

        // One-off transition (count == 1) must also stay silent.
        let one_off = TransitionSamples {
            local: vec![sample(
                "git status",
                Some(0),
                now - 100,
                Some(20),
                "git diff",
                now - 95,
                "/repos/app",
                Some("/repos/app"),
            )],
            global: vec![],
        };
        assert_eq!(
            predict_next_command(&PredictContext {
                prev_cmd: "git status",
                prev_exit_code: 0,
                cwd: Some("/repos/app"),
                git_root: Some("/repos/app"),
                now,
                samples: &one_off,
                scope_stats: None,
                aliases: None,
                suggest_cfg: None,
            }),
            None
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn global_fallback_allows_same_base_tool_or_repo_known_cmd_and_blocks_cross_repo_leaks() {
        let now = 1_700_000_000;
        // Global history from a Rust repo: `git status` -> `cargo test` (3x),
        // and `git add -p` -> `git commit` (3x).
        let samples = TransitionSamples {
            local: vec![],
            global: vec![
                sample(
                    "git status",
                    Some(0),
                    now - 300,
                    Some(20),
                    "cargo test",
                    now - 290,
                    "/repos/rust-app",
                    Some("/repos/rust-app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 200,
                    Some(20),
                    "cargo test",
                    now - 190,
                    "/repos/rust-app",
                    Some("/repos/rust-app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 100,
                    Some(20),
                    "cargo test",
                    now - 90,
                    "/repos/rust-app",
                    Some("/repos/rust-app"),
                ),
                sample(
                    "git add -p",
                    Some(0),
                    now - 300,
                    Some(20),
                    "git commit",
                    now - 290,
                    "/repos/rust-app",
                    Some("/repos/rust-app"),
                ),
                sample(
                    "git add -p",
                    Some(0),
                    now - 200,
                    Some(20),
                    "git commit",
                    now - 190,
                    "/repos/rust-app",
                    Some("/repos/rust-app"),
                ),
            ],
        };

        // In a fresh Go repo with no cargo history, `git status` must NOT suggest `cargo test`.
        let go_repo_stats = HashMap::from([(
            "go test ./...".to_string(),
            StatEntry {
                count: 5,
                last_seen: now - 50,
            },
        )]);
        let blocked = predict_next_command(&PredictContext {
            prev_cmd: "git status",
            prev_exit_code: 0,
            cwd: Some("/repos/go-app"),
            git_root: Some("/repos/go-app"),
            now,
            samples: &samples,
            scope_stats: Some(SuggestScopeStats {
                git_repo: Some(&go_repo_stats),
                directory: None,
                git_repo_outcomes: None,
                directory_outcomes: None,
            }),
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(blocked, None);

        // Same-tool global transition (`git add -p` -> `git commit`) IS allowed in the fresh Go repo.
        let same_tool = predict_next_command(&PredictContext {
            prev_cmd: "git add -p",
            prev_exit_code: 0,
            cwd: Some("/repos/go-app"),
            git_root: Some("/repos/go-app"),
            now,
            samples: &samples,
            scope_stats: Some(SuggestScopeStats {
                git_repo: Some(&go_repo_stats),
                directory: None,
                git_repo_outcomes: None,
                directory_outcomes: None,
            }),
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(same_tool.as_deref(), Some("git commit"));

        // If `cargo test` IS known in the current repo's scope_stats, global fallback may emit it.
        let rust_repo_stats = HashMap::from([(
            "cargo test".to_string(),
            StatEntry {
                count: 2,
                last_seen: now - 50,
            },
        )]);
        let allowed_known = predict_next_command(&PredictContext {
            prev_cmd: "git status",
            prev_exit_code: 0,
            cwd: Some("/repos/other-rust"),
            git_root: Some("/repos/other-rust"),
            now,
            samples: &samples,
            scope_stats: Some(SuggestScopeStats {
                git_repo: Some(&rust_repo_stats),
                directory: None,
                git_repo_outcomes: None,
                directory_outcomes: None,
            }),
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(allowed_known.as_deref(), Some("cargo test"));
    }

    #[test]
    fn boosts_exact_cwd_over_other_dirs_in_same_git_repo_and_filters_redundant_cd() {
        let now = 1_700_000_000;
        let samples = TransitionSamples {
            local: vec![
                // Two transitions in `/repos/app/web` -> `npm test`
                sample(
                    "git pull",
                    Some(0),
                    now - 400,
                    Some(100),
                    "npm test",
                    now - 390,
                    "/repos/app/web",
                    Some("/repos/app"),
                ),
                sample(
                    "git pull",
                    Some(0),
                    now - 300,
                    Some(100),
                    "npm test",
                    now - 290,
                    "/repos/app/web",
                    Some("/repos/app"),
                ),
                // One transition in `/repos/app/api` -> `cargo test`
                sample(
                    "git pull",
                    Some(0),
                    now - 200,
                    Some(100),
                    "cargo test",
                    now - 190,
                    "/repos/app/api",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };

        // In `/repos/app/web`, `npm test` gets 1.5x boost (2 * 4 * 1.5 = 12) vs `cargo test` (4) -> 3x lead.
        let pred = predict_next_command(&PredictContext {
            prev_cmd: "git pull",
            prev_exit_code: 0,
            cwd: Some("/repos/app/web"),
            git_root: Some("/repos/app"),
            now,
            samples: &samples,
            scope_stats: None,
            aliases: None,
            suggest_cfg: None,
        });
        assert_eq!(pred.as_deref(), Some("npm test"));

        // Redundant `cd` into current directory must be filtered out.
        let cd_samples = TransitionSamples {
            local: vec![
                sample(
                    "git status",
                    Some(0),
                    now - 200,
                    Some(10),
                    "cd /repos/app/web",
                    now - 195,
                    "/repos/app/web",
                    Some("/repos/app"),
                ),
                sample(
                    "git status",
                    Some(0),
                    now - 100,
                    Some(10),
                    "cd /repos/app/web",
                    now - 95,
                    "/repos/app/web",
                    Some("/repos/app"),
                ),
            ],
            global: vec![],
        };
        assert_eq!(
            predict_next_command(&PredictContext {
                prev_cmd: "git status",
                prev_exit_code: 0,
                cwd: Some("/repos/app/web"),
                git_root: Some("/repos/app"),
                now,
                samples: &cd_samples,
                scope_stats: None,
                aliases: None,
                suggest_cfg: None,
            }),
            None
        );
    }

    #[test]
    fn chronological_log_replay_predicts_strictly_from_prior_events() {
        // Synthetic multi-step session log replayed chronologically:
        // each step predicts using ONLY transitions observed before it.
        let base_ts = 1_700_000_000u64;
        let events: &[(&str, i32, u64)] = &[
            ("git add src/a.rs", 0, 0),
            ("git commit -m \"feat: a\"", 0, 10),
            ("git push", 0, 20),
            ("git add src/b.rs", 0, 100),
            ("git commit -m \"feat: b\"", 0, 110),
            ("git push", 0, 120),
            ("git add src/c.rs", 0, 200),
            ("git commit -m \"feat: c\"", 0, 210),
            ("git push", 0, 220),
            ("git add src/d.rs", 0, 300),
            ("git commit -m \"feat: d\"", 0, 310),
            ("git push", 0, 320),
        ];

        let mut prior = TransitionSamples::default();
        let mut predictions = 0usize;
        let mut hits = 0usize;

        for idx in 1..events.len() {
            let (prev_cmd, prev_exit, prev_off) = events[idx - 1];
            let (actual_next, _, next_off) = events[idx];
            let pred = predict_next_command(&PredictContext {
                prev_cmd,
                prev_exit_code: prev_exit,
                cwd: Some("/repos/app"),
                git_root: Some("/repos/app"),
                now: base_ts + next_off,
                samples: &prior,
                scope_stats: None,
                aliases: None,
                suggest_cfg: None,
            });
            if let Some(ref p) = pred {
                predictions += 1;
                if actual_next == p || (p.ends_with(' ') && actual_next.starts_with(p.as_str())) {
                    hits += 1;
                }
            }
            let s = sample(
                prev_cmd,
                Some(prev_exit),
                base_ts + prev_off,
                Some(500),
                actual_next,
                base_ts + next_off,
                "/repos/app",
                Some("/repos/app"),
            );
            prior.local.push(s.clone());
            prior.global.push(s);
        }

        // After the first two cycles teach `git add -> git commit -m ` and `git commit -> git push`,
        // cycles 3 and 4 should produce accurate predictions with 100% precision.
        assert!(
            predictions >= 4,
            "expected >= 4 predictions across cycles 3-4, got {predictions}"
        );
        assert_eq!(hits, predictions, "every emitted prediction should match");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn predict_next_command_blocks_destructive_predictions_and_demotes_failing_followups() {
        let now = 1_700_000_000;
        let cfg = SuggestConfig::default();

        // 1. Repeated destructive transitions must never be predicted on an empty prompt.
        let destructive_samples = TransitionSamples {
            local: vec![
                sample(
                    "cargo build",
                    Some(0),
                    now - 200,
                    Some(500),
                    "rm -rf target",
                    now - 190,
                    "/repos/app",
                    Some("/repos/app"),
                ),
                sample(
                    "cargo build",
                    Some(0),
                    now - 100,
                    Some(500),
                    "rm -rf target",
                    now - 90,
                    "/repos/app",
                    Some("/repos/app"),
                ),
            ],
            global: Vec::new(),
        };
        assert_eq!(
            predict_next_command(&PredictContext {
                prev_cmd: "cargo build",
                prev_exit_code: 0,
                cwd: Some("/repos/app"),
                git_root: Some("/repos/app"),
                now,
                samples: &destructive_samples,
                scope_stats: None,
                aliases: None,
                suggest_cfg: Some(&cfg),
            }),
            None
        );

        // 2. Competing failing vs working follow-ups: 3 failing `just broken` must not beat
        //    2 passing `just check`.
        let mut s_fail1 = sample(
            "git pull",
            Some(0),
            now - 300,
            Some(100),
            "just broken",
            now - 295,
            "/repos/app",
            Some("/repos/app"),
        );
        s_fail1.next_exit_code = Some(1);
        let mut s_fail2 = sample(
            "git pull",
            Some(0),
            now - 200,
            Some(100),
            "just broken",
            now - 195,
            "/repos/app",
            Some("/repos/app"),
        );
        s_fail2.next_exit_code = Some(1);
        let mut s_fail3 = sample(
            "git pull",
            Some(0),
            now - 50,
            Some(100),
            "just broken",
            now - 45,
            "/repos/app",
            Some("/repos/app"),
        );
        s_fail3.next_exit_code = Some(1);

        let s_ok1 = sample(
            "git pull",
            Some(0),
            now - 400,
            Some(100),
            "just check",
            now - 395,
            "/repos/app",
            Some("/repos/app"),
        );
        let s_ok2 = sample(
            "git pull",
            Some(0),
            now - 150,
            Some(100),
            "just check",
            now - 145,
            "/repos/app",
            Some("/repos/app"),
        );

        let competing = TransitionSamples {
            local: vec![s_ok1, s_fail1, s_fail2, s_ok2, s_fail3],
            global: Vec::new(),
        };
        assert_ne!(
            predict_next_command(&PredictContext {
                prev_cmd: "git pull",
                prev_exit_code: 0,
                cwd: Some("/repos/app"),
                git_root: Some("/repos/app"),
                now,
                samples: &competing,
                scope_stats: None,
                aliases: None,
                suggest_cfg: Some(&cfg),
            })
            .as_deref(),
            Some("just broken")
        );

        // 3. Sole repeated TDD re-run still predicts even when the follow-up failed.
        let mut tdd1 = sample(
            "cargo nextest run",
            Some(1),
            now - 200,
            Some(100),
            "cargo nextest run",
            now - 180,
            "/repos/app",
            Some("/repos/app"),
        );
        tdd1.next_exit_code = Some(1);
        let mut tdd2 = sample(
            "cargo nextest run",
            Some(1),
            now - 100,
            Some(100),
            "cargo nextest run",
            now - 80,
            "/repos/app",
            Some("/repos/app"),
        );
        tdd2.next_exit_code = Some(1);
        let tdd_samples = TransitionSamples {
            local: vec![tdd1, tdd2],
            global: Vec::new(),
        };
        assert_eq!(
            predict_next_command(&PredictContext {
                prev_cmd: "cargo nextest run",
                prev_exit_code: 1,
                cwd: Some("/repos/app"),
                git_root: Some("/repos/app"),
                now,
                samples: &tdd_samples,
                scope_stats: None,
                aliases: None,
                suggest_cfg: Some(&cfg),
            })
            .as_deref(),
            Some("cargo nextest run")
        );
    }
}

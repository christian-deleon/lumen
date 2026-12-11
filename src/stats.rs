//! Frecency (frequency + recency) usage statistics for commands, subcommands, and full lines.
//!
//! Maintained as a pure in-memory hot cache during keystrokes and persisted in `lumos.db` via
//! [`crate::db::StateDb`]; includes read-only `stats.tsv` parsing for one-time migration.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_LINES: usize = 4000;
pub const MAX_DIR_LINES: usize = 6000;
pub const MAX_COMMANDS: usize = 1000;
pub const MAX_SUBCOMMANDS: usize = 2000;

/// Single usage record for a command, subcommand pair, or full command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatEntry {
    pub count: u64,
    pub last_seen: u64,
}

/// Aggregated exit-code outcome counts for a single command line.
///
/// Exit code `0` counts as a success, `1..=127` counts as a failure, and `None`, `< 0`, or
/// `>= 128` (e.g. `130` from `Ctrl+C` / `SIGINT`, or imported `.bash_history`) counts as neutral
/// (included in `total`, excluded from `failures`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OutcomeStats {
    pub total: u64,
    pub successes: u64,
    pub failures: u64,
}

impl OutcomeStats {
    pub fn record(&mut self, exit_code: Option<i32>) {
        self.total = self.total.saturating_add(1);
        if let Some(code) = exit_code {
            if code == 0 {
                self.successes = self.successes.saturating_add(1);
            } else if (1..=127).contains(&code) {
                self.failures = self.failures.saturating_add(1);
            }
        }
    }

    /// Has good runs and fails no more often than it works.
    #[must_use]
    pub const fn works(self) -> bool {
        self.good_runs() > 0 && self.failures <= self.good_runs()
    }

    /// Has failed and never once completed without failing.
    #[must_use]
    pub const fn never_succeeded(self) -> bool {
        self.failures > 0 && self.good_runs() == 0
    }

    /// Runs that did not fail (`successes + neutral`), including `0`, `NULL`, and signal exits.
    #[must_use]
    pub const fn good_runs(self) -> u64 {
        self.total.saturating_sub(self.failures)
    }

    /// Laplace-smoothed reliability ratio in `(0.0, 1.0]` based on recorded successes vs failures.
    #[must_use]
    pub fn reliability(self) -> f64 {
        if self.failures == 0 {
            return 1.0;
        }
        #[allow(clippy::cast_precision_loss)]
        {
            (self.successes as f64 + 1.0) / (self.successes as f64 + self.failures as f64 + 1.0)
        }
    }

    /// Multiplicative discount applied to frecency scores when failure-aware ranking is enabled,
    /// discounting both retry-count inflation and high historical failure rates.
    #[must_use]
    pub fn frecency_multiplier(self) -> f64 {
        if self.failures == 0 || self.total == 0 {
            return 1.0;
        }
        #[allow(clippy::cast_precision_loss)]
        let effective_ratio =
            (self.good_runs() as f64 + 0.25 * self.failures as f64) / (self.total as f64);
        effective_ratio * self.reliability()
    }
}

/// Compute a command's frecency score, optionally discounted by historical non-zero exit rates.
#[must_use]
pub fn adjusted_frecency(
    stat: StatEntry,
    outcome: Option<OutcomeStats>,
    now: u64,
    failure_ranking: bool,
) -> f64 {
    if !failure_ranking {
        return stat.frecency(now);
    }
    let Some(out) = outcome else {
        return stat.frecency(now);
    };
    if out.failures == 0 {
        return stat.frecency(now);
    }
    let recency_weight = StatEntry {
        count: 1,
        last_seen: stat.last_seen,
    }
    .frecency(now);
    #[allow(clippy::cast_precision_loss)]
    let effective_count = (out.good_runs() as f64) + 0.25 * (out.failures as f64);
    effective_count * recency_weight * out.reliability()
}

fn set_membership(set: &mut HashSet<String>, item: &str, present: bool) {
    if present {
        if !set.contains(item) {
            set.insert(item.to_string());
        }
    } else {
        set.remove(item);
    }
}

impl StatEntry {
    /// Compute a zoxide-style frecency score combining frequency and recency.
    pub fn frecency(self, now: u64) -> f64 {
        let age = now.saturating_sub(self.last_seen);
        let weight = if age < 3_600 {
            4.0
        } else if age < 86_400 {
            2.0
        } else if age < 604_800 {
            1.0
        } else if age < 2_592_000 {
            0.5
        } else {
            0.25
        };
        #[allow(clippy::cast_precision_loss)]
        let base = self.count as f64 * weight;
        base
    }
}

#[derive(Debug, Default, Clone)]
pub struct StatsStore {
    lines: HashMap<String, StatEntry>,
    dir_lines: HashMap<String, StatEntry>,
    commands: HashMap<String, StatEntry>,
    subcommands: HashMap<String, StatEntry>,
    outcomes: HashMap<String, OutcomeStats>,
    /// Never-succeeded lines keyed by `"before\0edit-key\0after"` (see `typo::one_edit_keys`).
    typo_index: HashMap<String, HashSet<String>>,
    typo_shadowed: HashSet<String>,
}

impl StatsStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse a TSV stats document into a `StatsStore`. Malformed lines are skipped safely.
    pub fn parse(content: &str) -> Self {
        let mut store = Self::new();
        for raw in content.lines() {
            let line = raw.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.splitn(4, '\t');
            let (Some(kind), Some(count_s), Some(seen_s), Some(key)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Ok(count), Ok(last_seen)) = (count_s.parse::<u64>(), seen_s.parse::<u64>()) else {
                continue;
            };
            if key.is_empty() {
                continue;
            }
            if kind == "-L" {
                store.lines.remove(key);
                let suffix = format!("\t{key}");
                store.dir_lines.retain(|k, _| !k.ends_with(&suffix));
                continue;
            }
            if count == 0 {
                continue;
            }
            let entry = StatEntry { count, last_seen };
            match kind {
                "L" => {
                    store.lines.insert(key.to_string(), entry);
                }
                "D" => {
                    if key.contains('\t') {
                        store.dir_lines.insert(key.to_string(), entry);
                    }
                }
                "C" => {
                    store.commands.insert(key.to_string(), entry);
                }
                "S" => {
                    store.subcommands.insert(key.to_string(), entry);
                }
                "+L" => merge_single_delta(&mut store.lines, key, entry),
                "+D" => {
                    if key.contains('\t') {
                        merge_single_delta(&mut store.dir_lines, key, entry);
                    }
                }
                "+C" => merge_single_delta(&mut store.commands, key, entry),
                "+S" => merge_single_delta(&mut store.subcommands, key, entry),
                _ => {}
            }
        }
        store
    }

    /// Seed empty stats from existing Bash history lines so first-run frecency works immediately.
    pub fn seed_from_history(&mut self, history: &[&str], now: u64) {
        if !self.lines.is_empty() || !self.commands.is_empty() {
            return;
        }
        let total = history.len();
        for (idx, &raw) in history.iter().enumerate() {
            // Spread synthetic timestamps gently backward so newer history entries score higher.
            let offset = u64::try_from(total.saturating_sub(idx)).unwrap_or(0) * 60;
            let ts = now.saturating_sub(offset);
            self.record_internal(raw, None, ts);
        }
    }

    /// Record an executed command line at `now` (Unix epoch seconds).
    pub fn record(&mut self, raw_line: &str, now: u64) {
        self.record_internal(raw_line, None, now);
    }

    /// Record an executed command line along with its repository/directory scope.
    pub fn record_with_scope(&mut self, raw_line: &str, scope: Option<&str>, now: u64) {
        self.record_internal(raw_line, scope, now);
    }

    fn record_internal(&mut self, raw_line: &str, scope: Option<&str>, now: u64) {
        // Respect ignorespace convention and skip multiline/control-containing entries.
        if raw_line.is_empty()
            || raw_line.starts_with(char::is_whitespace)
            || raw_line.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return;
        }
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            return;
        }

        bump(&mut self.lines, trimmed, now);

        if let Some(sc) = scope
            && !sc.is_empty()
            && !sc.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            let scoped_key = format!("{sc}\t{trimmed}");
            bump(&mut self.dir_lines, &scoped_key, now);
        }

        if let Some((cmd, sub, sub2)) = extract_cmd_and_subs(trimmed) {
            bump(&mut self.commands, cmd, now);
            if let Some(sub_word) = sub {
                let pair = format!("{cmd} {sub_word}");
                bump(&mut self.subcommands, &pair, now);
                if let Some(sub2_word) = sub2 {
                    let triple = format!("{cmd} {sub_word} {sub2_word}");
                    bump(&mut self.subcommands, &triple, now);
                }
            }
        }
    }

    /// Remove a command line from global and directory-scoped in-memory stats.
    pub fn remove_line(&mut self, raw_line: &str) {
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            return;
        }
        self.lines.remove(trimmed);
        if let Some(old) = self.outcomes.remove(trimmed) {
            self.update_typo_shadows(trimmed, old.works());
        }
        let suffix = format!("\t{trimmed}");
        self.dir_lines.retain(|k, _| !k.ends_with(&suffix));
    }

    pub fn line_score(&self, line: &str, now: u64) -> Option<(f64, u64)> {
        self.lines.get(line).map(|e| (e.frecency(now), e.last_seen))
    }

    pub fn line_entry(&self, line: &str) -> Option<StatEntry> {
        self.lines.get(line).copied()
    }

    pub fn record_outcome(&mut self, raw_line: &str, exit_code: Option<i32>) {
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            return;
        }
        let entry = self.outcomes.entry(trimmed.to_string()).or_default();
        let was_working = entry.works();
        entry.record(exit_code);
        self.update_typo_shadows(trimmed, was_working);
    }

    pub fn insert_loaded_outcome(&mut self, cmd: &str, outcome: OutcomeStats) {
        if cmd.is_empty() || outcome.total == 0 {
            return;
        }
        let was_working = self
            .outcomes
            .insert(cmd.to_string(), outcome)
            .is_some_and(OutcomeStats::works);
        self.update_typo_shadows(cmd, was_working);
    }

    /// Re-evaluate typo shadowing around `line` after its outcome changed or was removed.
    /// A never-succeeded line is shadowed while a working line one edit away in the subcommand
    /// slot exists, so ghost suggestions prefer the command that was meant.
    fn update_typo_shadows(&mut self, line: &str, was_working: bool) {
        use crate::typo::{is_one_edit_typo, is_typo_comparable, one_edit_keys};

        let Some((before, word, after)) = crate::typo::split_subcommand_slot(line) else {
            return;
        };
        if !is_typo_comparable(word) {
            return;
        }
        let outcome = self.outcomes.get(line).copied();
        let keys: Vec<String> = one_edit_keys(word)
            .into_iter()
            .map(|k| format!("{before}\0{k}\0{after}"))
            .collect();

        if outcome.is_some_and(OutcomeStats::never_succeeded) {
            for key in &keys {
                self.typo_index
                    .entry(key.clone())
                    .or_default()
                    .insert(line.to_string());
            }
            let shadowed = self.has_working_twin(before, word, after);
            set_membership(&mut self.typo_shadowed, line, shadowed);
        } else {
            for key in &keys {
                if let Some(set) = self.typo_index.get_mut(key) {
                    set.remove(line);
                    if set.is_empty() {
                        self.typo_index.remove(key);
                    }
                }
            }
            self.typo_shadowed.remove(line);
        }

        let line_works = outcome.is_some_and(OutcomeStats::works);
        if line_works == was_working {
            return;
        }
        let neighbors: HashSet<String> = keys
            .iter()
            .filter_map(|k| self.typo_index.get(k))
            .flatten()
            .filter(|typo| typo.as_str() != line)
            .cloned()
            .collect();
        for typo in neighbors {
            let typo_word = &typo[before.len()..typo.len() - after.len()];
            if !is_one_edit_typo(typo_word, word) {
                continue;
            }
            let shadowed = line_works || self.has_working_twin(before, typo_word, after);
            set_membership(&mut self.typo_shadowed, &typo, shadowed);
        }
    }

    fn has_working_twin(&self, before: &str, word: &str, after: &str) -> bool {
        let mut candidate = String::with_capacity(before.len() + word.len() + 1 + after.len());
        crate::typo::any_one_edit_variant(word, |variant| {
            candidate.clear();
            candidate.push_str(before);
            candidate.push_str(variant);
            candidate.push_str(after);
            self.outcomes.get(&candidate).is_some_and(|o| o.works())
                && crate::typo::is_one_edit_typo(word, variant)
        })
    }

    #[must_use]
    pub fn line_outcome(&self, line: &str) -> Option<OutcomeStats> {
        self.outcomes.get(line).copied()
    }

    #[must_use]
    pub fn outcomes(&self) -> &HashMap<String, OutcomeStats> {
        &self.outcomes
    }

    #[must_use]
    pub fn typo_shadowed(&self) -> &HashSet<String> {
        &self.typo_shadowed
    }

    #[must_use]
    pub fn is_typo_shadowed(&self, line: &str) -> bool {
        self.typo_shadowed.contains(line)
    }

    pub fn dir_line_score(&self, scope: &str, line: &str, now: u64) -> Option<(f64, u64)> {
        let key = format!("{scope}\t{line}");
        self.dir_lines
            .get(&key)
            .map(|e| (e.frecency(now), e.last_seen))
    }

    /// Iterate over all command lines recorded under a specific repository/directory `scope`.
    pub fn iter_scope_lines<'a>(
        &'a self,
        scope: &'a str,
    ) -> impl Iterator<Item = (&'a str, StatEntry)> {
        let prefix = format!("{scope}\t");
        self.dir_lines
            .iter()
            .filter_map(move |(k, v)| k.strip_prefix(&prefix).map(|line| (line, *v)))
    }

    pub fn command_score(&self, cmd: &str, now: u64) -> Option<(f64, u64)> {
        self.commands
            .get(cmd)
            .map(|e| (e.frecency(now), e.last_seen))
    }

    pub fn subcommand_score(&self, cmd: &str, sub: &str, now: u64) -> Option<(f64, u64)> {
        let key = format!("{cmd} {sub}");
        self.subcommands
            .get(&key)
            .map(|e| (e.frecency(now), e.last_seen))
    }

    pub fn subcommand_count(&self, cmd: &str, sub: &str) -> u64 {
        let key = format!("{cmd} {sub}");
        self.subcommands.get(&key).map_or(0, |e| e.count)
    }

    pub fn nested_subcommand_score(
        &self,
        cmd: &str,
        sub: &str,
        sub2: &str,
        now: u64,
    ) -> Option<(f64, u64)> {
        let key = format!("{cmd} {sub} {sub2}");
        self.subcommands
            .get(&key)
            .map(|e| (e.frecency(now), e.last_seen))
    }

    /// Iterate over all recorded full command lines and their stats.
    pub fn iter_lines(&self) -> impl Iterator<Item = (&str, StatEntry)> {
        self.lines.iter().map(|(k, v)| (k.as_str(), *v))
    }

    /// Iterate over all directory-scoped line stats as `(scope, line, entry)`.
    pub fn iter_dir_lines(&self) -> impl Iterator<Item = (&str, &str, StatEntry)> {
        self.dir_lines
            .iter()
            .filter_map(|(k, v)| k.split_once('\t').map(|(scope, line)| (scope, line, *v)))
    }

    /// Iterate over all recorded top-level command stats.
    pub fn iter_commands(&self) -> impl Iterator<Item = (&str, StatEntry)> {
        self.commands.iter().map(|(k, v)| (k.as_str(), *v))
    }

    /// Iterate over all recorded subcommand and nested-subcommand stats.
    pub fn iter_subcommands(&self) -> impl Iterator<Item = (&str, StatEntry)> {
        self.subcommands.iter().map(|(k, v)| (k.as_str(), *v))
    }

    /// Hydrate a single entry loaded from persistent storage into the in-memory hot cache.
    pub fn insert_loaded(&mut self, kind: &str, key: &str, scope: &str, entry: StatEntry) {
        if key.is_empty() || entry.count == 0 {
            return;
        }
        match kind {
            "L" => {
                self.lines.insert(key.to_string(), entry);
            }
            "D" if !scope.is_empty() => {
                self.dir_lines.insert(format!("{scope}\t{key}"), entry);
            }
            "C" => {
                self.commands.insert(key.to_string(), entry);
            }
            "S" => {
                self.subcommands.insert(key.to_string(), entry);
            }
            _ => {}
        }
    }

    /// Fast O(1) check whether `(cmd, sub)` has been recorded in stats.
    pub fn has_subcommand(&self, cmd: &str, sub: &str) -> bool {
        let key = format!("{cmd} {sub}");
        self.subcommands.contains_key(&key)
    }

    /// Fast O(1) check whether `(cmd, sub, sub2)` has been recorded in stats.
    pub fn has_nested_subcommand(&self, cmd: &str, sub: &str, sub2: &str) -> bool {
        let key = format!("{cmd} {sub} {sub2}");
        self.subcommands.contains_key(&key)
    }

    /// Collect all recorded subcommands for a given command `cmd`.
    pub fn learned_subcommands(&self, cmd: &str) -> Vec<&str> {
        let prefix = format!("{cmd} ");
        self.subcommands
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix))
            .filter(|rest| !rest.contains(' '))
            .collect()
    }

    /// Collect all recorded nested subcommands for `(cmd, sub)`.
    pub fn learned_nested_subcommands(&self, cmd: &str, sub: &str) -> Vec<&str> {
        let prefix = format!("{cmd} {sub} ");
        self.subcommands
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix))
            .filter(|rest| !rest.contains(' '))
            .collect()
    }

    pub fn total_entries(&self) -> usize {
        self.lines.len() + self.commands.len() + self.subcommands.len()
    }
}

pub fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Walk upward from `cwd` looking for a `.git` directory or file; returns `None` outside git repos.
/// For linked git worktrees (`.git` file with `gitdir:` + `commondir`), resolves to the shared
/// repository root so sibling worktrees share one repository scope.
pub fn resolve_git_root(cwd: &Path) -> Option<String> {
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        let dot_git = dir.join(".git");
        if let Ok(meta) = fs::metadata(&dot_git) {
            let root = if meta.is_file() {
                resolve_worktree_common_root(dir, &dot_git).unwrap_or_else(|| dir.to_path_buf())
            } else {
                dir.to_path_buf()
            };
            let canonical = fs::canonicalize(&root).unwrap_or(root);
            return Some(canonical.to_string_lossy().into_owned());
        }
        cur = dir.parent();
    }
    None
}

fn read_small_regular_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn resolve_worktree_common_root(worktree_dir: &Path, dot_git: &Path) -> Option<PathBuf> {
    let raw = read_small_regular_file(dot_git)?;
    let first_line = raw.lines().next()?.trim();
    let gitdir_str = first_line.strip_prefix("gitdir:")?.trim();
    if gitdir_str.is_empty() {
        return None;
    }
    let gitdir_raw = Path::new(gitdir_str);
    let gitdir = if gitdir_raw.is_absolute() {
        normalize_path(gitdir_raw)
    } else {
        normalize_path(&worktree_dir.join(gitdir_raw))
    };

    // Linked worktrees have a `commondir` file pointing to the shared `.git`/`.bare` dir;
    // submodules do not, so they stay scoped to their own directory.
    let commondir_raw = read_small_regular_file(&gitdir.join("commondir"))?;
    let commondir_str = commondir_raw.lines().next()?.trim();
    if commondir_str.is_empty() {
        return None;
    }
    let commondir_path = Path::new(commondir_str);
    let common_dir = if commondir_path.is_absolute() {
        normalize_path(commondir_path)
    } else {
        normalize_path(&gitdir.join(commondir_path))
    };

    match common_dir.file_name().and_then(|n| n.to_str()) {
        Some(".git" | ".bare") => common_dir.parent().map(Path::to_path_buf),
        _ => Some(common_dir),
    }
}

fn normalize_path(path: &Path) -> PathBuf {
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

/// Resolve the repository/directory scope for `cwd`: returns the git root when inside a repo,
/// otherwise `cwd` itself.
pub fn resolve_scope(cwd: &Path) -> String {
    resolve_git_root(cwd).unwrap_or_else(|| cwd.to_string_lossy().into_owned())
}

/// Short display label for a scope path (basename, or `/` for filesystem root).
pub fn scope_label(scope: &str) -> &str {
    Path::new(scope)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(scope)
}

/// Extract `(command, optional_subcommand, optional_nested_subcommand)` from a command line,
/// skipping leading env assignments (`FOO=1`) and `sudo` wrappers.
pub fn extract_cmd_and_subs(line: &str) -> Option<(&str, Option<&str>, Option<&str>)> {
    let parsed = crate::shell::parse(line);
    let seg = parsed.segments.first()?;
    let cmd_tok = seg.command.as_ref()?;
    let cmd = &line[cmd_tok.range.clone()];
    if cmd.is_empty() {
        return None;
    }

    let sub = seg
        .args
        .first()
        .map(|a| &line[a.range.clone()])
        .filter(|t| is_subcommand_token(t));
    let sub2 = if sub.is_some() {
        seg.args
            .get(1)
            .map(|a| &line[a.range.clone()])
            .filter(|t| is_subcommand_token(t))
    } else {
        None
    };
    Some((cmd, sub, sub2))
}

fn is_subcommand_token(tok: &str) -> bool {
    !tok.is_empty()
        && !tok.starts_with('-')
        && !tok.contains('/')
        && !tok.contains('=')
        && !tok.contains('$')
        && tok
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b':')
        && tok.as_bytes()[0].is_ascii_alphabetic()
}

fn bump(map: &mut HashMap<String, StatEntry>, key: &str, now: u64) {
    map.entry(key.to_string())
        .and_modify(|e| {
            e.count = e.count.saturating_add(1);
            e.last_seen = e.last_seen.max(now);
        })
        .or_insert(StatEntry {
            count: 1,
            last_seen: now,
        });
}

fn merge_single_delta(target: &mut HashMap<String, StatEntry>, key: &str, d: StatEntry) {
    target
        .entry(key.to_string())
        .and_modify(|e| {
            e.count = e.count.saturating_add(d.count);
            e.last_seen = e.last_seen.max(d.last_seen);
        })
        .or_insert(d);
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pretty_assertions::assert_eq;
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn frecency_favors_frequent_recent_over_one_off() {
        let now = 1_700_000_000;
        let frequent_yesterday = StatEntry {
            count: 50,
            last_seen: now - 40_000,
        };
        let one_off_just_now = StatEntry {
            count: 1,
            last_seen: now - 30,
        };
        assert!(frequent_yesterday.frecency(now) > one_off_just_now.frecency(now));

        let brand_new = StatEntry {
            count: 1,
            last_seen: now - 10,
        };
        let old_rare = StatEntry {
            count: 2,
            last_seen: now - 4_000_000,
        };
        assert!(brand_new.frecency(now) > old_rare.frecency(now));
    }

    #[test]
    fn record_extracts_command_and_subcommand_including_sudo_and_env() {
        let mut store = StatsStore::new();
        let now = 1_700_000_000;
        store.record("kubectl get pods -A", now);
        store.record("KUBECONFIG=/tmp/k sudo -E kubectl get nodes", now + 5);
        store.record("cat ./README.md", now + 10);
        store.record(" secret-cmd", now + 15);

        assert_eq!(store.commands.get("kubectl").map(|e| e.count), Some(2));
        assert!(store.has_subcommand("kubectl", "get"));
        assert!(!store.has_subcommand("kubectl", "delete"));
        assert!(store.has_nested_subcommand("kubectl", "get", "pods"));
        assert!(!store.has_nested_subcommand("kubectl", "get", "secrets"));
        assert_eq!(
            store.subcommands.get("kubectl get").map(|e| e.count),
            Some(2)
        );
        assert_eq!(store.commands.get("cat").map(|e| e.count), Some(1));
        assert_eq!(store.learned_subcommands("cat"), Vec::<&str>::new());
        assert!(!store.commands.contains_key("secret-cmd"));
    }

    #[test]
    fn parse_merges_legacy_tsv_deltas_and_tombstones() {
        let raw = "# lumos stats v1\n\
            C\t2\t1000\tgit\n\
            L\t2\t1000\tgit status\n\
            D\t2\t1000\t/repos/app\tgit status\n\
            +C\t1\t1010\tgit\n\
            +L\t1\t1010\tgit status\n\
            +L\t1\t1020\tcargo check\n\
            +D\t1\t1020\t/repos/app\tcargo check\n\
            -L\t0\t0\tcargo check\n";
        let store = StatsStore::parse(raw);
        assert_eq!(store.lines.get("git status").map(|e| e.count), Some(3));
        assert_eq!(store.commands.get("git").map(|e| e.count), Some(3));
        assert!(
            store
                .dir_line_score("/repos/app", "git status", 1020)
                .is_some()
        );
        assert!(store.line_score("cargo check", 1020).is_none());
        assert!(
            store
                .dir_line_score("/repos/app", "cargo check", 1020)
                .is_none()
        );
    }

    #[test]
    fn remove_line_cleans_global_and_scoped_entries() {
        let now = 1_700_000_000;
        let mut store = StatsStore::new();
        store.record_with_scope("cargo nextest run", Some("/repos/lumos"), now);
        store.record_with_scope("kubectl get pods", Some("/repos/infra"), now + 1);

        assert!(
            store
                .dir_line_score("/repos/lumos", "cargo nextest run", now + 2)
                .is_some()
        );
        assert!(
            store
                .dir_line_score("/repos/infra", "cargo nextest run", now + 2)
                .is_none()
        );

        store.remove_line("cargo nextest run");
        assert!(store.line_score("cargo nextest run", now + 3).is_none());
        assert!(
            store
                .dir_line_score("/repos/lumos", "cargo nextest run", now + 3)
                .is_none()
        );
        assert!(store.line_score("kubectl get pods", now + 3).is_some());
    }

    #[test]
    fn resolve_scope_finds_git_root_and_falls_back_to_cwd() {
        let dir = tempdir().expect("tempdir");
        let repo = dir.path().join("myrepo");
        let nested = repo.join("src").join("sub");
        fs::create_dir_all(&nested).expect("mkdir");
        fs::create_dir(repo.join(".git")).expect("mkdir .git");
        let canonical_repo = fs::canonicalize(&repo).unwrap_or_else(|_| repo.clone());

        assert_eq!(
            resolve_git_root(&nested).as_deref(),
            Some(canonical_repo.to_string_lossy().as_ref())
        );
        assert_eq!(resolve_scope(&nested), canonical_repo.to_string_lossy());
        assert_eq!(scope_label(&resolve_scope(&nested)), "myrepo");

        let plain = dir.path().join("plain");
        fs::create_dir(&plain).expect("mkdir plain");
        assert_eq!(resolve_git_root(&plain), None);
        assert_eq!(resolve_scope(&plain), plain.to_string_lossy());
    }

    #[test]
    fn resolve_git_root_unifies_linked_worktrees_and_preserves_submodules() {
        let dir = tempdir().expect("tempdir");
        let base = fs::canonicalize(dir.path()).unwrap_or_else(|_| dir.path().to_path_buf());

        // 1. Standard repo with two sibling linked worktrees (codename folders).
        let main_repo = base.join("myrepo");
        let git_dir = main_repo.join(".git");
        let wt1_gitdir = git_dir.join("worktrees").join("wt-alpha");
        let wt2_gitdir = git_dir.join("worktrees").join("wt-beta");
        let wt1 = main_repo.join("wt-alpha");
        let wt1_sub = wt1.join("src");
        let wt2 = main_repo.join("wt-beta");
        fs::create_dir_all(&wt1_gitdir).expect("mkdir wt1 gitdir");
        fs::create_dir_all(&wt2_gitdir).expect("mkdir wt2 gitdir");
        fs::create_dir_all(&wt1_sub).expect("mkdir wt1/src");
        fs::create_dir_all(&wt2).expect("mkdir wt2");
        fs::write(wt1_gitdir.join("commondir"), "../..\n").expect("write wt1 commondir");
        fs::write(wt2_gitdir.join("commondir"), "../..\n").expect("write wt2 commondir");
        fs::write(
            wt1.join(".git"),
            format!("gitdir: {}\n", wt1_gitdir.display()),
        )
        .expect("write wt1 .git");
        fs::write(wt2.join(".git"), "gitdir: ../.git/worktrees/wt-beta\n").expect("write wt2 .git");

        let expected_repo = main_repo.to_string_lossy().into_owned();
        assert_eq!(
            resolve_git_root(&main_repo).as_deref(),
            Some(expected_repo.as_str())
        );
        assert_eq!(
            resolve_git_root(&wt1).as_deref(),
            Some(expected_repo.as_str())
        );
        assert_eq!(
            resolve_git_root(&wt1_sub).as_deref(),
            Some(expected_repo.as_str())
        );
        assert_eq!(
            resolve_git_root(&wt2).as_deref(),
            Some(expected_repo.as_str())
        );
        assert_eq!(scope_label(&expected_repo), "myrepo");

        // 2. Bare repo (`.bare` layout) with a linked worktree.
        let bare_root = base.join("project");
        let bare_wt_gitdir = bare_root.join(".bare").join("worktrees").join("bright-fox");
        let bare_wt = bare_root.join("bright-fox");
        fs::create_dir_all(&bare_wt_gitdir).expect("mkdir bare wt gitdir");
        fs::create_dir_all(&bare_wt).expect("mkdir bare wt");
        fs::write(bare_wt_gitdir.join("commondir"), "../..\n").expect("write bare commondir");
        fs::write(
            bare_wt.join(".git"),
            format!("gitdir: {}\n", bare_wt_gitdir.display()),
        )
        .expect("write bare wt .git");
        assert_eq!(
            resolve_git_root(&bare_wt).as_deref(),
            Some(bare_root.to_string_lossy().as_ref())
        );

        // 3. Linked worktree whose `.git` file points through a symlinked parent (like `/var` -> `/private/var` on macOS).
        #[cfg(unix)]
        {
            let link_root = base.join("symlink_root");
            std::os::unix::fs::symlink(&base, &link_root).expect("symlink root");
            let wt_sym_gitdir = git_dir.join("worktrees").join("wt-sym");
            let wt_sym = base.join("wt-sym");
            fs::create_dir_all(&wt_sym_gitdir).expect("mkdir wt-sym gitdir");
            fs::create_dir_all(&wt_sym).expect("mkdir wt-sym");
            fs::write(wt_sym_gitdir.join("commondir"), "../..\n").expect("write wt-sym commondir");
            let symlinked_gitdir = link_root
                .join("myrepo")
                .join(".git")
                .join("worktrees")
                .join("wt-sym");
            fs::write(
                wt_sym.join(".git"),
                format!("gitdir: {}\n", symlinked_gitdir.display()),
            )
            .expect("write wt-sym .git");
            assert_eq!(resolve_git_root(&wt_sym), resolve_git_root(&main_repo));
        }

        // 4. Git submodule (`.git` file without `commondir`) stays scoped to the submodule root.
        let submod_gitdir = git_dir.join("modules").join("vendor");
        let submod = main_repo.join("vendor");
        fs::create_dir_all(&submod_gitdir).expect("mkdir submod gitdir");
        fs::create_dir_all(&submod).expect("mkdir submod");
        fs::write(
            submod.join(".git"),
            format!("gitdir: {}\n", submod_gitdir.display()),
        )
        .expect("write submod .git");
        assert_eq!(
            resolve_git_root(&submod).as_deref(),
            Some(submod.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn typo_shadow_hides_never_succeeded_subcommand_with_working_twin() {
        let mut store = StatsStore::new();
        store.record_outcome("tofu apply", Some(0));
        for _ in 0..4 {
            store.record_outcome("tofu appyl", Some(1));
        }
        store.insert_loaded_outcome(
            "git push",
            OutcomeStats {
                total: 3,
                successes: 3,
                failures: 0,
            },
        );
        store.record_outcome("git psuh", Some(1));
        assert!(store.is_typo_shadowed("tofu appyl"));
        assert!(store.is_typo_shadowed("git psuh"));
        assert!(!store.is_typo_shadowed("tofu apply"));

        // One success means it is a real command, not a typo.
        store.record_outcome("git psuh", Some(0));
        assert!(!store.is_typo_shadowed("git psuh"));

        // Without the working twin there is nothing to prefer.
        store.remove_line("tofu apply");
        assert!(!store.is_typo_shadowed("tofu appyl"));

        // Twin order does not matter: the typo is shadowed once the twin succeeds later.
        store.record_outcome("tofu apply", Some(0));
        assert!(store.is_typo_shadowed("tofu appyl"));

        // A twin that now fails more than it works stops vouching for the spelling.
        store.record_outcome("tofu apply", Some(1));
        store.record_outcome("tofu apply", Some(1));
        assert!(!store.is_typo_shadowed("tofu appyl"));
    }

    #[test]
    fn typo_shadow_ignores_argument_differences_digits_and_failing_twins() {
        let mut store = StatsStore::new();
        // Differences outside the subcommand slot are never twins.
        store.record_outcome("kubectl logs pod-a", Some(0));
        store.record_outcome("kubectl logs pod-b", Some(1));
        store.record_outcome("cargo test", Some(0));
        store.record_outcome("cargo test -p foo", Some(1));
        // Slot words differing in digits (hosts, ids) are never twins.
        store.record_outcome("ssh web1", Some(0));
        store.record_outcome("ssh web2", Some(1));
        // A twin that is itself failing is no evidence of a typo.
        store.record_outcome("make tests", Some(1));
        store.record_outcome("make test", Some(1));
        // More than one edit apart is not a twin.
        store.record_outcome("just check", Some(0));
        store.record_outcome("just chekc-all", Some(1));

        for line in [
            "kubectl logs pod-b",
            "cargo test -p foo",
            "ssh web2",
            "make tests",
            "make test",
            "just chekc-all",
        ] {
            assert!(
                !store.is_typo_shadowed(line),
                "{line} should not be shadowed"
            );
        }
    }

    #[test]
    fn stats_store_records_and_removes_in_memory_outcomes() {
        let mut store = StatsStore::new();
        store.record_outcome("cargo test", Some(0));
        store.record_outcome("cargo test", Some(1));
        store.record_outcome("cargo test", Some(127));
        store.record_outcome("cargo test", Some(130));
        store.record_outcome("cargo test", None);

        let out = store.line_outcome("cargo test").expect("recorded outcome");
        assert_eq!(
            out,
            OutcomeStats {
                total: 5,
                successes: 1,
                failures: 2,
            }
        );
        assert_eq!(out.good_runs(), 3);

        store.remove_line("cargo test");
        assert_eq!(store.line_outcome("cargo test"), None);

        let clean = OutcomeStats {
            total: 3,
            successes: 3,
            failures: 0,
        };
        let failing = OutcomeStats {
            total: 3,
            successes: 0,
            failures: 3,
        };
        assert!((clean.frecency_multiplier() - 1.0).abs() < f64::EPSILON);
        assert!(failing.frecency_multiplier() < 0.1);
    }
}

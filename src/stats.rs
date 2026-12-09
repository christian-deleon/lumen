//! Frecency (frequency + recency) usage statistics for commands, subcommands, and full lines.
//!
//! Persisted as a compact, human-readable TSV file under `~/.local/state/lumos/stats.tsv`
//! (or `$XDG_STATE_HOME/lumos/stats.tsv`). Concurrent shells merge pending increments on save
//! so multiple open tmux panes never clobber each other's counts.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const HEADER: &str = "# lumos stats v1";
const COMPACT_FLUSH_THRESHOLD: usize = 150;
const MAX_LINES: usize = 4000;
const MAX_DIR_LINES: usize = 6000;
const MAX_COMMANDS: usize = 1000;
const MAX_SUBCOMMANDS: usize = 2000;

/// Single usage record for a command, subcommand pair, or full command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatEntry {
    pub count: u64,
    pub last_seen: u64,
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
    pending_lines: HashMap<String, StatEntry>,
    pending_dir_lines: HashMap<String, StatEntry>,
    pending_commands: HashMap<String, StatEntry>,
    pending_subcommands: HashMap<String, StatEntry>,
    deleted_lines: HashSet<String>,
    flushes_since_compact: usize,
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

    /// Load stats from `path`. Missing files return an empty store without error.
    pub fn load_file(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(content) => Self::parse(&content),
            Err(_) => Self::new(),
        }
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
            self.record_internal(raw, None, ts, false);
        }
    }

    /// Record an executed command line at `now` (Unix epoch seconds).
    pub fn record(&mut self, raw_line: &str, now: u64) {
        self.record_internal(raw_line, None, now, true);
    }

    /// Record an executed command line along with its repository/directory scope.
    pub fn record_with_scope(&mut self, raw_line: &str, scope: Option<&str>, now: u64) {
        self.record_internal(raw_line, scope, now, true);
    }

    fn record_internal(
        &mut self,
        raw_line: &str,
        scope: Option<&str>,
        now: u64,
        track_pending: bool,
    ) {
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

        self.deleted_lines.remove(trimmed);
        bump(&mut self.lines, trimmed, now);
        if track_pending {
            bump(&mut self.pending_lines, trimmed, now);
        }

        if let Some(sc) = scope
            && !sc.is_empty()
            && !sc.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            let scoped_key = format!("{sc}\t{trimmed}");
            bump(&mut self.dir_lines, &scoped_key, now);
            if track_pending {
                bump(&mut self.pending_dir_lines, &scoped_key, now);
            }
        }

        if let Some((cmd, sub, sub2)) = extract_cmd_and_subs(trimmed) {
            bump(&mut self.commands, cmd, now);
            if track_pending {
                bump(&mut self.pending_commands, cmd, now);
            }
            if let Some(sub_word) = sub {
                let pair = format!("{cmd} {sub_word}");
                bump(&mut self.subcommands, &pair, now);
                if track_pending {
                    bump(&mut self.pending_subcommands, &pair, now);
                }
                if let Some(sub2_word) = sub2 {
                    let triple = format!("{cmd} {sub_word} {sub2_word}");
                    bump(&mut self.subcommands, &triple, now);
                    if track_pending {
                        bump(&mut self.pending_subcommands, &triple, now);
                    }
                }
            }
        }
    }

    /// Remove a command line from global and directory-scoped stats (and mark for deletion on flush).
    pub fn remove_line(&mut self, raw_line: &str) {
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            return;
        }
        self.lines.remove(trimmed);
        self.pending_lines.remove(trimmed);
        let suffix = format!("\t{trimmed}");
        self.dir_lines.retain(|k, _| !k.ends_with(&suffix));
        self.pending_dir_lines.retain(|k, _| !k.ends_with(&suffix));
        self.deleted_lines.insert(trimmed.to_string());
    }

    /// Persist pending increments to `path`. Appends tiny O(1) delta lines on normal `Enter`
    /// presses and periodically compacts the full file atomically to bound disk size.
    pub fn flush_to_file(&mut self, path: &Path, now: u64) -> io::Result<()> {
        if self.pending_lines.is_empty()
            && self.pending_dir_lines.is_empty()
            && self.pending_commands.is_empty()
            && self.pending_subcommands.is_empty()
            && self.deleted_lines.is_empty()
        {
            return Ok(());
        }

        let can_append = self.flushes_since_compact < COMPACT_FLUSH_THRESHOLD
            && fs::metadata(path).is_ok_and(|m| m.len() > 0);
        if can_append && self.append_pending_deltas(path).is_ok() {
            self.flushes_since_compact += 1;
            self.clear_pending();
            return Ok(());
        }

        let mut merged = Self::load_file(path);
        merge_deltas(&mut merged.lines, &self.pending_lines);
        merge_deltas(&mut merged.dir_lines, &self.pending_dir_lines);
        merge_deltas(&mut merged.commands, &self.pending_commands);
        merge_deltas(&mut merged.subcommands, &self.pending_subcommands);

        // If the disk file was empty/new and we had seeded history, keep our in-memory baseline.
        if merged.lines.len() < self.lines.len() {
            for (k, v) in &self.lines {
                merged.lines.entry(k.clone()).or_insert(*v);
            }
            for (k, v) in &self.dir_lines {
                merged.dir_lines.entry(k.clone()).or_insert(*v);
            }
            for (k, v) in &self.commands {
                merged.commands.entry(k.clone()).or_insert(*v);
            }
            for (k, v) in &self.subcommands {
                merged.subcommands.entry(k.clone()).or_insert(*v);
            }
        }

        for del in &self.deleted_lines {
            merged.lines.remove(del);
            let suffix = format!("\t{del}");
            merged.dir_lines.retain(|k, _| !k.ends_with(&suffix));
        }

        prune(&mut merged.lines, MAX_LINES, now);
        prune(&mut merged.dir_lines, MAX_DIR_LINES, now);
        prune(&mut merged.commands, MAX_COMMANDS, now);
        prune(&mut merged.subcommands, MAX_SUBCOMMANDS, now);

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
            set_private_dir_permissions(parent);
        }

        let serialized = merged.serialize();
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("stats"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        fs::write(&tmp_path, serialized)?;
        set_private_file_permissions(&tmp_path);
        fs::rename(&tmp_path, path)?;

        self.lines = merged.lines;
        self.dir_lines = merged.dir_lines;
        self.commands = merged.commands;
        self.subcommands = merged.subcommands;
        self.flushes_since_compact = 0;
        self.clear_pending();
        Ok(())
    }

    fn append_pending_deltas(&self, path: &Path) -> io::Result<()> {
        let mut out = String::with_capacity(256);
        for del in &self.deleted_lines {
            let _ = writeln!(out, "-L\t0\t0\t{del}");
        }
        write_delta_section(&mut out, "+C", &self.pending_commands);
        write_delta_section(&mut out, "+S", &self.pending_subcommands);
        write_delta_section(&mut out, "+L", &self.pending_lines);
        write_delta_section(&mut out, "+D", &self.pending_dir_lines);
        if out.is_empty() {
            return Ok(());
        }
        let mut file = OpenOptions::new().append(true).open(path)?;
        file.write_all(out.as_bytes())
    }

    fn clear_pending(&mut self) {
        self.pending_lines.clear();
        self.pending_dir_lines.clear();
        self.pending_commands.clear();
        self.pending_subcommands.clear();
        self.deleted_lines.clear();
    }

    pub fn serialize(&self) -> String {
        let mut out = String::with_capacity(4096);
        out.push_str(HEADER);
        out.push('\n');
        write_section(&mut out, "C", &self.commands);
        write_section(&mut out, "S", &self.subcommands);
        write_section(&mut out, "L", &self.lines);
        write_section(&mut out, "D", &self.dir_lines);
        out
    }

    pub fn line_score(&self, line: &str, now: u64) -> Option<(f64, u64)> {
        self.lines.get(line).map(|e| (e.frecency(now), e.last_seen))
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

/// Resolve the default stats file path from `LUMOS_STATE_DIR`, `XDG_STATE_HOME`, or `HOME`.
pub fn default_stats_path(
    lumos_state_dir: Option<&str>,
    xdg_state_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = lumos_state_dir.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(dir).join("stats.tsv"));
    }
    if let Some(xdg) = xdg_state_home.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("lumos").join("stats.tsv"));
    }
    home.filter(|s| !s.is_empty()).map(|h| {
        PathBuf::from(h)
            .join(".local")
            .join("state")
            .join("lumos")
            .join("stats.tsv")
    })
}

pub fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Resolve the repository/directory scope for `cwd`: walks up looking for `.git` (file or dir)
/// so subdirectories inside a git repository share one scope; falls back to `cwd` itself.
pub fn resolve_scope(cwd: &Path) -> String {
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return dir.to_string_lossy().into_owned();
        }
        cur = dir.parent();
    }
    cwd.to_string_lossy().into_owned()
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
    let mut tokens = line.split_whitespace().peekable();
    // Skip leading VAR=val assignments.
    while let Some(&tok) = tokens.peek() {
        if is_env_assignment(tok) {
            tokens.next();
        } else {
            break;
        }
    }
    let mut cmd = tokens.next()?;
    if cmd == "sudo" {
        // Skip sudo flags like -E, -i, -u root.
        while let Some(&tok) = tokens.peek() {
            if tok == "-u" || tok == "-g" {
                tokens.next();
                tokens.next();
            } else if tok.starts_with('-') || is_env_assignment(tok) {
                tokens.next();
            } else {
                break;
            }
        }
        cmd = tokens.next()?;
    }

    if cmd.is_empty() || is_shell_operator(cmd) {
        return None;
    }

    let sub = tokens.next().filter(|t| is_subcommand_token(t));
    let sub2 = if sub.is_some() {
        tokens.next().filter(|t| is_subcommand_token(t))
    } else {
        None
    };
    Some((cmd, sub, sub2))
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

fn is_shell_operator(tok: &str) -> bool {
    matches!(tok, "|" | "||" | "&" | "&&" | ";" | ">" | ">>" | "<" | "2>")
}

fn is_subcommand_token(tok: &str) -> bool {
    !tok.is_empty()
        && !tok.starts_with('-')
        && !is_shell_operator(tok)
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

fn merge_deltas(target: &mut HashMap<String, StatEntry>, deltas: &HashMap<String, StatEntry>) {
    for (k, d) in deltas {
        merge_single_delta(target, k, *d);
    }
}

fn write_delta_section(out: &mut String, kind: &str, map: &HashMap<String, StatEntry>) {
    for (key, entry) in map {
        let _ = writeln!(out, "{kind}\t{}\t{}\t{key}", entry.count, entry.last_seen);
    }
}

fn prune(map: &mut HashMap<String, StatEntry>, max_entries: usize, now: u64) {
    if map.len() <= max_entries {
        return;
    }
    let mut scored: Vec<(String, f64, u64)> = map
        .iter()
        .map(|(k, v)| (k.clone(), v.frecency(now), v.last_seen))
        .collect();
    scored.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    for (k, _, _) in scored.into_iter().skip(max_entries) {
        map.remove(&k);
    }
}

fn write_section(out: &mut String, kind: &str, map: &HashMap<String, StatEntry>) {
    let mut items: Vec<(&str, StatEntry)> = map.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    items.sort_by(|a, b| a.0.cmp(b.0));
    for (key, entry) in items {
        let _ = writeln!(out, "{kind}\t{}\t{}\t{key}", entry.count, entry.last_seen);
    }
}

#[cfg(unix)]
fn set_private_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_file_permissions(_path: &Path) {}

#[cfg(unix)]
fn set_private_dir_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_private_dir_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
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
        // `./README.md` contains `/` so it is not treated as a subcommand.
        assert_eq!(store.commands.get("cat").map(|e| e.count), Some(1));
        assert_eq!(store.learned_subcommands("cat"), Vec::<&str>::new());
        // Leading whitespace is skipped (ignorespace).
        assert!(!store.commands.contains_key("secret-cmd"));
    }

    #[test]
    fn concurrent_shells_merge_deltas_without_clobbering() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("stats.tsv");
        let now = 1_700_000_000;

        let mut shell_a = StatsStore::load_file(&path);
        let mut shell_b = StatsStore::load_file(&path);

        shell_a.record("git status", now);
        shell_a.record("git status", now + 1);
        shell_a.flush_to_file(&path, now + 1).expect("flush a");

        shell_b.record("git status", now + 2);
        shell_b.record("kubectl get pods", now + 3);
        shell_b.flush_to_file(&path, now + 3).expect("flush b");

        let reloaded = StatsStore::load_file(&path);
        assert_eq!(reloaded.lines.get("git status").map(|e| e.count), Some(3));
        assert_eq!(
            reloaded.lines.get("kubectl get pods").map(|e| e.count),
            Some(1)
        );
        assert_eq!(reloaded.commands.get("git").map(|e| e.count), Some(3));
    }

    #[test]
    fn default_stats_path_respects_override_and_xdg() {
        assert_eq!(
            default_stats_path(Some("/tmp/lumos"), Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/tmp/lumos/stats.tsv"))
        );
        assert_eq!(
            default_stats_path(None, Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/xdg/lumos/stats.tsv"))
        );
        assert_eq!(
            default_stats_path(None, None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.local/state/lumos/stats.tsv"))
        );
    }

    #[test]
    fn scoped_stats_persist_merge_and_remove_line_cleans_on_disk() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("stats.tsv");
        let now = 1_700_000_000;

        let mut store = StatsStore::new();
        store.record_with_scope("cargo nextest run", Some("/repos/lumos"), now);
        store.record_with_scope("kubectl get pods", Some("/repos/infra"), now + 1);
        store.flush_to_file(&path, now + 2).expect("flush");

        let reloaded = StatsStore::load_file(&path);
        assert!(
            reloaded
                .dir_line_score("/repos/lumos", "cargo nextest run", now + 2)
                .is_some()
        );
        assert!(
            reloaded
                .dir_line_score("/repos/infra", "cargo nextest run", now + 2)
                .is_none()
        );

        let mut deleter = StatsStore::load_file(&path);
        deleter.remove_line("cargo nextest run");
        deleter.flush_to_file(&path, now + 3).expect("flush delete");

        let after = StatsStore::load_file(&path);
        assert!(after.line_score("cargo nextest run", now + 3).is_none());
        assert!(
            after
                .dir_line_score("/repos/lumos", "cargo nextest run", now + 3)
                .is_none()
        );
        assert!(after.line_score("kubectl get pods", now + 3).is_some());
    }

    #[test]
    fn resolve_scope_finds_git_root_and_falls_back_to_cwd() {
        let dir = tempdir().expect("tempdir");
        let repo = dir.path().join("myrepo");
        let nested = repo.join("src").join("sub");
        fs::create_dir_all(&nested).expect("mkdir");
        fs::create_dir(repo.join(".git")).expect("mkdir .git");

        assert_eq!(resolve_scope(&nested), repo.to_string_lossy());
        assert_eq!(scope_label(&resolve_scope(&nested)), "myrepo");

        let plain = dir.path().join("plain");
        fs::create_dir(&plain).expect("mkdir plain");
        assert_eq!(resolve_scope(&plain), plain.to_string_lossy());
    }

    #[cfg(unix)]
    #[test]
    fn flush_to_file_sets_private_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("stats.tsv");
        let mut store = StatsStore::new();
        store.record("echo private_check", 1_700_000_000);
        store.flush_to_file(&path, 1_700_000_000).expect("flush");
        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "stats.tsv must be owner-readable/writable only"
        );
    }

    #[cfg(unix)]
    #[test]
    fn flush_to_file_appends_deltas_and_merges_across_panes() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("stats.tsv");
        let now = 1_700_000_000;

        let mut pane_a = StatsStore::new();
        pane_a.record("git status", now);
        pane_a.flush_to_file(&path, now).expect("initial flush");
        let initial_ino = fs::metadata(&path).expect("meta").ino();

        let mut pane_b = StatsStore::load_file(&path);
        pane_a.record("git status", now + 10);
        pane_a.flush_to_file(&path, now + 10).expect("append a");

        pane_b.record_with_scope("cargo check", Some("/repos/app"), now + 20);
        pane_b.flush_to_file(&path, now + 20).expect("append b");

        // Appending deltas should preserve the same inode (no full rewrite per Enter).
        assert_eq!(fs::metadata(&path).expect("meta after").ino(), initial_ino);
        let raw = fs::read_to_string(&path).expect("read raw");
        assert!(raw.contains("+L\t"), "expected append-only delta lines");

        let merged = StatsStore::load_file(&path);
        assert_eq!(merged.lines.get("git status").map(|e| e.count), Some(2));
        assert_eq!(merged.lines.get("cargo check").map(|e| e.count), Some(1));
        assert!(
            merged
                .dir_line_score("/repos/app", "cargo check", now + 20)
                .is_some()
        );
    }
}

//! Pure in-memory hot cache for deduplicated command history, plus read-only legacy
//! `history.tsv` parsing for one-time SQLite migration.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use crate::config::LumosConfig;
use crate::expand::expand_line;

use super::bash_histfile::is_timestamp_line;
use super::hygiene::{
    contains_secret, should_ignore_history_line, trim_trailing_unescaped_whitespace,
};

const MAX_SCOPES_PER_ENTRY: usize = 8;
const SCOPE_SEP: char = '\x1f';

/// A single deduplicated command record in Lumos's in-memory history hot cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub cmd: String,
    pub raw_cmd: Option<String>,
    pub timestamp: u64,
    pub exit_code: i32,
    pub count: u64,
    pub last_scope: String,
    pub scopes: HashSet<String>,
}

/// Pure in-memory deduplicated history hot cache backed on disk by `StateDb` (`lumos.db`).
#[derive(Debug, Default, Clone)]
pub struct HistoryStore {
    entries: Vec<HistoryEntry>,
    index: HashMap<String, usize>,
}

impl HistoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a hot cache directly from pre-aggregated `HistoryEntry` rows.
    pub fn from_entries(entries: Vec<HistoryEntry>) -> Self {
        let mut index = HashMap::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            index.insert(entry.cmd.clone(), idx);
        }
        Self { entries, index }
    }

    /// Parse legacy `history.tsv` contents (`S`, `A`, `U`, `D` event lines) into deduplicated entries.
    pub fn parse_legacy_tsv(content: &str) -> Vec<HistoryEntry> {
        let mut store = Self::new();
        for raw_line in content.lines() {
            let trimmed = raw_line.trim_end_matches('\r');
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            store.apply_event_line(trimmed);
        }
        store.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, cmd: &str) -> Option<&HistoryEntry> {
        self.index.get(cmd).and_then(|&idx| self.entries.get(idx))
    }

    /// Return all entries ordered newest-first (ties broken by most recently added).
    pub fn entries_newest_first(&self) -> Vec<&HistoryEntry> {
        let mut indexed: Vec<(usize, &HistoryEntry)> = self.entries.iter().enumerate().collect();
        indexed.sort_by(|(ia, a), (ib, b)| b.timestamp.cmp(&a.timestamp).then_with(|| ib.cmp(ia)));
        indexed.into_iter().map(|(_, e)| e).collect()
    }

    /// Record a command execution in the in-memory hot cache without touching disk.
    pub fn record_in_memory(
        &mut self,
        cmd: &str,
        raw_cmd: Option<&str>,
        scope: &str,
        timestamp: u64,
        exit_code: i32,
    ) {
        let clean_cmd = trim_trailing_unescaped_whitespace(cmd);
        if clean_cmd.is_empty() {
            return;
        }
        let clean_raw = raw_cmd
            .map(trim_trailing_unescaped_whitespace)
            .filter(|r| !r.is_empty() && *r != clean_cmd);
        self.upsert_in_memory(clean_cmd, clean_raw, scope, timestamp, exit_code, 1);
    }

    /// Update the exit status of a command in the in-memory hot cache without touching disk.
    pub fn update_exit_code_in_memory(&mut self, cmd: &str, timestamp: u64, exit_code: i32) {
        let clean_cmd = trim_trailing_unescaped_whitespace(cmd);
        if clean_cmd.is_empty() {
            return;
        }
        if let Some(&idx) = self.index.get(clean_cmd)
            && let Some(entry) = self.entries.get_mut(idx)
        {
            entry.exit_code = exit_code;
            if timestamp > entry.timestamp {
                entry.timestamp = timestamp;
            }
        }
    }

    /// Delete a command from the in-memory hot cache without touching disk.
    pub fn delete_in_memory(&mut self, cmd: &str) -> bool {
        let clean_cmd = trim_trailing_unescaped_whitespace(cmd);
        if clean_cmd.is_empty() {
            return false;
        }
        self.remove_in_memory(clean_cmd)
    }

    /// Import entries from raw `.bash_history` contents, applying whitespace cleanup,
    /// `HISTIGNORE` / `cfg.history.ignore`, optional secret scrubbing, and alias/dot/abbreviation
    /// expansion + deduplication. Returns the number of unique entries stored.
    pub fn import_bash_history<S: BuildHasher>(
        &mut self,
        bash_hist_content: &str,
        aliases: &HashMap<String, String, S>,
        cfg: &LumosConfig,
        histignore: &str,
    ) -> usize {
        self.import_bash_history_with_control(bash_hist_content, aliases, cfg, "", histignore)
    }

    /// Import entries from raw `.bash_history` contents while also honoring `HISTCONTROL`
    /// (e.g. `ignorespace` / `ignoreboth`).
    pub fn import_bash_history_with_control<S: BuildHasher>(
        &mut self,
        bash_hist_content: &str,
        aliases: &HashMap<String, String, S>,
        cfg: &LumosConfig,
        histcontrol: &str,
        histignore: &str,
    ) -> usize {
        let mut pending_ts: u64 = 0;
        let before = self.entries.len();

        for raw_line in bash_hist_content.lines() {
            if is_timestamp_line(raw_line) {
                pending_ts = raw_line[1..].parse::<u64>().unwrap_or(0);
                continue;
            }
            let ts = std::mem::take(&mut pending_ts);
            let trimmed = trim_trailing_unescaped_whitespace(raw_line);
            if trimmed.is_empty() {
                continue;
            }
            if cfg.history.scrub_secrets && contains_secret(trimmed) {
                continue;
            }
            let expanded = if cfg.history.expand_historical {
                expand_line(trimmed, aliases, cfg)
            } else {
                crate::expand::ExpandResult {
                    line: trimmed.to_string(),
                    changed: false,
                    expanded_alias: false,
                }
            };
            let final_cmd = trim_trailing_unescaped_whitespace(&expanded.line);
            if final_cmd.is_empty() {
                continue;
            }
            if should_ignore_history_line(
                raw_line,
                final_cmd,
                histcontrol,
                histignore,
                &cfg.history.ignore,
            ) {
                continue;
            }
            if cfg.history.scrub_secrets && contains_secret(final_cmd) {
                continue;
            }
            let raw_opt = (expanded.changed && trimmed != final_cmd).then_some(trimmed);
            self.upsert_in_memory(final_cmd, raw_opt, "", ts, 0, 1);
        }

        self.entries.len().saturating_sub(before)
    }

    /// Retroactively expand in-memory entries under current `aliases` and `cfg`, merging any
    /// newly colliding entries. Returns the number of entries that were expanded.
    pub fn expand_all<S: BuildHasher>(
        &mut self,
        aliases: &HashMap<String, String, S>,
        cfg: &LumosConfig,
    ) -> usize {
        if !cfg.history.expand_historical || self.entries.is_empty() {
            return 0;
        }
        let mut expanded_count = 0usize;
        let mut merged_entries: Vec<HistoryEntry> = Vec::with_capacity(self.entries.len());
        let mut merged_index: HashMap<String, usize> = HashMap::with_capacity(self.entries.len());

        for entry in &self.entries {
            let res = expand_line(&entry.cmd, aliases, cfg);
            let new_cmd = trim_trailing_unescaped_whitespace(&res.line);
            let introduces_secret = cfg.history.scrub_secrets && contains_secret(new_cmd);
            let (target_cmd, new_raw) =
                if res.changed && !new_cmd.is_empty() && new_cmd != entry.cmd && !introduces_secret
                {
                    expanded_count += 1;
                    (
                        new_cmd.to_string(),
                        entry.raw_cmd.clone().or_else(|| Some(entry.cmd.clone())),
                    )
                } else {
                    (entry.cmd.clone(), entry.raw_cmd.clone())
                };

            if let Some(&existing_idx) = merged_index.get(&target_cmd) {
                merge_entry_into(&mut merged_entries[existing_idx], entry, new_raw);
            } else {
                let idx = merged_entries.len();
                merged_index.insert(target_cmd.clone(), idx);
                merged_entries.push(HistoryEntry {
                    cmd: target_cmd,
                    raw_cmd: new_raw,
                    timestamp: entry.timestamp,
                    exit_code: entry.exit_code,
                    count: entry.count,
                    last_scope: entry.last_scope.clone(),
                    scopes: entry.scopes.clone(),
                });
            }
        }

        if expanded_count > 0 {
            self.entries = merged_entries;
            self.index = merged_index;
        }
        expanded_count
    }

    fn apply_event_line(&mut self, line: &str) {
        let mut parts = line.splitn(7, '\t');
        match parts.next() {
            Some("S") => self.apply_snapshot_event(&mut parts),
            Some("A") => self.apply_append_event(&mut parts),
            Some("U") => self.apply_update_event(&mut parts),
            Some("D") => self.apply_delete_event(&mut parts),
            _ => {}
        }
    }

    fn apply_snapshot_event<'a>(&mut self, parts: &mut impl Iterator<Item = &'a str>) {
        let (Some(ts_s), Some(exit_s), Some(cnt_s), Some(scopes_s), Some(raw_s), Some(cmd_s)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return;
        };
        let (Ok(ts), Ok(exit_code), Ok(count)) = (
            ts_s.parse::<u64>(),
            exit_s.parse::<i32>(),
            cnt_s.parse::<u64>(),
        ) else {
            return;
        };
        let cmd = unescape_field(cmd_s);
        if cmd.is_empty() {
            return;
        }
        let raw = unescape_field(raw_s);
        let raw_opt = (!raw.is_empty() && raw != cmd).then_some(raw);
        let scopes_decoded = unescape_field(scopes_s);
        let (last_scope, scopes) = decode_scopes(&scopes_decoded);
        let idx = self.entries.len();
        self.index.insert(cmd.clone(), idx);
        self.entries.push(HistoryEntry {
            cmd,
            raw_cmd: raw_opt,
            timestamp: ts,
            exit_code,
            count: count.max(1),
            last_scope,
            scopes,
        });
    }

    fn apply_append_event<'a>(&mut self, parts: &mut impl Iterator<Item = &'a str>) {
        let (Some(ts_s), Some(exit_s), Some(scope_s), Some(raw_s), Some(cmd_s)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return;
        };
        let (Ok(ts), Ok(exit_code)) = (ts_s.parse::<u64>(), exit_s.parse::<i32>()) else {
            return;
        };
        let cmd = unescape_field(cmd_s);
        if cmd.is_empty() {
            return;
        }
        let raw = unescape_field(raw_s);
        let raw_opt = (!raw.is_empty() && raw != cmd).then_some(raw);
        let scope = unescape_field(scope_s);
        self.upsert_in_memory(&cmd, raw_opt.as_deref(), &scope, ts, exit_code, 1);
    }

    fn apply_update_event<'a>(&mut self, parts: &mut impl Iterator<Item = &'a str>) {
        let (Some(ts_s), Some(exit_s), Some(cmd_s)) = (parts.next(), parts.next(), parts.next())
        else {
            return;
        };
        let (Ok(ts), Ok(exit_code)) = (ts_s.parse::<u64>(), exit_s.parse::<i32>()) else {
            return;
        };
        let cmd = unescape_field(cmd_s);
        if let Some(&idx) = self.index.get(&cmd)
            && let Some(entry) = self.entries.get_mut(idx)
        {
            entry.exit_code = exit_code;
            if ts > entry.timestamp {
                entry.timestamp = ts;
            }
        }
    }

    fn apply_delete_event<'a>(&mut self, parts: &mut impl Iterator<Item = &'a str>) {
        let Some(cmd_s) = parts.next() else {
            return;
        };
        let cmd = unescape_field(cmd_s);
        let _ = self.remove_in_memory(&cmd);
    }

    fn upsert_in_memory(
        &mut self,
        cmd: &str,
        raw_cmd: Option<&str>,
        scope: &str,
        timestamp: u64,
        exit_code: i32,
        delta_count: u64,
    ) {
        if let Some(&idx) = self.index.get(cmd)
            && let Some(entry) = self.entries.get_mut(idx)
        {
            entry.count = entry.count.saturating_add(delta_count);
            if timestamp >= entry.timestamp {
                entry.timestamp = timestamp;
                entry.exit_code = exit_code;
                if !scope.is_empty() {
                    entry.last_scope = scope.to_string();
                }
            }
            if let Some(raw) = raw_cmd
                && !raw.is_empty()
                && raw != cmd
            {
                entry.raw_cmd = Some(raw.to_string());
            }
            if !scope.is_empty() && entry.scopes.len() < MAX_SCOPES_PER_ENTRY {
                entry.scopes.insert(scope.to_string());
            }
            return;
        }

        let mut scopes = HashSet::new();
        if !scope.is_empty() {
            scopes.insert(scope.to_string());
        }
        let idx = self.entries.len();
        self.index.insert(cmd.to_string(), idx);
        self.entries.push(HistoryEntry {
            cmd: cmd.to_string(),
            raw_cmd: raw_cmd
                .filter(|r| !r.is_empty() && *r != cmd)
                .map(str::to_string),
            timestamp,
            exit_code,
            count: delta_count.max(1),
            last_scope: scope.to_string(),
            scopes,
        });
    }

    fn remove_in_memory(&mut self, target: &str) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|e| e.cmd != target && e.raw_cmd.as_deref().is_none_or(|r| r != target));
        if self.entries.len() == before {
            return false;
        }
        self.index.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            self.index.insert(entry.cmd.clone(), idx);
        }
        true
    }
}

fn merge_entry_into(target: &mut HistoryEntry, incoming: &HistoryEntry, new_raw: Option<String>) {
    target.count = target.count.saturating_add(incoming.count);
    if incoming.timestamp >= target.timestamp {
        target.timestamp = incoming.timestamp;
        target.exit_code = incoming.exit_code;
        if !incoming.last_scope.is_empty() {
            target.last_scope.clone_from(&incoming.last_scope);
        }
    }
    if target.raw_cmd.is_none() {
        target.raw_cmd = new_raw;
    }
    for scope in &incoming.scopes {
        if target.scopes.len() < MAX_SCOPES_PER_ENTRY {
            target.scopes.insert(scope.clone());
        }
    }
}

fn decode_scopes(encoded: &str) -> (String, HashSet<String>) {
    let mut last_scope = String::new();
    let mut set = HashSet::new();
    for (idx, part) in encoded.split(SCOPE_SEP).enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            last_scope = part.to_string();
        }
        set.insert(part.to_string());
    }
    (last_scope, set)
}

fn unescape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') | None => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn parses_legacy_history_tsv_events_including_updates_and_tombstones() {
        let raw = "# lumos history v1 gen=0000000000000001\n\
            S\t1000\t0\t3\t/repo/a\tgs\tgit status\n\
            A\t1010\t0\t/repo/b\t\techo \"line1\\nline2\"\n\
            U\t1015\t2\techo \"line1\\nline2\"\n\
            D\tgit status\n";
        let entries = HistoryStore::parse_legacy_tsv(raw);
        let store = HistoryStore::from_entries(entries);
        assert_eq!(store.len(), 1);
        assert!(store.get("git status").is_none());
        let ml = store.get("echo \"line1\nline2\"").expect("multiline entry");
        assert_eq!(ml.exit_code, 2);
        assert_eq!(ml.timestamp, 1015);
    }

    #[test]
    fn imports_bash_history_and_retroactively_expands_and_merges_aliases() {
        let mut cfg = LumosConfig::default();
        cfg.abbreviations.insert("J".into(), "| jq".into());
        let aliases = HashMap::from([
            ("kp".to_string(), "kubectl get pods".to_string()),
            ("k".to_string(), "kubectl".to_string()),
        ]);

        let raw_bash = "\
#100
kp -n prod
#110
ls
#120
AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY aws sts get-caller-identity
#130
kubectl get pods -n prod
#140
k get nodes J
";
        let mut store = HistoryStore::new();
        let imported = store.import_bash_history(raw_bash, &aliases, &cfg, "ls:clear");
        assert_eq!(imported, 2);
        let merged = store.get("kubectl get pods -n prod").expect("merged entry");
        assert_eq!(merged.count, 2);
        assert_eq!(merged.timestamp, 130);
        assert_eq!(merged.raw_cmd.as_deref(), Some("kp -n prod"));
        assert!(store.get("kubectl get nodes | jq").is_some());

        store.record_in_memory("gs", None, "/repo/x", 200, 0);
        store.record_in_memory("git status", None, "/repo/y", 250, 0);

        let mut aliases2 = aliases;
        aliases2.insert("gs".to_string(), "git status".to_string());
        let expanded_count = store.expand_all(&aliases2, &cfg);
        assert_eq!(expanded_count, 1);
        assert!(store.get("gs").is_none());
        let gs = store.get("git status").expect("merged git status");
        assert_eq!(gs.count, 2);
        assert_eq!(gs.timestamp, 250);
        assert!(gs.scopes.contains("/repo/x"));
        assert!(gs.scopes.contains("/repo/y"));
        assert_eq!(gs.raw_cmd.as_deref(), Some("gs"));
    }

    #[test]
    fn expand_all_skips_secret_introducing_alias_expansion() {
        let mut cfg = LumosConfig::default();
        cfg.history.scrub_secrets = true;
        let aliases = HashMap::from([(
            "auth".to_string(),
            "curl -H 'Authorization: Bearer secret123456' https://api.example.com".to_string(),
        )]);

        let mut store = HistoryStore::new();
        store.record_in_memory("auth", None, "/tmp", 100, 0);
        let expanded = store.expand_all(&aliases, &cfg);
        assert_eq!(expanded, 0);
        assert!(store.get("auth").is_some());
    }

    #[test]
    fn import_bash_history_with_control_honors_ignorespace() {
        let cfg = LumosConfig::default();
        let aliases: HashMap<String, String> = HashMap::new();
        let mut store = HistoryStore::new();
        let imported = store.import_bash_history_with_control(
            " secret_cmd\necho public_cmd\n",
            &aliases,
            &cfg,
            "ignorespace",
            "",
        );
        assert_eq!(imported, 1);
        assert!(store.get("secret_cmd").is_none());
        assert!(store.get("echo public_cmd").is_some());
    }
}

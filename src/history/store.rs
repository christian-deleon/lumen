//! Append-only structured history store (`history.tsv`) with multi-pane sync,
//! tombstone deletions, and atomic background compaction.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::hash::BuildHasher;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::LumosConfig;
use crate::expand::expand_line;
use crate::fs_util::{atomic_write_private_state, open_private_append};

use super::bash_histfile::is_timestamp_line;
use super::hygiene::{
    contains_secret, should_ignore_history_line, trim_trailing_unescaped_whitespace,
};

const HISTORY_HEADER_PREFIX: &str = "# lumos history v1 gen=";
const COMPACT_EVENT_THRESHOLD: usize = 250;
const MAX_SCOPES_PER_ENTRY: usize = 8;
const SCOPE_SEP: char = '\x1f';

static GEN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_generation() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    let seq = GEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    (nanos ^ (pid.rotate_left(17)) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15)).max(1)
}

/// Resolve Lumos's structured history path (`LUMOS_STATE_DIR`, `XDG_STATE_HOME`, or `HOME`).
pub fn default_history_path(
    lumos_state_dir: Option<&str>,
    xdg_state_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = lumos_state_dir.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(dir).join("history.tsv"));
    }
    if let Some(xdg) = xdg_state_home.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("lumos").join("history.tsv"));
    }
    home.filter(|s| !s.is_empty()).map(|h| {
        PathBuf::from(h)
            .join(".local")
            .join("state")
            .join("lumos")
            .join("history.tsv")
    })
}

/// A single deduplicated command record in Lumos's structured history store.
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

/// Pure-Rust structured, append-only history store with multi-pane incremental sync,
/// tombstone deletions, and atomic background compaction.
#[derive(Debug, Default, Clone)]
pub struct HistoryStore {
    entries: Vec<HistoryEntry>,
    index: HashMap<String, usize>,
    loaded_gen: u64,
    loaded_offset: u64,
    loaded_mtime: Option<SystemTime>,
    events_since_compact: usize,
}

impl HistoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load an existing `history.tsv` if present; otherwise return an empty store.
    pub fn load_or_init(path: &Path) -> Self {
        let mut store = Self::new();
        let _ = store.sync_from_disk(path);
        store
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

    /// Incrementally tail newly appended events from `path`, or perform a full reload if the
    /// file was compacted by another pane. Returns `Ok(true)` if any state changed.
    pub fn sync_from_disk(&mut self, path: &Path) -> io::Result<bool> {
        let Ok(meta) = fs::metadata(path) else {
            return Ok(false);
        };
        let file_len = meta.len();
        let mtime = meta.modified().ok();
        if file_len == 0 {
            return Ok(false);
        }
        if self.loaded_gen != 0 && self.loaded_mtime == mtime && self.loaded_offset == file_len {
            return Ok(false);
        }

        let mut file = fs::File::open(path)?;
        let header_gen = read_header_gen(&mut file)?;

        if self.loaded_gen != 0 && header_gen == self.loaded_gen && file_len >= self.loaded_offset {
            return self.tail_delta(&mut file, file_len, mtime);
        }

        self.reload_full(&mut file, header_gen, file_len, mtime)
    }

    fn tail_delta(
        &mut self,
        file: &mut fs::File,
        file_len: u64,
        mtime: Option<SystemTime>,
    ) -> io::Result<bool> {
        if file_len == self.loaded_offset {
            self.loaded_mtime = mtime;
            return Ok(false);
        }
        file.seek(SeekFrom::Start(self.loaded_offset))?;
        let mut delta = String::new();
        let bytes_read = file.read_to_string(&mut delta)?;
        let mut changed = false;
        let mut consumed = 0usize;
        for line in delta.split_inclusive('\n') {
            if !line.ends_with('\n') {
                break;
            }
            consumed += line.len();
            if self.apply_event_line(line.trim_end_matches(['\r', '\n'])) {
                changed = true;
            }
        }
        if consumed > 0 {
            self.loaded_offset += u64::try_from(consumed).unwrap_or(0);
        } else if bytes_read == 0 {
            self.loaded_offset = file_len;
        }
        self.loaded_mtime = mtime;
        Ok(changed)
    }

    fn reload_full(
        &mut self,
        file: &mut fs::File,
        header_gen: u64,
        file_len: u64,
        mtime: Option<SystemTime>,
    ) -> io::Result<bool> {
        file.seek(SeekFrom::Start(0))?;
        let mut raw = String::new();
        file.read_to_string(&mut raw)?;
        self.entries.clear();
        self.index.clear();
        self.events_since_compact = 0;

        let mut consumed = 0usize;
        for line in raw.split_inclusive('\n') {
            if !line.ends_with('\n') {
                break;
            }
            consumed += line.len();
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            self.apply_event_line(trimmed);
        }
        self.loaded_gen = header_gen.max(1);
        self.loaded_offset = u64::try_from(consumed).unwrap_or(file_len);
        self.loaded_mtime = mtime;
        Ok(true)
    }

    /// Record a command execution in memory and append an atomic `A` event to `path`.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        path: Option<&Path>,
        cmd: &str,
        raw_cmd: Option<&str>,
        scope: &str,
        timestamp: u64,
        exit_code: i32,
        max_entries: usize,
    ) -> io::Result<()> {
        let clean_cmd = trim_trailing_unescaped_whitespace(cmd);
        if clean_cmd.is_empty() {
            return Ok(());
        }
        let clean_raw = raw_cmd
            .map(trim_trailing_unescaped_whitespace)
            .filter(|r| !r.is_empty() && *r != clean_cmd);

        if let Some(p) = path {
            let _ = self.sync_from_disk(p);
        }

        self.upsert_in_memory(clean_cmd, clean_raw, scope, timestamp, exit_code, 1);
        self.events_since_compact += 1;

        if let Some(p) = path {
            let line = format_append_event(timestamp, exit_code, scope, clean_raw, clean_cmd);
            self.append_event_to_file(p, &line)?;
            if self.events_since_compact >= COMPACT_EVENT_THRESHOLD
                || self.entries.len() > max_entries.saturating_add(100)
            {
                self.compact_to_file(p, max_entries)?;
            }
        }
        Ok(())
    }

    /// Update the exit status of an already-recorded command after Bash finishes executing it.
    pub fn update_exit_code(
        &mut self,
        path: Option<&Path>,
        cmd: &str,
        timestamp: u64,
        exit_code: i32,
    ) -> io::Result<()> {
        let clean_cmd = trim_trailing_unescaped_whitespace(cmd);
        if clean_cmd.is_empty() {
            return Ok(());
        }
        if let Some(&idx) = self.index.get(clean_cmd)
            && let Some(entry) = self.entries.get_mut(idx)
        {
            entry.exit_code = exit_code;
            if timestamp > entry.timestamp {
                entry.timestamp = timestamp;
            }
        }
        self.events_since_compact += 1;
        if let Some(p) = path {
            let line = format!("U\t{timestamp}\t{exit_code}\t{}\n", escape_field(clean_cmd));
            self.append_event_to_file(p, &line)?;
        }
        Ok(())
    }

    /// Delete `cmd` from memory and append a `D` tombstone so sibling panes remove it too.
    pub fn delete(&mut self, path: Option<&Path>, cmd: &str) -> io::Result<bool> {
        let clean_cmd = trim_trailing_unescaped_whitespace(cmd);
        if clean_cmd.is_empty() {
            return Ok(false);
        }
        if let Some(p) = path {
            let _ = self.sync_from_disk(p);
        }
        let removed = self.remove_in_memory(clean_cmd);
        if removed {
            self.events_since_compact += 1;
            if let Some(p) = path {
                let line = format!("D\t{}\n", escape_field(clean_cmd));
                self.append_event_to_file(p, &line)?;
            }
        }
        Ok(removed)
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

    /// Retroactively expand stored entries under current `aliases` and `cfg`, merging any
    /// newly colliding entries and compacting to `path` if anything changed.
    /// Returns the number of entries that were expanded.
    pub fn expand_all<S: BuildHasher>(
        &mut self,
        path: Option<&Path>,
        aliases: &HashMap<String, String, S>,
        cfg: &LumosConfig,
    ) -> io::Result<usize> {
        if !cfg.history.expand_historical || self.entries.is_empty() {
            return Ok(0);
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
            if let Some(p) = path {
                self.compact_to_file(p, cfg.history.max_entries)?;
            }
        }
        Ok(expanded_count)
    }

    /// Atomically compact all surviving entries to `path` with a fresh generation header.
    pub fn compact_to_file(&mut self, path: &Path, max_entries: usize) -> io::Result<()> {
        self.trim_to_max_entries(max_entries);

        let new_gen = next_generation();
        let mut out = String::with_capacity(self.entries.len() * 64 + 64);
        let _ = writeln!(out, "{HISTORY_HEADER_PREFIX}{new_gen:016x}");
        for entry in &self.entries {
            let scopes_joined = encode_scopes(&entry.last_scope, &entry.scopes);
            let raw_field = entry.raw_cmd.as_deref().unwrap_or("");
            let _ = writeln!(
                out,
                "S\t{}\t{}\t{}\t{}\t{}\t{}",
                entry.timestamp,
                entry.exit_code,
                entry.count,
                escape_field(&scopes_joined),
                escape_field(raw_field),
                escape_field(&entry.cmd),
            );
        }

        atomic_write_private_state(path, out.as_bytes(), "lumos")?;

        self.loaded_gen = new_gen;
        self.loaded_offset = u64::try_from(out.len()).unwrap_or(0);
        self.loaded_mtime = fs::metadata(path).ok().and_then(|m| m.modified().ok());
        self.events_since_compact = 0;
        Ok(())
    }

    fn trim_to_max_entries(&mut self, max_entries: usize) {
        if max_entries == 0 || self.entries.len() <= max_entries {
            return;
        }
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by(|&a, &b| {
            self.entries[b]
                .timestamp
                .cmp(&self.entries[a].timestamp)
                .then_with(|| b.cmp(&a))
        });
        order.truncate(max_entries);
        order.sort_unstable();
        let mut kept = Vec::with_capacity(order.len());
        let mut new_index = HashMap::with_capacity(order.len());
        for old_idx in order {
            let entry = self.entries[old_idx].clone();
            new_index.insert(entry.cmd.clone(), kept.len());
            kept.push(entry);
        }
        self.entries = kept;
        self.index = new_index;
    }

    fn append_event_to_file(&mut self, path: &Path, event_line: &str) -> io::Result<()> {
        let needs_header = fs::metadata(path).map_or(true, |m| m.len() == 0);
        let mut file = open_private_append(path)?;
        if needs_header {
            let generation = next_generation();
            let header = format!("{HISTORY_HEADER_PREFIX}{generation:016x}\n");
            let mut payload = String::with_capacity(header.len() + event_line.len());
            payload.push_str(&header);
            payload.push_str(event_line);
            file.write_all(payload.as_bytes())?;
            self.loaded_gen = generation;
            self.loaded_offset = u64::try_from(payload.len()).unwrap_or(0);
        } else {
            file.write_all(event_line.as_bytes())?;
            self.loaded_offset = self
                .loaded_offset
                .saturating_add(u64::try_from(event_line.len()).unwrap_or(0));
        }
        self.loaded_mtime = fs::metadata(path).ok().and_then(|m| m.modified().ok());
        Ok(())
    }

    fn apply_event_line(&mut self, line: &str) -> bool {
        let mut parts = line.splitn(7, '\t');
        match parts.next() {
            Some("S") => self.apply_snapshot_event(&mut parts),
            Some("A") => self.apply_append_event(&mut parts),
            Some("U") => self.apply_update_event(&mut parts),
            Some("D") => self.apply_delete_event(&mut parts),
            _ => false,
        }
    }

    fn apply_snapshot_event<'a>(&mut self, parts: &mut impl Iterator<Item = &'a str>) -> bool {
        let (Some(ts_s), Some(exit_s), Some(cnt_s), Some(scopes_s), Some(raw_s), Some(cmd_s)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return false;
        };
        let (Ok(ts), Ok(exit_code), Ok(count)) = (
            ts_s.parse::<u64>(),
            exit_s.parse::<i32>(),
            cnt_s.parse::<u64>(),
        ) else {
            return false;
        };
        let cmd = unescape_field(cmd_s);
        if cmd.is_empty() {
            return false;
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
        true
    }

    fn apply_append_event<'a>(&mut self, parts: &mut impl Iterator<Item = &'a str>) -> bool {
        let (Some(ts_s), Some(exit_s), Some(scope_s), Some(raw_s), Some(cmd_s)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return false;
        };
        let (Ok(ts), Ok(exit_code)) = (ts_s.parse::<u64>(), exit_s.parse::<i32>()) else {
            return false;
        };
        let cmd = unescape_field(cmd_s);
        if cmd.is_empty() {
            return false;
        }
        let raw = unescape_field(raw_s);
        let raw_opt = (!raw.is_empty() && raw != cmd).then_some(raw);
        let scope = unescape_field(scope_s);
        self.upsert_in_memory(&cmd, raw_opt.as_deref(), &scope, ts, exit_code, 1);
        self.events_since_compact += 1;
        true
    }

    fn apply_update_event<'a>(&mut self, parts: &mut impl Iterator<Item = &'a str>) -> bool {
        let (Some(ts_s), Some(exit_s), Some(cmd_s)) = (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let (Ok(ts), Ok(exit_code)) = (ts_s.parse::<u64>(), exit_s.parse::<i32>()) else {
            return false;
        };
        let cmd = unescape_field(cmd_s);
        if let Some(&idx) = self.index.get(&cmd)
            && let Some(entry) = self.entries.get_mut(idx)
        {
            entry.exit_code = exit_code;
            if ts > entry.timestamp {
                entry.timestamp = ts;
            }
            self.events_since_compact += 1;
            return true;
        }
        false
    }

    fn apply_delete_event<'a>(&mut self, parts: &mut impl Iterator<Item = &'a str>) -> bool {
        let Some(cmd_s) = parts.next() else {
            return false;
        };
        let cmd = unescape_field(cmd_s);
        let removed = self.remove_in_memory(&cmd);
        if removed {
            self.events_since_compact += 1;
        }
        removed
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

fn format_append_event(
    timestamp: u64,
    exit_code: i32,
    scope: &str,
    raw_cmd: Option<&str>,
    cmd: &str,
) -> String {
    format!(
        "A\t{timestamp}\t{exit_code}\t{}\t{}\t{}\n",
        escape_field(scope),
        escape_field(raw_cmd.unwrap_or("")),
        escape_field(cmd),
    )
}

fn read_header_gen(file: &mut fs::File) -> io::Result<u64> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(file);
    let mut first_line = String::new();
    let _ = reader.read_line(&mut first_line)?;
    let trimmed = first_line.trim_end_matches(['\r', '\n']);
    let generation = trimmed
        .strip_prefix(HISTORY_HEADER_PREFIX)
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        .unwrap_or(0);
    Ok(generation)
}

fn encode_scopes(last_scope: &str, scopes: &HashSet<String>) -> String {
    let mut list: Vec<&str> = Vec::with_capacity(scopes.len() + 1);
    if !last_scope.is_empty() {
        list.push(last_scope);
    }
    let mut extras: Vec<&str> = scopes
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty() && *s != last_scope)
        .collect();
    extras.sort_unstable();
    for s in extras {
        if list.len() >= MAX_SCOPES_PER_ENTRY {
            break;
        }
        list.push(s);
    }
    list.join(&SCOPE_SEP.to_string())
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

fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '\t' => out.push_str(r"\t"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            c => out.push(c),
        }
    }
    out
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
    fn history_store_syncs_incrementally_across_panes_and_propagates_deletes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history.tsv");

        let mut pane1 = HistoryStore::load_or_init(&path);
        let mut pane2 = HistoryStore::load_or_init(&path);

        pane1
            .record(
                Some(&path),
                "kubectl get pods -n prod",
                Some("kp -n prod"),
                "/repo/a",
                1000,
                0,
                1000,
            )
            .expect("record 1");
        pane1
            .record(
                Some(&path),
                "echo \"line1\nline2\"",
                None,
                "/repo/b",
                1010,
                0,
                1000,
            )
            .expect("record 2");

        assert!(pane2.sync_from_disk(&path).expect("sync"));
        assert_eq!(pane2.len(), 2);
        let kp = pane2.get("kubectl get pods -n prod").expect("kp entry");
        assert_eq!(kp.raw_cmd.as_deref(), Some("kp -n prod"));
        assert_eq!(kp.timestamp, 1000);
        assert_eq!(kp.count, 1);
        assert!(kp.scopes.contains("/repo/a"));

        pane1
            .update_exit_code(Some(&path), "echo \"line1\nline2\"", 1015, 2)
            .expect("update exit");
        assert!(
            pane1
                .delete(Some(&path), "kubectl get pods -n prod")
                .expect("delete")
        );

        assert!(pane2.sync_from_disk(&path).expect("sync 2"));
        assert_eq!(pane2.len(), 1);
        assert!(pane2.get("kubectl get pods -n prod").is_none());
        let ml = pane2.get("echo \"line1\nline2\"").expect("multiline entry");
        assert_eq!(ml.exit_code, 2);

        pane1.compact_to_file(&path, 1000).expect("compact");
        let reloaded = HistoryStore::load_or_init(&path);
        assert_eq!(reloaded.len(), 1);
        assert_eq!(
            reloaded.get("echo \"line1\nline2\"").map(|e| e.exit_code),
            Some(2)
        );
    }

    #[test]
    fn imports_bash_history_and_retroactively_expands_and_merges_aliases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history.tsv");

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

        store
            .record(Some(&path), "gs", None, "/repo/x", 200, 0, 1000)
            .expect("record gs");
        store
            .record(Some(&path), "git status", None, "/repo/y", 250, 0, 1000)
            .expect("record git status");

        let mut aliases2 = aliases;
        aliases2.insert("gs".to_string(), "git status".to_string());
        let expanded_count = store
            .expand_all(Some(&path), &aliases2, &cfg)
            .expect("expand_all");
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
        store
            .record(None, "auth", None, "/tmp", 100, 0, 1000)
            .expect("record");
        let expanded = store.expand_all(None, &aliases, &cfg).expect("expand_all");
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

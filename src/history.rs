//! Pure-Rust structured history store, automatic hygiene (secret scrubbing, whitespace
//! cleanup, `HISTIGNORE`/`HISTCONTROL`, retroactive alias expansion), and legacy `.bash_history`
//! deduplication helpers.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::hash::BuildHasher;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::LumenConfig;
use crate::expand::expand_line;

/// Deduplicate raw `.bash_history` contents, preserving `#<epoch>` timestamps on the last
/// occurrence of each command (trailing spaces ignored for comparison) and dropping commands
/// matched by colon-separated `histignore` patterns.
pub fn dedup_history_text(content: &str, histignore: &str) -> String {
    let patterns = parse_histignore(histignore);
    let mut entries: Vec<(Option<&str>, &str)> = Vec::new();
    let mut pending_ts: Option<&str> = None;

    for line in content.lines() {
        if is_timestamp_line(line) {
            pending_ts = Some(line);
        } else {
            entries.push((pending_ts.take(), line));
        }
    }

    let mut seen: HashSet<&str> = HashSet::with_capacity(entries.len());
    let mut kept: Vec<(Option<&str>, &str)> = Vec::with_capacity(entries.len());

    for (ts, cmd) in entries.into_iter().rev() {
        let key = cmd.trim_end_matches([' ', '\t']);
        if key.is_empty() {
            continue;
        }
        if patterns.iter().any(|pat| glob_matches(pat, key)) {
            continue;
        }
        if seen.insert(key) {
            kept.push((ts, cmd));
        }
    }

    kept.reverse();
    let mut out = String::with_capacity(content.len());
    for (ts, cmd) in kept {
        if let Some(t) = ts {
            out.push_str(t);
            out.push('\n');
        }
        out.push_str(cmd);
        out.push('\n');
    }
    out
}

/// Deduplicate `path` in place if its mtime changed since `.mtime` stamp, preserving symlinks
/// and abandoning the write if a concurrent shell grew the file during the pass.
pub fn dedup_history_file(path: &Path, histignore: &str, force: bool) -> io::Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let stamp = stamp_path(&target);

    let meta_before = fs::metadata(&target)?;
    if meta_before.len() == 0 {
        return Ok(false);
    }
    let stamp_before = format_mtime(&meta_before);

    if !force
        && let Ok(recorded) = fs::read_to_string(&stamp)
        && recorded.trim() == stamp_before
    {
        return Ok(false);
    }

    let bytes = fs::read(&target)?;
    let raw = String::from_utf8_lossy(&bytes);
    let deduped = dedup_history_text(&raw, histignore);

    let meta_after = fs::metadata(&target)?;
    if meta_after.len() != meta_before.len() {
        return Ok(false);
    }

    if deduped == raw.as_ref() {
        let _ = fs::write(&stamp, format!("{stamp_before}\n"));
        return Ok(false);
    }

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(".bash_history");
    let tmp = parent.join(format!(".{file_name}.lumen.{}", std::process::id()));
    fs::write(&tmp, deduped.as_bytes())?;
    let _ = fs::set_permissions(&tmp, meta_before.permissions());
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if let Ok(new_meta) = fs::metadata(&target) {
        let _ = fs::write(&stamp, format!("{}\n", format_mtime(&new_meta)));
    }
    Ok(true)
}

/// Remove every occurrence of `target` (ignoring trailing spaces/tabs) and its preceding
/// `#<epoch>` timestamp line from raw `.bash_history` text.
pub fn delete_history_entry_text(content: &str, target: &str) -> String {
    let needle = target.trim_end_matches([' ', '\t']);
    if needle.is_empty() {
        return content.to_string();
    }
    let mut entries: Vec<(Option<&str>, &str)> = Vec::new();
    let mut pending_ts: Option<&str> = None;

    for line in content.lines() {
        if is_timestamp_line(line) {
            pending_ts = Some(line);
        } else {
            entries.push((pending_ts.take(), line));
        }
    }

    let mut out = String::with_capacity(content.len());
    for (ts, cmd) in entries {
        if cmd.trim_end_matches([' ', '\t']) == needle {
            continue;
        }
        if let Some(t) = ts {
            out.push_str(t);
            out.push('\n');
        }
        out.push_str(cmd);
        out.push('\n');
    }
    out
}

/// Atomically remove all occurrences of `target_cmd` from `path` (preserving symlinks and
/// updating the `.mtime` stamp). Returns `Ok(true)` if the file was modified.
pub fn delete_history_entry_file(path: &Path, target_cmd: &str) -> io::Result<bool> {
    if !path.exists() || target_cmd.trim().is_empty() {
        return Ok(false);
    }
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = fs::metadata(&target)?;
    let bytes = fs::read(&target)?;
    let raw = String::from_utf8_lossy(&bytes);
    let updated = delete_history_entry_text(&raw, target_cmd);
    if updated == raw.as_ref() {
        return Ok(false);
    }

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(".bash_history");
    let tmp = parent.join(format!(".{file_name}.lumen.del.{}", std::process::id()));
    fs::write(&tmp, updated.as_bytes())?;
    let _ = fs::set_permissions(&tmp, meta.permissions());
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Ok(new_meta) = fs::metadata(&target) {
        let stamp = stamp_path(&target);
        let _ = fs::write(&stamp, format!("{}\n", format_mtime(&new_meta)));
    }
    Ok(true)
}

fn stamp_path(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(".mtime");
    PathBuf::from(os)
}

fn format_mtime(meta: &fs::Metadata) -> String {
    match meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
    {
        Some(d) => format!("{}.{:09}:{}", d.as_secs(), d.subsec_nanos(), meta.len()),
        None => format!("0:{}", meta.len()),
    }
}

fn is_timestamp_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('#') else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 12 && rest.bytes().all(|b| b.is_ascii_digit())
}

fn parse_histignore(histignore: &str) -> Vec<Vec<GlobToken>> {
    let mut out = Vec::new();
    for raw_pat in histignore.split(':') {
        if raw_pat.is_empty() || raw_pat == "&" {
            continue;
        }
        let mut tokens = Vec::new();
        let mut chars = raw_pat.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        tokens.push(GlobToken::Literal(escaped));
                    }
                }
                '*' => tokens.push(GlobToken::Star),
                '?' => tokens.push(GlobToken::Any),
                c => tokens.push(GlobToken::Literal(c)),
            }
        }
        if !tokens.is_empty() {
            out.push(tokens);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobToken {
    Literal(char),
    Star,
    Any,
}

fn glob_matches(pat: &[GlobToken], text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let (mut pat_idx, mut txt_idx) = (0usize, 0usize);
    let (mut star_pat, mut star_txt) = (None::<usize>, 0usize);

    while txt_idx < chars.len() {
        match pat.get(pat_idx).copied() {
            Some(GlobToken::Literal(c)) if c == chars[txt_idx] => {
                pat_idx += 1;
                txt_idx += 1;
            }
            Some(GlobToken::Any) => {
                pat_idx += 1;
                txt_idx += 1;
            }
            Some(GlobToken::Star) => {
                star_pat = Some(pat_idx);
                star_txt = txt_idx;
                pat_idx += 1;
            }
            _ => {
                let Some(sp) = star_pat else {
                    return false;
                };
                pat_idx = sp + 1;
                star_txt += 1;
                txt_idx = star_txt;
            }
        }
    }

    while pat.get(pat_idx) == Some(&GlobToken::Star) {
        pat_idx += 1;
    }
    pat_idx == pat.len()
}

const HISTORY_HEADER_PREFIX: &str = "# lumen history v1 gen=";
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

/// Resolve Lumen's structured history path (`LUMEN_STATE_DIR`, `XDG_STATE_HOME`, or `HOME`).
pub fn default_history_path(
    lumen_state_dir: Option<&str>,
    xdg_state_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = lumen_state_dir.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(dir).join("history.tsv"));
    }
    if let Some(xdg) = xdg_state_home.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("lumen").join("history.tsv"));
    }
    home.filter(|s| !s.is_empty()).map(|h| {
        PathBuf::from(h)
            .join(".local")
            .join("state")
            .join("lumen")
            .join("history.tsv")
    })
}

/// Trim trailing unescaped spaces and tabs while preserving leading whitespace (so
/// `HISTCONTROL=ignorespace` still works) and backslash-escaped trailing spaces.
pub fn trim_trailing_unescaped_whitespace(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t') {
        let mut backslashes = 0usize;
        let mut j = end - 1;
        while j > 0 && bytes[j - 1] == b'\\' {
            backslashes += 1;
            j -= 1;
        }
        if backslashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &line[..end]
}

/// Return `true` when a command should be skipped based on `HISTCONTROL`, `HISTIGNORE`,
/// or `config.history.ignore` glob patterns.
pub fn should_ignore_history_line(
    raw_line: &str,
    cmd: &str,
    histcontrol: &str,
    histignore: &str,
    extra_ignore: &[String],
) -> bool {
    if raw_line.starts_with([' ', '\t'])
        && histcontrol
            .split(':')
            .any(|v| matches!(v, "ignorespace" | "ignoreboth"))
    {
        return true;
    }

    let trimmed_raw = raw_line.trim_end_matches([' ', '\t']);
    let trimmed_cmd = cmd.trim_end_matches([' ', '\t']);
    if trimmed_cmd.is_empty() {
        return true;
    }

    let mut patterns = parse_histignore(histignore);
    for pat in extra_ignore {
        patterns.extend(parse_histignore(pat));
    }

    patterns
        .iter()
        .any(|pat| glob_matches(pat, trimmed_cmd) || glob_matches(pat, trimmed_raw))
}

/// Detect high-confidence literal secrets (tokens, API keys, JWTs, auth headers, URL creds,
/// sensitive `KEY=literal` assignments) without false positives on variable references like `$TOKEN`.
pub fn contains_secret(line: &str) -> bool {
    if has_auth_header_literal(line) {
        return true;
    }
    for token in line.split_whitespace() {
        let cleaned = token.trim_matches(|c| matches!(c, '\'' | '"' | ',' | ';' | ')' | '('));
        if cleaned.is_empty() {
            continue;
        }
        if has_known_token_prefix(cleaned)
            || is_jwt_token(cleaned)
            || has_url_inline_credentials(cleaned)
            || has_sensitive_assignment(cleaned)
        {
            return true;
        }
    }
    false
}

fn has_auth_header_literal(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    for marker in ["authorization: bearer ", "authorization: basic "] {
        if let Some(idx) = lower.find(marker) {
            let rest = line[idx + marker.len()..].trim_start();
            let val = rest
                .split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"'))
                .next()
                .unwrap_or("");
            if !val.is_empty() && !val.starts_with('$') {
                return true;
            }
        }
    }
    false
}

fn has_known_token_prefix(token: &str) -> bool {
    const PREFIXES: [&str; 14] = [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xapp-",
        "sk-ant-",
        "sk-proj-",
        "sk-live-",
    ];
    // Also inspect the value side of `KEY=value` or `--flag=value`.
    let candidate = token
        .split_once('=')
        .map_or(token, |(_, v)| v.trim_matches(|c| matches!(c, '\'' | '"')));
    if PREFIXES
        .iter()
        .any(|p| candidate.starts_with(p) && candidate.len() > p.len() + 4)
    {
        return true;
    }

    if let Some(rest) = candidate.strip_prefix("sk-")
        && rest.len() >= 20
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return true;
    }

    if (candidate.starts_with("AKIA") || candidate.starts_with("ASIA"))
        && candidate.len() == 20
        && candidate[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return true;
    }

    false
}

fn is_jwt_token(token: &str) -> bool {
    let candidate = token
        .split_once('=')
        .map_or(token, |(_, v)| v.trim_matches(|c| matches!(c, '\'' | '"')));
    let mut parts = candidate.split('.');
    let (Some(p1), Some(p2), Some(p3), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    p1.starts_with("eyJ")
        && p2.starts_with("eyJ")
        && p1.len() >= 10
        && p2.len() >= 10
        && !p3.is_empty()
        && [p1, p2, p3].iter().all(|seg| {
            seg.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
        })
}

fn has_url_inline_credentials(token: &str) -> bool {
    let Some((_, after_scheme)) = token.split_once("://") else {
        return false;
    };
    let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return false;
    };
    if host.is_empty() {
        return false;
    }
    let Some((_, pass)) = userinfo.split_once(':') else {
        return false;
    };
    !pass.is_empty() && !pass.starts_with('$')
}

fn has_sensitive_assignment(token: &str) -> bool {
    const SENSITIVE_KEYS: [&str; 10] = [
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "APIKEY",
        "PRIVATE_KEY",
        "ACCESS_KEY",
        "PGPASSWORD",
        "MYSQL_PWD",
    ];
    let Some((raw_key, raw_val)) = token.split_once('=') else {
        return false;
    };
    let val = raw_val.trim_matches(|c| matches!(c, '\'' | '"'));
    if val.is_empty() || val.starts_with('$') {
        return false;
    }
    let key = raw_key
        .trim_start_matches('-')
        .to_ascii_uppercase()
        .replace('-', "_");
    SENSITIVE_KEYS.iter().any(|needle| key.contains(needle))
}

/// A single deduplicated command record in Lumen's structured history store.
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
            return Ok(changed);
        }

        // Full reload (first load or after compaction by another pane).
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
        cfg: &LumenConfig,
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
            if should_ignore_history_line(raw_line, final_cmd, "", histignore, &cfg.history.ignore)
            {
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
        cfg: &LumenConfig,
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
            let (target_cmd, new_raw) =
                if res.changed && !new_cmd.is_empty() && new_cmd != entry.cmd {
                    expanded_count += 1;
                    (
                        new_cmd.to_string(),
                        entry.raw_cmd.clone().or_else(|| Some(entry.cmd.clone())),
                    )
                } else {
                    (entry.cmd.clone(), entry.raw_cmd.clone())
                };

            if let Some(&existing_idx) = merged_index.get(&target_cmd) {
                let target = &mut merged_entries[existing_idx];
                target.count = target.count.saturating_add(entry.count);
                if entry.timestamp >= target.timestamp {
                    target.timestamp = entry.timestamp;
                    target.exit_code = entry.exit_code;
                    if !entry.last_scope.is_empty() {
                        target.last_scope.clone_from(&entry.last_scope);
                    }
                }
                if target.raw_cmd.is_none() {
                    target.raw_cmd = new_raw;
                }
                for scope in &entry.scopes {
                    if target.scopes.len() < MAX_SCOPES_PER_ENTRY {
                        target.scopes.insert(scope.clone());
                    }
                }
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
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Keep the newest `max_entries` entries if over budget.
        if max_entries > 0 && self.entries.len() > max_entries {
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

        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(".history.tsv.lumen.{}", std::process::id()));
        fs::write(&tmp, out.as_bytes())?;
        set_private_permissions(&tmp);
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }

        self.loaded_gen = new_gen;
        self.loaded_offset = u64::try_from(out.len()).unwrap_or(0);
        self.loaded_mtime = fs::metadata(path).ok().and_then(|m| m.modified().ok());
        self.events_since_compact = 0;
        Ok(())
    }

    fn append_event_to_file(&mut self, path: &Path, event_line: &str) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let needs_header = fs::metadata(path).map_or(true, |m| m.len() == 0);
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        if needs_header {
            set_private_permissions(path);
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

    #[allow(clippy::too_many_lines)]
    fn apply_event_line(&mut self, line: &str) -> bool {
        let mut parts = line.splitn(7, '\t');
        let Some(kind) = parts.next() else {
            return false;
        };
        match kind {
            "S" => {
                let (
                    Some(ts_s),
                    Some(exit_s),
                    Some(cnt_s),
                    Some(scopes_s),
                    Some(raw_s),
                    Some(cmd_s),
                ) = (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                )
                else {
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
            "A" => {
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
            "U" => {
                let (Some(ts_s), Some(exit_s), Some(cmd_s)) =
                    (parts.next(), parts.next(), parts.next())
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
            "D" => {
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
            _ => false,
        }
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

#[cfg(unix)]
fn set_private_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn dedup_keeps_last_occurrence_with_timestamp_and_applies_histignore() {
        let raw = "\
#1700000001
git status
#1700000002
cargo test --lib
#1700000003
ls
#1700000004
wtc feat/login
#1700000005
cargo test --lib   
#1700000006
git diff
";
        let ignore = "ls:gs:wtc:wtc *:clear:&";
        let got = dedup_history_text(raw, ignore);
        let want = "\
#1700000001
git status
#1700000005
cargo test --lib   
#1700000006
git diff
";
        assert_eq!(got, want);
    }

    #[test]
    fn dedup_handles_un_timestamped_entries_and_escaped_ampersands_in_histignore() {
        let raw = "echo one\necho two\necho one\ncd /tmp && ls\n";
        let ignore = r"cd * \&\& ls";
        let got = dedup_history_text(raw, ignore);
        assert_eq!(got, "echo two\necho one\n");
    }

    #[test]
    fn dedup_file_rewrites_once_and_skips_when_mtime_matches_stamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hist = dir.path().join(".bash_history");
        std::fs::write(&hist, "#100\necho a\n#200\nls\n#300\necho a\n").expect("write");

        let changed = dedup_history_file(&hist, "ls", false).expect("first dedup");
        assert!(changed);
        assert_eq!(
            std::fs::read_to_string(&hist).expect("read"),
            "#300\necho a\n"
        );

        let second = dedup_history_file(&hist, "ls", false).expect("cached dedup");
        assert!(!second);
    }

    #[test]
    fn delete_history_entry_removes_command_and_timestamp() {
        let raw = "#100\ngit status\n#200\nkubectl get podz\n#300\ncargo check\n";
        let got = delete_history_entry_text(raw, "kubectl get podz");
        assert_eq!(got, "#100\ngit status\n#300\ncargo check\n");
    }

    #[test]
    fn delete_history_entry_file_rewrites_atomically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hist = dir.path().join(".bash_history");
        std::fs::write(&hist, "#100\necho keep\n#200\necho typo\n").expect("write");

        let changed = delete_history_entry_file(&hist, "echo typo").expect("delete");
        assert!(changed);
        assert_eq!(
            std::fs::read_to_string(&hist).expect("read"),
            "#100\necho keep\n"
        );
        assert!(!delete_history_entry_file(&hist, "echo typo").expect("second delete"));
    }

    #[test]
    fn trims_trailing_unescaped_whitespace_while_preserving_leading_and_escaped_spaces() {
        assert_eq!(
            trim_trailing_unescaped_whitespace("git status   \t"),
            "git status"
        );
        assert_eq!(
            trim_trailing_unescaped_whitespace("  secret cmd  "),
            "  secret cmd"
        );
        assert_eq!(
            trim_trailing_unescaped_whitespace(r"echo hello\ "),
            r"echo hello\ "
        );
        assert_eq!(
            trim_trailing_unescaped_whitespace(r"echo hello\\  "),
            r"echo hello\\"
        );
    }

    #[test]
    fn detects_real_secrets_without_false_positives_on_vars_or_normal_commands() {
        // Real secrets must be caught.
        assert!(contains_secret(
            "AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY aws s3 ls"
        ));
        assert!(contains_secret(
            "curl -H 'Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig' https://api.example.com"
        ));
        assert!(contains_secret(
            "export GITHUB_TOKEN=ghp_1234567890abcdefghijklmnopqrstuvwx"
        ));
        assert!(contains_secret(
            "curl https://admin:s3cr3tpass@internal.example.com/api"
        ));
        assert!(contains_secret(
            "myapp --api-key=sk-proj-1234567890abcdefghijklmnop"
        ));
        assert!(contains_secret("PGPASSWORD=supersecret psql -U postgres"));

        // Safe everyday commands and variable references must NOT be flagged.
        assert!(!contains_secret("kubectl get secrets -n prod"));
        assert!(!contains_secret("git commit -m 'fix token refresh'"));
        assert!(!contains_secret("GITHUB_TOKEN=$MY_TOKEN gh pr list"));
        assert!(!contains_secret(
            "curl -H \"Authorization: Bearer $TOKEN\" https://api.example.com"
        ));
        assert!(!contains_secret("mkdir -p /tmp/foo && ssh -p 2222 host"));
    }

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

        // Pane 2 syncs incrementally and sees both entries with metadata intact.
        assert!(pane2.sync_from_disk(&path).expect("sync"));
        assert_eq!(pane2.len(), 2);
        let kp = pane2.get("kubectl get pods -n prod").expect("kp entry");
        assert_eq!(kp.raw_cmd.as_deref(), Some("kp -n prod"));
        assert_eq!(kp.timestamp, 1000);
        assert_eq!(kp.count, 1);
        assert!(kp.scopes.contains("/repo/a"));

        // Pane 1 updates exit status and deletes entry; pane 2 picks up tombstone.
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

        // Compaction preserves surviving entries with a new generation, and pane 2 reloads cleanly.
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

        let mut cfg = LumenConfig::default();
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
        // `kp -n prod` and `kubectl get pods -n prod` merged into one entry with count=2, ts=130, raw_cmd=Some("kp -n prod").
        let merged = store.get("kubectl get pods -n prod").expect("merged entry");
        assert_eq!(merged.count, 2);
        assert_eq!(merged.timestamp, 130);
        assert_eq!(merged.raw_cmd.as_deref(), Some("kp -n prod"));
        // `k get nodes J` expanded to `kubectl get nodes | jq`.
        assert!(store.get("kubectl get nodes | jq").is_some());

        // Later, user adds a new alias `gs = "git status"` and had old `gs` in history.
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
}

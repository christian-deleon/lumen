//! Bundled SQLite state store (`lumos.db`) with WAL mode, `PRAGMA user_version` schema
//! migrations, FTS5 command indexing, multi-pane `PRAGMA data_version` sync, and one-time
//! legacy TSV / `.bash_history` auto-migration.

mod migrate;
mod schema;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::BuildHasher;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};

use crate::config::LumosConfig;
use crate::expand::expand_line;
use crate::fs_util::prepare_private_db_path;
use crate::history::{
    HistoryEntry, HistoryStore, contains_secret, trim_trailing_unescaped_whitespace,
};
use crate::picker::{PickerExecution, SCOPE_DIRECTORY, SCOPE_GIT_REPO, SCOPE_HOST, SCOPE_SESSION};
use crate::stats::{
    MAX_COMMANDS, MAX_DIR_LINES, MAX_LINES, MAX_SUBCOMMANDS, StatEntry, StatsStore,
    extract_cmd_and_subs,
};
use crate::suggest::{TransitionSample, TransitionSamples};

pub const SCHEMA_VERSION: i32 = 4;
const BUSY_TIMEOUT_MS: u64 = 250;
const MAX_SCOPES_PER_ENTRY: usize = 8;
const PRUNE_BATCH_SLACK: usize = 250;
const FRECENCY_PRUNE_INTERVAL: usize = 200;
const LOCAL_TRANSITION_LIMIT: i64 = 2_000;
const GLOBAL_TRANSITION_LIMIT: i64 = 4_000;

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub enum DbError {
    Io(io::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "database I/O error: {err}"),
            Self::Sqlite(err) => write!(f, "SQLite error: {err}"),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Sqlite(err) => Some(err),
        }
    }
}

impl From<io::Error> for DbError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rusqlite::Error> for DbError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

/// Per-execution command payload written on Enter and finalized at the next prompt boundary.
#[derive(Debug, Clone)]
pub struct ExecutionRecord<'a> {
    pub timestamp: u64,
    pub duration_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub cwd: &'a str,
    pub git_root: Option<&'a str>,
    pub scope: &'a str,
    pub host: &'a str,
    pub session_id: &'a str,
    pub actor: &'a str,
    pub agent: Option<&'a str>,
    pub raw_cmd: Option<&'a str>,
    pub expanded_cmd: &'a str,
}

/// Materialized row from `history_events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionRow {
    pub id: i64,
    pub timestamp: u64,
    pub duration_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub cwd: String,
    pub git_root: Option<String>,
    pub host: String,
    pub session_id: String,
    pub actor: String,
    pub agent: Option<String>,
    pub raw_cmd: Option<String>,
    pub expanded_cmd: String,
}

/// Per-command `(count, last_seen)` aggregates across session, directory, git repo, and host scopes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScopedCommandStats {
    pub session: HashMap<String, StatEntry>,
    pub directory: HashMap<String, StatEntry>,
    pub git_repo: HashMap<String, StatEntry>,
    pub host: HashMap<String, StatEntry>,
}

/// Disposable single-pass `Ctrl+R` snapshot materialized from `history_events`.
#[derive(Debug, Default)]
pub struct PickerHistorySnapshot {
    pub scoped: ScopedCommandStats,
    pub cwd_pool: Vec<String>,
    pub executions: HashMap<String, Vec<PickerExecution>>,
}

/// Per-command `(count, last_seen)` and outcome aggregates for the current git repository and directory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SuggestScopeMaps {
    pub git_repo: HashMap<String, StatEntry>,
    pub directory: HashMap<String, StatEntry>,
    pub git_repo_outcomes: HashMap<String, crate::stats::OutcomeStats>,
    pub directory_outcomes: HashMap<String, crate::stats::OutcomeStats>,
}

/// Inputs for one-time auto-migration from legacy TSV files and `.bash_history`.
pub struct MigrationSources<'a> {
    pub legacy_history_tsv: Option<&'a Path>,
    pub legacy_stats_tsv: Option<&'a Path>,
    pub bash_history_file: Option<&'a Path>,
    pub mem_history: &'a [(String, Option<u64>)],
    pub aliases: &'a HashMap<String, String>,
    pub cfg: &'a LumosConfig,
    pub histcontrol: &'a str,
    pub histignore: &'a str,
    pub now: u64,
}

/// Resolve the Lumos state directory (`LUMOS_STATE_DIR`, `XDG_STATE_HOME`, or `HOME`).
pub fn default_state_dir(
    lumos_state_dir: Option<&str>,
    xdg_state_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = lumos_state_dir.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(xdg) = xdg_state_home.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("lumos"));
    }
    home.filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".local").join("state").join("lumos"))
}

/// Resolve the default SQLite database path (`<state_dir>/lumos.db`).
pub fn default_db_path(
    lumos_state_dir: Option<&str>,
    xdg_state_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    default_state_dir(lumos_state_dir, xdg_state_home, home).map(|dir| dir.join("lumos.db"))
}

/// Generate a unique per-shell session identifier.
pub fn generate_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    let pid = u64::from(std::process::id());
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    let hi = nanos ^ pid.rotate_left(21);
    let lo = seq
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(pid.rotate_right(7));
    format!("{hi:016x}{lo:016x}")
}

/// Resolve `(actor, agent)` metadata from environment variables (`LUMOS_AGENT` / `LUMOS_ACTOR`).
pub fn resolve_actor_and_agent<F>(get: F) -> (String, Option<String>)
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(agent) = get("LUMOS_AGENT")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        return ("agent".to_string(), Some(agent));
    }
    if let Some(actor) = get("LUMOS_ACTOR")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        return (actor, None);
    }
    ("human".to_string(), None)
}

/// Persistent bundled-SQLite handle backing Lumos's prompt-boundary persistence and multi-pane sync.
pub struct StateDb {
    conn: Connection,
    last_data_version: i64,
    approx_event_count: usize,
    writes_since_frecency_prune: usize,
}

impl StateDb {
    /// Open (or create) `lumos.db` at `path` with `0600` permissions, WAL mode, and schema v1.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        prepare_private_db_path(path)?;
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        Self::init_connection(conn, true)
    }

    /// Open an in-memory SQLite database initialized to schema v1 (for unit tests).
    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn, false)
    }

    fn init_connection(mut conn: Connection, enable_wal: bool) -> Result<Self, DbError> {
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
        if enable_wal {
            conn.pragma_update(None, "journal_mode", "WAL")?;
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        schema::migrate_schema(&mut conn)?;

        let last_data_version: i64 =
            conn.pragma_query_value(None, "data_version", |row| row.get(0))?;
        let approx_event_count = query_event_count(&conn)?;
        Ok(Self {
            conn,
            last_data_version,
            approx_event_count,
            writes_since_frecency_prune: 0,
        })
    }

    pub fn schema_version(&self) -> Result<i32, DbError> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }

    pub fn journal_mode(&self) -> Result<String, DbError> {
        Ok(self
            .conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))?)
    }

    pub fn data_version(&self) -> Result<i64, DbError> {
        Ok(self
            .conn
            .pragma_query_value(None, "data_version", |row| row.get(0))?)
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>, DbError> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    /// Run one-time auto-migration from legacy `history.tsv`, `stats.tsv`, and `.bash_history`.
    /// Leaves legacy TSV files untouched on disk.
    pub fn migrate_legacy_if_needed(
        &mut self,
        sources: &MigrationSources<'_>,
    ) -> Result<bool, DbError> {
        let migrated = migrate::migrate_legacy_if_needed(&mut self.conn, sources)?;
        if migrated {
            self.approx_event_count = query_event_count(&self.conn)?;
            self.last_data_version = self.data_version()?;
        }
        Ok(migrated)
    }

    /// Hydrate the in-memory `HistoryStore` and `StatsStore` hot caches from SQLite within a single
    /// consistent WAL read snapshot.
    pub fn load_hot_cache(&mut self) -> Result<(HistoryStore, StatsStore), DbError> {
        let tx = self.conn.transaction()?;
        let dv: i64 = tx.pragma_query_value(None, "data_version", |row| row.get(0))?;
        let history = load_history_store(&tx)?;
        let stats = load_stats_store(&tx)?;
        let event_count = query_event_count(&tx)?;
        tx.commit()?;
        self.last_data_version = dv;
        self.approx_event_count = event_count;
        Ok((history, stats))
    }

    /// Check `PRAGMA data_version` and refresh the in-memory hot caches only when another
    /// connection has committed changes since the last sync.
    pub fn sync_if_changed(
        &mut self,
        history: &mut HistoryStore,
        stats: &mut StatsStore,
    ) -> Result<bool, DbError> {
        let tx = self.conn.transaction()?;
        let dv: i64 = tx.pragma_query_value(None, "data_version", |row| row.get(0))?;
        if dv == self.last_data_version {
            tx.commit()?;
            return Ok(false);
        }
        let next_history = load_history_store(&tx)?;
        let next_stats = load_stats_store(&tx)?;
        let event_count = query_event_count(&tx)?;
        tx.commit()?;
        *history = next_history;
        *stats = next_stats;
        self.last_data_version = dv;
        self.approx_event_count = event_count;
        Ok(true)
    }

    /// Persist a command execution event, summary row, and frecency counters in one transaction.
    pub fn record_execution(
        &mut self,
        rec: &ExecutionRecord<'_>,
        record_history: bool,
        record_frecency: bool,
        max_entries: usize,
    ) -> Result<Option<i64>, DbError> {
        let clean_cmd = trim_trailing_unescaped_whitespace(rec.expanded_cmd);
        if clean_cmd.is_empty() || (!record_history && !record_frecency) {
            return Ok(None);
        }
        let clean_raw = rec
            .raw_cmd
            .map(trim_trailing_unescaped_whitespace)
            .filter(|r| !r.is_empty());
        let summary_raw = clean_raw.filter(|r| *r != clean_cmd);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut inserted_id = None;

        if record_history {
            tx.execute(
                "INSERT INTO history_events
                    (timestamp, duration_ms, exit_code, cwd, git_root, host, session_id, actor, agent, raw_cmd, expanded_cmd)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    i64::try_from(rec.timestamp).unwrap_or(i64::MAX),
                    rec.duration_ms.map(|d| i64::try_from(d).unwrap_or(i64::MAX)),
                    rec.exit_code,
                    rec.cwd,
                    rec.git_root,
                    rec.host,
                    rec.session_id,
                    rec.actor,
                    rec.agent,
                    clean_raw,
                    clean_cmd,
                ],
            )?;
            inserted_id = Some(tx.last_insert_rowid());

            let cmd_id = upsert_command_in_tx(
                &tx,
                clean_cmd,
                summary_raw,
                rec.timestamp,
                rec.exit_code,
                1,
                rec.scope,
            )?;
            if !rec.scope.is_empty() {
                insert_command_scope_bounded(&tx, cmd_id, rec.scope)?;
            }

            self.approx_event_count = self.approx_event_count.saturating_add(1);
            let prune_limit = if max_entries <= 1000 {
                max_entries
            } else {
                max_entries.saturating_add(PRUNE_BATCH_SLACK)
            };
            if max_entries > 0 && self.approx_event_count > prune_limit {
                prune_events_in_tx(&tx, max_entries)?;
                self.approx_event_count = query_event_count(&tx)?;
            }
        }

        if record_frecency {
            record_frecency_in_tx(&tx, clean_cmd, rec.scope, rec.timestamp)?;
            self.writes_since_frecency_prune += 1;
            if self.writes_since_frecency_prune >= FRECENCY_PRUNE_INTERVAL {
                prune_frecency_in_tx(&tx)?;
                self.writes_since_frecency_prune = 0;
            }
        }

        tx.commit()?;
        Ok(inserted_id)
    }

    /// Record the final `exit_code` and `duration_ms` for an execution at the next prompt boundary.
    pub fn finalize_execution(
        &mut self,
        event_id: Option<i64>,
        expanded_cmd: &str,
        timestamp: u64,
        exit_code: i32,
        duration_ms: u64,
    ) -> Result<(), DbError> {
        let clean_cmd = trim_trailing_unescaped_whitespace(expanded_cmd);
        if clean_cmd.is_empty() && event_id.is_none() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(id) = event_id {
            tx.execute(
                "UPDATE history_events SET exit_code = ?1, duration_ms = ?2 WHERE id = ?3",
                params![
                    exit_code,
                    i64::try_from(duration_ms).unwrap_or(i64::MAX),
                    id
                ],
            )?;
        }
        if !clean_cmd.is_empty() {
            tx.execute(
                "UPDATE commands SET last_exit_code = ?1 WHERE expanded_cmd = ?2 AND last_timestamp <= ?3",
                params![
                    exit_code,
                    clean_cmd,
                    i64::try_from(timestamp).unwrap_or(i64::MAX),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Delete every occurrence of `cmd` from `history_events`, `commands` (and `commands_fts` /
    /// `command_scopes`), and line/dir-line `frecency_stats`.
    pub fn delete_command(&mut self, cmd: &str) -> Result<bool, DbError> {
        let clean = trim_trailing_unescaped_whitespace(cmd);
        if clean.is_empty() {
            return Ok(false);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let deleted_events = tx.execute(
            "DELETE FROM history_events WHERE expanded_cmd = ?1 OR raw_cmd = ?1",
            [clean],
        )?;
        let deleted_cmds = tx.execute(
            "DELETE FROM commands WHERE expanded_cmd = ?1 OR raw_cmd = ?1",
            [clean],
        )?;
        let deleted_stats = tx.execute(
            "DELETE FROM frecency_stats WHERE kind IN ('L', 'D') AND key = ?1",
            [clean],
        )?;
        tx.commit()?;
        if deleted_events > 0 {
            self.approx_event_count = self.approx_event_count.saturating_sub(deleted_events);
        }
        Ok(deleted_events > 0 || deleted_cmds > 0 || deleted_stats > 0)
    }

    /// Retroactively expand stored commands under current `aliases` and `cfg`, merging colliding
    /// command summaries and updating `history_events` in one transaction.
    pub fn expand_all<S: BuildHasher>(
        &mut self,
        aliases: &HashMap<String, String, S>,
        cfg: &LumosConfig,
    ) -> Result<usize, DbError> {
        if !cfg.history.expand_historical {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = load_command_rows(&tx)?;
        if existing.is_empty() {
            return Ok(0);
        }

        let mut rewrites: Vec<(i64, String, String, Option<String>)> = Vec::new();
        for row in &existing {
            let res = expand_line(&row.expanded_cmd, aliases, cfg);
            let new_cmd = trim_trailing_unescaped_whitespace(&res.line);
            let introduces_secret = cfg.history.scrub_secrets && contains_secret(new_cmd);
            if res.changed
                && !new_cmd.is_empty()
                && new_cmd != row.expanded_cmd
                && !introduces_secret
            {
                let new_raw = row
                    .raw_cmd
                    .clone()
                    .or_else(|| Some(row.expanded_cmd.clone()));
                rewrites.push((
                    row.id,
                    row.expanded_cmd.clone(),
                    new_cmd.to_string(),
                    new_raw,
                ));
            }
        }
        if rewrites.is_empty() {
            return Ok(0);
        }

        for (old_id, old_cmd, target_cmd, new_raw) in &rewrites {
            merge_expanded_command_in_tx(&tx, *old_id, old_cmd, target_cmd, new_raw.as_deref())?;
        }
        tx.commit()?;
        Ok(rewrites.len())
    }

    /// Import raw `.bash_history` text into `lumos.db`, returning the number of newly added
    /// unique commands.
    pub fn import_bash_history_text<S: BuildHasher>(
        &mut self,
        content: &str,
        aliases: &HashMap<String, String, S>,
        cfg: &LumosConfig,
        histcontrol: &str,
        histignore: &str,
    ) -> Result<usize, DbError> {
        let entries =
            migrate::parse_bash_history_entries(content, aliases, cfg, histcontrol, histignore);
        if entries.is_empty() {
            return Ok(0);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before: i64 = tx.query_row("SELECT COUNT(*) FROM commands", [], |r| r.get(0))?;

        for item in &entries {
            tx.execute(
                "INSERT INTO history_events
                    (timestamp, duration_ms, exit_code, cwd, git_root, host, session_id, actor, agent, raw_cmd, expanded_cmd)
                 VALUES (?1, NULL, NULL, '', NULL, '', '', 'human', NULL, ?2, ?3)",
                params![
                    i64::try_from(item.timestamp).unwrap_or(i64::MAX),
                    item.raw_cmd.as_deref(),
                    item.expanded_cmd,
                ],
            )?;
            let _ = upsert_command_in_tx(
                &tx,
                &item.expanded_cmd,
                item.raw_cmd.as_deref(),
                item.timestamp,
                None,
                1,
                "",
            )?;
        }

        if cfg.history.max_entries > 0 {
            prune_events_in_tx(&tx, cfg.history.max_entries)?;
        }
        let after: i64 = tx.query_row("SELECT COUNT(*) FROM commands", [], |r| r.get(0))?;
        self.approx_event_count = query_event_count(&tx)?;
        tx.commit()?;

        let added = usize::try_from(after.saturating_sub(before)).unwrap_or(0);
        Ok(added)
    }

    /// Search unique commands using the bundled FTS5 index (`commands_fts`).
    pub fn fts_search(&self, query: &str, limit: usize) -> Result<Vec<String>, DbError> {
        let fts_query = build_fts_query(query);
        if fts_query.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT c.expanded_cmd
             FROM commands_fts f
             JOIN commands c ON c.id = f.rowid
             WHERE commands_fts MATCH ?1
             ORDER BY bm25(commands_fts), c.last_timestamp DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![fts_query, i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| row.get::<_, String>(0),
        )?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Run SQLite FTS5's built-in `'integrity-check'` against `commands_fts` and `commands`.
    pub fn verify_fts_integrity(&self) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO commands_fts(commands_fts) VALUES('integrity-check')",
            [],
        )?;
        Ok(())
    }

    /// Return the most recent `limit` execution events ordered newest-first.
    pub fn recent_events(&self, limit: usize) -> Result<Vec<ExecutionRow>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, timestamp, duration_ms, exit_code, cwd, git_root, host, session_id, actor, agent, raw_cmd, expanded_cmd
             FROM history_events
             ORDER BY timestamp DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            let ts: i64 = row.get(1)?;
            let dur: Option<i64> = row.get(2)?;
            Ok(ExecutionRow {
                id: row.get(0)?,
                timestamp: u64::try_from(ts).unwrap_or(0),
                duration_ms: dur.map(|d| u64::try_from(d).unwrap_or(0)),
                exit_code: row.get(3)?,
                cwd: row.get(4)?,
                git_root: row.get(5)?,
                host: row.get(6)?,
                session_id: row.get(7)?,
                actor: row.get(8)?,
                agent: row.get(9)?,
                raw_cmd: row.get(10)?,
                expanded_cmd: row.get(11)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Total number of per-execution event rows currently stored in `history_events`.
    pub fn event_count(&self) -> Result<usize, DbError> {
        query_event_count(&self.conn)
    }

    /// Aggregate `(count, last_seen)` per command across session, directory, git repo, and host
    /// scopes within a single WAL read snapshot.
    pub fn load_scoped_command_stats(
        &mut self,
        session_id: &str,
        cwd: &str,
        git_root: Option<&str>,
        host: &str,
    ) -> Result<ScopedCommandStats, DbError> {
        let tx = self.conn.transaction()?;
        let session = if session_id.is_empty() {
            HashMap::new()
        } else {
            query_scoped_stats(
                &tx,
                "SELECT expanded_cmd, COUNT(*), MAX(timestamp)
                 FROM history_events
                 WHERE session_id = ?1
                 GROUP BY expanded_cmd",
                session_id,
            )?
        };
        let directory = if cwd.is_empty() {
            HashMap::new()
        } else {
            query_scoped_stats(
                &tx,
                "SELECT expanded_cmd, COUNT(*), MAX(timestamp)
                 FROM history_events
                 WHERE cwd = ?1
                 GROUP BY expanded_cmd",
                cwd,
            )?
        };
        let git_repo = match git_root.filter(|s| !s.is_empty()) {
            Some(root) => query_scoped_stats(
                &tx,
                "SELECT expanded_cmd, COUNT(*), MAX(timestamp)
                 FROM history_events
                 WHERE git_root = ?1
                 GROUP BY expanded_cmd",
                root,
            )?,
            None => HashMap::new(),
        };
        let host_map = if host.is_empty() {
            HashMap::new()
        } else {
            query_scoped_stats(
                &tx,
                "SELECT expanded_cmd, COUNT(*), MAX(timestamp)
                 FROM history_events
                 WHERE host = ?1
                 GROUP BY expanded_cmd",
                host,
            )?
        };
        tx.commit()?;
        Ok(ScopedCommandStats {
            session,
            directory,
            git_repo,
            host: host_map,
        })
    }

    /// Materialize per-command execution metadata, interned `cwd` paths, and `Ctrl+D` scoped
    /// stats in a single WAL read pass over `history_events` when `Ctrl+R` opens.
    pub fn load_picker_history_snapshot(
        &mut self,
        session_id: &str,
        cwd: &str,
        git_root: Option<&str>,
        host: &str,
    ) -> Result<PickerHistorySnapshot, DbError> {
        let tx = self.conn.transaction()?;
        let git_root = git_root.filter(|s| !s.is_empty());

        let mut scoped = ScopedCommandStats::default();
        let mut cwd_pool: Vec<String> = Vec::new();
        let mut cwd_ids: HashMap<String, u32> = HashMap::new();
        let mut executions: HashMap<String, Vec<PickerExecution>> = HashMap::new();

        {
            let mut stmt = tx.prepare(
                "SELECT expanded_cmd, timestamp, duration_ms, exit_code, cwd, git_root, host, session_id
                 FROM history_events
                 ORDER BY timestamp DESC, id DESC",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let cmd = row.get_ref(0)?.as_str().unwrap_or("");
                if cmd.is_empty() {
                    continue;
                }
                let timestamp = row
                    .get_ref(1)?
                    .as_i64()
                    .ok()
                    .and_then(|v| u64::try_from(v).ok())
                    .unwrap_or(0);
                let duration_ms = row
                    .get_ref(2)?
                    .as_i64_or_null()
                    .ok()
                    .flatten()
                    .and_then(|v| u64::try_from(v).ok());
                let exit_code = row
                    .get_ref(3)?
                    .as_i64_or_null()
                    .ok()
                    .flatten()
                    .and_then(|v| i32::try_from(v).ok());
                let row_cwd = row
                    .get_ref(4)?
                    .as_str_or_null()
                    .ok()
                    .flatten()
                    .unwrap_or("");
                let row_git_root = row.get_ref(5)?.as_str_or_null().ok().flatten();
                let row_host = row
                    .get_ref(6)?
                    .as_str_or_null()
                    .ok()
                    .flatten()
                    .unwrap_or("");
                let row_session = row
                    .get_ref(7)?
                    .as_str_or_null()
                    .ok()
                    .flatten()
                    .unwrap_or("");

                let cwd_id = intern_cwd(row_cwd, &mut cwd_pool, &mut cwd_ids);

                let mut scope_mask = 0u8;
                if !session_id.is_empty() && row_session == session_id {
                    scope_mask |= SCOPE_SESSION;
                    bump_scoped_stat(&mut scoped.session, cmd, timestamp);
                }
                if !cwd.is_empty() && row_cwd == cwd {
                    scope_mask |= SCOPE_DIRECTORY;
                    bump_scoped_stat(&mut scoped.directory, cmd, timestamp);
                }
                if let Some(root) = git_root
                    && row_git_root == Some(root)
                {
                    scope_mask |= SCOPE_GIT_REPO;
                    bump_scoped_stat(&mut scoped.git_repo, cmd, timestamp);
                }
                if !host.is_empty() && row_host == host {
                    scope_mask |= SCOPE_HOST;
                    bump_scoped_stat(&mut scoped.host, cmd, timestamp);
                }

                let exec = PickerExecution {
                    timestamp,
                    duration_ms,
                    exit_code,
                    cwd_id,
                    scope_mask,
                };
                if let Some(list) = executions.get_mut(cmd) {
                    list.push(exec);
                } else {
                    executions.insert(cmd.to_string(), vec![exec]);
                }
            }
        }

        tx.commit()?;
        Ok(PickerHistorySnapshot {
            scoped,
            cwd_pool,
            executions,
        })
    }

    /// Aggregate `(count, last_seen)` and pass/fail outcomes per command for the current git
    /// repository and working directory in a single WAL read snapshot for the prompt-boundary
    /// ghost-suggestion cache.
    pub fn load_suggest_scope_stats(
        &mut self,
        cwd: &str,
        git_root: Option<&str>,
    ) -> Result<SuggestScopeMaps, DbError> {
        let tx = self.conn.transaction()?;
        let (git_repo, git_repo_outcomes) = match git_root.filter(|s| !s.is_empty()) {
            Some(root) => query_scoped_stats_with_outcomes(
                &tx,
                "SELECT expanded_cmd,
                        COUNT(*),
                        MAX(timestamp),
                        SUM(CASE WHEN exit_code = 0 THEN 1 ELSE 0 END),
                        SUM(CASE WHEN exit_code BETWEEN 1 AND 127 THEN 1 ELSE 0 END)
                 FROM history_events
                 WHERE git_root = ?1
                 GROUP BY expanded_cmd",
                root,
            )?,
            None => (HashMap::new(), HashMap::new()),
        };
        let (directory, directory_outcomes) = if cwd.is_empty() {
            (HashMap::new(), HashMap::new())
        } else {
            query_scoped_stats_with_outcomes(
                &tx,
                "SELECT expanded_cmd,
                        COUNT(*),
                        MAX(timestamp),
                        SUM(CASE WHEN exit_code = 0 THEN 1 ELSE 0 END),
                        SUM(CASE WHEN exit_code BETWEEN 1 AND 127 THEN 1 ELSE 0 END)
                 FROM history_events
                 WHERE cwd = ?1
                 GROUP BY expanded_cmd",
                cwd,
            )?
        };
        tx.commit()?;
        Ok(SuggestScopeMaps {
            git_repo,
            directory,
            git_repo_outcomes,
            directory_outcomes,
        })
    }

    /// Load recent local (current git repo or cwd) and global human session command transitions
    /// in a single WAL read snapshot for prompt-boundary next-command prediction.
    pub fn load_transition_samples(
        &mut self,
        cwd: &str,
        git_root: Option<&str>,
    ) -> Result<TransitionSamples, DbError> {
        let tx = self.conn.transaction()?;
        let local = if let Some(root) = git_root.filter(|s| !s.is_empty()) {
            query_local_transitions(
                &tx,
                "WITH recent_local AS (
                     SELECT id, session_id, timestamp, exit_code, cwd, git_root, expanded_cmd
                     FROM history_events
                     WHERE git_root = ?1
                       AND session_id != ''
                       AND actor = 'human'
                     ORDER BY timestamp DESC, id DESC
                     LIMIT ?2
                 )
                 SELECT
                     p.expanded_cmd,
                     p.exit_code,
                     p.timestamp,
                     p.duration_ms,
                     n.expanded_cmd,
                     n.timestamp,
                     n.cwd,
                     n.git_root,
                     n.exit_code
                 FROM recent_local n
                 JOIN history_events p
                   ON p.id = (
                       SELECT MAX(prev.id)
                       FROM history_events prev
                       WHERE prev.session_id = n.session_id
                         AND prev.id < n.id
                   )
                 WHERE p.actor = 'human'",
                root,
                LOCAL_TRANSITION_LIMIT,
            )?
        } else if !cwd.is_empty() {
            query_local_transitions(
                &tx,
                "WITH recent_local AS (
                     SELECT id, session_id, timestamp, exit_code, cwd, git_root, expanded_cmd
                     FROM history_events
                     WHERE cwd = ?1
                       AND session_id != ''
                       AND actor = 'human'
                     ORDER BY timestamp DESC, id DESC
                     LIMIT ?2
                 )
                 SELECT
                     p.expanded_cmd,
                     p.exit_code,
                     p.timestamp,
                     p.duration_ms,
                     n.expanded_cmd,
                     n.timestamp,
                     n.cwd,
                     n.git_root,
                     n.exit_code
                 FROM recent_local n
                 JOIN history_events p
                   ON p.id = (
                       SELECT MAX(prev.id)
                       FROM history_events prev
                       WHERE prev.session_id = n.session_id
                         AND prev.id < n.id
                   )
                 WHERE p.actor = 'human'",
                cwd,
                LOCAL_TRANSITION_LIMIT,
            )?
        } else {
            Vec::new()
        };

        let global = query_global_transitions(&tx, GLOBAL_TRANSITION_LIMIT)?;
        tx.commit()?;
        Ok(TransitionSamples { local, global })
    }
}

fn map_transition_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TransitionSample> {
    let prev_ts: i64 = row.get(2)?;
    let prev_dur: Option<i64> = row.get(3)?;
    let next_ts: i64 = row.get(5)?;
    Ok(TransitionSample {
        prev_cmd: row.get(0)?,
        prev_exit_code: row.get(1)?,
        prev_timestamp: u64::try_from(prev_ts).unwrap_or(0),
        prev_duration_ms: prev_dur.map(|d| u64::try_from(d).unwrap_or(0)),
        next_cmd: row.get(4)?,
        next_exit_code: row.get(8)?,
        next_timestamp: u64::try_from(next_ts).unwrap_or(0),
        next_cwd: row.get(6)?,
        next_git_root: row.get(7)?,
    })
}

fn query_local_transitions(
    conn: &Connection,
    sql: &str,
    scope_val: &str,
    limit: i64,
) -> Result<Vec<TransitionSample>, DbError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![scope_val, limit], map_transition_row)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn query_global_transitions(
    conn: &Connection,
    limit: i64,
) -> Result<Vec<TransitionSample>, DbError> {
    let mut stmt = conn.prepare(
        "WITH recent_global AS (
             SELECT id, session_id, actor, timestamp, duration_ms, exit_code, cwd, git_root, expanded_cmd
             FROM history_events
             WHERE session_id != ''
             ORDER BY timestamp DESC, id DESC
             LIMIT ?1
         ),
         paired AS (
             SELECT
                 LAG(expanded_cmd) OVER (PARTITION BY session_id ORDER BY id ASC) AS prev_cmd,
                 LAG(exit_code) OVER (PARTITION BY session_id ORDER BY id ASC) AS prev_exit_code,
                 LAG(timestamp) OVER (PARTITION BY session_id ORDER BY id ASC) AS prev_timestamp,
                 LAG(duration_ms) OVER (PARTITION BY session_id ORDER BY id ASC) AS prev_duration_ms,
                 LAG(actor) OVER (PARTITION BY session_id ORDER BY id ASC) AS prev_actor,
                 actor AS next_actor,
                 expanded_cmd AS next_cmd,
                 exit_code AS next_exit_code,
                 timestamp AS next_timestamp,
                 cwd AS next_cwd,
                 git_root AS next_git_root
             FROM recent_global
         )
         SELECT
             prev_cmd,
             prev_exit_code,
             prev_timestamp,
             prev_duration_ms,
             next_cmd,
             next_timestamp,
             next_cwd,
             next_git_root,
             next_exit_code
         FROM paired
         WHERE prev_cmd IS NOT NULL
           AND prev_actor = 'human'
           AND next_actor = 'human'",
    )?;
    let rows = stmt.query_map([limit], map_transition_row)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn intern_cwd(
    row_cwd: &str,
    cwd_pool: &mut Vec<String>,
    cwd_ids: &mut HashMap<String, u32>,
) -> Option<u32> {
    if row_cwd.is_empty() {
        return None;
    }
    if let Some(&id) = cwd_ids.get(row_cwd) {
        return Some(id);
    }
    let id = u32::try_from(cwd_pool.len()).ok()?;
    let owned = row_cwd.to_string();
    cwd_pool.push(owned.clone());
    cwd_ids.insert(owned, id);
    Some(id)
}

fn bump_scoped_stat(map: &mut HashMap<String, StatEntry>, cmd: &str, timestamp: u64) {
    if let Some(entry) = map.get_mut(cmd) {
        entry.count = entry.count.saturating_add(1);
        entry.last_seen = entry.last_seen.max(timestamp);
    } else {
        map.insert(
            cmd.to_string(),
            StatEntry {
                count: 1,
                last_seen: timestamp,
            },
        );
    }
}

type ScopedStatsWithOutcomes = (
    HashMap<String, StatEntry>,
    HashMap<String, crate::stats::OutcomeStats>,
);

fn query_scoped_stats_with_outcomes(
    conn: &Connection,
    sql: &str,
    param: &str,
) -> Result<ScopedStatsWithOutcomes, DbError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([param], |row| {
        let cmd: String = row.get(0)?;
        let count: i64 = row.get(1)?;
        let last_seen: i64 = row.get(2)?;
        let successes: i64 = row.get(3)?;
        let failures: i64 = row.get(4)?;
        let total = u64::try_from(count).unwrap_or(0);
        Ok((
            cmd,
            StatEntry {
                count: total,
                last_seen: u64::try_from(last_seen).unwrap_or(0),
            },
            crate::stats::OutcomeStats {
                total,
                successes: u64::try_from(successes).unwrap_or(0),
                failures: u64::try_from(failures).unwrap_or(0),
            },
        ))
    })?;
    let mut stats = HashMap::new();
    let mut outcomes = HashMap::new();
    for item in rows {
        let (cmd, entry, outcome) = item?;
        if !cmd.is_empty() && entry.count > 0 {
            outcomes.insert(cmd.clone(), outcome);
            stats.insert(cmd, entry);
        }
    }
    Ok((stats, outcomes))
}

fn query_scoped_stats(
    conn: &Connection,
    sql: &str,
    param: &str,
) -> Result<HashMap<String, StatEntry>, DbError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([param], |row| {
        let cmd: String = row.get(0)?;
        let count: i64 = row.get(1)?;
        let last_seen: i64 = row.get(2)?;
        Ok((
            cmd,
            StatEntry {
                count: u64::try_from(count).unwrap_or(0),
                last_seen: u64::try_from(last_seen).unwrap_or(0),
            },
        ))
    })?;
    let mut out = HashMap::new();
    for item in rows {
        let (cmd, entry) = item?;
        if !cmd.is_empty() && entry.count > 0 {
            out.insert(cmd, entry);
        }
    }
    Ok(out)
}

struct CommandRow {
    id: i64,
    expanded_cmd: String,
    raw_cmd: Option<String>,
}

fn merge_expanded_command_in_tx(
    tx: &Transaction<'_>,
    old_id: i64,
    old_cmd: &str,
    target_cmd: &str,
    new_raw: Option<&str>,
) -> Result<(), DbError> {
    tx.execute(
        "UPDATE history_events
         SET raw_cmd = COALESCE(raw_cmd, expanded_cmd), expanded_cmd = ?1
         WHERE expanded_cmd = ?2",
        params![target_cmd, old_cmd],
    )?;

    let target_existing: Option<(i64, i64, i32, i64, String, Option<String>)> = tx
        .query_row(
            "SELECT id, last_timestamp, last_exit_code, count, last_scope, raw_cmd
             FROM commands WHERE expanded_cmd = ?1",
            [target_cmd],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;

    if let Some((target_id, t_ts, t_exit, t_cnt, t_scope, t_raw)) = target_existing {
        let Some((o_ts, o_exit, o_cnt, o_scope)): Option<(i64, i32, i64, String)> = tx
            .query_row(
                "SELECT last_timestamp, last_exit_code, count, last_scope FROM commands WHERE id = ?1",
                [old_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
        else {
            return Ok(());
        };
        let (merged_ts, merged_exit, merged_scope) = if o_ts >= t_ts {
            (
                o_ts,
                o_exit,
                if o_scope.is_empty() { t_scope } else { o_scope },
            )
        } else {
            (t_ts, t_exit, t_scope)
        };
        let merged_raw = t_raw.or_else(|| new_raw.map(str::to_string));
        tx.execute(
            "UPDATE commands
             SET count = ?1, last_timestamp = ?2, last_exit_code = ?3, last_scope = ?4, raw_cmd = ?5
             WHERE id = ?6",
            params![
                t_cnt.saturating_add(o_cnt),
                merged_ts,
                merged_exit,
                merged_scope,
                merged_raw,
                target_id,
            ],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO command_scopes (command_id, scope)
             SELECT ?1, scope FROM command_scopes WHERE command_id = ?2",
            params![target_id, old_id],
        )?;
        tx.execute("DELETE FROM commands WHERE id = ?1", [old_id])?;
    } else {
        tx.execute(
            "UPDATE commands SET expanded_cmd = ?1, raw_cmd = ?2 WHERE id = ?3",
            params![target_cmd, new_raw, old_id],
        )?;
    }
    Ok(())
}

fn load_command_rows(conn: &Connection) -> Result<Vec<CommandRow>, DbError> {
    let mut stmt = conn.prepare("SELECT id, expanded_cmd, raw_cmd FROM commands")?;
    let rows = stmt.query_map([], |row| {
        Ok(CommandRow {
            id: row.get(0)?,
            expanded_cmd: row.get(1)?,
            raw_cmd: row.get(2)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn query_event_count(conn: &Connection) -> Result<usize, DbError> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM history_events", [], |r| r.get(0))?;
    Ok(usize::try_from(count).unwrap_or(0))
}

fn load_history_store(conn: &Connection) -> Result<HistoryStore, DbError> {
    let mut scope_map: HashMap<i64, HashSet<String>> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT command_id, scope FROM command_scopes")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        for r in rows {
            let (cmd_id, scope) = r?;
            if !scope.is_empty() {
                scope_map.entry(cmd_id).or_default().insert(scope);
            }
        }
    }

    let mut stmt = conn.prepare(
        "SELECT id, expanded_cmd, raw_cmd, last_timestamp, last_exit_code, count, last_scope
         FROM commands
         ORDER BY last_timestamp ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let id: i64 = row.get(0)?;
        let cmd: String = row.get(1)?;
        let raw_cmd: Option<String> = row.get(2)?;
        let ts: i64 = row.get(3)?;
        let exit_code: i32 = row.get(4)?;
        let count: i64 = row.get(5)?;
        let last_scope: String = row.get(6)?;
        Ok((id, cmd, raw_cmd, ts, exit_code, count, last_scope))
    })?;

    let mut entries = Vec::new();
    for r in rows {
        let (id, cmd, raw_cmd, ts, exit_code, count, last_scope) = r?;
        let mut scopes = scope_map.remove(&id).unwrap_or_default();
        if !last_scope.is_empty() {
            scopes.insert(last_scope.clone());
        }
        entries.push(HistoryEntry {
            raw_cmd: raw_cmd.filter(|r| !r.is_empty() && r != &cmd),
            cmd,
            timestamp: u64::try_from(ts).unwrap_or(0),
            exit_code,
            count: u64::try_from(count).unwrap_or(1).max(1),
            last_scope,
            scopes,
        });
    }
    Ok(HistoryStore::from_entries(entries))
}

fn load_stats_store(conn: &Connection) -> Result<StatsStore, DbError> {
    let mut store = StatsStore::new();
    let mut stmt = conn.prepare("SELECT kind, key, scope, count, last_seen FROM frecency_stats")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
        ))
    })?;
    for r in rows {
        let (kind, key, scope, count, last_seen) = r?;
        store.insert_loaded(
            &kind,
            &key,
            &scope,
            StatEntry {
                count: u64::try_from(count).unwrap_or(0),
                last_seen: u64::try_from(last_seen).unwrap_or(0),
            },
        );
    }

    let mut outcome_stmt = conn.prepare(
        "SELECT expanded_cmd,
                COUNT(*),
                SUM(CASE WHEN exit_code = 0 THEN 1 ELSE 0 END),
                SUM(CASE WHEN exit_code BETWEEN 1 AND 127 THEN 1 ELSE 0 END)
         FROM history_events
         GROUP BY expanded_cmd",
    )?;
    let outcome_rows = outcome_stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    for r in outcome_rows {
        let (cmd, total, successes, failures) = r?;
        store.insert_loaded_outcome(
            &cmd,
            crate::stats::OutcomeStats {
                total: u64::try_from(total).unwrap_or(0),
                successes: u64::try_from(successes).unwrap_or(0),
                failures: u64::try_from(failures).unwrap_or(0),
            },
        );
    }

    Ok(store)
}

pub(super) fn upsert_command_in_tx(
    tx: &Transaction<'_>,
    expanded_cmd: &str,
    raw_cmd: Option<&str>,
    timestamp: u64,
    exit_code: Option<i32>,
    delta_count: u64,
    scope: &str,
) -> Result<i64, DbError> {
    let ts_i64 = i64::try_from(timestamp).unwrap_or(i64::MAX);
    let cnt_i64 = i64::try_from(delta_count.max(1)).unwrap_or(i64::MAX);
    let clean_raw = raw_cmd.filter(|r| !r.is_empty() && *r != expanded_cmd);
    let exit_val = exit_code.unwrap_or(0);

    tx.execute(
        "INSERT INTO commands (expanded_cmd, raw_cmd, last_timestamp, last_exit_code, count, last_scope)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(expanded_cmd) DO UPDATE SET
             count = commands.count + excluded.count,
             raw_cmd = COALESCE(excluded.raw_cmd, commands.raw_cmd),
             last_exit_code = CASE
                 WHEN excluded.last_timestamp >= commands.last_timestamp AND ?7 THEN excluded.last_exit_code
                 ELSE commands.last_exit_code
             END,
             last_scope = CASE
                 WHEN excluded.last_timestamp >= commands.last_timestamp AND excluded.last_scope != '' THEN excluded.last_scope
                 ELSE commands.last_scope
             END,
             last_timestamp = MAX(commands.last_timestamp, excluded.last_timestamp)",
        params![
            expanded_cmd,
            clean_raw,
            ts_i64,
            exit_val,
            cnt_i64,
            scope,
            exit_code.is_some(),
        ],
    )?;

    let id: i64 = tx.query_row(
        "SELECT id FROM commands WHERE expanded_cmd = ?1",
        [expanded_cmd],
        |row| row.get(0),
    )?;
    Ok(id)
}

fn insert_command_scope_bounded(
    tx: &Transaction<'_>,
    command_id: i64,
    scope: &str,
) -> Result<(), DbError> {
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM command_scopes WHERE command_id = ?1",
        [command_id],
        |row| row.get(0),
    )?;
    if usize::try_from(count).unwrap_or(0) < MAX_SCOPES_PER_ENTRY {
        tx.execute(
            "INSERT OR IGNORE INTO command_scopes (command_id, scope) VALUES (?1, ?2)",
            params![command_id, scope],
        )?;
    }
    Ok(())
}

pub(super) fn upsert_frecency_key_in_tx(
    tx: &Transaction<'_>,
    kind: &str,
    key: &str,
    scope: &str,
    delta_count: u64,
    last_seen: u64,
) -> Result<(), DbError> {
    if key.is_empty() || delta_count == 0 {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO frecency_stats (kind, key, scope, count, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(kind, key, scope) DO UPDATE SET
             count = frecency_stats.count + excluded.count,
             last_seen = MAX(frecency_stats.last_seen, excluded.last_seen)",
        params![
            kind,
            key,
            scope,
            i64::try_from(delta_count).unwrap_or(i64::MAX),
            i64::try_from(last_seen).unwrap_or(i64::MAX),
        ],
    )?;
    Ok(())
}

fn record_frecency_in_tx(
    tx: &Transaction<'_>,
    raw_line: &str,
    scope: &str,
    now: u64,
) -> Result<(), DbError> {
    if raw_line.is_empty()
        || raw_line.starts_with(char::is_whitespace)
        || raw_line.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Ok(());
    }
    let trimmed = raw_line.trim_end();
    if trimmed.is_empty() {
        return Ok(());
    }

    upsert_frecency_key_in_tx(tx, "L", trimmed, "", 1, now)?;
    if !scope.is_empty() && !scope.bytes().any(|b| b < 0x20 || b == 0x7f) {
        upsert_frecency_key_in_tx(tx, "D", trimmed, scope, 1, now)?;
    }
    if let Some((cmd, sub, sub2)) = extract_cmd_and_subs(trimmed) {
        upsert_frecency_key_in_tx(tx, "C", cmd, "", 1, now)?;
        if let Some(sub_word) = sub {
            let pair = format!("{cmd} {sub_word}");
            upsert_frecency_key_in_tx(tx, "S", &pair, "", 1, now)?;
            if let Some(sub2_word) = sub2 {
                let triple = format!("{cmd} {sub_word} {sub2_word}");
                upsert_frecency_key_in_tx(tx, "S", &triple, "", 1, now)?;
            }
        }
    }
    Ok(())
}

fn prune_events_in_tx(tx: &Transaction<'_>, max_entries: usize) -> Result<(), DbError> {
    tx.execute(
        "DELETE FROM history_events
         WHERE id IN (
             SELECT id FROM history_events
             ORDER BY timestamp DESC, id DESC
             LIMIT -1 OFFSET ?1
         )",
        [i64::try_from(max_entries).unwrap_or(i64::MAX)],
    )?;
    tx.execute(
        "DELETE FROM commands
         WHERE NOT EXISTS (
             SELECT 1 FROM history_events h WHERE h.expanded_cmd = commands.expanded_cmd
         )",
        [],
    )?;
    Ok(())
}

fn prune_frecency_in_tx(tx: &Transaction<'_>) -> Result<(), DbError> {
    for (kind, limit) in [
        ("L", MAX_LINES),
        ("D", MAX_DIR_LINES),
        ("C", MAX_COMMANDS),
        ("S", MAX_SUBCOMMANDS),
    ] {
        tx.execute(
            "DELETE FROM frecency_stats
             WHERE kind = ?1
               AND (key, scope) IN (
                   SELECT key, scope FROM frecency_stats
                   WHERE kind = ?1
                   ORDER BY count DESC, last_seen DESC
                   LIMIT -1 OFFSET ?2
               )",
            params![kind, i64::try_from(limit).unwrap_or(i64::MAX)],
        )?;
    }
    Ok(())
}

fn build_fts_query(raw: &str) -> String {
    let mut terms = Vec::new();
    for tok in raw.split_whitespace() {
        let escaped = tok.replace('"', "\"\"");
        if !escaped.is_empty() {
            terms.push(format!("\"{escaped}\"*"));
        }
    }
    terms.join(" ")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn default_db_path_follows_lumos_state_dir_xdg_and_home_precedence() {
        assert_eq!(
            default_db_path(Some("/tmp/lumos"), Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/tmp/lumos/lumos.db"))
        );
        assert_eq!(
            default_db_path(None, Some("/xdg"), Some("/home/u")),
            Some(PathBuf::from("/xdg/lumos/lumos.db"))
        );
        assert_eq!(
            default_db_path(None, None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.local/state/lumos/lumos.db"))
        );
        assert_eq!(default_db_path(None, None, None), None);
    }

    #[test]
    fn resolve_actor_and_agent_defaults_to_human_and_reads_env() {
        assert_eq!(
            resolve_actor_and_agent(|_| None),
            ("human".to_string(), None)
        );
        assert_eq!(
            resolve_actor_and_agent(|k| (k == "LUMOS_AGENT").then(|| "codex".to_string())),
            ("agent".to_string(), Some("codex".to_string()))
        );
        assert_eq!(
            resolve_actor_and_agent(|k| (k == "LUMOS_ACTOR").then(|| "automation".to_string())),
            ("automation".to_string(), None)
        );
    }

    #[test]
    fn open_sets_wal_mode_user_version_and_private_0600_permissions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("state").join("lumos.db");
        let db = StateDb::open(&db_path).expect("open db");

        assert_eq!(db.schema_version().expect("user_version"), SCHEMA_VERSION);
        assert_eq!(
            db.journal_mode()
                .expect("journal_mode")
                .to_ascii_lowercase(),
            "wal"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&db_path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn records_per_execution_metadata_finalizes_duration_and_indexes_fts5() {
        let mut db = StateDb::open_in_memory().expect("in-memory db");

        let id1 = db
            .record_execution(
                &ExecutionRecord {
                    timestamp: 1_700_000_001,
                    duration_ms: None,
                    exit_code: None,
                    cwd: "/repos/lumos/src",
                    git_root: Some("/repos/lumos"),
                    scope: "/repos/lumos",
                    host: "devbox",
                    session_id: "sess-1",
                    actor: "human",
                    agent: None,
                    raw_cmd: Some("kp -n prod"),
                    expanded_cmd: "kubectl get pods -n prod",
                },
                true,
                true,
                100_000,
            )
            .expect("record 1");
        assert!(id1.is_some());

        db.finalize_execution(id1, "kubectl get pods -n prod", 1_700_000_001, 0, 42)
            .expect("finalize 1");

        let id2 = db
            .record_execution(
                &ExecutionRecord {
                    timestamp: 1_700_000_010,
                    duration_ms: None,
                    exit_code: None,
                    cwd: "/repos/lumos",
                    git_root: Some("/repos/lumos"),
                    scope: "/repos/lumos",
                    host: "devbox",
                    session_id: "sess-1",
                    actor: "agent",
                    agent: Some("claude-code"),
                    raw_cmd: Some("kubectl get pods -n prod"),
                    expanded_cmd: "kubectl get pods -n prod",
                },
                true,
                true,
                100_000,
            )
            .expect("record 2");
        db.finalize_execution(id2, "kubectl get pods -n prod", 1_700_000_010, 1, 135)
            .expect("finalize 2");

        let events = db.recent_events(10).expect("recent events");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].exit_code, Some(1));
        assert_eq!(events[0].duration_ms, Some(135));
        assert_eq!(events[0].actor, "agent");
        assert_eq!(events[0].agent.as_deref(), Some("claude-code"));
        assert_eq!(events[1].exit_code, Some(0));
        assert_eq!(events[1].duration_ms, Some(42));
        assert_eq!(events[1].cwd, "/repos/lumos/src");
        assert_eq!(events[1].git_root.as_deref(), Some("/repos/lumos"));
        assert_eq!(events[1].host, "devbox");
        assert_eq!(events[1].session_id, "sess-1");
        assert_eq!(events[1].raw_cmd.as_deref(), Some("kp -n prod"));

        let hits = db.fts_search("kubectl pods", 5).expect("fts search");
        assert_eq!(hits, vec!["kubectl get pods -n prod".to_string()]);
        db.verify_fts_integrity().expect("fts integrity");

        assert!(
            db.delete_command("kubectl get pods -n prod")
                .expect("delete")
        );
        assert_eq!(db.event_count().expect("event count"), 0);
        assert_eq!(
            db.fts_search("kubectl", 5).expect("fts after delete"),
            Vec::<String>::new()
        );
        db.verify_fts_integrity()
            .expect("fts integrity after delete");
    }

    #[test]
    fn multi_pane_sync_uses_data_version_and_updates_hot_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("lumos.db");

        let mut pane1 = StateDb::open(&db_path).expect("pane1");
        let mut pane2 = StateDb::open(&db_path).expect("pane2");
        let (mut hist2, mut stats2) = pane2.load_hot_cache().expect("load pane2");
        assert!(
            !pane2
                .sync_if_changed(&mut hist2, &mut stats2)
                .expect("idle sync")
        );

        let id = pane1
            .record_execution(
                &ExecutionRecord {
                    timestamp: 2000,
                    duration_ms: None,
                    exit_code: None,
                    cwd: "/repo/a",
                    git_root: Some("/repo/a"),
                    scope: "/repo/a",
                    host: "h1",
                    session_id: "s1",
                    actor: "human",
                    agent: None,
                    raw_cmd: Some("gs"),
                    expanded_cmd: "git status",
                },
                true,
                true,
                100_000,
            )
            .expect("record pane1");
        pane1
            .finalize_execution(id, "git status", 2000, 0, 18)
            .expect("finalize pane1");

        assert!(
            pane2
                .sync_if_changed(&mut hist2, &mut stats2)
                .expect("sync after pane1 write")
        );
        assert!(
            !pane2
                .sync_if_changed(&mut hist2, &mut stats2)
                .expect("no-op second sync")
        );
        let entry = hist2.get("git status").expect("git status in hot cache");
        assert_eq!(entry.raw_cmd.as_deref(), Some("gs"));
        assert!(entry.scopes.contains("/repo/a"));
        assert!(stats2.line_score("git status", 2005).is_some());
        assert!(
            stats2
                .dir_line_score("/repo/a", "git status", 2005)
                .is_some()
        );

        assert!(pane1.delete_command("git status").expect("delete pane1"));
        assert!(
            pane2
                .sync_if_changed(&mut hist2, &mut stats2)
                .expect("sync after delete")
        );
        assert!(hist2.get("git status").is_none());
        assert!(stats2.line_score("git status", 2010).is_none());
    }

    #[test]
    fn prunes_oldest_execution_events_and_orphaned_commands_at_max_entries() {
        let mut db = StateDb::open_in_memory().expect("in-memory db");
        for i in 1..=7u64 {
            let cmd = format!("echo cmd_{i}");
            let _ = db
                .record_execution(
                    &ExecutionRecord {
                        timestamp: 1000 + i,
                        duration_ms: Some(5),
                        exit_code: Some(0),
                        cwd: "/tmp",
                        git_root: None,
                        scope: "/tmp",
                        host: "h",
                        session_id: "s",
                        actor: "human",
                        agent: None,
                        raw_cmd: Some(&cmd),
                        expanded_cmd: &cmd,
                    },
                    true,
                    true,
                    4,
                )
                .expect("record");
        }
        assert_eq!(db.event_count().expect("count"), 4);
        let (hist, _) = db.load_hot_cache().expect("hot cache");
        assert_eq!(hist.len(), 4);
        assert!(hist.get("echo cmd_1").is_none());
        assert!(hist.get("echo cmd_4").is_some());
        assert!(hist.get("echo cmd_7").is_some());
        db.verify_fts_integrity()
            .expect("fts integrity after prune");
    }

    #[test]
    fn auto_migrates_legacy_tsvs_and_bash_history_once_without_modifying_tsvs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hist_tsv = dir.path().join("history.tsv");
        let stats_tsv = dir.path().join("stats.tsv");
        let bash_hist = dir.path().join(".bash_history");
        let db_path = dir.path().join("lumos.db");

        let hist_tsv_raw = "# lumos history v1 gen=0000000000000001\n\
            S\t200\t0\t5\t/repo/a\tgs\tgit status\n\
            A\t210\t2\t/repo/b\t\tcargo test\n";
        let stats_tsv_raw = "# lumos stats v1\n\
            C\t5\t200\tgit\n\
            S\t5\t200\tgit status\n\
            L\t5\t200\tgit status\n\
            D\t5\t200\t/repo/a\tgit status\n";
        let bash_hist_raw = "#100\n\
            gs\n\
            #250\n\
            kubectl get nodes\n";

        fs::write(&hist_tsv, hist_tsv_raw).expect("write history.tsv");
        fs::write(&stats_tsv, stats_tsv_raw).expect("write stats.tsv");
        fs::write(&bash_hist, bash_hist_raw).expect("write .bash_history");

        let cfg = LumosConfig::default();
        let aliases = HashMap::from([("gs".to_string(), "git status".to_string())]);
        let sources = MigrationSources {
            legacy_history_tsv: Some(&hist_tsv),
            legacy_stats_tsv: Some(&stats_tsv),
            bash_history_file: Some(&bash_hist),
            mem_history: &[],
            aliases: &aliases,
            cfg: &cfg,
            histcontrol: "",
            histignore: "",
            now: 300,
        };

        let mut db = StateDb::open(&db_path).expect("open db");
        assert!(
            db.migrate_legacy_if_needed(&sources)
                .expect("first migrate")
        );
        assert!(
            !db.migrate_legacy_if_needed(&sources)
                .expect("second migrate is no-op")
        );

        assert_eq!(
            fs::read_to_string(&hist_tsv).expect("read hist"),
            hist_tsv_raw
        );
        assert_eq!(
            fs::read_to_string(&stats_tsv).expect("read stats"),
            stats_tsv_raw
        );

        let (hist, stats) = db.load_hot_cache().expect("hot cache");
        let gs = hist.get("git status").expect("git status migrated");
        assert_eq!(gs.count, 5);
        assert_eq!(gs.timestamp, 200);
        assert_eq!(gs.raw_cmd.as_deref(), Some("gs"));
        assert!(gs.scopes.contains("/repo/a"));

        let ct = hist.get("cargo test").expect("cargo test migrated");
        assert_eq!(ct.exit_code, 2);
        assert!(hist.get("kubectl get nodes").is_some());

        let events = db.recent_events(20).expect("events");
        assert!(
            events
                .iter()
                .any(|e| e.expanded_cmd == "git status" && e.timestamp == 100)
        );
        assert!(
            events
                .iter()
                .any(|e| e.expanded_cmd == "git status" && e.timestamp == 200)
        );

        assert!(stats.dir_line_score("/repo/a", "git status", 300).is_some());
        assert!(stats.has_subcommand("git", "status"));
        db.verify_fts_integrity()
            .expect("fts integrity after migrate");
    }

    #[test]
    fn expand_all_merges_colliding_commands_updates_events_and_skips_secrets() {
        let mut db = StateDb::open_in_memory().expect("in-memory db");
        let _ = db
            .record_execution(
                &ExecutionRecord {
                    timestamp: 200,
                    duration_ms: Some(10),
                    exit_code: Some(0),
                    cwd: "/repo/x",
                    git_root: Some("/repo/x"),
                    scope: "/repo/x",
                    host: "h",
                    session_id: "s",
                    actor: "human",
                    agent: None,
                    raw_cmd: Some("gs"),
                    expanded_cmd: "gs",
                },
                true,
                false,
                100_000,
            )
            .expect("record gs");
        let _ = db
            .record_execution(
                &ExecutionRecord {
                    timestamp: 250,
                    duration_ms: Some(12),
                    exit_code: Some(0),
                    cwd: "/repo/y",
                    git_root: Some("/repo/y"),
                    scope: "/repo/y",
                    host: "h",
                    session_id: "s",
                    actor: "human",
                    agent: None,
                    raw_cmd: Some("git status"),
                    expanded_cmd: "git status",
                },
                true,
                false,
                100_000,
            )
            .expect("record git status");
        let _ = db
            .record_execution(
                &ExecutionRecord {
                    timestamp: 260,
                    duration_ms: Some(1),
                    exit_code: Some(0),
                    cwd: "/tmp",
                    git_root: None,
                    scope: "/tmp",
                    host: "h",
                    session_id: "s",
                    actor: "human",
                    agent: None,
                    raw_cmd: Some("auth"),
                    expanded_cmd: "auth",
                },
                true,
                false,
                100_000,
            )
            .expect("record auth");

        let cfg = LumosConfig::default();
        let aliases = HashMap::from([
            ("gs".to_string(), "git status".to_string()),
            (
                "auth".to_string(),
                "curl -H 'Authorization: Bearer secret123456' https://api.example.com".to_string(),
            ),
        ]);

        let expanded = db.expand_all(&aliases, &cfg).expect("expand_all");
        assert_eq!(expanded, 1);

        let (hist, _) = db.load_hot_cache().expect("hot cache");
        assert!(hist.get("gs").is_none());
        let gs = hist.get("git status").expect("merged git status");
        assert_eq!(gs.count, 2);
        assert_eq!(gs.timestamp, 250);
        assert_eq!(gs.raw_cmd.as_deref(), Some("gs"));
        assert!(gs.scopes.contains("/repo/x"));
        assert!(gs.scopes.contains("/repo/y"));
        assert!(hist.get("auth").is_some());
        db.verify_fts_integrity()
            .expect("fts integrity after expand");
    }

    #[test]
    fn re_enabling_history_after_stats_only_start_still_migrates_legacy_history() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hist_tsv = dir.path().join("history.tsv");
        let stats_tsv = dir.path().join("stats.tsv");
        let db_path = dir.path().join("lumos.db");

        fs::write(
            &hist_tsv,
            "# lumos history v1 gen=0000000000000001\nS\t200\t0\t2\t/repo\t\techo later_migrated\n",
        )
        .expect("write history.tsv");
        fs::write(&stats_tsv, "# lumos stats v1\nC\t2\t200\techo\n").expect("write stats.tsv");

        let aliases = HashMap::new();
        let mut cfg = LumosConfig::default();
        cfg.history.enabled = false;
        cfg.features.frecency = true;

        let mut db = StateDb::open(&db_path).expect("open db");
        assert!(
            db.migrate_legacy_if_needed(&MigrationSources {
                legacy_history_tsv: Some(&hist_tsv),
                legacy_stats_tsv: Some(&stats_tsv),
                bash_history_file: None,
                mem_history: &[],
                aliases: &aliases,
                cfg: &cfg,
                histcontrol: "",
                histignore: "",
                now: 300,
            })
            .expect("stats-only migrate")
        );
        let (hist_before, stats_before) = db.load_hot_cache().expect("load before");
        assert!(hist_before.is_empty());
        assert!(stats_before.command_score("echo", 300).is_some());

        cfg.history.enabled = true;
        assert!(
            db.migrate_legacy_if_needed(&MigrationSources {
                legacy_history_tsv: Some(&hist_tsv),
                legacy_stats_tsv: Some(&stats_tsv),
                bash_history_file: None,
                mem_history: &[],
                aliases: &aliases,
                cfg: &cfg,
                histcontrol: "",
                histignore: "",
                now: 310,
            })
            .expect("history migrate after re-enable")
        );
        let (hist_after, _) = db.load_hot_cache().expect("load after");
        assert!(hist_after.get("echo later_migrated").is_some());
    }

    #[test]
    fn migrates_v1_database_to_v2_and_creates_host_index() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("lumos.db");

        {
            let conn = Connection::open(&db_path).expect("raw open");
            conn.execute_batch(
                "CREATE TABLE history_events (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    timestamp INTEGER NOT NULL,
                    duration_ms INTEGER,
                    exit_code INTEGER,
                    cwd TEXT NOT NULL DEFAULT '',
                    git_root TEXT,
                    host TEXT NOT NULL DEFAULT '',
                    session_id TEXT NOT NULL DEFAULT '',
                    actor TEXT NOT NULL DEFAULT 'human',
                    agent TEXT,
                    raw_cmd TEXT,
                    expanded_cmd TEXT NOT NULL
                );
                PRAGMA user_version = 1;",
            )
            .expect("seed v1");
        }

        let db = StateDb::open(&db_path).expect("upgrade to latest");
        assert_eq!(db.schema_version().expect("schema_version"), SCHEMA_VERSION);
        let has_host_idx: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_history_events_host'",
                [],
                |r| r.get(0),
            )
            .expect("query sqlite_master");
        assert_eq!(has_host_idx, 1);
        let has_seq_idx: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_history_events_session_seq'",
                [],
                |r| r.get(0),
            )
            .expect("query sqlite_master");
        assert_eq!(has_seq_idx, 1);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn loads_scoped_command_stats_across_session_cwd_git_root_and_host() {
        let mut db = StateDb::open_in_memory().expect("in-memory db");
        let records = [
            // Current session, subdir of repo, host-a
            (
                "s1",
                "/repos/app/sub",
                Some("/repos/app"),
                "host-a",
                1000,
                "cargo test",
            ),
            (
                "s1",
                "/repos/app/sub",
                Some("/repos/app"),
                "host-a",
                1050,
                "cargo test",
            ),
            // Other session, repo root (different cwd, same git_root), host-a
            (
                "s2",
                "/repos/app",
                Some("/repos/app"),
                "host-a",
                1100,
                "git status",
            ),
            // Same command also run on another host and outside repo at a later time
            ("s2", "/tmp/other", None, "host-b", 2000, "cargo test"),
            // Command only run on host-b
            ("s2", "/tmp/other", None, "host-b", 1200, "echo remote"),
        ];
        for (sess, cwd, git_root, host, ts, cmd) in records {
            let scope = git_root.unwrap_or(cwd);
            let _ = db
                .record_execution(
                    &ExecutionRecord {
                        timestamp: ts,
                        duration_ms: Some(10),
                        exit_code: Some(0),
                        cwd,
                        git_root,
                        scope,
                        host,
                        session_id: sess,
                        actor: "human",
                        agent: None,
                        raw_cmd: Some(cmd),
                        expanded_cmd: cmd,
                    },
                    true,
                    false,
                    100_000,
                )
                .expect("record");
        }

        let scoped = db
            .load_scoped_command_stats("s1", "/repos/app/sub", Some("/repos/app"), "host-a")
            .expect("scoped stats");

        assert_eq!(
            scoped.session.get("cargo test"),
            Some(&StatEntry {
                count: 2,
                last_seen: 1050
            })
        );
        assert!(!scoped.session.contains_key("git status"));

        assert_eq!(
            scoped.directory.get("cargo test"),
            Some(&StatEntry {
                count: 2,
                last_seen: 1050
            })
        );
        assert!(!scoped.directory.contains_key("git status"));

        assert_eq!(
            scoped.git_repo.get("cargo test"),
            Some(&StatEntry {
                count: 2,
                last_seen: 1050
            })
        );
        assert_eq!(
            scoped.git_repo.get("git status"),
            Some(&StatEntry {
                count: 1,
                last_seen: 1100
            })
        );
        assert!(!scoped.git_repo.contains_key("echo remote"));

        assert_eq!(
            scoped.host.get("cargo test"),
            Some(&StatEntry {
                count: 2,
                last_seen: 1050
            })
        );
        assert_eq!(
            scoped.host.get("git status"),
            Some(&StatEntry {
                count: 1,
                last_seen: 1100
            })
        );
        assert!(!scoped.host.contains_key("echo remote"));

        let no_repo = db
            .load_scoped_command_stats("s2", "/tmp/other", None, "host-b")
            .expect("no-repo stats");
        assert!(no_repo.git_repo.is_empty());
        assert_eq!(
            no_repo.directory.get("echo remote"),
            Some(&StatEntry {
                count: 1,
                last_seen: 1200
            })
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn loads_picker_history_snapshot_with_interned_cwds_executions_and_scoped_stats() {
        let mut db = StateDb::open_in_memory().expect("open mem db");
        let id1 = db
            .record_execution(
                &ExecutionRecord {
                    timestamp: 1000,
                    duration_ms: Some(250),
                    exit_code: Some(0),
                    cwd: "/repos/app/sub",
                    git_root: Some("/repos/app"),
                    scope: "/repos/app",
                    host: "host-a",
                    session_id: "s1",
                    actor: "human",
                    agent: None,
                    raw_cmd: Some("cargo test"),
                    expanded_cmd: "cargo test",
                },
                true,
                false,
                100_000,
            )
            .expect("record 1");
        assert!(id1.is_some());
        db.record_execution(
            &ExecutionRecord {
                timestamp: 1500,
                duration_ms: Some(6200),
                exit_code: Some(101),
                cwd: "/repos/app/sub",
                git_root: Some("/repos/app"),
                scope: "/repos/app",
                host: "host-a",
                session_id: "s2",
                actor: "human",
                agent: None,
                raw_cmd: Some("cargo test"),
                expanded_cmd: "cargo test",
            },
            true,
            false,
            100_000,
        )
        .expect("record 2");
        db.record_execution(
            &ExecutionRecord {
                timestamp: 1200,
                duration_ms: None,
                exit_code: None,
                cwd: "",
                git_root: None,
                scope: "",
                host: "host-b",
                session_id: "s3",
                actor: "human",
                agent: None,
                raw_cmd: Some("git status"),
                expanded_cmd: "git status",
            },
            true,
            false,
            100_000,
        )
        .expect("record 3");

        let snap = db
            .load_picker_history_snapshot("s1", "/repos/app/sub", Some("/repos/app"), "host-a")
            .expect("picker snapshot");

        // CWD pool deduplicates identical directories and omits empty cwd.
        assert_eq!(snap.cwd_pool, vec!["/repos/app/sub".to_string()]);

        // Executions are ordered newest-first per command with accurate scope masks and metadata.
        let cargo_runs = snap.executions.get("cargo test").expect("cargo runs");
        assert_eq!(cargo_runs.len(), 2);
        assert_eq!(cargo_runs[0].timestamp, 1500);
        assert_eq!(cargo_runs[0].duration_ms, Some(6200));
        assert_eq!(cargo_runs[0].exit_code, Some(101));
        assert_eq!(cargo_runs[0].cwd_id, Some(0));
        assert_eq!(
            cargo_runs[0].scope_mask,
            crate::picker::SCOPE_DIRECTORY
                | crate::picker::SCOPE_GIT_REPO
                | crate::picker::SCOPE_HOST
        );

        assert_eq!(cargo_runs[1].timestamp, 1000);
        assert_eq!(cargo_runs[1].duration_ms, Some(250));
        assert_eq!(cargo_runs[1].exit_code, Some(0));
        assert_eq!(cargo_runs[1].cwd_id, Some(0));
        assert_eq!(
            cargo_runs[1].scope_mask,
            crate::picker::SCOPE_SESSION
                | crate::picker::SCOPE_DIRECTORY
                | crate::picker::SCOPE_GIT_REPO
                | crate::picker::SCOPE_HOST
        );

        let git_runs = snap.executions.get("git status").expect("git runs");
        assert_eq!(git_runs.len(), 1);
        assert_eq!(git_runs[0].cwd_id, None);
        assert_eq!(git_runs[0].exit_code, None);
        assert_eq!(git_runs[0].duration_ms, None);
        assert_eq!(git_runs[0].scope_mask, 0);

        // Scoped stats match load_scoped_command_stats in the same single pass.
        let expected_scoped = db
            .load_scoped_command_stats("s1", "/repos/app/sub", Some("/repos/app"), "host-a")
            .expect("scoped stats");
        assert_eq!(snap.scoped.session, expected_scoped.session);
        assert_eq!(snap.scoped.directory, expected_scoped.directory);
        assert_eq!(snap.scoped.git_repo, expected_scoped.git_repo);
        assert_eq!(snap.scoped.host, expected_scoped.host);
    }

    #[test]
    fn loads_suggest_scope_stats_for_git_repo_and_directory() {
        let mut db = StateDb::open_in_memory().expect("open mem db");
        let events = [
            (
                1000,
                "/repos/app/sub",
                Some("/repos/app"),
                "cargo test -p sub",
            ),
            (
                1050,
                "/repos/app/sub",
                Some("/repos/app"),
                "cargo test -p sub",
            ),
            (
                1100,
                "/repos/app",
                Some("/repos/app"),
                "cargo test --workspace",
            ),
            (1200, "/tmp/scratch", None, "cargo test -p scratch"),
        ];
        for (ts, cwd, git_root, cmd) in events {
            let scope = git_root.unwrap_or(cwd);
            db.record_execution(
                &ExecutionRecord {
                    timestamp: ts,
                    duration_ms: Some(10),
                    exit_code: Some(0),
                    cwd,
                    git_root,
                    scope,
                    host: "host-a",
                    session_id: "s1",
                    actor: "human",
                    agent: None,
                    raw_cmd: Some(cmd),
                    expanded_cmd: cmd,
                },
                true,
                true,
                1000,
            )
            .expect("record");
        }

        let scoped = db
            .load_suggest_scope_stats("/repos/app/sub", Some("/repos/app"))
            .expect("load repo+dir");
        assert_eq!(
            scoped.git_repo.get("cargo test -p sub"),
            Some(&StatEntry {
                count: 2,
                last_seen: 1050
            })
        );
        assert_eq!(
            scoped.git_repo.get("cargo test --workspace"),
            Some(&StatEntry {
                count: 1,
                last_seen: 1100
            })
        );
        assert!(!scoped.git_repo.contains_key("cargo test -p scratch"));

        assert_eq!(
            scoped.directory.get("cargo test -p sub"),
            Some(&StatEntry {
                count: 2,
                last_seen: 1050
            })
        );
        assert!(!scoped.directory.contains_key("cargo test --workspace"));

        let scratch = db
            .load_suggest_scope_stats("/tmp/scratch", None)
            .expect("load dir only");
        assert!(scratch.git_repo.is_empty());
        assert_eq!(
            scratch.directory.get("cargo test -p scratch"),
            Some(&StatEntry {
                count: 1,
                last_seen: 1200
            })
        );
    }

    #[test]
    fn migrates_v2_database_to_v3_and_creates_session_seq_index() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("lumos.db");

        {
            let conn = Connection::open(&db_path).expect("raw open");
            conn.execute_batch(
                "CREATE TABLE history_events (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    timestamp INTEGER NOT NULL,
                    duration_ms INTEGER,
                    exit_code INTEGER,
                    cwd TEXT NOT NULL DEFAULT '',
                    git_root TEXT,
                    host TEXT NOT NULL DEFAULT '',
                    session_id TEXT NOT NULL DEFAULT '',
                    actor TEXT NOT NULL DEFAULT 'human',
                    agent TEXT,
                    raw_cmd TEXT,
                    expanded_cmd TEXT NOT NULL
                );
                CREATE INDEX idx_history_events_host ON history_events(host, timestamp DESC);
                PRAGMA user_version = 2;",
            )
            .expect("seed v2");
        }

        let db = StateDb::open(&db_path).expect("upgrade to v3");
        assert_eq!(db.schema_version().expect("schema_version"), SCHEMA_VERSION);
        let has_seq_idx: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_history_events_session_seq'",
                [],
                |r| r.get(0),
            )
            .expect("query sqlite_master");
        assert_eq!(has_seq_idx, 1);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn loads_transition_samples_for_interleaved_sessions_cd_and_delete() {
        let mut db = StateDb::open_in_memory().expect("in-memory db");
        let records = [
            // Legacy imported rows with empty session_id must never pair.
            (
                "",
                "human",
                900,
                "/repos/app",
                Some("/repos/app"),
                "legacy_a",
            ),
            (
                "",
                "human",
                905,
                "/repos/app",
                Some("/repos/app"),
                "legacy_b",
            ),
            // Session 1: cd from /tmp into /repos/app, then git status in /repos/app.
            ("s1", "human", 1000, "/tmp", None, "cd /repos/app"),
            // Interleaved pane (Session 2) runs something else in between.
            (
                "s2",
                "human",
                1005,
                "/repos/other",
                Some("/repos/other"),
                "cargo check",
            ),
            (
                "s1",
                "human",
                1010,
                "/repos/app",
                Some("/repos/app"),
                "git status",
            ),
            (
                "s2",
                "human",
                1015,
                "/repos/other",
                Some("/repos/other"),
                "cargo test",
            ),
            // Agent command in s1 should not be paired with human commands.
            (
                "s1",
                "agent",
                1020,
                "/repos/app",
                Some("/repos/app"),
                "git diff",
            ),
            (
                "s1",
                "human",
                1025,
                "/repos/app",
                Some("/repos/app"),
                "git log",
            ),
        ];

        for (sess, actor, ts, cwd, git_root, cmd) in records {
            let scope = git_root.unwrap_or(cwd);
            db.record_execution(
                &ExecutionRecord {
                    timestamp: ts,
                    duration_ms: Some(15),
                    exit_code: Some(0),
                    cwd,
                    git_root,
                    scope,
                    host: "h",
                    session_id: sess,
                    actor,
                    agent: (actor == "agent").then_some("bot"),
                    raw_cmd: Some(cmd),
                    expanded_cmd: cmd,
                },
                true,
                false,
                100_000,
            )
            .expect("record");
        }

        let samples = db
            .load_transition_samples("/repos/app", Some("/repos/app"))
            .expect("load transitions");

        // Local for /repos/app must contain `cd /repos/app -> git status` (scoped by next's git_root),
        // and must NOT contain legacy empty-session pairs, s2 pairs, or agent-broken `git diff -> git log`.
        assert_eq!(samples.local.len(), 1);
        assert_eq!(samples.local[0].prev_cmd, "cd /repos/app");
        assert_eq!(samples.local[0].next_cmd, "git status");
        assert_eq!(
            samples.local[0].next_git_root.as_deref(),
            Some("/repos/app")
        );

        // Global must contain both s1's `cd /repos/app -> git status` and s2's `cargo check -> cargo test`.
        let global_pairs: Vec<(&str, &str)> = samples
            .global
            .iter()
            .map(|s| (s.prev_cmd.as_str(), s.next_cmd.as_str()))
            .collect();
        assert!(global_pairs.contains(&("cd /repos/app", "git status")));
        assert!(global_pairs.contains(&("cargo check", "cargo test")));
        assert!(!global_pairs.iter().any(|(p, _)| *p == "legacy_a"));
        assert!(!global_pairs.iter().any(|(p, _)| *p == "git diff"));

        // Deleting `git status` immediately removes it from transition samples.
        assert!(db.delete_command("git status").expect("delete"));
        let after_delete = db
            .load_transition_samples("/repos/app", Some("/repos/app"))
            .expect("load after delete");
        assert_eq!(after_delete.local, Vec::new());
        assert!(
            !after_delete
                .global
                .iter()
                .any(|s| s.next_cmd == "git status")
        );
    }

    #[test]
    fn migrates_v3_database_to_v4_preserving_existing_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("lumos.db");

        {
            let conn = Connection::open(&db_path).expect("raw open");
            conn.execute_batch(
                "CREATE TABLE history_events (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    timestamp INTEGER NOT NULL,
                    duration_ms INTEGER,
                    exit_code INTEGER,
                    cwd TEXT NOT NULL DEFAULT '',
                    git_root TEXT,
                    host TEXT NOT NULL DEFAULT '',
                    session_id TEXT NOT NULL DEFAULT '',
                    actor TEXT NOT NULL DEFAULT 'human',
                    agent TEXT,
                    raw_cmd TEXT,
                    expanded_cmd TEXT NOT NULL
                );
                INSERT INTO history_events (timestamp, exit_code, cwd, expanded_cmd)
                VALUES (1000, 0, '/tmp', 'echo preserved');
                PRAGMA user_version = 3;",
            )
            .expect("seed v3");
        }

        let db = StateDb::open(&db_path).expect("upgrade to v4");
        assert_eq!(db.schema_version().expect("schema_version"), 4);
        let has_idx: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_history_events_cmd_exit'",
                [],
                |r| r.get(0),
            )
            .expect("query sqlite_master");
        assert_eq!(has_idx, 1);
        assert_eq!(db.event_count().expect("event_count"), 1);
    }

    #[test]
    fn load_hot_cache_aggregates_outcomes_and_treats_signals_and_nulls_as_neutral() {
        let mut db = StateDb::open_in_memory().expect("in-memory db");
        let codes = [
            Some(0),
            Some(1),
            Some(126),
            Some(127),
            Some(130),
            Some(143),
            None,
        ];
        for (idx, code) in codes.into_iter().enumerate() {
            db.record_execution(
                &ExecutionRecord {
                    timestamp: 1000 + idx as u64,
                    duration_ms: Some(10),
                    exit_code: code,
                    cwd: "/repos/app",
                    git_root: Some("/repos/app"),
                    host: "host-a",
                    session_id: "s1",
                    actor: "human",
                    agent: None,
                    raw_cmd: None,
                    expanded_cmd: "mycmd run",
                    scope: "/repos/app",
                },
                true,
                true,
                1000,
            )
            .expect("record");
        }

        let (_, stats) = db.load_hot_cache().expect("load_hot_cache");
        assert_eq!(
            stats.line_outcome("mycmd run"),
            Some(crate::stats::OutcomeStats {
                total: 7,
                successes: 1,
                failures: 3,
            })
        );

        // Deleting a command clears its outcomes on the next reload.
        assert!(db.delete_command("mycmd run").expect("delete"));
        let (_, after_delete) = db.load_hot_cache().expect("reload");
        assert_eq!(after_delete.line_outcome("mycmd run"), None);
    }

    #[test]
    fn load_suggest_scope_stats_isolates_outcomes_by_git_repo_and_directory() {
        let mut db = StateDb::open_in_memory().expect("in-memory db");
        for (ts, cwd, repo, code) in [
            (1000, "/repos/a/sub", Some("/repos/a"), Some(0)),
            (1001, "/repos/a/sub", Some("/repos/a"), Some(0)),
            (1002, "/repos/b/sub", Some("/repos/b"), Some(1)),
            (1003, "/repos/b/sub", Some("/repos/b"), Some(2)),
        ] {
            db.record_execution(
                &ExecutionRecord {
                    timestamp: ts,
                    duration_ms: Some(10),
                    exit_code: code,
                    cwd,
                    git_root: repo,
                    host: "host-a",
                    session_id: "s1",
                    actor: "human",
                    agent: None,
                    raw_cmd: None,
                    expanded_cmd: "just check",
                    scope: repo.unwrap_or(cwd),
                },
                true,
                true,
                1000,
            )
            .expect("record");
        }

        let scope_a = db
            .load_suggest_scope_stats("/repos/a/sub", Some("/repos/a"))
            .expect("scope a");
        assert_eq!(
            scope_a.git_repo_outcomes.get("just check"),
            Some(&crate::stats::OutcomeStats {
                total: 2,
                successes: 2,
                failures: 0,
            })
        );
        assert_eq!(
            scope_a.directory_outcomes.get("just check"),
            Some(&crate::stats::OutcomeStats {
                total: 2,
                successes: 2,
                failures: 0,
            })
        );

        let scope_b = db
            .load_suggest_scope_stats("/repos/b/sub", Some("/repos/b"))
            .expect("scope b");
        assert_eq!(
            scope_b.git_repo_outcomes.get("just check"),
            Some(&crate::stats::OutcomeStats {
                total: 2,
                successes: 0,
                failures: 2,
            })
        );
    }

    #[test]
    fn load_transition_samples_includes_next_command_exit_code() {
        let mut db = StateDb::open_in_memory().expect("in-memory db");
        for (ts, cmd, code) in [
            (1000, "git pull", Some(0)),
            (1005, "just broken", Some(1)),
            (1010, "just check", Some(0)),
        ] {
            db.record_execution(
                &ExecutionRecord {
                    timestamp: ts,
                    duration_ms: Some(10),
                    exit_code: code,
                    cwd: "/repos/app",
                    git_root: Some("/repos/app"),
                    host: "host-a",
                    session_id: "s1",
                    actor: "human",
                    agent: None,
                    raw_cmd: None,
                    expanded_cmd: cmd,
                    scope: "/repos/app",
                },
                true,
                true,
                1000,
            )
            .expect("record");
        }

        let samples = db
            .load_transition_samples("/repos/app", Some("/repos/app"))
            .expect("load transitions");
        let local_broken = samples
            .local
            .iter()
            .find(|s| s.prev_cmd == "git pull" && s.next_cmd == "just broken")
            .expect("local broken transition");
        assert_eq!(local_broken.next_exit_code, Some(1));

        let global_ok = samples
            .global
            .iter()
            .find(|s| s.prev_cmd == "just broken" && s.next_cmd == "just check")
            .expect("global ok transition");
        assert_eq!(global_ok.next_exit_code, Some(0));
    }
}

//! One-time lossless auto-migration from legacy `history.tsv`, `stats.tsv`, and `.bash_history`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::BuildHasher;
use std::path::Path;

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use crate::config::LumosConfig;
use crate::expand::expand_line;
use crate::history::{
    HistoryEntry, HistoryStore, contains_secret, is_timestamp_line, should_ignore_history_line,
    trim_trailing_unescaped_whitespace,
};
use crate::stats::{StatsStore, resolve_git_root};

use super::{DbError, MigrationSources, upsert_command_in_tx, upsert_frecency_key_in_tx};

const LEGACY_HISTORY_MIGRATED_KEY: &str = "legacy_history_migrated";
const LEGACY_STATS_MIGRATED_KEY: &str = "legacy_stats_migrated";

pub(super) struct ParsedBashEntry {
    pub(super) timestamp: u64,
    pub(super) raw_cmd: Option<String>,
    pub(super) expanded_cmd: String,
}

pub(super) fn parse_bash_history_entries<S: BuildHasher>(
    content: &str,
    aliases: &HashMap<String, String, S>,
    cfg: &LumosConfig,
    histcontrol: &str,
    histignore: &str,
) -> Vec<ParsedBashEntry> {
    let mut out = Vec::new();
    let mut pending_ts: u64 = 0;

    for raw_line in content.lines() {
        if is_timestamp_line(raw_line) {
            pending_ts = raw_line[1..].parse::<u64>().unwrap_or(0);
            continue;
        }
        let ts = std::mem::take(&mut pending_ts);
        if let Some(entry) =
            normalize_bash_line(raw_line, ts, aliases, cfg, histcontrol, histignore)
        {
            out.push(entry);
        }
    }
    out
}

fn normalize_bash_line<S: BuildHasher>(
    raw_line: &str,
    timestamp: u64,
    aliases: &HashMap<String, String, S>,
    cfg: &LumosConfig,
    histcontrol: &str,
    histignore: &str,
) -> Option<ParsedBashEntry> {
    let trimmed = trim_trailing_unescaped_whitespace(raw_line);
    if trimmed.is_empty() {
        return None;
    }
    if cfg.history.scrub_secrets && contains_secret(trimmed) {
        return None;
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
        return None;
    }
    if should_ignore_history_line(
        raw_line,
        final_cmd,
        histcontrol,
        histignore,
        &cfg.history.ignore,
    ) {
        return None;
    }
    if cfg.history.scrub_secrets && contains_secret(final_cmd) {
        return None;
    }
    let raw_cmd = (expanded.changed && trimmed != final_cmd).then(|| trimmed.to_string());
    Some(ParsedBashEntry {
        timestamp,
        raw_cmd,
        expanded_cmd: final_cmd.to_string(),
    })
}

pub(super) fn migrate_legacy_if_needed(
    conn: &mut rusqlite::Connection,
    sources: &MigrationSources<'_>,
) -> Result<bool, DbError> {
    let want_stats = sources.cfg.features.frecency;
    let want_history = sources.cfg.history.enabled;
    if !want_stats && !want_history {
        return Ok(false);
    }

    let stats_done = !want_stats || meta_flag_set(conn, LEGACY_STATS_MIGRATED_KEY)?;
    let history_done = !want_history || meta_flag_set(conn, LEGACY_HISTORY_MIGRATED_KEY)?;
    if stats_done && history_done {
        return Ok(false);
    }

    let legacy_stats = (!stats_done)
        .then(|| {
            sources
                .legacy_stats_tsv
                .and_then(|p| fs::read_to_string(p).ok())
                .map(|raw| StatsStore::parse(&raw))
        })
        .flatten();

    let legacy_history: Vec<HistoryEntry> = if history_done {
        Vec::new()
    } else {
        sources
            .legacy_history_tsv
            .and_then(|p| fs::read_to_string(p).ok())
            .map(|raw| HistoryStore::parse_legacy_tsv(&raw))
            .unwrap_or_default()
    };

    let mut bash_entries: Vec<ParsedBashEntry> = Vec::new();
    if !history_done {
        if let Some(hf) = sources.bash_history_file
            && let Ok(bytes) = fs::read(hf)
        {
            let raw = String::from_utf8_lossy(&bytes);
            bash_entries.extend(parse_bash_history_entries(
                &raw,
                sources.aliases,
                sources.cfg,
                sources.histcontrol,
                sources.histignore,
            ));
        }
        for (line, ts_opt) in sources.mem_history {
            if let Some(entry) = normalize_bash_line(
                line,
                ts_opt.unwrap_or(0),
                sources.aliases,
                sources.cfg,
                sources.histcontrol,
                sources.histignore,
            ) {
                bash_entries.push(entry);
            }
        }
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let locked_stats_done = !want_stats || meta_flag_set(&tx, LEGACY_STATS_MIGRATED_KEY)?;
    let locked_history_done = !want_history || meta_flag_set(&tx, LEGACY_HISTORY_MIGRATED_KEY)?;
    if locked_stats_done && locked_history_done {
        return Ok(false);
    }

    let mut migrated_stats_present = false;
    if !locked_stats_done {
        if let Some(ref stats) = legacy_stats
            && stats.total_entries() > 0
        {
            import_stats_store_in_tx(&tx, stats)?;
            migrated_stats_present = true;
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, '1')",
            [LEGACY_STATS_MIGRATED_KEY],
        )?;
    }

    if !locked_history_done {
        migrate_history_in_tx(&tx, &legacy_history, &bash_entries)?;

        if !migrated_stats_present && want_stats {
            let existing_stats: i64 =
                tx.query_row("SELECT COUNT(*) FROM frecency_stats", [], |r| r.get(0))?;
            if existing_stats == 0 {
                let mut seeded = StatsStore::new();
                let mut lines: Vec<&str> = Vec::new();
                for entry in &legacy_history {
                    lines.push(&entry.cmd);
                }
                for entry in &bash_entries {
                    lines.push(&entry.expanded_cmd);
                }
                seeded.seed_from_history(&lines, sources.now);
                if seeded.total_entries() > 0 {
                    import_stats_store_in_tx(&tx, &seeded)?;
                }
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, '1')",
            [LEGACY_HISTORY_MIGRATED_KEY],
        )?;
    }

    tx.commit()?;
    Ok(true)
}

fn meta_flag_set(conn: &rusqlite::Connection, key: &str) -> Result<bool, DbError> {
    let val: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(val.as_deref() == Some("1"))
}

fn migrate_history_in_tx(
    tx: &Transaction<'_>,
    legacy_history: &[HistoryEntry],
    bash_entries: &[ParsedBashEntry],
) -> Result<(), DbError> {
    let mut legacy_by_cmd: HashMap<&str, (u64, u64)> = HashMap::with_capacity(legacy_history.len());
    for entry in legacy_history {
        let git_root = (!entry.last_scope.is_empty())
            .then(|| resolve_git_root(Path::new(&entry.last_scope)))
            .flatten();
        tx.execute(
            "INSERT INTO history_events
                (timestamp, duration_ms, exit_code, cwd, git_root, host, session_id, actor, agent, raw_cmd, expanded_cmd)
             VALUES (?1, NULL, ?2, ?3, ?4, '', '', 'human', NULL, ?5, ?6)",
            params![
                i64::try_from(entry.timestamp).unwrap_or(i64::MAX),
                entry.exit_code,
                entry.last_scope,
                git_root,
                entry.raw_cmd.as_deref(),
                entry.cmd,
            ],
        )?;
        let cmd_id = upsert_command_in_tx(
            tx,
            &entry.cmd,
            entry.raw_cmd.as_deref(),
            entry.timestamp,
            Some(entry.exit_code),
            entry.count.max(1),
            &entry.last_scope,
        )?;
        for scope in &entry.scopes {
            if !scope.is_empty() {
                tx.execute(
                    "INSERT OR IGNORE INTO command_scopes (command_id, scope) VALUES (?1, ?2)",
                    params![cmd_id, scope],
                )?;
            }
        }
        legacy_by_cmd.insert(entry.cmd.as_str(), (entry.timestamp, entry.count.max(1)));
    }

    let mut seen_bash_ts: HashSet<(&str, u64)> = HashSet::new();
    let mut bash_counts: HashMap<&str, u64> = HashMap::new();
    for item in bash_entries {
        *bash_counts.entry(item.expanded_cmd.as_str()).or_insert(0) += 1;
        if let Some(&(legacy_ts, _)) = legacy_by_cmd.get(item.expanded_cmd.as_str()) {
            // Preserve older or distinct timestamped occurrences from `.bash_history`
            // without inflating `commands.count` beyond what `history.tsv` already recorded.
            if item.timestamp > 0
                && item.timestamp != legacy_ts
                && seen_bash_ts.insert((item.expanded_cmd.as_str(), item.timestamp))
            {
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
            }
            continue;
        }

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
            tx,
            &item.expanded_cmd,
            item.raw_cmd.as_deref(),
            item.timestamp,
            None,
            1,
            "",
        )?;
    }

    for (cmd, bash_cnt) in bash_counts {
        if let Some(&(_, legacy_cnt)) = legacy_by_cmd.get(cmd)
            && bash_cnt > legacy_cnt
        {
            tx.execute(
                "UPDATE commands SET count = MAX(count, ?1) WHERE expanded_cmd = ?2",
                params![i64::try_from(bash_cnt).unwrap_or(i64::MAX), cmd],
            )?;
        }
    }

    Ok(())
}

fn import_stats_store_in_tx(tx: &Transaction<'_>, stats: &StatsStore) -> Result<(), DbError> {
    for (line, entry) in stats.iter_lines() {
        upsert_frecency_key_in_tx(tx, "L", line, "", entry.count, entry.last_seen)?;
    }
    for (scope, line, entry) in stats.iter_dir_lines() {
        upsert_frecency_key_in_tx(tx, "D", line, scope, entry.count, entry.last_seen)?;
    }
    for (cmd, entry) in stats.iter_commands() {
        upsert_frecency_key_in_tx(tx, "C", cmd, "", entry.count, entry.last_seen)?;
    }
    for (sub, entry) in stats.iter_subcommands() {
        upsert_frecency_key_in_tx(tx, "S", sub, "", entry.count, entry.last_seen)?;
    }
    Ok(())
}

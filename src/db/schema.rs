//! SQLite schema definitions and `PRAGMA user_version` migrations.

use rusqlite::{Connection, TransactionBehavior};

use super::{DbError, SCHEMA_VERSION};

const SCHEMA_V1: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS history_events (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp    INTEGER NOT NULL,
    duration_ms  INTEGER,
    exit_code    INTEGER,
    cwd          TEXT NOT NULL DEFAULT '',
    git_root     TEXT,
    host         TEXT NOT NULL DEFAULT '',
    session_id   TEXT NOT NULL DEFAULT '',
    actor        TEXT NOT NULL DEFAULT 'human',
    agent        TEXT,
    raw_cmd      TEXT,
    expanded_cmd TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_history_events_ts
    ON history_events(timestamp DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_history_events_expanded_cmd
    ON history_events(expanded_cmd);
CREATE INDEX IF NOT EXISTS idx_history_events_cmd_exit
    ON history_events(expanded_cmd, exit_code);
CREATE INDEX IF NOT EXISTS idx_history_events_session
    ON history_events(session_id, timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_history_events_session_seq
    ON history_events(session_id, id);
CREATE INDEX IF NOT EXISTS idx_history_events_cwd
    ON history_events(cwd, timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_history_events_git_root
    ON history_events(git_root, timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_history_events_host
    ON history_events(host, timestamp DESC);

CREATE TABLE IF NOT EXISTS commands (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    expanded_cmd   TEXT NOT NULL UNIQUE,
    raw_cmd        TEXT,
    last_timestamp INTEGER NOT NULL,
    last_exit_code INTEGER NOT NULL DEFAULT 0,
    count          INTEGER NOT NULL DEFAULT 1,
    last_scope     TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS command_scopes (
    command_id INTEGER NOT NULL REFERENCES commands(id) ON DELETE CASCADE,
    scope      TEXT NOT NULL,
    PRIMARY KEY (command_id, scope)
) WITHOUT ROWID;

CREATE VIRTUAL TABLE IF NOT EXISTS commands_fts USING fts5(
    expanded_cmd,
    raw_cmd,
    content='commands',
    content_rowid='id',
    tokenize='unicode61'
);

CREATE TRIGGER IF NOT EXISTS commands_ai AFTER INSERT ON commands BEGIN
    INSERT INTO commands_fts(rowid, expanded_cmd, raw_cmd)
    VALUES (new.id, new.expanded_cmd, new.raw_cmd);
END;

CREATE TRIGGER IF NOT EXISTS commands_ad AFTER DELETE ON commands BEGIN
    INSERT INTO commands_fts(commands_fts, rowid, expanded_cmd, raw_cmd)
    VALUES ('delete', old.id, old.expanded_cmd, old.raw_cmd);
END;

CREATE TRIGGER IF NOT EXISTS commands_au AFTER UPDATE ON commands BEGIN
    INSERT INTO commands_fts(commands_fts, rowid, expanded_cmd, raw_cmd)
    VALUES ('delete', old.id, old.expanded_cmd, old.raw_cmd);
    INSERT INTO commands_fts(rowid, expanded_cmd, raw_cmd)
    VALUES (new.id, new.expanded_cmd, new.raw_cmd);
END;

CREATE TABLE IF NOT EXISTS frecency_stats (
    kind      TEXT NOT NULL,
    key       TEXT NOT NULL,
    scope     TEXT NOT NULL DEFAULT '',
    count     INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    PRIMARY KEY (kind, key, scope)
) WITHOUT ROWID;
";

const SCHEMA_V2_UPGRADE: &str = "
CREATE INDEX IF NOT EXISTS idx_history_events_host
    ON history_events(host, timestamp DESC);
";

const SCHEMA_V3_UPGRADE: &str = "
CREATE INDEX IF NOT EXISTS idx_history_events_session_seq
    ON history_events(session_id, id);
";

const SCHEMA_V4_UPGRADE: &str = "
CREATE INDEX IF NOT EXISTS idx_history_events_cmd_exit
    ON history_events(expanded_cmd, exit_code);
";

pub(super) fn migrate_schema(conn: &mut Connection) -> Result<(), DbError> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version >= SCHEMA_VERSION {
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let locked_version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if locked_version < 1 {
        tx.execute_batch(SCHEMA_V1)?;
    } else {
        if locked_version < 2 {
            tx.execute_batch(SCHEMA_V2_UPGRADE)?;
        }
        if locked_version < 3 {
            tx.execute_batch(SCHEMA_V3_UPGRADE)?;
        }
        if locked_version < 4 {
            tx.execute_batch(SCHEMA_V4_UPGRADE)?;
        }
    }
    if locked_version < SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.commit()?;
    Ok(())
}

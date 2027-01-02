//! Durable state: `agents.db` (SQLite) holds each agent record as JSON with its
//! idempotency key; `timelines/<agentId>.jsonl` holds the timeline rows, one per
//! line, append-only. Paseo keeps timelines in memory only; these survive a
//! restart with the same epoch. Projects and workspaces are JSON records in the same
//! database (Paseo: `projects/projects.json`, `projects/workspaces.json`), and so are
//! the commands queued for external agents' owner devices. A provider subagent's
//! descriptor and timeline rows are in `provider_subagents` and
//! `provider_subagent_rows` (an agent's rows are separate from its own).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use lucina_agents::external::AgentCommand;
use lucina_agents::subagent::Subagent;
use lucina_agents::workspace::{ProjectRecord, WorkspaceRecord};
use lucina_agents::{AgentRecord, AgentStatus, TimelineRow};
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// SQLite hygiene (LA-C169, P1-11B), set on every open, before the schema:
///
/// - `journal_mode = WAL`: readers never block the writer (the daemon writes an agent
///   record on every event while `lagent` reads the same file).
/// - `synchronous = NORMAL`: with WAL the only loss window is the last transaction of a
///   crash, not the whole database.
/// - `busy_timeout = 5000`: a second daemon or a CLI reading the file waits for the
///   writer instead of failing with `SQLITE_BUSY`.
/// - `wal_autocheckpoint = 1000` and `journal_size_limit = 67108864`: the WAL is
///   checkpointed often and its log never grows past 64 MiB, so a long-running daemon
///   cannot fill the disk with `agents.db-wal`.
const PRAGMAS: &str = "PRAGMA journal_mode = WAL;
                       PRAGMA synchronous = NORMAL;
                       PRAGMA busy_timeout = 5000;
                       PRAGMA wal_autocheckpoint = 1000;
                       PRAGMA journal_size_limit = 67108864;";

/// `auto_vacuum = INCREMENTAL`: freed pages go back to the filesystem on demand
/// ([`Store::maintenance`]) instead of leaving a database that only ever grows. It is set apart
/// from [`PRAGMAS`] and run first because SQLite will only change the mode of a database that has
/// no pages yet: a store opened on a database made before this change keeps whatever mode it has
/// and is only reclaimed by a `VACUUM`, and that must not stop the daemon from starting.
const AUTO_VACUUM: &str = "PRAGMA auto_vacuum = INCREMENTAL;";

/// How long a terminal agent is kept before retention drops it (days).
pub const AGENT_RETENTION_DAYS: i64 = 30;

/// The newest this many agents are always kept, whatever their age (LA-C169, P1-11B).
pub const AGENT_KEEP_MIN: usize = 200;

pub struct Store {
    dir: PathBuf,
    db: Mutex<Connection>,
    timelines: PathBuf,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// A database from before a column: `CREATE TABLE IF NOT EXISTS` never changes a table that is
/// already there, so the columns added since this one are created here. Rows from before read as
/// NULL, which is what they mean: an agent that was never given the guidelines has no version.
fn migrate(c: &Connection) -> Result<(), StoreError> {
    add_column(c, "agents", "guidelines_hash", "TEXT")
}

/// `ALTER TABLE .. ADD COLUMN` when the column is not there yet. Two daemons opening one file at
/// once may both try; the one that loses the race finds the column and goes on.
fn add_column(c: &Connection, table: &str, column: &str, decl: &str) -> Result<(), StoreError> {
    let has = c
        .prepare(&format!(
            "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}'"
        ))?
        .exists([])?;
    if has {
        return Ok(());
    }
    match c.execute(
        &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
        [],
    ) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("duplicate column") => Ok(()),
        Err(e) => Err(e.into()),
    }
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(dir)?;
        let timelines = dir.join("timelines");
        fs::create_dir_all(&timelines)?;
        let db = Connection::open(dir.join("agents.db"))?;
        // Before anything else: the mode can only be set while the database has no pages.
        if let Err(e) = db.execute_batch(AUTO_VACUUM) {
            tracing::debug!(error = %e, "auto_vacuum is not set on this database");
        }
        db.execute_batch(PRAGMAS)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS agents (
                 id TEXT PRIMARY KEY,
                 idempotency_key TEXT UNIQUE,
                 created_at TEXT NOT NULL,
                 record TEXT NOT NULL,
                 guidelines_hash TEXT
             );
             CREATE TABLE IF NOT EXISTS projects (id TEXT PRIMARY KEY, record TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS workspaces (id TEXT PRIMARY KEY, record TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS commands (
                 id TEXT PRIMARY KEY,
                 agent_id TEXT NOT NULL,
                 device_id TEXT NOT NULL,
                 expires_at_ms INTEGER NOT NULL,
                 state TEXT NOT NULL DEFAULT 'pending',
                 record TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS commands_device ON commands (device_id, state);
             CREATE TABLE IF NOT EXISTS provider_subagents (
                 agent_id TEXT NOT NULL,
                 id TEXT NOT NULL,
                 record TEXT NOT NULL,
                 PRIMARY KEY (agent_id, id)
             );
             CREATE TABLE IF NOT EXISTS provider_subagent_rows (
                 agent_id TEXT NOT NULL,
                 subagent_id TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 record TEXT NOT NULL,
                 PRIMARY KEY (agent_id, subagent_id, seq)
             );",
        )?;
        migrate(&db)?;
        Ok(Store {
            dir: dir.to_path_buf(),
            db: Mutex::new(db),
            timelines,
        })
    }

    /// The state directory this store lives in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Run `f` on the database, for the tables other modules own (schedules, finish
    /// subscriptions, the search index).
    pub fn with_db<T>(&self, f: impl FnOnce(&Connection) -> T) -> T {
        f(&self.db())
    }

    /// Give the database back to the filesystem (LA-C169, P1-11B): hand 200 free pages back per
    /// call, then checkpoint the WAL so `agents.db-wal` is emptied and truncated. The vacuum comes
    /// first because it writes too, and the checkpoint is what leaves the state dir as one
    /// database; a busy database (a reader holds it) is not an error worth failing the sweep over.
    pub fn maintenance(&self) -> Result<(), StoreError> {
        let db = self.db();
        db.execute_batch("PRAGMA incremental_vacuum(200); PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    pub fn save(&self, record: &AgentRecord) -> Result<(), StoreError> {
        let json = serde_json::to_string(record)?;
        self.db().execute(
            "INSERT INTO agents (id, idempotency_key, created_at, record, guidelines_hash)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET record = excluded.record,
                                           guidelines_hash = excluded.guidelines_hash",
            params![
                record.id,
                record.idempotency_key,
                record.created_at,
                json,
                record.guidelines_hash
            ],
        )?;
        Ok(())
    }

    pub fn load_all(&self) -> Result<Vec<AgentRecord>, StoreError> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT record FROM agents ORDER BY created_at")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    pub fn find_by_idempotency_key(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .db()
            .query_row(
                "SELECT id FROM agents WHERE idempotency_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        self.db()
            .execute("DELETE FROM agents WHERE id = ?1", params![id])?;
        self.db()
            .execute("DELETE FROM commands WHERE agent_id = ?1", params![id])?;
        self.delete_subagents(id)?;
        if valid_id(id) {
            match fs::remove_file(self.timelines.join(format!("{id}.jsonl"))) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    fn timeline_path(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_id(id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad agent id"));
        }
        Ok(self.timelines.join(format!("{id}.jsonl")))
    }

    pub fn append_row(&self, id: &str, row: &TimelineRow) -> Result<(), StoreError> {
        let mut line = serde_json::to_string(row)?;
        line.push('\n');
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.timeline_path(id)?)?;
        f.write_all(line.as_bytes())?;
        Ok(())
    }

    /// Replace an agent's stored timeline (a rewind took it back). Written beside the
    /// old file and renamed over it, so a crash leaves one whole timeline or the other.
    ///
    /// The rows older than what is replaced stay (LA-C169, P1-11A): the timeline an agent
    /// holds in RAM is a window of its newest rows, not its whole history, and a rewind
    /// truncates the window. What comes back is the older rows, then `rows`.
    pub fn replace_rows(&self, id: &str, rows: &[TimelineRow]) -> Result<(), StoreError> {
        let path = self.timeline_path(id)?;
        let tmp = path.with_extension("jsonl.tmp");
        let mut out = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)?;
        if let Some(before) = rows.first().map(|r| r.seq) {
            self.copy_older_rows(id, &path, &mut out, before)?;
        }
        for row in rows {
            let mut line = serde_json::to_string(row)?;
            line.push('\n');
            out.write_all(line.as_bytes())?;
        }
        out.flush()?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Copy the stored rows older than `before` into the timeline being written. A line
    /// whose sequence number can't be read is kept, so nothing is lost by a bad row.
    fn copy_older_rows(
        &self,
        id: &str,
        from: &Path,
        to: &mut File,
        before: u64,
    ) -> Result<(), StoreError> {
        let file = match File::open(from) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let keep = match parse_row(id, &line) {
                Some(row) => row.seq < before,
                // A row whose sequence number can't be read stays: losing it would be worse.
                None => true,
            };
            if !keep {
                break;
            }
            to.write_all(line.as_bytes())?;
            to.write_all(b"\n")?;
        }
        Ok(())
    }

    /// The stored rows; a torn last line (crash mid-write) is dropped.
    pub fn load_rows(&self, id: &str) -> Result<Vec<TimelineRow>, StoreError> {
        let path = self.timeline_path(id)?;
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut rows = Vec::new();
        for line in BufReader::new(file).lines() {
            if let Some(row) = parse_row(id, &line?) {
                rows.push(row);
            }
        }
        Ok(rows)
    }

    /// Only the last `limit` rows of an agent's timeline (LA-C169, P1-11A), read from the
    /// end of the file in chunks: a timeline of a hundred thousand rows costs a few small
    /// reads, not the whole file in RAM. A line the window cut in half is not a row and is
    /// dropped, so the result is the newest whole rows, oldest first — fewer than `limit` when
    /// the file's end holds less, or when the one MiB read window is used up first.
    pub fn load_rows_tail(&self, id: &str, limit: usize) -> Result<Vec<TimelineRow>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let path = self.timeline_path(id)?;
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        /// How much of the end of the file is read at a time.
        const CHUNK: u64 = 64 * 1024;
        /// How much of the end of the file is read in all: a file whose last line is torn (a
        /// crash mid-write) has no newline to stop on, and this is what bounds the read.
        const WINDOW: usize = 1024 * 1024;
        let len = file.metadata()?.len();
        // The chunks read so far, newest first, and how many lines they hold between them.
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        let mut newlines = 0usize;
        let mut read = 0usize;
        let mut pos = len;
        while pos > 0 {
            let take = CHUNK.min(pos) as usize;
            let start = pos - take as u64;
            file.seek(SeekFrom::Start(start))?;
            let mut chunk = Vec::new();
            std::io::Read::by_ref(&mut file)
                .take(take as u64)
                .read_to_end(&mut chunk)?;
            pos = start;
            newlines += chunk.iter().filter(|b| **b == b'\n').count();
            read += chunk.len();
            chunks.push(chunk);
            // One line more than asked for is enough to know the window is full.
            if newlines > limit || read >= WINDOW {
                break;
            }
        }
        let mut buf: Vec<u8> = Vec::with_capacity(read);
        for chunk in chunks.iter().rev() {
            buf.extend_from_slice(chunk);
        }
        // The window starts where the last chunk started: unless that byte is the newline that
        // ends the line before it, the oldest slice (at offset 0) is half a line cut by the read.
        let whole_first_line = chunks.last().is_some_and(|c| c.first() == Some(&b'\n'));
        let drop_first_fragment = pos != 0 && !whole_first_line;
        // Walk lines newest-first and parse valid rows until we have `limit` rows (skipping blank
        // lines and any torn/unreadable tail line so a crash fragment never steals a slot).
        let mut rows = Vec::with_capacity(limit);
        let mut end = buf.len();
        while end > 0 && rows.len() < limit {
            match buf[..end].iter().rposition(|b| *b == b'\n') {
                Some(i) => {
                    if i + 1 < end {
                        let line = &buf[i + 1..end];
                        if let Some(row) = parse_row(id, &String::from_utf8_lossy(line)) {
                            rows.push(row);
                        }
                    }
                    end = i;
                }
                None => {
                    if !drop_first_fragment {
                        if let Some(row) = parse_row(id, &String::from_utf8_lossy(&buf[..end])) {
                            rows.push(row);
                        }
                    }
                    break;
                }
            }
        }
        rows.reverse();
        Ok(rows)
    }

    /// The rows of an agent's timeline past seq `skip`, at most `limit` of them, oldest first
    /// (LA-C169, P1-11A). Streamed from the start of the file: a request far into a long
    /// history costs reads, never RAM — at most `limit` rows are held, whatever `skip` is.
    pub fn load_rows_from(
        &self,
        id: &str,
        skip: u64,
        limit: usize,
    ) -> Result<Vec<TimelineRow>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let path = self.timeline_path(id)?;
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut rows = Vec::new();
        for line in BufReader::new(file).lines() {
            if rows.len() >= limit {
                break;
            }
            let line = line?;
            if let Some(row) = parse_row(id, &line).filter(|r| r.seq > skip) {
                rows.push(row);
            }
        }
        Ok(rows)
    }
}

/// One timeline line; a torn or unreadable line is dropped (a crash mid-write, or a row
/// from a newer build), and said so once in the log.
fn parse_row(agent: &str, line: &str) -> Option<TimelineRow> {
    if line.trim().is_empty() {
        return None;
    }
    match serde_json::from_str::<TimelineRow>(line) {
        Ok(row) => Some(row),
        Err(e) => {
            tracing::warn!(agent, error = %e, "skipping unreadable timeline row");
            None
        }
    }
}

impl Store {
    fn put(&self, table: &str, id: &str, json: String) -> Result<(), StoreError> {
        self.db().execute(
            &format!("INSERT INTO {table} (id, record) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET record = excluded.record"),
            params![id, json],
        )?;
        Ok(())
    }

    fn all<T: serde::de::DeserializeOwned>(&self, table: &str) -> Result<Vec<T>, StoreError> {
        let db = self.db();
        let mut stmt = db.prepare(&format!("SELECT record FROM {table} ORDER BY id"))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    pub fn save_project(&self, p: &ProjectRecord) -> Result<(), StoreError> {
        self.put("projects", &p.project_id, serde_json::to_string(p)?)
    }

    pub fn load_projects(&self) -> Result<Vec<ProjectRecord>, StoreError> {
        self.all("projects")
    }

    pub fn delete_project(&self, id: &str) -> Result<(), StoreError> {
        self.db()
            .execute("DELETE FROM projects WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn save_workspace(&self, w: &WorkspaceRecord) -> Result<(), StoreError> {
        self.put("workspaces", &w.workspace_id, serde_json::to_string(w)?)
    }

    pub fn load_workspaces(&self) -> Result<Vec<WorkspaceRecord>, StoreError> {
        self.all("workspaces")
    }

    /// Forget a workspace row (LA-C169, P1-11B).
    pub fn delete_workspace(&self, id: &str) -> Result<(), StoreError> {
        self.db()
            .execute("DELETE FROM workspaces WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Copy `agents.db` beside itself as a self-contained SQLite snapshot (`VACUUM INTO`),
    /// safe under WAL mode. Returns the backup path (TC-C107).
    pub fn backup_beside(&self, label: &str) -> Result<PathBuf, StoreError> {
        let stamp = Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
        let name = format!("agents.db.{label}-{stamp}");
        let mut path = self.dir.join(&name);
        let mut n = 1u32;
        while path.exists() {
            path = self.dir.join(format!("{name}-{n}"));
            n += 1;
        }
        let path_str = path.display().to_string();
        self.db().execute("VACUUM INTO ?1", params![path_str])?;
        Ok(path)
    }

    /// Drop the workspace rows whose directory is gone from disk and that no live agent
    /// refers to (LA-C169, P1-11B): the worktrees a finished run left behind, which on
    /// this host were 2 383 of 2 824 rows. A workspace an active or non-terminal agent
    /// still names is kept whatever its directory says, and so is one whose directory is
    /// there. Returns the ids dropped.
    pub fn prune_orphaned_workspaces(
        &self,
        active_workspace_ids: &HashSet<String>,
    ) -> Result<Vec<String>, StoreError> {
        let orphans: Vec<String> = self
            .load_workspaces()?
            .into_iter()
            .filter(|w| !active_workspace_ids.contains(&w.workspace_id))
            .filter(|w| !w.cwd.is_empty() && !Path::new(&w.cwd).exists())
            .map(|w| w.workspace_id)
            .collect();
        for id in &orphans {
            self.delete_workspace(id)?;
        }
        Ok(orphans)
    }

    /// Drop the agents that are finished for good (LA-C169, P1-11B): `closed`, or archived,
    /// and older than `retention_days`. The newest `keep_min` agents are never touched, so
    /// a busy host keeps its recent history however old it is. Each one goes through
    /// [`Store::delete`], which also drops its commands, its provider subagents and its
    /// `timelines/<id>.jsonl`. Returns the ids dropped.
    pub fn prune_old_agents(
        &self,
        retention_days: i64,
        keep_min: usize,
    ) -> Result<Vec<String>, StoreError> {
        let cutoff = Utc::now() - chrono::Duration::days(retention_days.max(0));
        // `load_all` orders by `created_at`, so the newest `keep_min` are the tail.
        let all = self.load_all()?;
        let protected: HashSet<String> = all
            .iter()
            .rev()
            .take(keep_min)
            .map(|r| r.id.clone())
            .collect();
        let mut dropped = Vec::new();
        for record in all {
            if protected.contains(&record.id) {
                continue;
            }
            if record.last_status != AgentStatus::Closed && record.archived_at.is_none() {
                continue;
            }
            let Ok(created) = DateTime::parse_from_rfc3339(&record.created_at) else {
                // An unreadable date is kept, never deleted.
                continue;
            };
            let created = created.with_timezone(&Utc);
            if created > cutoff {
                continue;
            }
            self.delete(&record.id)?;
            dropped.push(record.id);
        }
        Ok(dropped)
    }
}

/// A queued command's state (`commands.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandState {
    Pending,
    Acked,
    Expired,
}

impl CommandState {
    fn as_str(self) -> &'static str {
        match self {
            CommandState::Pending => "pending",
            CommandState::Acked => "acked",
            CommandState::Expired => "expired",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "acked" => CommandState::Acked,
            "expired" => CommandState::Expired,
            _ => CommandState::Pending,
        }
    }
}

/// One stored command with its owner device and state.
#[derive(Debug, Clone)]
pub struct StoredCommand {
    pub command: AgentCommand,
    pub device_id: String,
    pub expires_at_ms: u64,
    pub state: CommandState,
}

impl Store {
    pub fn insert_command(
        &self,
        command: &AgentCommand,
        device_id: &str,
        expires_at_ms: u64,
    ) -> Result<(), StoreError> {
        self.db().execute(
            "INSERT INTO commands (id, agent_id, device_id, expires_at_ms, record) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![command.command_id, command.agent_id, device_id, expires_at_ms as i64, serde_json::to_string(command)?],
        )?;
        Ok(())
    }

    pub fn command(&self, id: &str) -> Result<Option<StoredCommand>, StoreError> {
        let row = self
            .db()
            .query_row(
                "SELECT record, device_id, expires_at_ms, state FROM commands WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(json, device_id, exp, state)| {
            Ok(StoredCommand {
                command: serde_json::from_str(&json)?,
                device_id,
                expires_at_ms: exp.max(0) as u64,
                state: CommandState::parse(&state),
            })
        })
        .transpose()
    }

    /// Pending commands of one device that have not expired by `now_ms`, oldest first.
    pub fn pending_commands(
        &self,
        device_id: &str,
        now_ms: u64,
    ) -> Result<Vec<AgentCommand>, StoreError> {
        let db = self.db();
        let mut stmt = db.prepare(
            "SELECT record FROM commands WHERE device_id = ?1 AND state = 'pending' AND expires_at_ms > ?2 ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![device_id, now_ms as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    pub fn set_command_state(&self, id: &str, state: CommandState) -> Result<(), StoreError> {
        self.db().execute(
            "UPDATE commands SET state = ?2 WHERE id = ?1",
            params![id, state.as_str()],
        )?;
        Ok(())
    }

    /// Mark pending commands past their expiry as expired; returns them.
    pub fn expire_commands(&self, now_ms: u64) -> Result<Vec<AgentCommand>, StoreError> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT record FROM commands WHERE state = 'pending' AND expires_at_ms <= ?1 ORDER BY rowid")?;
        let rows = stmt.query_map(params![now_ms as i64], |r| r.get::<_, String>(0))?;
        let mut out: Vec<AgentCommand> = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        drop(stmt);
        db.execute(
            "UPDATE commands SET state = 'expired' WHERE state = 'pending' AND expires_at_ms <= ?1",
            params![now_ms as i64],
        )?;
        // Finished commands are kept a week for inspection, then dropped.
        let week = 7 * 24 * 3_600_000_i64;
        db.execute(
            "DELETE FROM commands WHERE state != 'pending' AND expires_at_ms <= ?1",
            params![now_ms as i64 - week],
        )?;
        Ok(out)
    }
}

impl Store {
    pub fn save_subagent(&self, s: &Subagent) -> Result<(), StoreError> {
        self.db().execute(
            "INSERT INTO provider_subagents (agent_id, id, record) VALUES (?1, ?2, ?3)
             ON CONFLICT(agent_id, id) DO UPDATE SET record = excluded.record",
            params![s.parent_agent_id, s.id, serde_json::to_string(s)?],
        )?;
        Ok(())
    }

    pub fn append_subagent_row(
        &self,
        agent_id: &str,
        subagent_id: &str,
        row: &TimelineRow,
    ) -> Result<(), StoreError> {
        self.db().execute(
            "INSERT OR REPLACE INTO provider_subagent_rows (agent_id, subagent_id, seq, record) VALUES (?1, ?2, ?3, ?4)",
            params![agent_id, subagent_id, row.seq as i64, serde_json::to_string(row)?],
        )?;
        Ok(())
    }

    /// An agent's provider subagents with their rows, oldest first. An unreadable record is skipped.
    pub fn load_subagents(
        &self,
        agent_id: &str,
    ) -> Result<Vec<(Subagent, Vec<TimelineRow>)>, StoreError> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT record FROM provider_subagents WHERE agent_id = ?1")?;
        let records = stmt.query_map(params![agent_id], |r| r.get::<_, String>(0))?;
        let mut subs: Vec<Subagent> = records
            .flatten()
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect();
        subs.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut rows_stmt = db.prepare("SELECT record FROM provider_subagent_rows WHERE agent_id = ?1 AND subagent_id = ?2 ORDER BY seq")?;
        let mut out = Vec::new();
        for sub in subs {
            let rows = rows_stmt.query_map(params![agent_id, sub.id], |r| r.get::<_, String>(0))?;
            let rows: Vec<TimelineRow> = rows
                .flatten()
                .filter_map(|j| serde_json::from_str(&j).ok())
                .collect();
            out.push((sub, rows));
        }
        Ok(out)
    }

    pub fn delete_subagent(&self, agent_id: &str, subagent_id: &str) -> Result<(), StoreError> {
        self.db().execute(
            "DELETE FROM provider_subagents WHERE agent_id = ?1 AND id = ?2",
            params![agent_id, subagent_id],
        )?;
        self.db().execute(
            "DELETE FROM provider_subagent_rows WHERE agent_id = ?1 AND subagent_id = ?2",
            params![agent_id, subagent_id],
        )?;
        Ok(())
    }

    pub fn delete_subagents(&self, agent_id: &str) -> Result<(), StoreError> {
        self.db().execute(
            "DELETE FROM provider_subagents WHERE agent_id = ?1",
            params![agent_id],
        )?;
        self.db().execute(
            "DELETE FROM provider_subagent_rows WHERE agent_id = ?1",
            params![agent_id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucina_agents::workspace::WorkspaceKind;
    use lucina_agents::TimelineItem;

    fn open(dir: &tempfile::TempDir) -> Store {
        Store::open(dir.path()).unwrap()
    }

    fn row(seq: u64, text: &str) -> TimelineRow {
        TimelineRow {
            seq,
            timestamp: "2026-12-21T00:00:00.000Z".to_string(),
            item: TimelineItem::AssistantMessage {
                text: text.to_string(),
                message_id: None,
            },
            turn_id: None,
        }
    }

    fn text(row: &TimelineRow) -> String {
        match &row.item {
            TimelineItem::AssistantMessage { text, .. } => text.clone(),
            other => format!("{other:?}"),
        }
    }

    fn seqs(rows: &[TimelineRow]) -> Vec<u64> {
        rows.iter().map(|r| r.seq).collect()
    }

    fn record(id: &str, status: AgentStatus, created_at: &str) -> AgentRecord {
        AgentRecord {
            id: id.to_string(),
            provider: "mock".to_string(),
            cwd: std::env::temp_dir().display().to_string(),
            workspace_id: None,
            workspace_assigned: false,
            created_at: created_at.to_string(),
            updated_at: created_at.to_string(),
            last_activity_at: None,
            last_user_message_at: None,
            title: None,
            labels: Default::default(),
            last_status: status,
            last_mode_id: None,
            config: Default::default(),
            runtime_info: None,
            persistence: None,
            last_error: None,
            last_usage: None,
            requires_attention: false,
            attention_reason: None,
            attention_timestamp: None,
            internal: false,
            archived_at: None,
            idempotency_key: None,
            epoch: "e1".to_string(),
            gate: None,
            gate_request: None,
            external: false,
            owner_device_id: None,
            host: None,
            seed_context: None,
            guidelines_hash: None,
            project_memory_hash: None,
        }
    }

    fn workspace(id: &str, cwd: &str) -> WorkspaceRecord {
        WorkspaceRecord {
            workspace_id: id.to_string(),
            project_id: "prj_0123456789abcdef".to_string(),
            cwd: cwd.to_string(),
            kind: WorkspaceKind::Worktree,
            display_name: id.to_string(),
            title: None,
            branch: None,
            base_ref: None,
            base_sha: None,
            main_repo_root: None,
            owned_worktree: true,
            created_at: "2026-12-01T00:00:00.000Z".to_string(),
            updated_at: "2026-12-01T00:00:00.000Z".to_string(),
            archived_at: None,
            pinned_at: None,
            labels: Vec::new(),
            untrusted_source: None,
            background: false,
            setup: None,
            port: None,
            auto_name: None,
            removed_reason: None,
            parent_workspace_id: None,
            auto_created: false,
        }
    }

    fn days_ago(n: i64) -> String {
        (Utc::now() - chrono::Duration::days(n))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    /// The hygiene pragmas are in effect on a database this crate makes (LA-C169, P1-11B).
    #[test]
    fn the_database_hygiene_pragmas_are_set() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        s.with_db(|c| {
            let mode: String = c
                .query_row("PRAGMA journal_mode", params![], |r| r.get(0))
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
            let pragma = |sql: &str| -> i64 { c.query_row(sql, params![], |r| r.get(0)).unwrap() };
            assert_eq!(pragma("PRAGMA synchronous"), 1, "NORMAL");
            assert_eq!(pragma("PRAGMA busy_timeout"), 5000);
            assert_eq!(pragma("PRAGMA wal_autocheckpoint"), 1000);
            assert_eq!(pragma("PRAGMA journal_size_limit"), 67108864);
            assert_eq!(pragma("PRAGMA auto_vacuum"), 2, "INCREMENTAL");
        });
    }

    /// `maintenance` empties the write-ahead log and can be run again (LA-C169, P1-11B).
    #[test]
    fn maintenance_empties_the_write_ahead_log() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        for i in 0..60 {
            s.save(&record(
                &format!("agt-{i:02}"),
                AgentStatus::Idle,
                "2026-12-01T00:00:00.000Z",
            ))
            .unwrap();
        }
        for seq in 1..=60 {
            s.append_row("agt-01", &row(seq, "m")).unwrap();
        }
        s.delete("agt-02").unwrap();
        let wal = dir.path().join("agents.db-wal");
        assert!(wal.exists(), "the database is in WAL mode");
        assert!(
            wal.metadata().unwrap().len() > 0,
            "the writes are in the log"
        );
        s.maintenance().unwrap();
        assert_eq!(wal.metadata().unwrap().len(), 0, "TRUNCATE emptied the log");
        s.maintenance().unwrap();
        assert_eq!(wal.metadata().unwrap().len(), 0);
        // A checkpoint moves the pages to the database; it drops none of them.
        assert_eq!(seqs(&s.load_rows("agt-01").unwrap()).len(), 60);
        assert_eq!(s.load_all().unwrap().len(), 59);
    }

    /// The tail of a timeline is its newest rows, oldest first, at most `limit` of them
    /// (LA-C169, P1-11A).
    #[test]
    fn the_tail_is_the_newest_rows_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        assert!(
            s.load_rows_tail("agt-1", 10).unwrap().is_empty(),
            "no timeline yet"
        );
        assert!(
            s.load_rows_tail("agt-1", 0).unwrap().is_empty(),
            "nothing was asked for"
        );
        for seq in 1..=60 {
            s.append_row("agt-1", &row(seq, &format!("m{seq}")))
                .unwrap();
        }
        assert_eq!(
            seqs(&s.load_rows_tail("agt-1", 5).unwrap()),
            vec![56, 57, 58, 59, 60]
        );
        assert_eq!(seqs(&s.load_rows_tail("agt-1", 1).unwrap()), vec![60]);
        let all = s.load_rows("agt-1").unwrap();
        assert_eq!(seqs(&s.load_rows_tail("agt-1", 60).unwrap()), seqs(&all));
        assert_eq!(
            seqs(&s.load_rows_tail("agt-1", 500).unwrap()),
            seqs(&all),
            "more than the timeline holds"
        );
        assert_eq!(text(&s.load_rows_tail("agt-1", 2).unwrap()[0]), "m59");
    }

    /// A timeline much bigger than the read window: the newest rows come back without the file
    /// being read whole (LA-C169, P1-11A).
    #[test]
    fn a_long_tail_is_read_from_the_end_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        // 400 rows of a kilobyte each, so the file is several 64 KiB chunks long.
        for seq in 1..=400u64 {
            let pad = "x".repeat(1000 + (seq % 37) as usize);
            s.append_row("agt-1", &row(seq, &pad)).unwrap();
        }
        let path = s.timeline_path("agt-1").unwrap();
        assert!(
            path.metadata().unwrap().len() > 4 * 64 * 1024,
            "more than a chunk"
        );
        let rows = s.load_rows_tail("agt-1", 200).unwrap();
        assert_eq!(rows.len(), 200);
        assert_eq!(seqs(&rows).first(), Some(&201), "the newest 200 of 400");
        assert_eq!(seqs(&rows).last(), Some(&400));
        assert!(
            seqs(&rows).windows(2).all(|w| w[1] == w[0] + 1),
            "contiguous, oldest first"
        );
        assert_eq!(seqs(&s.load_rows("agt-1").unwrap()).len(), 400);
    }

    /// A crash mid-write leaves a torn last line: it is not a row, and the rows before it are
    /// (LA-C169, P1-11A).
    #[test]
    fn a_torn_last_line_is_not_a_row() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        for seq in 1..=5 {
            s.append_row("agt-1", &row(seq, &format!("m{seq}")))
                .unwrap();
        }
        let path = s.timeline_path("agt-1").unwrap();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"{\"seq\":6,\"timestamp\":\"2026-12-21T00:00:00.00Z\",\"ite")
            .unwrap();
        f.flush().unwrap();
        drop(f);
        assert_eq!(seqs(&s.load_rows_tail("agt-1", 3).unwrap()), vec![3, 4, 5]);
        assert_eq!(
            seqs(&s.load_rows_tail("agt-1", 10).unwrap()),
            vec![1, 2, 3, 4, 5]
        );
        assert_eq!(seqs(&s.load_rows("agt-1").unwrap()), vec![1, 2, 3, 4, 5]);
    }

    /// Rows past a sequence number, streamed from the start of the file (LA-C169, P1-11A).
    #[test]
    fn rows_past_a_sequence_are_read_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        assert!(s.load_rows_from("agt-1", 0, 5).unwrap().is_empty());
        for seq in 1..=10 {
            s.append_row("agt-1", &row(seq, &format!("m{seq}")))
                .unwrap();
        }
        assert_eq!(
            seqs(&s.load_rows_from("agt-1", 0, 4).unwrap()),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            seqs(&s.load_rows_from("agt-1", 4, 3).unwrap()),
            vec![5, 6, 7]
        );
        assert_eq!(
            seqs(&s.load_rows_from("agt-1", 7, 10).unwrap()),
            vec![8, 9, 10]
        );
        assert!(s.load_rows_from("agt-1", 10, 10).unwrap().is_empty());
        assert!(s.load_rows_from("agt-1", 0, 0).unwrap().is_empty());
        // A row the file cannot parse is skipped, not an error.
        let path = s.timeline_path("agt-1").unwrap();
        let mut lines = std::fs::read_to_string(&path).unwrap();
        lines.insert_str(0, "{\"seq\":99,\"timestamp\":broken}\n");
        std::fs::write(&path, lines).unwrap();
        assert_eq!(
            seqs(&s.load_rows_from("agt-1", 0, 3).unwrap()),
            vec![1, 2, 3]
        );
    }

    /// A rewind replaces the window of rows an agent holds; the rows older than it stay on disk
    /// (LA-C169, P1-11A).
    #[test]
    fn a_replaced_timeline_keeps_the_older_rows() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        for seq in 1..=10 {
            s.append_row("agt-1", &row(seq, &format!("m{seq}")))
                .unwrap();
        }
        s.replace_rows("agt-1", &[row(3, "a"), row(4, "b")])
            .unwrap();
        let rows = s.load_rows("agt-1").unwrap();
        assert_eq!(seqs(&rows), vec![1, 2, 3, 4]);
        assert_eq!(
            (text(&rows[2]), text(&rows[3])),
            ("a".to_string(), "b".to_string())
        );
        // An unreadable older line stays: losing it would be worse than keeping it.
        let path = s.timeline_path("agt-1").unwrap();
        let broken = "{\"type\":\"assistant_mess";
        let keep = serde_json::to_string(&row(1, "keep")).unwrap();
        let mid = serde_json::to_string(&row(2, "mid")).unwrap();
        std::fs::write(
            &path,
            format!(
                "{keep}\n{broken}\n{mid}\n{}\n",
                serde_json::to_string(&row(9, "newer")).unwrap()
            ),
        )
        .unwrap();
        s.replace_rows("agt-1", &[row(3, "a")]).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let stored: Vec<&str> = raw.lines().collect();
        assert_eq!(
            stored.len(),
            4,
            "the older rows, the unreadable one and the replacement"
        );
        assert_eq!(stored[0], keep);
        assert_eq!(stored[1], broken);
        assert_eq!(stored[2], mid);
        assert_eq!(seqs(&s.load_rows("agt-1").unwrap()), vec![1, 2, 3]);
        // An empty replacement leaves the timeline empty: a rewind that took everything back.
        s.replace_rows("agt-1", &[]).unwrap();
        assert!(s.load_rows("agt-1").unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 0);
        // A timeline that was never written is simply created.
        s.replace_rows("agt-2", &[row(1, "x")]).unwrap();
        assert_eq!(seqs(&s.load_rows("agt-2").unwrap()), vec![1]);
    }

    /// The workspace rows whose directory is gone from disk and that no live agent names are
    /// dropped (LA-C169, P1-11B).
    #[test]
    fn workspaces_whose_directory_is_gone_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        let gone = dir.path().join("wt-gone");
        let here = dir.path().join("wt-here");
        std::fs::create_dir(&here).unwrap();
        s.save_workspace(&workspace("wks-gone", gone.to_str().unwrap()))
            .unwrap();
        s.save_workspace(&workspace("wks-here", here.to_str().unwrap()))
            .unwrap();
        s.save_workspace(&workspace("wks-live", gone.to_str().unwrap()))
            .unwrap();
        s.save_workspace(&workspace("wks-empty", "")).unwrap();
        let active = HashSet::from(["wks-live".to_string()]);
        assert_eq!(
            s.prune_orphaned_workspaces(&active).unwrap(),
            vec!["wks-gone".to_string()]
        );
        let mut left: Vec<String> = s
            .load_workspaces()
            .unwrap()
            .iter()
            .map(|w| w.workspace_id.clone())
            .collect();
        left.sort();
        assert_eq!(left, vec!["wks-empty", "wks-here", "wks-live"]);
        assert!(s.delete_workspace("wks-here").is_ok());
        assert_eq!(s.load_workspaces().unwrap().len(), 2);
    }

    /// Ended agents past their retention are dropped, timeline and all; the rest are not
    /// (LA-C169, P1-11B).
    #[test]
    fn ended_agents_past_their_retention_are_dropped() {
        assert_eq!((AGENT_RETENTION_DAYS, AGENT_KEEP_MIN), (30, 200));
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        let old = days_ago(60);
        let recent = days_ago(1);
        s.save(&record("agt-closed", AgentStatus::Closed, &old))
            .unwrap();
        s.append_row("agt-closed", &row(1, "m")).unwrap();
        s.save(&record("agt-idle", AgentStatus::Idle, &old))
            .unwrap();
        s.append_row("agt-idle", &row(1, "m")).unwrap();
        let mut archived = record("agt-archived", AgentStatus::Idle, &old);
        archived.archived_at = Some(old.clone());
        s.save(&archived).unwrap();
        s.save(&record("agt-recent", AgentStatus::Closed, &recent))
            .unwrap();
        s.save(&record("agt-broken", AgentStatus::Closed, "yesterday"))
            .unwrap();
        let mut dropped = s.prune_old_agents(AGENT_RETENTION_DAYS, 0).unwrap();
        dropped.sort();
        assert_eq!(
            dropped,
            vec!["agt-archived".to_string(), "agt-closed".to_string()]
        );
        assert!(
            !s.timeline_path("agt-closed").unwrap().exists(),
            "the timeline of a dropped agent goes with it"
        );
        assert_eq!(s.load_rows("agt-idle").unwrap().len(), 1);
        let mut left: Vec<String> = s.load_all().unwrap().iter().map(|r| r.id.clone()).collect();
        left.sort();
        assert_eq!(left, vec!["agt-broken", "agt-idle", "agt-recent"]);
    }

    /// The newest `keep_min` agents are kept whatever their age (LA-C169, P1-11B).
    #[test]
    fn the_newest_agents_are_kept_whatever_their_age() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        // 250 ended agents: `agt-000` is the oldest at 310 days, `agt-249` the newest at 61.
        for i in 0..250u32 {
            s.save(&record(
                &format!("agt-{i:03}"),
                AgentStatus::Closed,
                &days_ago((310 - i) as i64),
            ))
            .unwrap();
        }
        let dropped = s
            .prune_old_agents(AGENT_RETENTION_DAYS, AGENT_KEEP_MIN)
            .unwrap();
        assert_eq!(dropped.len(), 50);
        let left: HashSet<String> = s.load_all().unwrap().iter().map(|r| r.id.clone()).collect();
        assert_eq!(left.len(), 200);
        assert!(left.contains("agt-050") && left.contains("agt-249"));
        assert!(!left.contains("agt-049") && !left.contains("agt-000"));
    }
}

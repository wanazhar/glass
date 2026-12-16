//! Append-only product rows beside the small durable document.
//!
//! The JSON document remains the revisioned control point, while bulky rows
//! that are written far more often than they are read live in one SQLite
//! database beside it. Rows are still whole JSON values: the storage layout can
//! evolve without inventing a second schema for every transcript or council
//! field, and exports/backups continue to serialize the complete in-memory
//! product state.

use crate::MarbleError;
use crate::state::{ProductState, TranscriptEntry};
use crate::store::STATE_FILE;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::Duration;

/// SQLite database beside `product-state.json` holding append-only rows.
pub const STATE_SIDECAR_FILE: &str = "product-state.sqlite3";

const ACTIVE_TRANSCRIPT_OWNER: &str = "";
const BUSY_TIMEOUT: Duration = Duration::from_millis(1_000);

type Fingerprint = [u8; 32];

#[derive(Debug, Default)]
struct SidecarCache {
    transcript: HashMap<String, Fingerprint>,
    outcomes: HashMap<String, Fingerprint>,
    councils: HashMap<String, Fingerprint>,
    hydrated: bool,
}

#[derive(Debug)]
struct RowImage {
    key: String,
    owner: String,
    position: usize,
    json: String,
    fingerprint: Fingerprint,
}

impl RowImage {
    fn fingerprints(rows: &[RowImage]) -> HashMap<String, Fingerprint> {
        rows.iter()
            .map(|row| (row.key.clone(), row.fingerprint))
            .collect()
    }
}

/// SQLite row store shared by clones of one `StateStore`.
pub(crate) struct StateSidecar {
    path: PathBuf,
    connection: Mutex<Option<Connection>>,
    cache: RwLock<SidecarCache>,
}

impl std::fmt::Debug for StateSidecar {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StateSidecar")
            .field("path", &self.path)
            .finish()
    }
}

fn sql(context: &str, error: rusqlite::Error) -> MarbleError {
    MarbleError::Protocol(format!("{context}: {error}"))
}

fn fingerprint(owner: &str, position: usize, json: &str) -> Fingerprint {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    digest.update(owner.as_bytes());
    digest.update(&[0]);
    digest.update(position.to_string().as_bytes());
    digest.update(&[0]);
    digest.update(json.as_bytes());
    let output = digest.finish();
    let mut fingerprint = [0; 32];
    fingerprint.copy_from_slice(output.as_ref());
    fingerprint
}

fn serialize_row<T: Serialize>(value: &T, context: &str) -> Result<String, MarbleError> {
    serde_json::to_string(value)
        .map_err(|error| MarbleError::Protocol(format!("cannot encode {context}: {error}")))
}

fn row_image(key: String, owner: String, position: usize, json: String) -> RowImage {
    let fingerprint = fingerprint(&owner, position, &json);
    RowImage {
        key,
        owner,
        position,
        json,
        fingerprint,
    }
}

fn keyed_rows<'a, T, F>(
    values: impl Iterator<Item = (usize, &'a T)>,
    owner: &str,
    id: F,
    context: &str,
    rows: &mut Vec<RowImage>,
) -> Result<(), MarbleError>
where
    T: Serialize + 'a,
    F: Fn(&T) -> &str,
{
    let mut occurrences: HashMap<String, usize> = HashMap::new();
    for (position, value) in values {
        let id = id(value);
        let occurrence = occurrences.entry(id.to_string()).or_insert(0);
        let key = serde_json::json!([owner, id, occurrence]).to_string();
        *occurrence += 1;
        let json = serialize_row(value, context)?;
        rows.push(row_image(key, owner.into(), position, json));
    }
    Ok(())
}

fn transcript_rows(state: &ProductState) -> Result<Vec<RowImage>, MarbleError> {
    let mut rows = Vec::new();
    keyed_rows(
        state.transcript.iter().enumerate(),
        ACTIVE_TRANSCRIPT_OWNER,
        |entry: &TranscriptEntry| entry.id.as_str(),
        "transcript entry",
        &mut rows,
    )?;
    for deleted in &state.deleted_chats {
        keyed_rows(
            deleted.transcript.iter().enumerate(),
            &deleted.id,
            |entry: &TranscriptEntry| entry.id.as_str(),
            "deleted transcript entry",
            &mut rows,
        )?;
    }
    Ok(rows)
}

fn outcome_rows(state: &ProductState) -> Result<Vec<RowImage>, MarbleError> {
    let mut rows = Vec::new();
    keyed_rows(
        state.learning.outcomes.iter().enumerate(),
        ACTIVE_TRANSCRIPT_OWNER,
        |outcome: &crate::learning::TaskOutcome| outcome.task_id.as_str(),
        "task outcome",
        &mut rows,
    )?;
    Ok(rows)
}

fn council_rows(state: &ProductState) -> Result<Vec<RowImage>, MarbleError> {
    let mut rows = Vec::new();
    keyed_rows(
        state.councils.iter().enumerate(),
        ACTIVE_TRANSCRIPT_OWNER,
        |council: &crate::council::Council| council.id.as_str(),
        "council",
        &mut rows,
    )?;
    Ok(rows)
}

fn open_connection(path: &Path) -> Result<Connection, MarbleError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(MarbleError::Io)?;
    }
    let connection = Connection::open(path)
        .map_err(|error| sql("cannot open marble append-only state", error))?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| sql("cannot configure marble append-only state", error))?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|error| sql("cannot enable append-only state journaling", error))?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(|error| sql("cannot enable durable append-only commits", error))?;
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|error| sql("cannot read append-only state schema version", error))?;
    if version > 1 {
        return Err(MarbleError::Protocol(format!(
            "append-only state schema version {version} is newer than this host supports"
        )));
    }
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS transcript_entries (
                row_key TEXT PRIMARY KEY,
                owner TEXT NOT NULL,
                position INTEGER NOT NULL,
                json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS transcript_entries_owner_position
                ON transcript_entries(owner, position);
            CREATE TABLE IF NOT EXISTS task_outcomes (
                row_key TEXT PRIMARY KEY,
                position INTEGER NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS councils (
                row_key TEXT PRIMARY KEY,
                position INTEGER NOT NULL,
                json TEXT NOT NULL
            );",
        )
        .map_err(|error| sql("cannot initialize marble append-only state", error))?;
    if version == 0 {
        connection
            .pragma_update(None, "user_version", 1)
            .map_err(|error| sql("cannot write append-only state schema version", error))?;
    }
    Ok(connection)
}

fn row_fingerprint(owner: &str, position: i64, json: &str) -> Result<Fingerprint, MarbleError> {
    let position = usize::try_from(position).map_err(|_| {
        MarbleError::Protocol("append-only state contains a negative row position".into())
    })?;
    Ok(fingerprint(owner, position, json))
}

fn path_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut source_name = path.as_os_str().to_os_string();
    source_name.push(suffix);
    PathBuf::from(source_name)
}

impl StateSidecar {
    pub(crate) fn for_document(path: &Path) -> Self {
        let path = if path.file_name().is_some_and(|name| name == STATE_FILE) {
            path.with_file_name(STATE_SIDECAR_FILE)
        } else {
            path.with_extension("sqlite3")
        };
        Self {
            path,
            connection: Mutex::new(None),
            cache: RwLock::new(SidecarCache::default()),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn exists(&self) -> bool {
        ["", "-wal", "-shm"]
            .iter()
            .any(|suffix| path_with_suffix(&self.path, suffix).exists())
    }

    pub(crate) fn database_file_exists(&self) -> bool {
        self.path.exists()
    }

    pub(crate) fn revision(&self) -> Result<Option<u64>, MarbleError> {
        let guard = self.connection()?;
        let Some(connection) = guard.as_ref() else {
            return Ok(None);
        };
        Self::read_revision(connection)
    }

    /// Move the database and its WAL companions aside before restoring a
    /// self-contained backup. Renaming preserves the damaged bytes without
    /// letting the next save keep writing to them.
    pub(crate) fn move_aside(&self, stamp: u64) -> Result<(), MarbleError> {
        self.move_aside_named(stamp, "corrupt")
    }

    pub(crate) fn move_aside_replaced(&self, stamp: u64) -> Result<(), MarbleError> {
        self.move_aside_named(stamp, "replaced")
    }

    fn move_aside_named(&self, stamp: u64, reason: &str) -> Result<(), MarbleError> {
        {
            let mut guard = self
                .connection
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *guard = None;
        }
        *self
            .cache
            .write()
            .unwrap_or_else(|error| error.into_inner()) = SidecarCache::default();
        let stem = self
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "product-state".into());
        let extension = self
            .path
            .extension()
            .map(|extension| extension.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sqlite3".into());
        for suffix in ["", "-wal", "-shm"] {
            let source = path_with_suffix(&self.path, suffix);
            if !source.exists() {
                continue;
            }
            let destination = self
                .path
                .with_file_name(format!("{stem}.{reason}-{stamp}.{extension}{suffix}"));
            fs::rename(&source, &destination).map_err(MarbleError::Io)?;
        }
        Ok(())
    }

    fn connection(&self) -> Result<std::sync::MutexGuard<'_, Option<Connection>>, MarbleError> {
        let mut guard = self
            .connection
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !self.path.exists() {
            if guard.is_some() {
                *guard = None;
            }
            *self
                .cache
                .write()
                .unwrap_or_else(|error| error.into_inner()) = SidecarCache::default();
        }
        if guard.is_none() && self.path.exists() {
            *guard = Some(open_connection(&self.path)?);
        }
        Ok(guard)
    }

    fn writable_connection(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, Option<Connection>>, MarbleError> {
        let mut guard = self
            .connection
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !self.path.exists() {
            if guard.is_some() {
                *guard = None;
            }
            *self
                .cache
                .write()
                .unwrap_or_else(|error| error.into_inner()) = SidecarCache::default();
        }
        if guard.is_none() {
            *guard = Some(open_connection(&self.path)?);
        }
        Ok(guard)
    }

    fn hydrate_cache(connection: &Connection, cache: &mut SidecarCache) -> Result<(), MarbleError> {
        if cache.hydrated {
            return Ok(());
        }
        cache.transcript = {
            let mut statement = connection
                .prepare("SELECT row_key, owner, position, json FROM transcript_entries")
                .map_err(|error| sql("cannot read append-only transcript rows", error))?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(|error| sql("cannot read append-only transcript rows", error))?;
            let mut fingerprints = HashMap::new();
            for row in rows {
                let (key, owner, position, json) =
                    row.map_err(|error| sql("cannot read append-only transcript rows", error))?;
                let fingerprint = row_fingerprint(&owner, position, &json)?;
                fingerprints.insert(key, fingerprint);
            }
            fingerprints
        };
        cache.outcomes = Self::simple_fingerprints(connection, "task_outcomes")?;
        cache.councils = Self::simple_fingerprints(connection, "councils")?;
        cache.hydrated = true;
        Ok(())
    }

    fn simple_fingerprints(
        connection: &Connection,
        table: &str,
    ) -> Result<HashMap<String, Fingerprint>, MarbleError> {
        let sql_text = format!("SELECT row_key, position, json FROM {table}");
        let mut statement = connection
            .prepare(&sql_text)
            .map_err(|error| sql("cannot read append-only rows", error))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| sql("cannot read append-only rows", error))?;
        let mut fingerprints = HashMap::new();
        for row in rows {
            let (key, position, json) =
                row.map_err(|error| sql("cannot read append-only rows", error))?;
            let fingerprint = row_fingerprint(ACTIVE_TRANSCRIPT_OWNER, position, &json)?;
            fingerprints.insert(key, fingerprint);
        }
        Ok(fingerprints)
    }

    fn read_revision(connection: &Connection) -> Result<Option<u64>, MarbleError> {
        let mut statement = connection
            .prepare("SELECT value FROM meta WHERE key = 'revision'")
            .map_err(|error| sql("cannot read append-only state revision", error))?;
        let value = statement
            .query_row([], |row| row.get::<_, String>(0))
            .optional()
            .map_err(|error| sql("cannot read append-only state revision", error))?;
        value
            .map(|value| {
                value.parse::<u64>().map_err(|_| {
                    MarbleError::Protocol("append-only state revision is not a number".into())
                })
            })
            .transpose()
    }

    /// Load the authoritative small document and its sidecar rows.
    ///
    /// The document bytes are committed in the same SQLite transaction as the
    /// rows they describe. `product-state.json` is only a compatibility
    /// snapshot, so a crash after the commit but before that snapshot is
    /// replaced cannot split one revision across the two files.
    pub(crate) fn load_document(&self) -> Result<Option<ProductState>, MarbleError> {
        let guard = self.connection()?;
        let Some(connection) = guard.as_ref() else {
            return Ok(None);
        };
        let revision = Self::read_revision(connection)?.ok_or_else(|| {
            MarbleError::Protocol(format!(
                "{} has no append-only state revision",
                self.path.display()
            ))
        })?;
        let mut statement = connection
            .prepare("SELECT value FROM meta WHERE key = 'document'")
            .map_err(|error| sql("cannot read append-only product document", error))?;
        let encoded = statement
            .query_row([], |row| row.get::<_, String>(0))
            .optional()
            .map_err(|error| sql("cannot read append-only product document", error))?
            .ok_or_else(|| {
                MarbleError::Protocol(format!(
                    "{} has no append-only product document",
                    self.path.display()
                ))
            })?;
        let mut state: ProductState = serde_json::from_str(&encoded).map_err(|error| {
            MarbleError::Protocol(format!(
                "cannot decode append-only product document: {error}"
            ))
        })?;
        if state.revision != revision {
            return Err(MarbleError::Protocol(format!(
                "append-only product document revision {} does not match state revision {revision}",
                state.revision
            )));
        }
        Self::load_rows(connection, &mut state)?;
        let mut cache = self
            .cache
            .write()
            .unwrap_or_else(|error| error.into_inner());
        cache.hydrated = false;
        Self::hydrate_cache(connection, &mut cache)?;
        Ok(Some(state))
    }

    fn load_rows(connection: &Connection, state: &mut ProductState) -> Result<(), MarbleError> {
        let transcript: Vec<(String, i64, String)> = {
            let mut statement = connection
                .prepare(
                    "SELECT owner, position, json FROM transcript_entries
                     ORDER BY owner, position",
                )
                .map_err(|error| sql("cannot read append-only transcript rows", error))?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(|error| sql("cannot read append-only transcript rows", error))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|error| sql("cannot read append-only transcript rows", error))?
        };
        for (owner, _, json) in transcript {
            let entry: TranscriptEntry = serde_json::from_str(&json).map_err(|error| {
                MarbleError::Protocol(format!(
                    "cannot decode append-only transcript entry: {error}"
                ))
            })?;
            if owner == ACTIVE_TRANSCRIPT_OWNER {
                state.transcript.push(entry);
            } else {
                let Some(deleted) = state
                    .deleted_chats
                    .iter_mut()
                    .find(|deleted| deleted.id == owner)
                else {
                    return Err(MarbleError::Protocol(format!(
                        "append-only transcript rows reference missing deleted chat {owner}"
                    )));
                };
                deleted.transcript.push(entry);
            }
        }

        state.learning.outcomes = Self::simple_rows(connection, "task_outcomes")?;
        state.councils = Self::simple_rows(connection, "councils")?;
        Ok(())
    }

    fn simple_rows<T>(connection: &Connection, table: &str) -> Result<Vec<T>, MarbleError>
    where
        T: serde::de::DeserializeOwned,
    {
        let sql_text = format!("SELECT json FROM {table} ORDER BY position");
        let mut statement = connection
            .prepare(&sql_text)
            .map_err(|error| sql("cannot read append-only rows", error))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| sql("cannot read append-only rows", error))?;
        let mut values = Vec::new();
        for row in rows {
            let json = row.map_err(|error| sql("cannot read append-only rows", error))?;
            values.push(serde_json::from_str(&json).map_err(|error| {
                MarbleError::Protocol(format!("cannot decode append-only row: {error}"))
            })?);
        }
        Ok(values)
    }

    /// Synchronize the row tables with one durable in-memory revision.
    ///
    /// Unchanged rows are recognized by a fingerprint of owner, position, and
    /// compact JSON, so an ordinary save writes only rows that actually moved
    /// or changed. Once the SQLite transaction commits it is authoritative,
    /// even if replacing the compatibility JSON snapshot afterwards fails.
    pub(crate) fn sync(&self, state: &ProductState, document: &[u8]) -> Result<(), MarbleError> {
        let transcript = transcript_rows(state)?;
        let outcomes = outcome_rows(state)?;
        let councils = council_rows(state)?;
        let transcript_image = RowImage::fingerprints(&transcript);
        let outcome_image = RowImage::fingerprints(&outcomes);
        let council_image = RowImage::fingerprints(&councils);

        let mut guard = self.writable_connection()?;
        let connection = guard.as_mut().ok_or_else(|| {
            MarbleError::Protocol("append-only state connection was not opened".into())
        })?;
        let mut cache = self
            .cache
            .write()
            .unwrap_or_else(|error| error.into_inner());
        Self::hydrate_cache(connection, &mut cache)?;

        let transcript_keys: HashSet<&str> =
            transcript.iter().map(|row| row.key.as_str()).collect();
        let transcript_deletes: Vec<String> = cache
            .transcript
            .keys()
            .filter(|key| !transcript_keys.contains(key.as_str()))
            .cloned()
            .collect();
        let transcript_writes: Vec<&RowImage> = transcript
            .iter()
            .filter(|row| cache.transcript.get(&row.key) != Some(&row.fingerprint))
            .collect();
        let outcome_keys: HashSet<&str> = outcomes.iter().map(|row| row.key.as_str()).collect();
        let outcome_deletes: Vec<String> = cache
            .outcomes
            .keys()
            .filter(|key| !outcome_keys.contains(key.as_str()))
            .cloned()
            .collect();
        let outcome_writes: Vec<&RowImage> = outcomes
            .iter()
            .filter(|row| cache.outcomes.get(&row.key) != Some(&row.fingerprint))
            .collect();
        let council_keys: HashSet<&str> = councils.iter().map(|row| row.key.as_str()).collect();
        let council_deletes: Vec<String> = cache
            .councils
            .keys()
            .filter(|key| !council_keys.contains(key.as_str()))
            .cloned()
            .collect();
        let council_writes: Vec<&RowImage> = councils
            .iter()
            .filter(|row| cache.councils.get(&row.key) != Some(&row.fingerprint))
            .collect();

        let document = std::str::from_utf8(document).map_err(|_| {
            MarbleError::Protocol("product state document is not UTF-8 JSON".into())
        })?;
        let transaction = connection
            .transaction()
            .map_err(|error| sql("cannot start append-only state transaction", error))?;
        for key in transcript_deletes {
            transaction
                .execute(
                    "DELETE FROM transcript_entries WHERE row_key = ?1",
                    params![key],
                )
                .map_err(|error| sql("cannot delete append-only transcript row", error))?;
        }
        for row in transcript_writes {
            transaction
                .execute(
                    "INSERT INTO transcript_entries (row_key, owner, position, json)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(row_key) DO UPDATE SET
                        owner = excluded.owner,
                        position = excluded.position,
                        json = excluded.json",
                    params![row.key, row.owner, row.position as i64, row.json],
                )
                .map_err(|error| sql("cannot write append-only transcript row", error))?;
        }
        Self::sync_simple_rows(
            &transaction,
            "task_outcomes",
            outcome_deletes,
            outcome_writes,
        )?;
        Self::sync_simple_rows(&transaction, "councils", council_deletes, council_writes)?;
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES ('revision', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![state.revision.to_string()],
            )
            .map_err(|error| sql("cannot write append-only state revision", error))?;
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES ('document', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![document],
            )
            .map_err(|error| sql("cannot write append-only product document", error))?;
        transaction
            .commit()
            .map_err(|error| sql("cannot commit append-only state", error))?;
        cache.transcript = transcript_image;
        cache.outcomes = outcome_image;
        cache.councils = council_image;
        cache.hydrated = true;
        Ok(())
    }

    fn sync_simple_rows(
        transaction: &rusqlite::Transaction<'_>,
        table: &str,
        deletes: Vec<String>,
        writes: Vec<&RowImage>,
    ) -> Result<(), MarbleError> {
        let delete_sql = format!("DELETE FROM {table} WHERE row_key = ?1");
        let write_sql = format!(
            "INSERT INTO {table} (row_key, position, json)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(row_key) DO UPDATE SET
                position = excluded.position,
                json = excluded.json"
        );
        for key in deletes {
            transaction
                .execute(&delete_sql, params![key])
                .map_err(|error| sql("cannot delete append-only row", error))?;
        }
        for row in writes {
            transaction
                .execute(&write_sql, params![row.key, row.position as i64, row.json])
                .map_err(|error| sql("cannot write append-only row", error))?;
        }
        Ok(())
    }
}

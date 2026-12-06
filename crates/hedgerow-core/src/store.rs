//! SQLite-backed local history: devices, contacts, channels, and messages.
//!
//! Every row is scoped by `node_id`, the 64-hex public key of the radio.
//! The store is the only copy of messages already drained from the radio's
//! queue, so it is history, not a cache: future schema versions migrate
//! forward and tables are never dropped.
//!
//! Channel conversations are keyed by the slot's occupant, not the slot
//! index: the stored thread key of a channel is the 32-hex secret of the
//! channel currently stored at that slot, or `idx:<n>` when the slot has no
//! stored channel. Every method taking a channel [`ThreadId`] resolves it
//! that way at call time.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Type;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, StatementStatus, TransactionBehavior, params,
};

use crate::error::{Error, Result};
use crate::model::{
    Channel, Contact, ContactKind, DeliveryStatus, DeviceInfo, Direction, Message, MessagePage,
    NewMessage, NotifyMode, SearchHit, SearchSnapshot, StoreRevisionsSnapshot, StoreSnapshot,
    ThreadId, ThreadSummary,
};
use crate::text;

/// Version of the table layout below; stored in `meta` as `schema_version`.
const SCHEMA_VERSION: u32 = 3;

/// Prefix of the fallback thread key for a slot with no stored channel.
const SLOT_KEY_PREFIX: &str = "idx:";

/// Column list matching [`message_from_row`].
macro_rules! message_cols {
    () => {
        "id, direction, sender, text, sender_ts, received_at, path_len, snr, status"
    };
}

/// SQL for loading the newest page of messages in one thread.
const MESSAGES_SQL: &str = concat!(
    "SELECT ",
    message_cols!(),
    " FROM messages WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3 \
     ORDER BY id DESC LIMIT ?4"
);

/// SQL for loading messages of one thread strictly newer than a known row id.
const MESSAGES_SINCE_SQL: &str = concat!(
    "SELECT ",
    message_cols!(),
    " FROM messages INDEXED BY messages_thread_id \
     WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3 AND id > ?4 \
     ORDER BY id ASC"
);

/// SQL for loading one message by id.
const MESSAGE_BY_ID_SQL: &str = concat!(
    "SELECT ",
    message_cols!(),
    ", thread_kind, thread_key FROM messages WHERE node_id = ?1 AND id = ?2"
);

/// SQL for searching addressable messages newest first without FTS5 (short
/// queries or queries containing NUL), forcing `messages_node_id` to avoid
/// temp B-tree sorts and `messages_ack`.
const SEARCH_SQL: &str = concat!(
    "SELECT ",
    message_cols!(),
    ", thread_kind, thread_key FROM messages INDEXED BY messages_node_id \
     WHERE node_id = ?1 \
       AND (thread_kind != 'channel' \
            OR thread_key LIKE 'idx:%' \
            OR thread_key IN (SELECT secret_hex FROM channels WHERE node_id = ?1)) \
       AND (text LIKE ?2 ESCAPE '\\' OR sender LIKE ?2 ESCAPE '\\') \
     ORDER BY id DESC"
);

/// SQL for searching addressable messages newest first using the external-content
/// FTS5 trigram index with an exact `LIKE` post-filter for ASCII-case parity.
const SEARCH_FTS_SQL: &str = concat!(
    "SELECT ",
    message_cols!(),
    ", thread_kind, thread_key FROM messages m \
     WHERE m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?3) \
       AND m.node_id = ?1 \
       AND (m.thread_kind != 'channel' \
            OR m.thread_key LIKE 'idx:%' \
            OR m.thread_key IN (SELECT secret_hex FROM channels WHERE node_id = ?1)) \
       AND (m.text LIKE ?2 ESCAPE '\\' OR m.sender LIKE ?2 ESCAPE '\\') \
     ORDER BY m.id DESC"
);

/// First pure range-seek for distinct thread discovery on `messages_thread_id`.
const SKIP_SCAN_FIRST_SQL: &str = "SELECT thread_kind, thread_key \
     FROM messages INDEXED BY messages_thread_id \
     WHERE node_id = ?1 \
     ORDER BY thread_kind, thread_key \
     LIMIT 1";

/// Same-kind greater-key pure range-seek on `messages_thread_id`.
const SKIP_SCAN_NEXT_KEY_SQL: &str = "SELECT thread_kind, thread_key \
     FROM messages INDEXED BY messages_thread_id \
     WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key > ?3 \
     ORDER BY thread_key \
     LIMIT 1";

/// Greater-kind pure range-seek on `messages_thread_id`.
const SKIP_SCAN_NEXT_KIND_SQL: &str = "SELECT thread_kind, thread_key \
     FROM messages INDEXED BY messages_thread_id \
     WHERE node_id = ?1 AND thread_kind > ?2 \
     ORDER BY thread_kind, thread_key \
     LIMIT 1";

/// Newest message metadata lookup for one thread key.
const THREAD_LATEST_SQL: &str = "SELECT id, sender, text, received_at \
     FROM messages INDEXED BY messages_thread_id \
     WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3 \
     ORDER BY id DESC \
     LIMIT 1";

/// Unread incoming message count for one thread key.
const THREAD_UNREAD_SQL: &str = "SELECT count(*) \
     FROM messages INDEXED BY messages_thread_dir_id \
     WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3 \
       AND direction = 'in' AND id > ?4";

/// SQL for reading incoming unread messages of one thread oldest first.
const UNREAD_INCOMING_SQL: &str = concat!(
    "SELECT ",
    message_cols!(),
    " FROM messages \
     WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3 AND direction = 'in' \
       AND id > coalesce((SELECT last_read_id FROM thread_state \
                          WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3), 0) \
     ORDER BY id"
);

/// Database schema for the current version; every statement is idempotent.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS devices(node_id TEXT PRIMARY KEY, info_json TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS contacts(node_id TEXT NOT NULL, public_key TEXT NOT NULL, name TEXT NOT NULL, kind INTEGER NOT NULL, path_len INTEGER NOT NULL, last_advert INTEGER NOT NULL, lat INTEGER NOT NULL, lon INTEGER NOT NULL, last_modified INTEGER NOT NULL, PRIMARY KEY(node_id, public_key));
CREATE TABLE IF NOT EXISTS channels(node_id TEXT NOT NULL, idx INTEGER NOT NULL, name TEXT NOT NULL, secret_hex TEXT NOT NULL, PRIMARY KEY(node_id, idx));
CREATE TABLE IF NOT EXISTS messages(id INTEGER PRIMARY KEY AUTOINCREMENT, node_id TEXT NOT NULL, thread_kind TEXT NOT NULL, thread_key TEXT NOT NULL, direction TEXT NOT NULL, sender TEXT, text TEXT NOT NULL, sender_ts INTEGER NOT NULL, received_at INTEGER NOT NULL, path_len INTEGER, snr REAL, status TEXT NOT NULL, ack_tag BLOB);
CREATE UNIQUE INDEX IF NOT EXISTS messages_dedup ON messages(node_id, thread_kind, thread_key, direction, sender_ts, ifnull(sender, ''), text);
CREATE INDEX IF NOT EXISTS messages_ack ON messages(node_id, ack_tag);
CREATE TABLE IF NOT EXISTS thread_state(node_id TEXT NOT NULL, thread_kind TEXT NOT NULL, thread_key TEXT NOT NULL, last_read_id INTEGER NOT NULL DEFAULT 0, notify TEXT NOT NULL DEFAULT 'default', archived_id INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(node_id, thread_kind, thread_key));
";

/// Composite indexes applied idempotently for both fresh and existing stores
/// without bumping [`SCHEMA_VERSION`].
const INDEXES: &str = "
CREATE INDEX IF NOT EXISTS messages_thread_id ON messages(node_id, thread_kind, thread_key, id DESC);
CREATE INDEX IF NOT EXISTS messages_thread_dir_id ON messages(node_id, thread_kind, thread_key, direction, id DESC);
CREATE INDEX IF NOT EXISTS messages_node_id ON messages(node_id, id DESC);
";

/// External-content FTS5 trigram search index and sync triggers, applied
/// idempotently without bumping [`SCHEMA_VERSION`].
const FTS_DDL: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    sender,
    text,
    content='messages',
    content_rowid='id',
    tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, sender, text) VALUES (new.id, new.sender, new.text);
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, sender, text) VALUES ('delete', old.id, old.sender, old.text);
END;
CREATE TRIGGER IF NOT EXISTS messages_fts_au AFTER UPDATE OF sender, text ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, sender, text) VALUES ('delete', old.id, old.sender, old.text);
    INSERT INTO messages_fts(rowid, sender, text) VALUES (new.id, new.sender, new.text);
END;
";

/// Shared atomic revision counters held by every clone of a [`Store`].
#[derive(Default)]
struct StoreRevisions {
    overall: AtomicU64,
    message_inserts: AtomicU64,
    message_statuses: AtomicU64,
    threads: AtomicU64,
    channels: AtomicU64,
    contacts: AtomicU64,
    device: AtomicU64,
}

impl StoreRevisions {
    fn snapshot(&self) -> StoreRevisionsSnapshot {
        let overall = self.overall.load(Ordering::Acquire);

        StoreRevisionsSnapshot {
            overall,
            message_inserts: self.message_inserts.load(Ordering::Acquire),
            message_statuses: self.message_statuses.load(Ordering::Acquire),
            threads: self.threads.load(Ordering::Acquire),
            channels: self.channels.load(Ordering::Acquire),
            contacts: self.contacts.load(Ordering::Acquire),
            device: self.device.load(Ordering::Acquire),
        }
    }

    fn bump_device(&self) {
        self.device.fetch_add(1, Ordering::Release);
        self.overall.fetch_add(1, Ordering::Release);
    }

    fn bump_contacts(&self) {
        self.contacts.fetch_add(1, Ordering::Release);
        self.threads.fetch_add(1, Ordering::Release);
        self.overall.fetch_add(1, Ordering::Release);
    }

    fn bump_channels(&self) {
        self.channels.fetch_add(1, Ordering::Release);
        self.threads.fetch_add(1, Ordering::Release);
        self.overall.fetch_add(1, Ordering::Release);
    }

    fn bump_message_inserts(&self) {
        self.message_inserts.fetch_add(1, Ordering::Release);
        self.threads.fetch_add(1, Ordering::Release);
        self.overall.fetch_add(1, Ordering::Release);
    }

    fn bump_message_statuses(&self) {
        self.message_statuses.fetch_add(1, Ordering::Release);
        self.threads.fetch_add(1, Ordering::Release);
        self.overall.fetch_add(1, Ordering::Release);
    }

    fn bump_threads(&self) {
        self.threads.fetch_add(1, Ordering::Release);
        self.overall.fetch_add(1, Ordering::Release);
    }

    fn bump_snapshot(&self) {
        self.device.fetch_add(1, Ordering::Release);
        self.channels.fetch_add(1, Ordering::Release);
        self.contacts.fetch_add(1, Ordering::Release);
        self.threads.fetch_add(1, Ordering::Release);
        self.overall.fetch_add(1, Ordering::Release);
    }
}

/// Execution trace for one SQL statement executed by a [`Store`] query helper.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct QueryStepReport {
    /// SQL text executed.
    pub sql: &'static str,
    /// SQLite `StatementStatus::VmStep` count for this execution.
    pub vm_steps: i32,
    /// `EXPLAIN QUERY PLAN` detail lines for this SQL and bound parameters.
    pub plan: String,
}

/// Handle to the database; clones share the underlying connections and
/// revision counters.
#[derive(Clone)]
pub struct Store {
    /// Connection used for writes (and shared with reads for in-memory stores).
    write: Arc<Mutex<Connection>>,
    /// Dedicated read-only connection for file-backed stores.
    read: Arc<Mutex<Connection>>,
    /// Monotonic domain revision counters shared across clones.
    revisions: Arc<StoreRevisions>,
}

impl Store {
    /// Opens (creating when missing) the database file at `path`.
    ///
    /// Creates the parent directory when it does not exist, switches the file
    /// to WAL mode, ensures indexes exist, and opens a dedicated read-only
    /// connection so reads do not contend with the write lock.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SchemaTooNew`] when the file was written by a newer
    /// build, and [`Error::Io`] or [`Error::Db`] on other failures.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let mut write_conn = Connection::open(path)?;
        write_conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let journal_mode: String =
            write_conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            write_conn.pragma_update(None, "journal_mode", "WAL")?;
        }
        write_conn.pragma_update(None, "synchronous", "NORMAL")?;
        write_conn.pragma_update(None, "temp_store", "MEMORY")?;
        write_conn.pragma_update(None, "cache_size", -16_000)?;
        write_conn.pragma_update(None, "mmap_size", 67_108_864)?;
        init_schema(&mut write_conn)?;

        let read_conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        read_conn.busy_timeout(std::time::Duration::from_secs(5))?;
        read_conn.pragma_update(None, "temp_store", "MEMORY")?;
        read_conn.pragma_update(None, "cache_size", -16_000)?;
        read_conn.pragma_update(None, "mmap_size", 67_108_864)?;

        Ok(Store {
            write: Arc::new(Mutex::new(write_conn)),
            read: Arc::new(Mutex::new(read_conn)),
            revisions: Arc::new(StoreRevisions::default()),
        })
    }

    /// Opens a private in-memory database, for tests and UI-test mode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] when SQLite fails to initialise.
    pub fn open_memory() -> Result<Store> {
        let mut conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        init_schema(&mut conn)?;

        let shared = Arc::new(Mutex::new(conn));

        Ok(Store {
            write: Arc::clone(&shared),
            read: shared,
            revisions: Arc::new(StoreRevisions::default()),
        })
    }

    /// Returns a snapshot of the store's monotonic per-domain revision counters.
    pub fn revisions(&self) -> StoreRevisionsSnapshot {
        self.revisions.snapshot()
    }

    /// Locks the write connection; a poisoned lock is recovered because every
    /// multi-statement write runs in a transaction.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.write.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Locks the read connection; a poisoned lock is recovered because reads
    /// never mutate state.
    fn lock_read(&self) -> MutexGuard<'_, Connection> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ── Devices ─────────────────────────────────────────────────────────────

    /// Stores the device record and makes it the most recent node.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn save_device(&self, info: &DeviceInfo) -> Result<()> {
        let json = serde_json::to_string(info)
            .map_err(|e| Error::Invalid(format!("device record: {e}")))?;
        let mut conn = self.lock();
        let tx = conn.transaction()?;

        write_device(&tx, &info.node_id, &json)?;
        tx.commit()?;
        self.revisions.bump_device();

        Ok(())
    }

    /// Writes the device record, `last_node` marker, channels, and contacts for
    /// `info.node_id` in one atomic SQLite transaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `info` cannot be serialised and
    /// [`Error::Db`] on SQLite failure; nothing changes on error.
    pub fn commit_snapshot(
        &self,
        info: &DeviceInfo,
        channels: &[Channel],
        contacts: &[Contact],
    ) -> Result<()> {
        let json = serde_json::to_string(info)
            .map_err(|e| Error::Invalid(format!("device record: {e}")))?;
        let node = &info.node_id;
        let mut conn = self.lock();
        let tx = conn.transaction()?;

        write_device(&tx, node, &json)?;
        tx.execute("DELETE FROM channels WHERE node_id = ?1", params![node])?;
        write_channels(&tx, node, channels)?;
        tx.execute("DELETE FROM contacts WHERE node_id = ?1", params![node])?;
        write_contacts(&tx, node, contacts)?;
        tx.commit()?;
        self.revisions.bump_snapshot();

        Ok(())
    }

    /// Returns the stored device record for `node`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure and [`Error::Invalid`] when
    /// the stored record cannot be decoded.
    pub fn device(&self, node: &str) -> Result<Option<DeviceInfo>> {
        let conn = self.lock_read();

        read_device(&conn, node)
    }

    /// Returns the node id of the most recently saved device.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn last_node(&self) -> Result<Option<String>> {
        let conn = self.lock_read();
        let mut stmt = conn.prepare_cached("SELECT value FROM meta WHERE key = 'last_node'")?;
        let value: Option<Option<String>> = stmt.query_row([], |r| r.get(0)).optional()?;

        Ok(value.flatten())
    }

    // ── Contacts ────────────────────────────────────────────────────────────

    /// Replaces all contacts of `node` in one transaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure; nothing changes then.
    pub fn replace_contacts(&self, node: &str, contacts: &[Contact]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;

        tx.execute("DELETE FROM contacts WHERE node_id = ?1", params![node])?;
        write_contacts(&tx, node, contacts)?;
        tx.commit()?;
        self.revisions.bump_contacts();

        Ok(())
    }

    /// Inserts or updates contacts of `node` by public key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure; nothing changes then.
    pub fn upsert_contacts(&self, node: &str, contacts: &[Contact]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;

        write_contacts(&tx, node, contacts)?;
        tx.commit()?;
        self.revisions.bump_contacts();

        Ok(())
    }

    /// Deletes one contact of `node`; a missing contact is not an error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn remove_contact(&self, node: &str, public_key: &str) -> Result<()> {
        self.lock().execute(
            "DELETE FROM contacts WHERE node_id = ?1 AND public_key = ?2",
            params![node, public_key],
        )?;
        self.revisions.bump_contacts();

        Ok(())
    }

    /// Lists the contacts of `node`, ordered by name ignoring case.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn contacts(&self, node: &str) -> Result<Vec<Contact>> {
        let conn = self.lock_read();
        let mut stmt = conn.prepare_cached(
            "SELECT public_key, name, kind, path_len, last_advert, lat, lon, last_modified \
             FROM contacts WHERE node_id = ?1 ORDER BY name COLLATE NOCASE, public_key",
        )?;
        let rows = stmt.query_map(params![node], contact_from_row)?;

        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Finds the contact of `node` whose `public_key` begins with `prefix`,
    /// breaking ties by lexicographically smallest `public_key`.
    ///
    /// An empty `prefix` always returns `Ok(None)`. Whitespace is not trimmed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn contact_by_prefix(&self, node: &str, prefix: &str) -> Result<Option<Contact>> {
        if prefix.is_empty() {
            return Ok(None);
        }

        let conn = self.lock_read();

        if let Some(upper) = prefix_upper_bound(prefix) {
            let mut stmt = conn.prepare_cached(
                "SELECT public_key, name, kind, path_len, last_advert, lat, lon, last_modified \
                 FROM contacts \
                 WHERE node_id = ?1 AND public_key >= ?2 AND public_key < ?3 \
                 ORDER BY public_key LIMIT 1",
            )?;

            Ok(stmt
                .query_row(params![node, prefix, upper], contact_from_row)
                .optional()?)
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT public_key, name, kind, path_len, last_advert, lat, lon, last_modified \
                 FROM contacts \
                 WHERE node_id = ?1 AND public_key >= ?2 \
                   AND substr(public_key, 1, length(?2)) = ?2 \
                 ORDER BY public_key LIMIT 1",
            )?;

            Ok(stmt
                .query_row(params![node, prefix], contact_from_row)
                .optional()?)
        }
    }

    /// Returns the newest `last_modified` among the contacts of `node`, or 0.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn max_contact_modified(&self, node: &str) -> Result<u32> {
        let conn = self.lock_read();
        let mut stmt =
            conn.prepare_cached("SELECT max(last_modified) FROM contacts WHERE node_id = ?1")?;
        let max: Option<u32> = stmt.query_row(params![node], |r| r.get(0))?;

        Ok(max.unwrap_or(0))
    }

    // ── Channels ────────────────────────────────────────────────────────────

    /// Replaces all channels of `node` in one transaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure; nothing changes then.
    pub fn replace_channels(&self, node: &str, channels: &[Channel]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;

        tx.execute("DELETE FROM channels WHERE node_id = ?1", params![node])?;
        write_channels(&tx, node, channels)?;
        tx.commit()?;
        self.revisions.bump_channels();

        Ok(())
    }

    /// Lists the channels of `node`, ordered by slot index.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure and [`Error::Invalid`] when a
    /// stored secret is malformed.
    pub fn channels(&self, node: &str) -> Result<Vec<Channel>> {
        let conn = self.lock_read();

        parse_stored_channels(&stored_channels(&conn, node)?)
    }

    /// Returns the channel stored at slot `idx` of `node`, if any.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure and [`Error::Invalid`] when the
    /// stored secret is malformed.
    pub fn channel(&self, node: &str, idx: u8) -> Result<Option<Channel>> {
        let conn = self.lock_read();
        let mut stmt = conn.prepare_cached(
            "SELECT name, secret_hex FROM channels WHERE node_id = ?1 AND idx = ?2",
        )?;
        let row: Option<(String, String)> = stmt
            .query_row(params![node, idx], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;

        row.map(|(name, secret_hex)| {
            Ok(Channel {
                idx,
                name,
                secret: text::parse_secret(&secret_hex)?,
            })
        })
        .transpose()
    }

    // ── Messages ────────────────────────────────────────────────────────────

    /// Stores a message; `None` means an identical message already exists.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn insert_message(&self, node: &str, m: &NewMessage) -> Result<Option<i64>> {
        let conn = self.lock();
        let (kind, key) = thread_key(&conn, node, &m.thread)?;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO messages(node_id, thread_kind, thread_key, direction, sender, text, \
             sender_ts, received_at, path_len, snr, status) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) ON CONFLICT DO NOTHING",
        )?;
        let inserted = stmt.execute(params![
            node,
            kind,
            key,
            direction_str(m.direction),
            m.sender,
            m.text,
            m.sender_ts,
            m.received_at,
            m.path_len,
            m.snr.map(f64::from),
            m.status.as_str(),
        ])?;

        if inserted == 0 {
            return Ok(None);
        }

        let id = conn.last_insert_rowid();
        self.revisions.bump_message_inserts();

        Ok(Some(id))
    }

    /// Inserts a batch of messages in one transaction, skipping duplicates and
    /// returning only newly inserted row ids in input order.
    ///
    /// An empty slice is a no-op that does not open a transaction or bump
    /// revisions.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure; nothing changes then.
    pub fn insert_messages_batch(&self, node: &str, messages: &[NewMessage]) -> Result<Vec<i64>> {
        if messages.is_empty() {
            return Ok(Vec::new());
        }

        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let channels = stored_channels(&tx, node)?;
        let mut inserted_ids = Vec::with_capacity(messages.len());

        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO messages(node_id, thread_kind, thread_key, direction, sender, text, \
                 sender_ts, received_at, path_len, snr, status) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) ON CONFLICT DO NOTHING",
            )?;

            for m in messages {
                let (kind, key) = match &m.thread {
                    ThreadId::Channel(idx) => {
                        let key = channels
                            .iter()
                            .find(|(slot_idx, ..)| slot_idx == idx)
                            .map_or_else(
                                || format!("{SLOT_KEY_PREFIX}{idx}"),
                                |(_, _, secret_hex)| secret_hex.clone(),
                            );

                        ("channel", key)
                    }
                    ThreadId::Contact(prefix) => ("contact", prefix.clone()),
                };

                let inserted = stmt.execute(params![
                    node,
                    kind,
                    key,
                    direction_str(m.direction),
                    m.sender,
                    m.text,
                    m.sender_ts,
                    m.received_at,
                    m.path_len,
                    m.snr.map(f64::from),
                    m.status.as_str(),
                ])?;

                if inserted > 0 {
                    inserted_ids.push(tx.last_insert_rowid());
                }
            }
        }

        tx.commit()?;

        if !inserted_ids.is_empty() {
            self.revisions.bump_message_inserts();
        }

        Ok(inserted_ids)
    }

    /// Returns the newest `limit` messages of `thread` in oldest-first order
    /// together with whether at least one older message exists, using a single
    /// `LIMIT limit + 1` query inside one deferred read transaction.
    ///
    /// Returns an empty page with `has_older = false` when `node` is empty,
    /// `thread` is an empty contact key, or the resolved key is not addressable
    /// as `thread` (such as a higher duplicate-secret channel slot).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn messages_page(&self, node: &str, thread: &ThreadId, limit: u32) -> Result<MessagePage> {
        if node.is_empty() || matches!(thread, ThreadId::Contact(k) if k.is_empty()) {
            return Ok(MessagePage {
                messages: Vec::new(),
                has_older: false,
            });
        }

        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let (kind, key) = thread_key(&tx, node, thread)?;

        if row_thread(&tx, node, kind, &key)?.as_ref() != Some(thread) {
            return Ok(MessagePage {
                messages: Vec::new(),
                has_older: false,
            });
        }

        let fetch_limit = i64::from(limit) + 1;
        let mut messages: Vec<Message> = {
            let mut stmt = tx.prepare_cached(MESSAGES_SQL)?;
            let rows = stmt.query_map(params![node, kind, key, fetch_limit], |r| {
                message_from_row(r, thread.clone())
            })?;

            rows.collect::<rusqlite::Result<_>>()?
        };

        tx.commit()?;

        let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);
        let has_older = messages.len() > limit_usize;

        if has_older {
            messages.truncate(limit_usize);
        }

        messages.reverse();

        Ok(MessagePage {
            messages,
            has_older,
        })
    }

    /// Returns messages of `thread` with `id > after_id`, oldest first.
    ///
    /// Returns an empty vector when `node` is empty, `thread` is an empty
    /// contact key, or the resolved key is not addressable as `thread`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn messages_since(
        &self,
        node: &str,
        thread: &ThreadId,
        after_id: i64,
    ) -> Result<Vec<Message>> {
        if node.is_empty() || matches!(thread, ThreadId::Contact(k) if k.is_empty()) {
            return Ok(Vec::new());
        }

        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let (kind, key) = thread_key(&tx, node, thread)?;

        if row_thread(&tx, node, kind, &key)?.as_ref() != Some(thread) {
            return Ok(Vec::new());
        }

        let messages: Vec<Message> = {
            let mut stmt = tx.prepare_cached(MESSAGES_SINCE_SQL)?;
            let rows = stmt.query_map(params![node, kind, key, after_id], |r| {
                message_from_row(r, thread.clone())
            })?;

            rows.collect::<rusqlite::Result<_>>()?
        };

        tx.commit()?;

        Ok(messages)
    }

    /// Returns the newest `limit` messages of `thread`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn messages(&self, node: &str, thread: &ThreadId, limit: u32) -> Result<Vec<Message>> {
        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let (kind, key) = thread_key(&tx, node, thread)?;

        if row_thread(&tx, node, kind, &key)?.as_ref() != Some(thread) {
            return Ok(Vec::new());
        }

        let mut messages: Vec<Message> = {
            let mut stmt = tx.prepare_cached(MESSAGES_SQL)?;
            let rows = stmt.query_map(params![node, kind, key, limit], |r| {
                message_from_row(r, thread.clone())
            })?;

            rows.collect::<rusqlite::Result<_>>()?
        };

        tx.commit()?;
        messages.reverse();

        Ok(messages)
    }

    /// Reports whether `thread` has any stored message with `id < oldest_id`
    /// under `node`'s current channel mapping.
    ///
    /// Returns `Ok(false)` immediately when `oldest_id <= 0`, when `thread` is
    /// an empty contact key, or when the resolved key is not addressable as
    /// `thread` (such as a higher duplicate channel slot).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn has_older_messages(
        &self,
        node: &str,
        thread: &ThreadId,
        oldest_id: i64,
    ) -> Result<bool> {
        if oldest_id <= 0 || matches!(thread, ThreadId::Contact(k) if k.is_empty()) {
            return Ok(false);
        }

        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let (kind, key) = thread_key(&tx, node, thread)?;

        if row_thread(&tx, node, kind, &key)?.as_ref() != Some(thread) {
            return Ok(false);
        }

        let found: Option<i64> = {
            let mut stmt = tx.prepare_cached(
                "SELECT 1 FROM messages \
                 WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3 AND id < ?4 \
                 LIMIT 1",
            )?;

            stmt.query_row(params![node, kind, key, oldest_id], |r| r.get(0))
                .optional()?
        };

        tx.commit()?;

        Ok(found.is_some())
    }

    /// Returns one message of `node`; `None` for another node's message or
    /// a channel row that is not addressable.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn message(&self, node: &str, id: i64) -> Result<Option<Message>> {
        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let found = {
            let mut stmt = tx.prepare_cached(MESSAGE_BY_ID_SQL)?;

            stmt.query_row(params![node, id], |r| {
                let kind: String = r.get(9)?;
                let key: String = r.get(10)?;

                Ok((message_from_row(r, ThreadId::Channel(0))?, kind, key))
            })
            .optional()?
        };
        let Some((mut message, kind, key)) = found else {
            return Ok(None);
        };
        let Some(thread) = row_thread(&tx, node, &kind, &key)? else {
            return Ok(None);
        };

        tx.commit()?;
        message.thread = thread;

        Ok(Some(message))
    }

    /// Finds the addressable messages of `node` whose text or sender contains
    /// `query`, newest first, at most `limit` of them, each with its resolved
    /// `thread`.
    ///
    /// The query is trimmed; an empty one finds nothing. The match is a SQL
    /// `LIKE` with `%`, `_`, and `\` in the query taken literally, so it
    /// ignores case for ASCII letters only. A channel row counts only when
    /// its key is the current key of some slot; contact rows always count.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn search(&self, node: &str, query: &str, limit: u32) -> Result<Vec<Message>> {
        let query = query.trim();

        if query.is_empty() {
            return Ok(Vec::new());
        }

        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let pattern = format!("%{}%", escape_like(query));
        let fts = fts_phrase_query(query);
        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        // Read once inside the same snapshot: hidden channel rows are skipped
        // in SQL, and `idx:<n>` rows are validated against this channel table.
        let channels = stored_channels(&tx, node)?;
        let found = {
            let mut found = Vec::new();
            let mut collect = |r: &Row<'_>| -> rusqlite::Result<bool> {
                if found.len() >= limit {
                    return Ok(false);
                }

                let kind: String = r.get(9)?;
                let key: String = r.get(10)?;
                let thread = if kind == "channel" {
                    resolve_channel_key(&channels, &key)
                } else {
                    Some(ThreadId::Contact(key))
                };

                if let Some(thread) = thread {
                    found.push(message_from_row(r, thread)?);
                }

                Ok(found.len() < limit)
            };

            run_search_query(&tx, node, &pattern, fts.as_deref(), &mut collect, None)?;

            found
        };

        tx.commit()?;

        Ok(found)
    }

    /// Searches addressable messages of `node` and resolves titles, channel
    /// secrets, and the node's channel list from one consistent SQLite read
    /// snapshot.
    ///
    /// For an empty or whitespace-only `query`, returns no hits together with
    /// the current stored `channels`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure and [`Error::Invalid`] when a
    /// stored channel secret is malformed.
    pub fn search_snapshot(&self, node: &str, query: &str, limit: u32) -> Result<SearchSnapshot> {
        let query = query.trim();
        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let raw_channels = stored_channels(&tx, node)?;
        let channels = parse_stored_channels(&raw_channels)?;

        if query.is_empty() {
            tx.commit()?;

            return Ok(SearchSnapshot {
                hits: Vec::new(),
                channels,
            });
        }

        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let pattern = format!("%{}%", escape_like(query));
        let fts = fts_phrase_query(query);
        let contacts = read_contact_names(&tx, node)?;
        let hits = {
            let mut hits = Vec::new();
            let mut collect = |r: &Row<'_>| -> rusqlite::Result<bool> {
                if hits.len() >= limit {
                    return Ok(false);
                }

                let kind: String = r.get(9)?;
                let key: String = r.get(10)?;
                let (thread, title, channel_secret) = if kind == "channel" {
                    let Some(thread) = resolve_channel_key(&raw_channels, &key) else {
                        return Ok(true);
                    };
                    let ThreadId::Channel(idx) = thread else {
                        return Ok(true);
                    };
                    let (title, secret) = channels.iter().find(|ch| ch.idx == idx).map_or_else(
                        || (format!("Channel {idx}"), None),
                        |ch| (ch.name.clone(), Some(ch.secret)),
                    );

                    (thread, title, secret)
                } else {
                    let title = lookup_contact_name(&contacts, &key)
                        .map_or_else(|| key.clone(), str::to_string);

                    (ThreadId::Contact(key), title, None)
                };

                hits.push(SearchHit {
                    message: message_from_row(r, thread)?,
                    title,
                    channel_secret,
                });

                Ok(hits.len() < limit)
            };

            run_search_query(&tx, node, &pattern, fts.as_deref(), &mut collect, None)?;

            hits
        };

        tx.commit()?;

        Ok(SearchSnapshot { hits, channels })
    }

    /// Sets a message's delivery status; `ack` of `None` keeps the ack tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn set_status(&self, id: i64, status: DeliveryStatus, ack: Option<[u8; 4]>) -> Result<()> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "UPDATE messages SET status = ?1, ack_tag = coalesce(?2, ack_tag) WHERE id = ?3",
        )?;

        let changed = stmt.execute(params![status.as_str(), ack.map(|a| a.to_vec()), id])?;

        if changed > 0 {
            self.revisions.bump_message_statuses();
        }

        Ok(())
    }

    /// Finds the newest message of `node` carrying the ack tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn message_by_ack(&self, node: &str, ack: [u8; 4]) -> Result<Option<i64>> {
        let conn = self.lock_read();
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM messages WHERE node_id = ?1 AND ack_tag = ?2 \
             ORDER BY id DESC LIMIT 1",
        )?;

        Ok(stmt
            .query_row(params![node, ack.to_vec()], |r| r.get(0))
            .optional()?)
    }

    /// Fails outgoing messages that can no longer finish; returns the count.
    ///
    /// Outgoing rows still `Pending`, and outgoing contact rows still
    /// `Sent` (their ack never came), become `Failed`. Sent channel rows
    /// stay `Sent`: channel text has no acknowledgement.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn fail_unfinished(&self, node: &str) -> Result<u32> {
        let changed = self.lock().execute(
            "UPDATE messages SET status = ?1 WHERE node_id = ?2 AND direction = 'out' \
             AND (status = ?3 OR (status = ?4 AND thread_kind = 'contact'))",
            params![
                DeliveryStatus::Failed.as_str(),
                node,
                DeliveryStatus::Pending.as_str(),
                DeliveryStatus::Sent.as_str(),
            ],
        )?;

        if changed > 0 {
            self.revisions.bump_message_statuses();
        }

        Ok(u32::try_from(changed).unwrap_or(u32::MAX))
    }

    // ── Threads and read state ──────────────────────────────────────────────

    /// Reads the complete sidebar and header snapshot for `node` inside a
    /// single deferred read transaction: threads, channels, device, and total
    /// unread count.
    ///
    /// An empty `node` yields empty collections, `None` device, and `0` unread.
    /// Whitespace-only `node` is not trimmed and matches only a literal
    /// whitespace `node_id`. When two channel slots share one secret, both
    /// slots appear in `threads` while `unread_total` counts each unique
    /// conversation key once.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure and [`Error::Invalid`] when a
    /// stored channel secret or device record is malformed.
    pub fn snapshot(&self, node: &str) -> Result<StoreSnapshot> {
        if node.is_empty() {
            return Ok(StoreSnapshot {
                threads: Vec::new(),
                channels: Vec::new(),
                device: None,
                unread_total: 0,
            });
        }

        let (raw_channels, channels, device, states, contacts, latest, unreads) = {
            let mut conn = self.lock_read();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let raw_channels = stored_channels(&tx, node)?;
            let channels = parse_stored_channels(&raw_channels)?;
            let device = read_device(&tx, node)?;
            let states = read_thread_states(&tx, node)?;
            let contacts = read_contact_names(&tx, node)?;
            let active_keys = active_thread_keys(&tx, node, &raw_channels, None)?;
            let latest = read_latest_rows(&tx, node, &active_keys, None)?;
            let unreads = read_unread_counts(&tx, node, &active_keys, &states, None)?;

            tx.commit()?;

            (
                raw_channels,
                channels,
                device,
                states,
                contacts,
                latest,
                unreads,
            )
        };

        let unread_total = unreads.values().copied().fold(0u32, u32::saturating_add);
        let threads = build_thread_summaries(raw_channels, &states, &contacts, latest, &unreads);

        Ok(StoreSnapshot {
            threads,
            channels,
            device,
            unread_total,
        })
    }

    /// Lists conversations: every stored channel by slot, then contact
    /// threads with messages, newest first. A contact thread with no message
    /// after its archive marker is flagged [`ThreadSummary::archived`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn threads(&self, node: &str) -> Result<Vec<ThreadSummary>> {
        self.threads_inner(node, || ())
    }

    /// Test-only hook into [`Store::threads`] invoked right after the
    /// latest-message query completes and before the unread-count query runs.
    #[cfg(test)]
    fn threads_with_hook(
        &self,
        node: &str,
        after_latest: impl FnOnce(),
    ) -> Result<Vec<ThreadSummary>> {
        self.threads_inner(node, after_latest)
    }

    /// Shared implementation of [`Store::threads`], using index skip-scan and
    /// per-thread seeks inside one deferred read transaction.
    fn threads_inner(&self, node: &str, after_latest: impl FnOnce()) -> Result<Vec<ThreadSummary>> {
        let (raw_channels, states, contacts, latest, unreads) = {
            let mut conn = self.lock_read();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let raw_channels = stored_channels(&tx, node)?;
            let states = read_thread_states(&tx, node)?;
            let contacts = read_contact_names(&tx, node)?;
            let active_keys = active_thread_keys(&tx, node, &raw_channels, None)?;
            let latest = read_latest_rows(&tx, node, &active_keys, None)?;

            after_latest();

            let unreads = read_unread_counts(&tx, node, &active_keys, &states, None)?;

            tx.commit()?;

            (raw_channels, states, contacts, latest, unreads)
        };

        Ok(build_thread_summaries(
            raw_channels,
            &states,
            &contacts,
            latest,
            &unreads,
        ))
    }

    /// Marks every message of `thread` read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn mark_read(&self, node: &str, thread: &ThreadId) -> Result<()> {
        let conn = self.lock();
        let (kind, key) = thread_key(&conn, node, thread)?;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO thread_state(node_id, thread_kind, thread_key, last_read_id) \
             VALUES(?1, ?2, ?3, coalesce((SELECT max(id) FROM messages \
             WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3), 0)) \
             ON CONFLICT(node_id, thread_kind, thread_key) \
             DO UPDATE SET last_read_id = excluded.last_read_id",
        )?;

        stmt.execute(params![node, kind, key])?;
        self.revisions.bump_threads();

        Ok(())
    }

    /// Makes exactly the newest incoming message of `thread` unread; does
    /// nothing when the thread has no incoming message.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn mark_unread(&self, node: &str, thread: &ThreadId) -> Result<()> {
        let conn = self.lock();
        let (kind, key) = thread_key(&conn, node, thread)?;
        let newest_in: Option<i64> = {
            let mut stmt = conn.prepare_cached(
                "SELECT max(id) FROM messages \
                 WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3 AND direction = 'in'",
            )?;

            stmt.query_row(params![node, kind, key], |r| r.get(0))?
        };
        let Some(newest_in) = newest_in else {
            return Ok(());
        };
        let mut stmt = conn.prepare_cached(
            "INSERT INTO thread_state(node_id, thread_kind, thread_key, last_read_id) \
             VALUES(?1, ?2, ?3, ?4) \
             ON CONFLICT(node_id, thread_kind, thread_key) \
             DO UPDATE SET last_read_id = excluded.last_read_id",
        )?;

        stmt.execute(params![node, kind, key, newest_in - 1])?;
        self.revisions.bump_threads();

        Ok(())
    }

    /// Archives contact `thread` and marks it read. Its history stays, and
    /// the next message in either direction unarchives it. A channel is
    /// never archived, so archiving one has no visible effect.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn archive(&self, node: &str, thread: &ThreadId) -> Result<()> {
        let conn = self.lock();
        let (kind, key) = thread_key(&conn, node, thread)?;
        let newest: i64 = {
            let mut stmt = conn.prepare_cached(
                "SELECT coalesce(max(id), 0) FROM messages \
                 WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3",
            )?;

            stmt.query_row(params![node, kind, key], |r| r.get(0))?
        };
        let mut stmt = conn.prepare_cached(
            "INSERT INTO thread_state(node_id, thread_kind, thread_key, last_read_id, archived_id) \
             VALUES(?1, ?2, ?3, ?4, ?4) \
             ON CONFLICT(node_id, thread_kind, thread_key) \
             DO UPDATE SET last_read_id = excluded.last_read_id, archived_id = excluded.archived_id",
        )?;

        stmt.execute(params![node, kind, key, newest])?;
        self.revisions.bump_threads();

        Ok(())
    }

    /// Unarchives `thread`, keeping its read marker.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn unarchive(&self, node: &str, thread: &ThreadId) -> Result<()> {
        let conn = self.lock();
        let (kind, key) = thread_key(&conn, node, thread)?;
        let mut stmt = conn.prepare_cached(
            "UPDATE thread_state SET archived_id = 0 \
             WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3",
        )?;

        stmt.execute(params![node, kind, key])?;
        self.revisions.bump_threads();

        Ok(())
    }

    /// Marks every conversation key with messages read, hidden ones included,
    /// so a channel re-added later shows no old unread messages.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn mark_all_read(&self, node: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO thread_state(node_id, thread_kind, thread_key, last_read_id) \
             SELECT node_id, thread_kind, thread_key, max(id) FROM messages \
             WHERE node_id = ?1 GROUP BY node_id, thread_kind, thread_key \
             ON CONFLICT(node_id, thread_kind, thread_key) \
             DO UPDATE SET last_read_id = excluded.last_read_id",
            params![node],
        )?;
        self.revisions.bump_threads();

        Ok(())
    }

    /// Returns the notification mode of `thread`; [`NotifyMode::Default`]
    /// when none was set. A channel's mode follows its secret, so it moves
    /// with the channel to another slot and a different channel in the same
    /// slot starts at the default.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn notify_mode(&self, node: &str, thread: &ThreadId) -> Result<NotifyMode> {
        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let (kind, key) = thread_key(&tx, node, thread)?;
        let mode = read_notify(&tx, node, kind, &key)?;

        tx.commit()?;

        Ok(mode)
    }

    /// Sets the notification mode of `thread`, keeping its read marker.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn set_notify(&self, node: &str, thread: &ThreadId, mode: NotifyMode) -> Result<()> {
        let conn = self.lock();
        let (kind, key) = thread_key(&conn, node, thread)?;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO thread_state(node_id, thread_kind, thread_key, last_read_id, notify) \
             VALUES(?1, ?2, ?3, 0, ?4) \
             ON CONFLICT(node_id, thread_kind, thread_key) \
             DO UPDATE SET notify = excluded.notify",
        )?;

        stmt.execute(params![node, kind, key, notify_str(mode)])?;
        self.revisions.bump_threads();

        Ok(())
    }

    /// Returns the incoming messages of `thread` after its read marker,
    /// oldest first. Empty when the thread's stored rows are not
    /// addressable as `thread` (a channel slot whose channel changed).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn unread_incoming(&self, node: &str, thread: &ThreadId) -> Result<Vec<Message>> {
        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let (kind, key) = thread_key(&tx, node, thread)?;

        if row_thread(&tx, node, kind, &key)?.as_ref() != Some(thread) {
            return Ok(Vec::new());
        }

        let messages = {
            let mut stmt = tx.prepare_cached(UNREAD_INCOMING_SQL)?;
            let rows = stmt.query_map(params![node, kind, key], |r| {
                message_from_row(r, thread.clone())
            })?;

            rows.collect::<rusqlite::Result<_>>()?
        };

        tx.commit()?;

        Ok(messages)
    }

    /// Counts unread incoming messages in contact threads and stored channels.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    pub fn unread_total(&self, node: &str) -> Result<u32> {
        if node.is_empty() {
            return Ok(0);
        }

        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let raw_channels = stored_channels(&tx, node)?;
        let states = read_thread_states(&tx, node)?;
        let active_keys = active_thread_keys(&tx, node, &raw_channels, None)?;
        let unreads = read_unread_counts(&tx, node, &active_keys, &states, None)?;

        tx.commit()?;

        Ok(unreads.values().copied().fold(0u32, u32::saturating_add))
    }

    /// Runs the snapshot skip-scan, latest-row, and unread-count queries for
    /// `node`, returning SQLite VM-step counts and `EXPLAIN QUERY PLAN` lines
    /// for each executed statement.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    #[doc(hidden)]
    pub fn inspect_snapshot_queries(&self, node: &str) -> Result<Vec<QueryStepReport>> {
        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let raw_channels = stored_channels(&tx, node)?;
        let states = read_thread_states(&tx, node)?;
        let mut reports = Vec::new();
        let active_keys = active_thread_keys(&tx, node, &raw_channels, Some(&mut reports))?;
        let _ = read_latest_rows(&tx, node, &active_keys, Some(&mut reports))?;
        let _ = read_unread_counts(&tx, node, &active_keys, &states, Some(&mut reports))?;

        tx.commit()?;

        Ok(reports)
    }

    /// Runs the search query selected for `query`, returning SQLite VM-step
    /// count and `EXPLAIN QUERY PLAN` lines for the executed statement.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Db`] on SQLite failure.
    #[doc(hidden)]
    pub fn inspect_search_query(
        &self,
        node: &str,
        query: &str,
        limit: u32,
    ) -> Result<Option<QueryStepReport>> {
        let query = query.trim();

        if query.is_empty() {
            return Ok(None);
        }

        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let pattern = format!("%{}%", escape_like(query));
        let fts = fts_phrase_query(query);
        let mut conn = self.lock_read();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let mut count = 0usize;
        let mut collect = |_: &Row<'_>| -> rusqlite::Result<bool> {
            count += 1;

            Ok(count < limit)
        };
        let mut report = None;

        run_search_query(
            &tx,
            node,
            &pattern,
            fts.as_deref(),
            &mut collect,
            Some(&mut report),
        )?;
        tx.commit()?;

        Ok(report)
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────────

/// Latest message metadata returned by the per-thread newest-row seek.
struct LatestRow {
    id: i64,
    sender: Option<String>,
    text: String,
    received_at: i64,
}

/// Stored per-thread state: `(last_read_id, notify_mode, archived_id)`.
type ThreadStateMap = HashMap<(String, String), (i64, NotifyMode, i64)>;

/// Returns `true` when the database is already at the current schema version
/// with all composite indexes, the FTS5 virtual table, and its three sync
/// triggers present, allowing `init_schema` to return without a write lock.
fn schema_is_current(conn: &Connection) -> Result<bool> {
    let objects: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE \
         (type = 'table' AND name IN ('meta', 'messages_fts')) \
         OR (type = 'index' AND name IN ('messages_thread_id', 'messages_thread_dir_id', 'messages_node_id')) \
         OR (type = 'trigger' AND name IN ('messages_fts_ai', 'messages_fts_ad', 'messages_fts_au'))",
        [],
        |r| r.get(0),
    )?;

    if objects != 8 {
        return Ok(false);
    }

    let version: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();

    Ok(version.as_deref() == Some("3"))
}

/// Creates the schema in a fresh database, or checks the version of an
/// existing one, and ensures composite indexes and the FTS5 search index exist.
fn init_schema(conn: &mut Connection) -> Result<()> {
    if schema_is_current(conn)? {
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    tx.execute_batch("CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);")?;

    let found: Option<String> = tx
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();

    match found {
        None => {
            tx.execute_batch(SCHEMA)?;
            tx.execute(
                "INSERT INTO meta(key, value) VALUES('schema_version', ?1)",
                params![SCHEMA_VERSION.to_string()],
            )?;
        }
        Some(v) => {
            let found: u32 = v
                .parse()
                .map_err(|_| Error::Invalid(format!("schema_version {v:?} is not a number")))?;

            if found > SCHEMA_VERSION {
                return Err(Error::SchemaTooNew {
                    found,
                    supported: SCHEMA_VERSION,
                });
            }

            if found == 0 {
                return Err(Error::Invalid(format!("unknown schema_version {found}")));
            }

            if found < 2 {
                tx.execute_batch(
                    "ALTER TABLE thread_state ADD COLUMN notify TEXT NOT NULL DEFAULT 'default';",
                )?;
            }

            if found < 3 {
                tx.execute_batch(
                    "ALTER TABLE thread_state ADD COLUMN archived_id INTEGER NOT NULL DEFAULT 0;",
                )?;
            }

            if found < SCHEMA_VERSION {
                tx.execute(
                    "UPDATE meta SET value = ?1 WHERE key = 'schema_version'",
                    params![SCHEMA_VERSION.to_string()],
                )?;
            }
        }
    }

    let fts_existed = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'messages_fts'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();

    tx.execute_batch(INDEXES)?;
    tx.execute_batch(FTS_DDL)?;

    if !fts_existed {
        tx.execute(
            "INSERT INTO messages_fts(messages_fts) VALUES('rebuild')",
            [],
        )?;
    }

    tx.commit()?;

    Ok(())
}

/// Returns the current Unix time in seconds.
fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Writes the device JSON and updates `meta.last_node` inside an open transaction.
fn write_device(conn: &Connection, node: &str, json: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO devices(node_id, info_json, updated_at) VALUES(?1, ?2, ?3) \
         ON CONFLICT(node_id) DO UPDATE SET info_json = excluded.info_json, \
         updated_at = excluded.updated_at",
        params![node, json, now_secs()],
    )?;
    conn.execute(
        "INSERT INTO meta(key, value) VALUES('last_node', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![node],
    )?;

    Ok(())
}

/// Reads and decodes the stored device record for `node`.
fn read_device(conn: &Connection, node: &str) -> Result<Option<DeviceInfo>> {
    let mut stmt = conn.prepare_cached("SELECT info_json FROM devices WHERE node_id = ?1")?;
    let json: Option<String> = stmt.query_row(params![node], |r| r.get(0)).optional()?;

    json.map(|j| {
        serde_json::from_str(&j).map_err(|e| Error::Invalid(format!("device record: {e}")))
    })
    .transpose()
}

/// Inserts channel rows inside an open transaction.
fn write_channels(conn: &Connection, node: &str, channels: &[Channel]) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO channels(node_id, idx, name, secret_hex) VALUES(?1, ?2, ?3, ?4)",
    )?;

    for ch in channels {
        stmt.execute(params![node, ch.idx, ch.name, text::to_hex(&ch.secret)])?;
    }

    Ok(())
}

/// Reads all `thread_state` rows for `node`.
fn read_thread_states(conn: &Connection, node: &str) -> Result<ThreadStateMap> {
    let mut stmt = conn.prepare_cached(
        "SELECT thread_kind, thread_key, last_read_id, notify, archived_id \
         FROM thread_state WHERE node_id = ?1",
    )?;
    let rows = stmt.query_map(params![node], |r| {
        let kind: String = r.get(0)?;
        let key: String = r.get(1)?;
        let last_read_id: i64 = r.get(2)?;
        let notify_raw: String = r.get(3)?;
        let archived_id: i64 = r.get(4)?;

        Ok((
            (kind, key),
            (last_read_id, parse_notify(&notify_raw), archived_id),
        ))
    })?;

    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Discovers distinct `(thread_kind, thread_key)` pairs for `node` using two
/// pure range-seek queries on `messages_thread_id`, keeping only contact
/// threads and currently stored channel secrets.
fn active_thread_keys(
    conn: &Connection,
    node: &str,
    raw_channels: &[(u8, String, String)],
    reports: Option<&mut Vec<QueryStepReport>>,
) -> Result<Vec<(String, String)>> {
    let channel_secrets: HashSet<&str> = raw_channels.iter().map(|(_, _, s)| s.as_str()).collect();
    let discovered = discover_threads(conn, node, reports)?;

    Ok(discovered
        .into_iter()
        .filter(|(kind, key)| {
            kind == "contact" || (kind == "channel" && channel_secrets.contains(key.as_str()))
        })
        .collect())
}

/// Discovers every distinct `(thread_kind, thread_key)` in `messages` for
/// `node` using pure range-seek index skip-scans on `messages_thread_id`.
fn discover_threads(
    conn: &Connection,
    node: &str,
    mut reports: Option<&mut Vec<QueryStepReport>>,
) -> Result<Vec<(String, String)>> {
    let mut found = Vec::new();

    let first: Option<(String, String)> = {
        let mut stmt = conn.prepare_cached(SKIP_SCAN_FIRST_SQL)?;
        let before = stmt.get_status(StatementStatus::VmStep);
        let row = stmt
            .query_row(params![node], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let vm_steps = stmt.get_status(StatementStatus::VmStep) - before;

        if let Some(out) = reports.as_deref_mut() {
            out.push(QueryStepReport {
                sql: SKIP_SCAN_FIRST_SQL,
                vm_steps,
                plan: explain_query_plan(conn, SKIP_SCAN_FIRST_SQL, params![node])?,
            });
        }

        row
    };

    let Some(mut cur) = first else {
        return Ok(found);
    };

    loop {
        let (kind, key) = cur;
        let next_same_kind: Option<(String, String)> = {
            let mut stmt = conn.prepare_cached(SKIP_SCAN_NEXT_KEY_SQL)?;
            let before = stmt.get_status(StatementStatus::VmStep);
            let row = stmt
                .query_row(params![node, kind, key], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let vm_steps = stmt.get_status(StatementStatus::VmStep) - before;

            if let Some(out) = reports.as_deref_mut() {
                out.push(QueryStepReport {
                    sql: SKIP_SCAN_NEXT_KEY_SQL,
                    vm_steps,
                    plan: explain_query_plan(
                        conn,
                        SKIP_SCAN_NEXT_KEY_SQL,
                        params![node, &kind, &key],
                    )?,
                });
            }

            row
        };

        let next = match next_same_kind {
            Some(pair) => Some(pair),
            None => {
                let mut stmt = conn.prepare_cached(SKIP_SCAN_NEXT_KIND_SQL)?;
                let before = stmt.get_status(StatementStatus::VmStep);
                let row = stmt
                    .query_row(params![node, &kind], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                let vm_steps = stmt.get_status(StatementStatus::VmStep) - before;

                if let Some(out) = reports.as_deref_mut() {
                    out.push(QueryStepReport {
                        sql: SKIP_SCAN_NEXT_KIND_SQL,
                        vm_steps,
                        plan: explain_query_plan(
                            conn,
                            SKIP_SCAN_NEXT_KIND_SQL,
                            params![node, &kind],
                        )?,
                    });
                }

                row
            }
        };

        found.push((kind, key));

        match next {
            Some(pair) => cur = pair,
            None => break,
        }
    }

    Ok(found)
}

/// Reads the newest message metadata for each thread key using `O(log N)`
/// index seeks on `messages_thread_id`.
fn read_latest_rows(
    conn: &Connection,
    node: &str,
    keys: &[(String, String)],
    mut reports: Option<&mut Vec<QueryStepReport>>,
) -> Result<HashMap<(String, String), LatestRow>> {
    let mut latest = HashMap::with_capacity(keys.len());

    for (kind, key) in keys {
        let mut stmt = conn.prepare_cached(THREAD_LATEST_SQL)?;
        let before = stmt.get_status(StatementStatus::VmStep);
        let row = stmt
            .query_row(params![node, kind, key], |r| {
                Ok(LatestRow {
                    id: r.get(0)?,
                    sender: r.get(1)?,
                    text: r.get(2)?,
                    received_at: r.get(3)?,
                })
            })
            .optional()?;
        let vm_steps = stmt.get_status(StatementStatus::VmStep) - before;

        if let Some(out) = reports.as_deref_mut() {
            out.push(QueryStepReport {
                sql: THREAD_LATEST_SQL,
                vm_steps,
                plan: explain_query_plan(conn, THREAD_LATEST_SQL, params![node, kind, key])?,
            });
        }

        if let Some(row) = row {
            latest.insert((kind.clone(), key.clone()), row);
        }
    }

    Ok(latest)
}

/// Counts unread incoming messages for each thread key using covering index
/// range seeks on `messages_thread_dir_id`.
fn read_unread_counts(
    conn: &Connection,
    node: &str,
    keys: &[(String, String)],
    states: &ThreadStateMap,
    mut reports: Option<&mut Vec<QueryStepReport>>,
) -> Result<HashMap<(String, String), u32>> {
    let mut unreads = HashMap::with_capacity(keys.len());

    for (kind, key) in keys {
        let map_key = (kind.clone(), key.clone());
        let last_read_id = states.get(&map_key).map_or(0, |(id, _, _)| *id);
        let mut stmt = conn.prepare_cached(THREAD_UNREAD_SQL)?;
        let before = stmt.get_status(StatementStatus::VmStep);
        let count: u32 = stmt.query_row(params![node, kind, key, last_read_id], |r| r.get(0))?;
        let vm_steps = stmt.get_status(StatementStatus::VmStep) - before;

        if let Some(out) = reports.as_deref_mut() {
            out.push(QueryStepReport {
                sql: THREAD_UNREAD_SQL,
                vm_steps,
                plan: explain_query_plan(
                    conn,
                    THREAD_UNREAD_SQL,
                    params![node, kind, key, last_read_id],
                )?,
            });
        }

        if count > 0 {
            unreads.insert(map_key, count);
        }
    }

    Ok(unreads)
}

/// Assembles [`ThreadSummary`] values in display order from snapshot maps.
fn build_thread_summaries(
    channels: Vec<(u8, String, String)>,
    states: &ThreadStateMap,
    contacts: &[(String, String)],
    latest: HashMap<(String, String), LatestRow>,
    unreads: &HashMap<(String, String), u32>,
) -> Vec<ThreadSummary> {
    let mut threads = Vec::with_capacity(channels.len() + latest.len());

    for (idx, name, secret_hex) in channels {
        let map_key = ("channel".to_string(), secret_hex);
        let (last_sender, last_text, last_at) = match latest.get(&map_key) {
            Some(row) => (
                row.sender.clone(),
                Some(row.text.clone()),
                Some(row.received_at),
            ),
            None => (None, None, None),
        };
        let unread = unreads.get(&map_key).copied().unwrap_or(0);
        let notify = states
            .get(&map_key)
            .map_or(NotifyMode::Default, |(_, notify, _)| *notify);

        threads.push(ThreadSummary {
            thread: ThreadId::Channel(idx),
            title: name,
            last_sender,
            last_text,
            last_at,
            unread,
            notify,
            archived: false,
        });
    }

    let mut contact_threads = Vec::new();

    for ((kind, key), row) in latest {
        if kind != "contact" {
            continue;
        }

        let map_key = (kind, key);
        let unread = unreads.get(&map_key).copied().unwrap_or(0);
        let (notify, archived_id) = states
            .get(&map_key)
            .map_or((NotifyMode::Default, 0), |(_, notify, archived_id)| {
                (*notify, *archived_id)
            });
        let key = map_key.1;
        let title = lookup_contact_name(contacts, &key).map_or_else(|| key.clone(), str::to_string);

        contact_threads.push(ThreadSummary {
            thread: ThreadId::Contact(key),
            title,
            last_sender: row.sender,
            last_text: Some(row.text),
            last_at: Some(row.received_at),
            unread,
            notify,
            archived: row.id <= archived_id,
        });
    }

    contact_threads.sort_by(|a, b| {
        b.last_at
            .cmp(&a.last_at)
            .then_with(|| a.thread.key().cmp(&b.thread.key()))
    });
    threads.extend(contact_threads);

    threads
}

/// Returns the FTS5 trigram phrase query when `trimmed` has at least three
/// Unicode scalar values and no embedded NUL byte; otherwise `None` so callers
/// fall back to the indexed `LIKE` scan.
fn fts_phrase_query(trimmed: &str) -> Option<String> {
    if trimmed.chars().count() >= 3 && !trimmed.contains('\0') {
        Some(format!("\"{}\"", trimmed.replace('"', "\"\"")))
    } else {
        None
    }
}

/// Runs either the FTS5-backed or `messages_node_id`-indexed search query,
/// passing each matching row to `on_row` until exhausted or `on_row` returns
/// `Ok(false)`.
fn run_search_query(
    conn: &Connection,
    node: &str,
    pattern: &str,
    fts_query: Option<&str>,
    on_row: &mut impl FnMut(&Row<'_>) -> rusqlite::Result<bool>,
    report_out: Option<&mut Option<QueryStepReport>>,
) -> Result<()> {
    if let Some(fts) = fts_query {
        let mut stmt = conn.prepare_cached(SEARCH_FTS_SQL)?;
        let before = stmt.get_status(StatementStatus::VmStep);

        {
            let mut rows = stmt.query(params![node, pattern, fts])?;

            while let Some(r) = rows.next()? {
                if !on_row(r)? {
                    break;
                }
            }
        }

        let vm_steps = stmt.get_status(StatementStatus::VmStep) - before;

        if let Some(slot) = report_out {
            *slot = Some(QueryStepReport {
                sql: SEARCH_FTS_SQL,
                vm_steps,
                plan: explain_query_plan(conn, SEARCH_FTS_SQL, params![node, pattern, fts])?,
            });
        }
    } else {
        let mut stmt = conn.prepare_cached(SEARCH_SQL)?;
        let before = stmt.get_status(StatementStatus::VmStep);

        {
            let mut rows = stmt.query(params![node, pattern])?;

            while let Some(r) = rows.next()? {
                if !on_row(r)? {
                    break;
                }
            }
        }

        let vm_steps = stmt.get_status(StatementStatus::VmStep) - before;

        if let Some(slot) = report_out {
            *slot = Some(QueryStepReport {
                sql: SEARCH_SQL,
                vm_steps,
                plan: explain_query_plan(conn, SEARCH_SQL, params![node, pattern])?,
            });
        }
    }

    Ok(())
}

/// Runs `EXPLAIN QUERY PLAN` for `sql` and joins its detail lines.
fn explain_query_plan(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let details: Vec<String> = stmt
        .query_map(params, |r| r.get::<_, String>(3))?
        .collect::<rusqlite::Result<_>>()?;

    Ok(details.join("\n"))
}

/// Writes contacts with upsert semantics inside an open transaction.
fn write_contacts(conn: &Connection, node: &str, contacts: &[Contact]) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO contacts(node_id, public_key, name, kind, path_len, last_advert, lat, lon, \
         last_modified) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
         ON CONFLICT(node_id, public_key) DO UPDATE SET name = excluded.name, \
         kind = excluded.kind, path_len = excluded.path_len, last_advert = excluded.last_advert, \
         lat = excluded.lat, lon = excluded.lon, last_modified = excluded.last_modified",
    )?;

    for c in contacts {
        stmt.execute(params![
            node,
            c.public_key,
            c.name,
            c.kind.as_u8(),
            c.path_len,
            c.last_advert,
            c.lat,
            c.lon,
            c.last_modified,
        ])?;
    }

    Ok(())
}

/// Builds a [`Contact`] from a row selecting all eight contact columns.
fn contact_from_row(r: &Row<'_>) -> rusqlite::Result<Contact> {
    Ok(Contact {
        public_key: r.get(0)?,
        name: r.get(1)?,
        kind: ContactKind::from_u8(r.get(2)?),
        path_len: r.get(3)?,
        last_advert: r.get(4)?,
        lat: r.get(5)?,
        lon: r.get(6)?,
        last_modified: r.get(7)?,
    })
}

/// Reads `(public_key, name)` of every contact of `node`, ordered by
/// `public_key` for binary-search prefix lookup.
fn read_contact_names(conn: &Connection, node: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT public_key, name FROM contacts WHERE node_id = ?1 ORDER BY public_key",
    )?;
    let rows = stmt.query_map(params![node], |r| Ok((r.get(0)?, r.get(1)?)))?;

    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Looks up the first contact name whose `public_key` begins with `prefix` in a
/// slice sorted by `public_key`.
fn lookup_contact_name<'a>(contacts: &'a [(String, String)], prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        return None;
    }

    let idx = contacts.partition_point(|(k, _)| k.as_str() < prefix);

    contacts
        .get(idx)
        .filter(|(k, _)| k.starts_with(prefix))
        .map(|(_, name)| name.as_str())
}

/// Computes the exclusive UTF-8 text upper bound for prefix range queries, or
/// `None` when every character in `prefix` is [`char::MAX`].
fn prefix_upper_bound(prefix: &str) -> Option<String> {
    for (byte_idx, c) in prefix.char_indices().rev() {
        let scalar = u32::from(c);

        if scalar < u32::from(char::MAX) {
            let next = match scalar + 1 {
                0xD800 => 0xE000,
                v => v,
            };

            if let Some(next_char) = char::from_u32(next) {
                let mut bound = String::with_capacity(byte_idx + next_char.len_utf8());

                bound.push_str(&prefix[..byte_idx]);
                bound.push(next_char);

                return Some(bound);
            }
        }
    }

    None
}

/// Reads `(idx, name, secret_hex)` of every stored channel, by slot.
fn stored_channels(conn: &Connection, node: &str) -> Result<Vec<(u8, String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT idx, name, secret_hex FROM channels WHERE node_id = ?1 ORDER BY idx",
    )?;
    let rows = stmt.query_map(params![node], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;

    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Decodes raw `(idx, name, secret_hex)` channel rows into [`Channel`] values.
fn parse_stored_channels(rows: &[(u8, String, String)]) -> Result<Vec<Channel>> {
    rows.iter()
        .map(|(idx, name, secret_hex)| {
            Ok(Channel {
                idx: *idx,
                name: name.clone(),
                secret: text::parse_secret(secret_hex)?,
            })
        })
        .collect()
}

/// Resolves a thread to its stored `(thread_kind, thread_key)`.
///
/// A channel's key is the secret of the channel stored at its slot, or
/// `idx:<n>` when the slot is empty.
fn thread_key(conn: &Connection, node: &str, thread: &ThreadId) -> Result<(&'static str, String)> {
    let ThreadId::Channel(idx) = thread else {
        return Ok((thread.kind(), thread.key()));
    };
    let mut stmt =
        conn.prepare_cached("SELECT secret_hex FROM channels WHERE node_id = ?1 AND idx = ?2")?;
    let secret: Option<String> = stmt
        .query_row(params![node, idx], |r| r.get(0))
        .optional()?;

    Ok((
        thread.kind(),
        secret.unwrap_or_else(|| format!("{SLOT_KEY_PREFIX}{idx}")),
    ))
}

/// Maps a stored row key back to the thread it is addressable as, or `None`
/// for a channel key that no slot currently uses.
fn row_thread(conn: &Connection, node: &str, kind: &str, key: &str) -> Result<Option<ThreadId>> {
    if kind != "channel" {
        return Ok(Some(ThreadId::Contact(key.to_string())));
    }

    Ok(resolve_channel_key(&stored_channels(conn, node)?, key))
}

/// Maps a channel row key to its thread given the node's stored `channels`
/// (as [`stored_channels`] reads them, by slot): the lowest slot holding the
/// secret, the slot itself for an `idx:<n>` key of an empty slot, else `None`.
fn resolve_channel_key(channels: &[(u8, String, String)], key: &str) -> Option<ThreadId> {
    if let Some(slot) = key.strip_prefix(SLOT_KEY_PREFIX) {
        let idx = slot.parse::<u8>().ok()?;

        return channels
            .iter()
            .all(|(slot_idx, ..)| *slot_idx != idx)
            .then_some(ThreadId::Channel(idx));
    }

    channels
        .iter()
        .find(|(_, _, secret_hex)| secret_hex == key)
        .map(|(idx, ..)| ThreadId::Channel(*idx))
}

/// Escapes `%`, `_`, and `\` so a `LIKE ... ESCAPE '\'` pattern matches
/// `text` literally.
fn escape_like(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());

    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            escaped.push('\\');
        }

        escaped.push(c);
    }

    escaped
}

/// Builds a [`Message`] from `message_cols!()` and an already-known thread.
fn message_from_row(r: &Row<'_>, thread: ThreadId) -> rusqlite::Result<Message> {
    let direction: String = r.get(1)?;
    let status: String = r.get(8)?;
    let snr: Option<f64> = r.get(7)?;

    Ok(Message {
        id: r.get(0)?,
        thread,
        direction: parse_direction(&direction).ok_or_else(|| bad_value(1, &direction))?,
        sender: r.get(2)?,
        text: r.get(3)?,
        sender_ts: r.get(4)?,
        received_at: r.get(5)?,
        path_len: r.get(6)?,
        snr: snr.map(|v| v as f32),
        status: DeliveryStatus::parse(&status).ok_or_else(|| bad_value(8, &status))?,
    })
}

/// Builds the error for an unrecognised enum string in column `col`.
fn bad_value(col: usize, value: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        col,
        Type::Text,
        format!("unrecognised value {value:?}").into(),
    )
}

/// Returns the database spelling of a direction.
fn direction_str(d: Direction) -> &'static str {
    match d {
        Direction::In => "in",
        Direction::Out => "out",
    }
}

/// Parses the output of [`direction_str`].
fn parse_direction(s: &str) -> Option<Direction> {
    match s {
        "in" => Some(Direction::In),
        "out" => Some(Direction::Out),
        _ => None,
    }
}

/// Returns the database spelling of a notification mode.
fn notify_str(mode: NotifyMode) -> &'static str {
    match mode {
        NotifyMode::Default => "default",
        NotifyMode::All => "all",
        NotifyMode::Mute => "mute",
    }
}

/// Parses a stored notification mode string; unknown values map to
/// [`NotifyMode::Default`].
fn parse_notify(stored: &str) -> NotifyMode {
    match stored {
        "all" => NotifyMode::All,
        "mute" => NotifyMode::Mute,
        _ => NotifyMode::Default,
    }
}

/// Reads the stored mode of a conversation key; any unknown stored value
/// reads as [`NotifyMode::Default`].
fn read_notify(
    conn: &Connection,
    node: &str,
    kind: &str,
    key: &str,
) -> rusqlite::Result<NotifyMode> {
    let mut stmt = conn.prepare_cached(
        "SELECT notify FROM thread_state \
         WHERE node_id = ?1 AND thread_kind = ?2 AND thread_key = ?3",
    )?;
    let stored: Option<String> = stmt
        .query_row(params![node, kind, key], |r| r.get(0))
        .optional()?;

    Ok(stored.as_deref().map_or(NotifyMode::Default, parse_notify))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE: &str = "aa00000000000000000000000000000000000000000000000000000000000000";

    fn channel_message(idx: u8, body: &str) -> NewMessage {
        NewMessage {
            thread: ThreadId::Channel(idx),
            direction: Direction::In,
            sender: Some("Al".into()),
            text: body.into(),
            sender_ts: 10,
            received_at: 15,
            path_len: None,
            snr: None,
            status: DeliveryStatus::Received,
        }
    }

    mod search {
        use super::*;

        /// An incoming message on `thread` from `sender` with a unique clock.
        fn said(thread: ThreadId, sender: Option<&str>, text: &str, ts: u32) -> NewMessage {
            NewMessage {
                thread,
                direction: Direction::In,
                sender: sender.map(str::to_string),
                text: text.into(),
                sender_ts: ts,
                received_at: i64::from(ts),
                path_len: None,
                snr: None,
                status: DeliveryStatus::Received,
            }
        }

        /// A store with the stored channel `#a` in slot 0.
        fn store_with_channel() -> Store {
            let s = Store::open_memory().unwrap();

            s.replace_channels(
                NODE,
                &[Channel {
                    idx: 0,
                    name: "#a".into(),
                    secret: [1; 16],
                }],
            )
            .unwrap();

            s
        }

        /// The texts of the hits for `query`, in order.
        fn texts(s: &Store, query: &str) -> Vec<String> {
            s.search(NODE, query, 100)
                .unwrap()
                .into_iter()
                .map(|m| m.text)
                .collect()
        }

        #[test]
        fn should_match_the_text() {
            let s = store_with_channel();

            s.insert_message(NODE, &said(ThreadId::Channel(0), None, "net at eight", 1))
                .unwrap();
            s.insert_message(NODE, &said(ThreadId::Channel(0), None, "lunch", 2))
                .unwrap();

            assert_eq!(texts(&s, "at eig"), ["net at eight"]);
        }

        #[test]
        fn should_match_the_sender() {
            let s = store_with_channel();

            s.insert_message(NODE, &said(ThreadId::Channel(0), Some("Carol"), "hi", 1))
                .unwrap();
            s.insert_message(NODE, &said(ThreadId::Channel(0), Some("Bob"), "yo", 2))
                .unwrap();

            assert_eq!(texts(&s, "aro"), ["hi"]);
        }

        #[test]
        fn should_ignore_ascii_case() {
            let s = store_with_channel();

            s.insert_message(
                NODE,
                &said(ThreadId::Channel(0), Some("Dave"), "Antenna", 1),
            )
            .unwrap();

            assert_eq!(texts(&s, "ANTENNA"), ["Antenna"]);
            assert_eq!(texts(&s, "dAvE"), ["Antenna"]);
        }

        #[test]
        fn should_treat_percent_and_underscore_literally() {
            let s = store_with_channel();

            for (ts, body) in [(1, "50% off"), (2, "a_b"), (3, "axb"), (4, "plain")] {
                s.insert_message(NODE, &said(ThreadId::Channel(0), None, body, ts))
                    .unwrap();
            }

            assert_eq!(texts(&s, "%"), ["50% off"]);
            assert_eq!(texts(&s, "_"), ["a_b"]);
            assert_eq!(texts(&s, "a_b"), ["a_b"]);
        }

        #[test]
        fn should_treat_a_backslash_literally() {
            let s = store_with_channel();

            for (ts, body) in [(1, r"C:\temp"), (2, "C:temp")] {
                s.insert_message(NODE, &said(ThreadId::Channel(0), None, body, ts))
                    .unwrap();
            }

            assert_eq!(texts(&s, r"\"), [r"C:\temp"]);
        }

        #[test]
        fn should_keep_search_cost_low_when_fifty_thousand_matches_are_hidden() {
            let s = store_with_channel();

            for ts in 1..=300 {
                s.insert_message(
                    NODE,
                    &said(ThreadId::Channel(0), None, "visible antenna", ts),
                )
                .unwrap();
            }

            // Newer than every visible row, in a channel no slot holds.
            s.lock()
                .execute_batch(&format!(
                    "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<50000) \
                     INSERT INTO messages(node_id, thread_kind, thread_key, direction, text, \
                                          sender_ts, received_at, status) \
                     SELECT '{NODE}', 'channel', 'removed-secret', 'in', 'hidden antenna '||x, \
                            x, x, 'received' FROM n"
                ))
                .unwrap();

            let started = std::time::Instant::now();
            let hits = s.search(NODE, "antenna", 200).unwrap();
            let elapsed = started.elapsed();

            assert_eq!(hits.len(), 200);
            assert!(
                hits.iter().all(|m| m.text == "visible antenna"),
                "a hidden row was returned"
            );
            assert!(
                elapsed < std::time::Duration::from_millis(300),
                "search took {elapsed:?}"
            );
        }

        #[test]
        fn should_exclude_another_nodes_rows() {
            let s = store_with_channel();
            let other = "bb00000000000000000000000000000000000000000000000000000000000000";

            s.insert_message(NODE, &said(ThreadId::Channel(0), None, "shared word", 1))
                .unwrap();
            s.replace_channels(
                other,
                &[Channel {
                    idx: 0,
                    name: "#a".into(),
                    secret: [1; 16],
                }],
            )
            .unwrap();
            s.insert_message(other, &said(ThreadId::Channel(0), None, "shared word", 2))
                .unwrap();

            // The other radio holds the same channel, so only the node
            // filter keeps its row out of NODE's results.

            assert_eq!(s.search(NODE, "shared", 10).unwrap().len(), 1);
            assert_eq!(s.search(other, "shared", 10).unwrap().len(), 1);
        }

        #[test]
        fn should_exclude_a_removed_channels_rows() {
            let s = store_with_channel();

            s.insert_message(NODE, &said(ThreadId::Channel(0), None, "old news", 1))
                .unwrap();
            s.replace_channels(NODE, &[]).unwrap();

            // Slot 0 is now empty, so the old channel's rows have no thread.
            assert!(texts(&s, "old news").is_empty());
        }

        #[test]
        fn should_exclude_slot_rows_hidden_by_a_new_channel() {
            let s = Store::open_memory().unwrap();

            s.insert_message(NODE, &said(ThreadId::Channel(6), None, "slot six", 1))
                .unwrap();

            assert_eq!(texts(&s, "slot six"), ["slot six"]);

            s.replace_channels(
                NODE,
                &[Channel {
                    idx: 6,
                    name: "#new".into(),
                    secret: [6; 16],
                }],
            )
            .unwrap();

            assert!(texts(&s, "slot six").is_empty());
        }

        #[test]
        fn should_return_newest_first_and_stop_at_the_limit() {
            let s = store_with_channel();

            for ts in 1..=5 {
                s.insert_message(
                    NODE,
                    &said(ThreadId::Channel(0), None, &format!("hit {ts}"), ts),
                )
                .unwrap();
            }

            let hits = s.search(NODE, "hit", 3).unwrap();
            let texts: Vec<&str> = hits.iter().map(|m| m.text.as_str()).collect();

            assert_eq!(texts, ["hit 5", "hit 4", "hit 3"]);
        }

        #[test]
        fn should_resolve_the_thread_of_channel_and_contact_hits() {
            let s = store_with_channel();
            let contact = ThreadId::Contact("a1a1a1a1a1a1".into());

            s.insert_message(NODE, &said(ThreadId::Channel(0), None, "needle one", 1))
                .unwrap();
            s.insert_message(NODE, &said(contact.clone(), None, "needle two", 2))
                .unwrap();

            let threads: Vec<ThreadId> = s
                .search(NODE, "needle", 10)
                .unwrap()
                .into_iter()
                .map(|m| m.thread)
                .collect();

            assert_eq!(threads, [contact, ThreadId::Channel(0)]);
        }

        #[test]
        fn should_find_nothing_for_a_blank_query() {
            let s = store_with_channel();

            s.insert_message(NODE, &said(ThreadId::Channel(0), None, "anything", 1))
                .unwrap();

            assert!(texts(&s, "").is_empty());
            assert!(texts(&s, "  \t").is_empty());
        }

        #[test]
        fn should_trim_the_query() {
            let s = store_with_channel();

            s.insert_message(NODE, &said(ThreadId::Channel(0), None, "anything", 1))
                .unwrap();

            assert_eq!(texts(&s, "  thing "), ["anything"]);
        }
    }

    mod open {
        use super::*;

        #[test]
        fn should_write_the_current_schema_version_on_a_fresh_file() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("fresh.db");

            drop(Store::open(&path).unwrap());

            let conn = Connection::open(&path).unwrap();
            let version: String = conn
                .query_row(
                    "SELECT value FROM meta WHERE key = 'schema_version'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(version, SCHEMA_VERSION.to_string());
        }

        #[test]
        fn should_create_a_missing_parent_directory() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a").join("b").join("x.db");

            let opened = Store::open(&path);

            assert!(opened.is_ok(), "open failed: {:?}", opened.err());
            assert!(path.is_file());
        }
    }

    mod archive {
        use super::*;

        /// Alice's direct thread.
        fn alice() -> ThreadId {
            ThreadId::Contact("a1a1a1a1a1a1".into())
        }

        /// An incoming message from Alice with text `body`, sent at `ts`.
        fn from_alice(body: &str, ts: u32) -> NewMessage {
            NewMessage {
                thread: alice(),
                direction: Direction::In,
                sender: None,
                text: body.into(),
                sender_ts: ts,
                received_at: i64::from(ts),
                path_len: None,
                snr: None,
                status: DeliveryStatus::Received,
            }
        }

        /// The threads of `NODE` that are not archived.
        fn listed(s: &Store) -> Vec<ThreadId> {
            s.threads(NODE)
                .unwrap()
                .into_iter()
                .filter(|t| !t.archived)
                .map(|t| t.thread)
                .collect()
        }

        #[test]
        fn should_unlist_the_thread_and_mark_it_read_but_keep_its_history() {
            let s = Store::open_memory().unwrap();

            s.insert_message(NODE, &from_alice("hello", 1)).unwrap();
            s.archive(NODE, &alice()).unwrap();

            assert_eq!(listed(&s), Vec::<ThreadId>::new());
            assert_eq!(s.unread_total(NODE).unwrap(), 0);
            assert_eq!(s.messages(NODE, &alice(), 10).unwrap().len(), 1);
        }

        #[test]
        fn should_list_the_thread_again_when_a_new_message_arrives() {
            let s = Store::open_memory().unwrap();

            s.insert_message(NODE, &from_alice("hello", 1)).unwrap();
            s.archive(NODE, &alice()).unwrap();
            s.insert_message(NODE, &from_alice("again", 2)).unwrap();

            assert_eq!(listed(&s), [alice()]);
        }

        #[test]
        fn should_still_list_the_thread_flagged_archived() {
            let s = Store::open_memory().unwrap();

            s.insert_message(NODE, &from_alice("hello", 1)).unwrap();
            s.archive(NODE, &alice()).unwrap();

            let archived: Vec<bool> = s
                .threads(NODE)
                .unwrap()
                .iter()
                .map(|t| t.archived)
                .collect();

            assert_eq!(archived, [true]);
        }

        #[test]
        fn should_list_the_thread_again_when_unarchived_and_keep_it_read() {
            let s = Store::open_memory().unwrap();

            s.insert_message(NODE, &from_alice("hello", 1)).unwrap();
            s.archive(NODE, &alice()).unwrap();
            s.unarchive(NODE, &alice()).unwrap();

            assert_eq!(listed(&s), [alice()]);
            assert_eq!(s.unread_total(NODE).unwrap(), 0);
        }

        #[test]
        fn should_keep_the_notification_mode() {
            let s = Store::open_memory().unwrap();

            s.insert_message(NODE, &from_alice("hello", 1)).unwrap();
            s.set_notify(NODE, &alice(), NotifyMode::Mute).unwrap();
            s.archive(NODE, &alice()).unwrap();

            assert_eq!(s.notify_mode(NODE, &alice()).unwrap(), NotifyMode::Mute);
        }
    }

    mod channel_identity {
        use super::*;

        #[test]
        fn should_hide_slot_history_once_a_channel_is_stored_and_restore_it_on_removal() {
            let s = Store::open_memory().unwrap();
            let slot = ThreadId::Channel(6);
            let id = s
                .insert_message(NODE, &channel_message(6, "before"))
                .unwrap()
                .unwrap();

            assert_eq!(s.messages(NODE, &slot, 10).unwrap().len(), 1);
            assert_eq!(s.message(NODE, id).unwrap().unwrap().thread, slot);

            s.replace_channels(
                NODE,
                &[Channel {
                    idx: 6,
                    name: "#new".into(),
                    secret: [6; 16],
                }],
            )
            .unwrap();

            assert!(s.messages(NODE, &slot, 10).unwrap().is_empty());
            assert_eq!(s.message(NODE, id).unwrap(), None);

            s.replace_channels(NODE, &[]).unwrap();

            assert_eq!(s.messages(NODE, &slot, 10).unwrap().len(), 1);
            assert_eq!(s.message(NODE, id).unwrap().unwrap().thread, slot);
        }
    }

    mod perf {
        use std::sync::mpsc;
        use std::thread;
        use std::time::Duration;

        use super::*;

        const OTHER: &str = "bb00000000000000000000000000000000000000000000000000000000000000";

        fn msg(
            thread: ThreadId,
            direction: Direction,
            sender: Option<&str>,
            text: &str,
            ts: u32,
        ) -> NewMessage {
            NewMessage {
                thread,
                direction,
                sender: sender.map(str::to_string),
                text: text.into(),
                sender_ts: ts,
                received_at: i64::from(ts) + 100,
                path_len: Some(2),
                snr: Some(6.5),
                status: match direction {
                    Direction::In => DeliveryStatus::Received,
                    Direction::Out => DeliveryStatus::Sent,
                },
            }
        }

        fn make_contact(key_prefix: &str, suffix: char, name: &str, last_advert: u32) -> Contact {
            let mut public_key = key_prefix.to_string();

            while public_key.len() < 64 {
                public_key.push(suffix);
            }

            Contact {
                public_key,
                name: name.into(),
                kind: ContactKind::Chat,
                path_len: 1,
                last_advert,
                lat: 12_345,
                lon: -67_890,
                last_modified: last_advert,
            }
        }

        fn explain_plan(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> String {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let details: Vec<String> = stmt
                .query_map(params, |r| r.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();

            details.join("\n")
        }

        #[test]
        fn query_plans_avoid_temp_btree() {
            let s = Store::open_memory().unwrap();
            let secret = [0x11; 16];
            let secret_hex = text::to_hex(&secret);

            s.replace_channels(
                NODE,
                &[Channel {
                    idx: 0,
                    name: "#general".into(),
                    secret,
                }],
            )
            .unwrap();
            s.replace_channels(
                OTHER,
                &[Channel {
                    idx: 0,
                    name: "#other".into(),
                    secret: [0x22; 16],
                }],
            )
            .unwrap();

            for ts in 1..=20 {
                s.insert_message(
                    NODE,
                    &msg(
                        ThreadId::Channel(0),
                        Direction::In,
                        Some("Al"),
                        "needle",
                        ts,
                    ),
                )
                .unwrap();
                s.insert_message(
                    OTHER,
                    &msg(
                        ThreadId::Channel(0),
                        Direction::In,
                        Some("Bo"),
                        "needle",
                        ts,
                    ),
                )
                .unwrap();
            }

            let conn = s.lock_read();
            let messages_plan = explain_plan(
                &conn,
                MESSAGES_SQL,
                params![NODE, "channel", secret_hex, 50u32],
            );
            let search_plan = explain_plan(&conn, SEARCH_SQL, params![NODE, "%needle%"]);
            let unread_plan = explain_plan(
                &conn,
                UNREAD_INCOMING_SQL,
                params![NODE, "channel", secret_hex],
            );

            assert!(
                !messages_plan.contains("USE TEMP B-TREE FOR ORDER BY")
                    && messages_plan.contains("messages_thread_id"),
                "messages() plan did not use messages_thread_id without temp B-tree:\n{messages_plan}"
            );
            assert!(
                !search_plan.contains("USE TEMP B-TREE FOR ORDER BY")
                    && search_plan.contains("messages_node_id"),
                "search() plan did not use messages_node_id without temp B-tree:\n{search_plan}"
            );
            assert!(
                !unread_plan.contains("USE TEMP B-TREE FOR ORDER BY")
                    && unread_plan.contains("messages_thread_dir_id"),
                "unread_incoming() plan did not use messages_thread_dir_id without temp B-tree:\n{unread_plan}"
            );
        }

        #[test]
        fn migrates_v3_file_to_add_indexes_and_keeps_schema_v3() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("legacy_v3.db");
            let peer = "0a0b0c0d0e0f";

            {
                let conn = Connection::open(&path).unwrap();
                conn.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);")
                    .unwrap();
                conn.execute_batch(SCHEMA).unwrap();
                conn.execute(
                    "INSERT INTO meta(key, value) VALUES('schema_version', '3')",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO messages(node_id, thread_kind, thread_key, direction, sender, \
                     text, sender_ts, received_at, status) \
                     VALUES(?1, 'contact', ?2, 'in', NULL, 'kept message', 10, 20, 'received')",
                    params![NODE, peer],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO messages(node_id, thread_kind, thread_key, direction, sender, \
                     text, sender_ts, received_at, status) \
                     VALUES(?1, 'contact', ?2, 'in', NULL, 'other node', 11, 21, 'received')",
                    params![OTHER, peer],
                )
                .unwrap();
            }

            let store = Store::open(&path).unwrap();
            let dm = ThreadId::Contact(peer.into());
            let msgs = store.messages(NODE, &dm, 10).unwrap();

            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs[0].text, "kept message");

            let conn = store.lock_read();
            let version: String = conn
                .query_row(
                    "SELECT value FROM meta WHERE key = 'schema_version'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(version, "3");

            let mut stmt = conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name = ?1")
                .unwrap();
            for index_name in [
                "messages_thread_id",
                "messages_thread_dir_id",
                "messages_node_id",
            ] {
                let found: Option<String> = stmt
                    .query_row(params![index_name], |r| r.get(0))
                    .optional()
                    .unwrap();
                assert_eq!(
                    found.as_deref(),
                    Some(index_name),
                    "missing migrated index {index_name}"
                );
            }
        }

        #[test]
        fn read_connection_does_not_block_on_write_lock() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("concurrent.db");
            let store = Store::open(&path).unwrap();

            store
                .replace_channels(
                    NODE,
                    &[Channel {
                        idx: 0,
                        name: "#pub".into(),
                        secret: [1; 16],
                    }],
                )
                .unwrap();
            store
                .replace_channels(
                    OTHER,
                    &[Channel {
                        idx: 0,
                        name: "#other".into(),
                        secret: [1; 16],
                    }],
                )
                .unwrap();
            store
                .insert_message(
                    NODE,
                    &msg(ThreadId::Channel(0), Direction::In, Some("Al"), "hello", 1),
                )
                .unwrap();
            store
                .insert_message(
                    OTHER,
                    &msg(
                        ThreadId::Channel(0),
                        Direction::In,
                        Some("Eve"),
                        "competing",
                        2,
                    ),
                )
                .unwrap();

            let write_guard = store.lock();

            let (tx_a, rx_a) = mpsc::channel();
            let store_a = store.clone();
            let handle_a = thread::spawn(move || {
                let res = store_a.messages(NODE, &ThreadId::Channel(0), 10);
                let _ = tx_a.send(res);
            });

            let (tx_b, rx_b) = mpsc::channel();
            let store_b = store.clone();
            let handle_b = thread::spawn(move || {
                let res = store_b.threads(NODE);
                let _ = tx_b.send(res);
            });

            let res_a = rx_a.recv_timeout(Duration::from_secs(2));
            let res_b = rx_b.recv_timeout(Duration::from_secs(2));

            drop(write_guard);
            handle_a.join().unwrap();
            handle_b.join().unwrap();

            let msgs = res_a
                .expect("messages() blocked while write lock was held")
                .unwrap();
            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs[0].text, "hello");

            let threads = res_b
                .expect("threads() blocked while write lock was held")
                .unwrap();
            assert_eq!(threads.len(), 1);
            assert_eq!(threads[0].title, "#pub");
            assert_eq!(threads[0].last_text.as_deref(), Some("hello"));
            assert_eq!(threads[0].last_sender.as_deref(), Some("Al"));
        }

        #[test]
        fn concurrent_write_preserves_threads_snapshot_consistency() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("snapshot.db");
            let store = Store::open(&path).unwrap();

            store
                .replace_channels(
                    NODE,
                    &[Channel {
                        idx: 0,
                        name: "#pub".into(),
                        secret: [1; 16],
                    }],
                )
                .unwrap();
            store
                .replace_channels(
                    OTHER,
                    &[Channel {
                        idx: 0,
                        name: "#other".into(),
                        secret: [1; 16],
                    }],
                )
                .unwrap();
            store
                .insert_message(
                    OTHER,
                    &msg(
                        ThreadId::Channel(0),
                        Direction::In,
                        Some("Eve"),
                        "other node noise",
                        1,
                    ),
                )
                .unwrap();

            let (paused_tx, paused_rx) = mpsc::channel();
            let (resume_tx, resume_rx) = mpsc::channel();
            let store_w = store.clone();
            let worker = thread::spawn(move || {
                store_w.threads_with_hook(NODE, move || {
                    let _ = paused_tx.send(());
                    let _ = resume_rx.recv_timeout(Duration::from_secs(5));
                })
            });

            let paused = paused_rx.recv_timeout(Duration::from_secs(5));
            let committed_id = store
                .insert_message(
                    NODE,
                    &msg(
                        ThreadId::Channel(0),
                        Direction::In,
                        Some("Al"),
                        "first beacon",
                        10,
                    ),
                )
                .unwrap();

            let _ = resume_tx.send(());
            let worker_res = worker.join().unwrap();

            assert!(paused.is_ok(), "worker did not reach after_latest hook");
            assert!(committed_id.is_some());

            let snapshot_threads = worker_res.unwrap();
            assert_eq!(snapshot_threads.len(), 1);
            assert_eq!(snapshot_threads[0].thread, ThreadId::Channel(0));
            assert_eq!(snapshot_threads[0].last_text, None);
            assert_eq!(snapshot_threads[0].last_sender, None);
            assert_eq!(snapshot_threads[0].unread, 0);

            // A fresh read after the write sees the committed message.
            let after = store.threads(NODE).unwrap();
            assert_eq!(after[0].last_text.as_deref(), Some("first beacon"));
            assert_eq!(after[0].unread, 1);

            // Verify search_snapshot returns consistent title + channel_secret,
            // excludes competing nodes and replaced channels, and returns channels on blank query.
            let dm_prefix = "0a0b0c0d0e0f";
            store
                .replace_contacts(NODE, &[make_contact(dm_prefix, '1', "Alice", 50)])
                .unwrap();
            store
                .insert_message(
                    NODE,
                    &msg(
                        ThreadId::Contact(dm_prefix.into()),
                        Direction::In,
                        None,
                        "dm beacon",
                        11,
                    ),
                )
                .unwrap();
            store
                .insert_message(
                    OTHER,
                    &msg(
                        ThreadId::Channel(0),
                        Direction::In,
                        Some("Eve"),
                        "competing beacon",
                        12,
                    ),
                )
                .unwrap();

            // Insert into a channel that is then replaced so it becomes hidden.
            store
                .replace_channels(
                    NODE,
                    &[
                        Channel {
                            idx: 0,
                            name: "#pub".into(),
                            secret: [1; 16],
                        },
                        Channel {
                            idx: 1,
                            name: "#old".into(),
                            secret: [9; 16],
                        },
                    ],
                )
                .unwrap();
            store
                .insert_message(
                    NODE,
                    &msg(
                        ThreadId::Channel(1),
                        Direction::In,
                        Some("Al"),
                        "old beacon",
                        13,
                    ),
                )
                .unwrap();
            store
                .replace_channels(
                    NODE,
                    &[
                        Channel {
                            idx: 0,
                            name: "#pub".into(),
                            secret: [1; 16],
                        },
                        Channel {
                            idx: 1,
                            name: "#new".into(),
                            secret: [8; 16],
                        },
                    ],
                )
                .unwrap();

            let blank = store.search_snapshot(NODE, "   ", 10).unwrap();
            assert!(blank.hits.is_empty());
            assert_eq!(blank.channels.len(), 2);

            let snap = store.search_snapshot(NODE, "beacon", 10).unwrap();
            assert_eq!(snap.channels.len(), 2);
            assert_eq!(snap.hits.len(), 2);

            // Newest first: DM hit then channel 0 hit (old channel 1 & OTHER excluded).
            assert_eq!(snap.hits[0].message.text, "dm beacon");
            assert_eq!(snap.hits[0].title, "Alice");
            assert_eq!(snap.hits[0].channel_secret, None);

            assert_eq!(snap.hits[1].message.text, "first beacon");
            assert_eq!(snap.hits[1].title, "#pub");
            assert_eq!(snap.hits[1].channel_secret, Some([1; 16]));
        }

        #[test]
        fn threads_populates_last_sender_and_preserves_contact_prefix_order() {
            let s = Store::open_memory().unwrap();
            let prefix = "a1b2c3d4e5f6";
            let archived_prefix = "c3c3c3c3c3c3";

            s.replace_channels(
                NODE,
                &[
                    Channel {
                        idx: 0,
                        name: "#empty".into(),
                        secret: [1; 16],
                    },
                    Channel {
                        idx: 1,
                        name: "#chat".into(),
                        secret: [2; 16],
                    },
                ],
            )
            .unwrap();
            s.replace_channels(
                OTHER,
                &[Channel {
                    idx: 1,
                    name: "#chat".into(),
                    secret: [2; 16],
                }],
            )
            .unwrap();

            // Competing contact with a higher public_key has a lexicographically earlier name.
            s.replace_contacts(
                NODE,
                &[
                    make_contact(prefix, 'f', "Aaron", 999),
                    make_contact(prefix, '0', "Zoe", 10),
                ],
            )
            .unwrap();
            s.replace_contacts(OTHER, &[make_contact(prefix, '0', "Intruder", 1)])
                .unwrap();

            s.insert_message(
                NODE,
                &msg(ThreadId::Channel(1), Direction::In, Some("Bo"), "first", 10),
            )
            .unwrap();
            s.insert_message(
                NODE,
                &msg(
                    ThreadId::Channel(1),
                    Direction::In,
                    Some("Al"),
                    "second",
                    20,
                ),
            )
            .unwrap();
            // Competing node writes a newer message to the same channel secret.
            s.insert_message(
                OTHER,
                &msg(
                    ThreadId::Channel(1),
                    Direction::In,
                    Some("Eve"),
                    "other-newest",
                    30,
                ),
            )
            .unwrap();

            s.insert_message(
                NODE,
                &msg(
                    ThreadId::Contact(prefix.into()),
                    Direction::In,
                    None,
                    "dm body",
                    25,
                ),
            )
            .unwrap();
            s.insert_message(
                NODE,
                &msg(
                    ThreadId::Contact(archived_prefix.into()),
                    Direction::In,
                    None,
                    "old dm",
                    5,
                ),
            )
            .unwrap();
            s.archive(NODE, &ThreadId::Contact(archived_prefix.into()))
                .unwrap();

            let threads = s.threads(NODE).unwrap();
            assert_eq!(threads.len(), 4);

            // Channel 0: empty.
            assert_eq!(threads[0].thread, ThreadId::Channel(0));
            assert_eq!(threads[0].last_sender, None);
            assert_eq!(threads[0].last_text, None);
            assert_eq!(threads[0].unread, 0);
            assert!(!threads[0].archived);

            // Channel 1: newest message is from "Al", unaffected by OTHER's "Eve".
            assert_eq!(threads[1].thread, ThreadId::Channel(1));
            assert_eq!(threads[1].last_sender.as_deref(), Some("Al"));
            assert_eq!(threads[1].last_text.as_deref(), Some("second"));
            assert_eq!(threads[1].unread, 2);
            assert!(!threads[1].archived);

            // Contact thread 1: resolves lowest public_key ("Zoe"), not "Aaron".
            assert_eq!(threads[2].thread, ThreadId::Contact(prefix.into()));
            assert_eq!(threads[2].title, "Zoe");
            assert_eq!(threads[2].last_sender, None);
            assert_eq!(threads[2].last_text.as_deref(), Some("dm body"));
            assert_eq!(threads[2].unread, 1);
            assert!(!threads[2].archived);

            // Contact thread 2: archived, unknown contact falls back to raw prefix.
            assert_eq!(threads[3].thread, ThreadId::Contact(archived_prefix.into()));
            assert_eq!(threads[3].title, archived_prefix);
            assert_eq!(threads[3].last_sender, None);
            assert_eq!(threads[3].unread, 0);
            assert!(threads[3].archived);
        }

        #[test]
        fn channel_and_contact_by_prefix_contracts() {
            let s = Store::open_memory().unwrap();
            let ch_node = Channel {
                idx: 2,
                name: "#local".into(),
                secret: [0xaa; 16],
            };
            let ch_other_same_slot = Channel {
                idx: 2,
                name: "#remote".into(),
                secret: [0xbb; 16],
            };
            let ch_other_only = Channel {
                idx: 3,
                name: "#remote-only".into(),
                secret: [0xcc; 16],
            };

            s.replace_channels(NODE, std::slice::from_ref(&ch_node))
                .unwrap();
            s.replace_channels(OTHER, &[ch_other_same_slot, ch_other_only])
                .unwrap();

            assert_eq!(s.channel(NODE, 2).unwrap(), Some(ch_node));
            assert_eq!(s.channel(NODE, 3).unwrap(), None);
            assert_eq!(s.channel("", 2).unwrap(), None);
            assert_eq!(s.channel("   ", 2).unwrap(), None);

            let prefix = "0a0b0c0d0e0f";
            let c_low = make_contact(&format!("{prefix}1"), '0', "Zelda", 10);
            let c_high = make_contact(&format!("{prefix}2"), '0', "Aaron", 999);
            let c_other_lower = make_contact(&format!("{prefix}0"), '0', "OtherLow", 1);

            s.replace_contacts(NODE, &[c_high.clone(), c_low.clone()])
                .unwrap();
            s.replace_contacts(OTHER, &[c_other_lower]).unwrap();

            assert_eq!(s.contact_by_prefix(NODE, "").unwrap(), None);
            assert_eq!(s.contact_by_prefix(NODE, "  ").unwrap(), None);
            assert_eq!(s.contact_by_prefix(NODE, "ÿ").unwrap(), None);
            assert_eq!(s.contact_by_prefix(NODE, "\u{10FFFF}").unwrap(), None);
            assert_eq!(
                s.contact_by_prefix(NODE, &c_high.public_key).unwrap(),
                Some(c_high)
            );
            assert_eq!(s.contact_by_prefix(NODE, prefix).unwrap(), Some(c_low));

            // Verify UTF-8 upper-bound edge cases directly.
            assert_eq!(prefix_upper_bound("ÿ").as_deref(), Some("\u{0100}"));
            assert_eq!(prefix_upper_bound("\u{D7FF}").as_deref(), Some("\u{E000}"));
            assert_eq!(prefix_upper_bound("a\u{10FFFF}").as_deref(), Some("b"));
            assert_eq!(prefix_upper_bound("\u{10FFFF}"), None);
        }

        #[test]
        fn has_older_messages_contracts() {
            let s = Store::open_memory().unwrap();
            let dm = ThreadId::Contact("a1a1a1a1a1a1".into());
            let other_dm = ThreadId::Contact("b2b2b2b2b2b2".into());

            // Empty thread.
            assert!(!s.has_older_messages(NODE, &dm, 100).unwrap());

            // Malformed raw empty-key row must still yield false for Contact("").
            s.lock()
                .execute(
                    "INSERT INTO messages(node_id, thread_kind, thread_key, direction, sender, \
                     text, sender_ts, received_at, status) \
                     VALUES(?1, 'contact', '', 'in', NULL, 'bad', 1, 1, 'received')",
                    params![NODE],
                )
                .unwrap();
            assert!(
                !s.has_older_messages(NODE, &ThreadId::Contact(String::new()), i64::MAX)
                    .unwrap()
            );

            // Older rows on OTHER node and another thread on NODE must not count.
            s.insert_message(OTHER, &msg(dm.clone(), Direction::In, None, "other", 1))
                .unwrap();
            s.insert_message(
                NODE,
                &msg(other_dm.clone(), Direction::In, None, "other-thread", 2),
            )
            .unwrap();

            let m1 = s
                .insert_message(NODE, &msg(dm.clone(), Direction::In, None, "one", 3))
                .unwrap()
                .unwrap();
            assert!(!s.has_older_messages(NODE, &dm, 0).unwrap());
            assert!(!s.has_older_messages(NODE, &dm, -5).unwrap());
            assert!(!s.has_older_messages(NODE, &dm, m1).unwrap());

            let m2 = s
                .insert_message(NODE, &msg(dm.clone(), Direction::In, None, "two", 4))
                .unwrap()
                .unwrap();
            assert!(s.has_older_messages(NODE, &dm, m2).unwrap());
            assert!(!s.has_older_messages(NODE, &dm, m1).unwrap());

            // Unaddressable higher duplicate channel slot returns false.
            s.replace_channels(
                NODE,
                &[
                    Channel {
                        idx: 1,
                        name: "#a".into(),
                        secret: [7; 16],
                    },
                    Channel {
                        idx: 5,
                        name: "#a-dup".into(),
                        secret: [7; 16],
                    },
                ],
            )
            .unwrap();
            let d1 = s
                .insert_message(
                    NODE,
                    &msg(ThreadId::Channel(1), Direction::In, Some("Al"), "d1", 10),
                )
                .unwrap()
                .unwrap();
            let d2 = s
                .insert_message(
                    NODE,
                    &msg(ThreadId::Channel(1), Direction::In, Some("Al"), "d2", 11),
                )
                .unwrap()
                .unwrap();
            assert!(d1 < d2);
            assert!(
                s.has_older_messages(NODE, &ThreadId::Channel(1), d2)
                    .unwrap()
            );
            assert!(
                !s.has_older_messages(NODE, &ThreadId::Channel(5), d2)
                    .unwrap()
            );

            // Channel replacement in slot 0 checks the new occupant's history.
            s.replace_channels(
                NODE,
                &[Channel {
                    idx: 0,
                    name: "#old".into(),
                    secret: [1; 16],
                }],
            )
            .unwrap();
            let a1 = s
                .insert_message(
                    NODE,
                    &msg(ThreadId::Channel(0), Direction::In, Some("Al"), "a1", 20),
                )
                .unwrap()
                .unwrap();
            let a2 = s
                .insert_message(
                    NODE,
                    &msg(ThreadId::Channel(0), Direction::In, Some("Al"), "a2", 21),
                )
                .unwrap()
                .unwrap();
            assert!(a1 < a2);
            assert!(
                s.has_older_messages(NODE, &ThreadId::Channel(0), a2)
                    .unwrap()
            );

            s.replace_channels(
                NODE,
                &[Channel {
                    idx: 0,
                    name: "#new".into(),
                    secret: [2; 16],
                }],
            )
            .unwrap();
            assert!(
                !s.has_older_messages(NODE, &ThreadId::Channel(0), a2)
                    .unwrap()
            );

            let b1 = s
                .insert_message(
                    NODE,
                    &msg(ThreadId::Channel(0), Direction::In, Some("Al"), "b1", 22),
                )
                .unwrap()
                .unwrap();
            assert!(
                !s.has_older_messages(NODE, &ThreadId::Channel(0), b1)
                    .unwrap()
            );
            let b2 = s
                .insert_message(
                    NODE,
                    &msg(ThreadId::Channel(0), Direction::In, Some("Al"), "b2", 23),
                )
                .unwrap()
                .unwrap();
            assert!(
                s.has_older_messages(NODE, &ThreadId::Channel(0), b2)
                    .unwrap()
            );
        }
    }
}

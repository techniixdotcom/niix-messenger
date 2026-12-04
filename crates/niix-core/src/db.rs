//! The encrypted database: one SQLCipher file holding everything the app remembers.
//!
//! The whole file is encrypted, page by page, with a key derived from the master key (see
//! [`crate::vault`]); nothing in it, not even table names, is readable without that key. The
//! schema is versioned and only ever moves forward, one migration per version, each applied in
//! its own transaction so an interrupted upgrade leaves the previous version intact.

use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use zeroize::Zeroizing;

use crate::vault::KEY_LEN;

/// What can go wrong with the database.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// The key doesn't open this file (or the file isn't a NiiX database at all).
    #[error("the database key is wrong")]
    WrongKey,
    /// The file was written by a newer version of NiiX than this one.
    #[error("the database is from a newer version (schema {found}, this build knows {known})")]
    TooNew {
        /// Schema version in the file.
        found: u32,
        /// Newest schema version this build has migrations for.
        known: u32,
    },
    /// Anything else SQLite reports.
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A path SQLite can't be given.
    #[error("the path can't be used")]
    BadPath,
}

/// Each entry takes the schema from its index to index + 1. Never edit one that has shipped:
/// add another.
const MIGRATIONS: &[&str] = &[
    // 1: the first schema.
    "
    CREATE TABLE settings (
        key   TEXT PRIMARY KEY NOT NULL,
        value BLOB NOT NULL
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE contacts (
        id           INTEGER PRIMARY KEY,
        address      TEXT NOT NULL UNIQUE,
        name         TEXT NOT NULL,
        identity_key BLOB,
        verified     INTEGER NOT NULL DEFAULT 0 CHECK (verified IN (0, 1)),
        blocked      INTEGER NOT NULL DEFAULT 0 CHECK (blocked IN (0, 1)),
        calls        INTEGER NOT NULL DEFAULT 0 CHECK (calls IN (0, 1)),
        accepted     INTEGER NOT NULL DEFAULT 1 CHECK (accepted IN (0, 1)),
        created_at   INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE conversations (
        id             INTEGER PRIMARY KEY,
        kind           INTEGER NOT NULL CHECK (kind IN (0, 1)),
        contact_id     INTEGER UNIQUE REFERENCES contacts(id) ON DELETE CASCADE,
        group_id       BLOB UNIQUE,
        title          TEXT NOT NULL,
        disappear_secs INTEGER NOT NULL DEFAULT 0 CHECK (disappear_secs >= 0),
        muted          INTEGER NOT NULL DEFAULT 0 CHECK (muted IN (0, 1)),
        last_activity  INTEGER NOT NULL,
        CHECK ((kind = 0 AND contact_id IS NOT NULL AND group_id IS NULL)
            OR (kind = 1 AND contact_id IS NULL AND group_id IS NOT NULL))
    ) STRICT;
    CREATE INDEX conversations_by_activity ON conversations(last_activity DESC);

    CREATE TABLE group_members (
        conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
        contact_id      INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        PRIMARY KEY (conversation_id, contact_id)
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE messages (
        id              INTEGER PRIMARY KEY,
        conversation_id INTEGER NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
        wire_id         BLOB NOT NULL UNIQUE CHECK (length(wire_id) = 16),
        sender_id       INTEGER REFERENCES contacts(id) ON DELETE SET NULL,
        kind            INTEGER NOT NULL,
        body            BLOB NOT NULL,
        sent_at         INTEGER NOT NULL,
        received_at     INTEGER,
        state           INTEGER NOT NULL,
        expire_secs     INTEGER NOT NULL DEFAULT 0 CHECK (expire_secs >= 0),
        expires_at      INTEGER
    ) STRICT;
    CREATE INDEX messages_by_conversation ON messages(conversation_id, sent_at, id);
    CREATE INDEX messages_by_expiry ON messages(expires_at) WHERE expires_at IS NOT NULL;

    CREATE TABLE outbox (
        id          INTEGER PRIMARY KEY,
        message_id  INTEGER REFERENCES messages(id) ON DELETE CASCADE,
        recipient   TEXT NOT NULL,
        payload     BLOB NOT NULL,
        attempts    INTEGER NOT NULL DEFAULT 0,
        next_try_at INTEGER NOT NULL,
        created_at  INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX outbox_by_due ON outbox(next_try_at);
    CREATE INDEX outbox_by_recipient ON outbox(recipient, id);

    CREATE TABLE signal_identities (
        address      TEXT PRIMARY KEY NOT NULL,
        identity_key BLOB NOT NULL
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE signal_sessions (
        address TEXT PRIMARY KEY NOT NULL,
        record  BLOB NOT NULL
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE signal_prekeys (
        kind   INTEGER NOT NULL CHECK (kind IN (0, 1, 2)),
        id     INTEGER NOT NULL,
        record BLOB NOT NULL,
        PRIMARY KEY (kind, id)
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE signal_kyber_used (
        kyber_id  INTEGER NOT NULL,
        signed_id INTEGER NOT NULL,
        base_key  BLOB NOT NULL,
        PRIMARY KEY (kyber_id, signed_id, base_key)
    ) STRICT, WITHOUT ROWID;
    ",
    // 2: attachments.
    "
    CREATE TABLE attachments (
        message_id  INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
        kind        INTEGER NOT NULL CHECK (kind IN (0, 1, 2)),
        name        TEXT NOT NULL,
        mime        TEXT NOT NULL,
        size        INTEGER NOT NULL CHECK (size >= 0),
        cipher_size INTEGER NOT NULL CHECK (cipher_size > 0),
        key         BLOB NOT NULL CHECK (length(key) = 32),
        digest      BLOB NOT NULL CHECK (length(digest) = 32),
        duration_ms INTEGER NOT NULL DEFAULT 0 CHECK (duration_ms >= 0),
        state       INTEGER NOT NULL CHECK (state IN (0, 1, 2))
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX attachments_by_digest ON attachments(digest);

    ALTER TABLE outbox ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;
    ",
    // 3: groups keep a revision of their membership, who may remove members, whether the user
    // has taken them up, and whether this device has left.
    "
    ALTER TABLE conversations ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE conversations ADD COLUMN left INTEGER NOT NULL DEFAULT 0 CHECK (left IN (0, 1));
    ALTER TABLE conversations ADD COLUMN accepted INTEGER NOT NULL DEFAULT 1 CHECK (accepted IN (0, 1));
    ALTER TABLE conversations ADD COLUMN admin TEXT;
    ",
    // 4: linked devices. A contact's other devices, their signed list, and which revision of
    // this account's own list they have been sent.
    "
    CREATE TABLE contact_devices (
        address    TEXT PRIMARY KEY NOT NULL,
        contact_id INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX contact_devices_by_contact ON contact_devices(contact_id);

    ALTER TABLE contacts ADD COLUMN device_list BLOB;
    ALTER TABLE contacts ADD COLUMN devices_revision INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE contacts ADD COLUMN devices_sent INTEGER NOT NULL DEFAULT 0;
    ",
    // 5: offline delivery through Nostr relays. The mailboxes this device listens on, one per
    // device that writes to it, with the relay settings it last told that device; the mailboxes
    // it leaves envelopes in for others; events already handled; and when each outbox item was
    // last left on relays.
    "
    CREATE TABLE mailboxes_in (
        device   TEXT PRIMARY KEY NOT NULL,
        secret   BLOB NOT NULL,
        revision INTEGER NOT NULL DEFAULT 0
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE mailboxes_out (
        device TEXT PRIMARY KEY NOT NULL,
        secret BLOB NOT NULL,
        relays TEXT NOT NULL
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE relay_seen (
        id TEXT PRIMARY KEY NOT NULL,
        at INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX relay_seen_by_age ON relay_seen(at);
    ALTER TABLE outbox ADD COLUMN relayed_at INTEGER NOT NULL DEFAULT 0;
    ",
    // 6: calls only between people who allowed them. Whether this account allows calls with a
    // contact, whether they said they allow them, and the keys their devices gave for ringing
    // them while locked.
    "
    ALTER TABLE contacts ADD COLUMN they_allow_calls INTEGER NOT NULL DEFAULT 0 CHECK (they_allow_calls IN (0, 1));
    ALTER TABLE contacts ADD COLUMN may_wipe INTEGER NOT NULL DEFAULT 0 CHECK (may_wipe IN (0, 1));
    ALTER TABLE contacts ADD COLUMN can_wipe INTEGER NOT NULL DEFAULT 0 CHECK (can_wipe IN (0, 1));
    CREATE TABLE ring_keys_out (
        device TEXT PRIMARY KEY NOT NULL,
        key    BLOB NOT NULL
    ) STRICT, WITHOUT ROWID;
    ",
    // 7: replies and profile pictures (muting was in the first schema).
    "
    ALTER TABLE messages ADD COLUMN reply_to BLOB CHECK (reply_to IS NULL OR length(reply_to) = 16);
    ALTER TABLE contacts ADD COLUMN picture BLOB;
    ALTER TABLE conversations ADD COLUMN picture BLOB;
    ",
];

/// The newest schema version this build knows.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

/// An open, unlocked database.
#[derive(Debug)]
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Opens the database at `path`, creating it if it doesn't exist, and brings its schema up
    /// to date.
    pub fn open(path: &Path, key: &[u8; KEY_LEN]) -> Result<Self, DbError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        // SQLite refuses a path with a link anywhere in it, and the folders apps are given often
        // have one: Android's /data/user/0 is a link to /data/data, and some Linux systems link
        // /home. The folder is resolved to its real place first; the file itself still may not
        // be a link.
        let name = path.file_name().ok_or(DbError::BadPath)?;
        let folder = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let real = std::fs::canonicalize(folder).map_err(|_| DbError::BadPath)?.join(name);
        Self::prepare(Connection::open_with_flags(&real, flags)?, key)
    }

    /// A database that lives only in memory, for tests.
    pub fn open_in_memory(key: &[u8; KEY_LEN]) -> Result<Self, DbError> {
        Self::prepare(Connection::open_in_memory()?, key)
    }

    fn prepare(conn: Connection, key: &[u8; KEY_LEN]) -> Result<Self, DbError> {
        // A raw key: ours is already 32 uniformly random bytes, so SQLCipher's own passphrase
        // stretching would only cost time. Held in a buffer that is wiped afterwards.
        let mut literal = Zeroizing::new(String::with_capacity(KEY_LEN * 2 + 3));
        literal.push_str("x'");
        literal.push_str(&data_encoding::HEXLOWER.encode(key));
        literal.push('\'');
        conn.pragma_update(None, "key", literal.as_str())?;
        // Wipe SQLCipher's own working memory when it's freed.
        conn.pragma_update(None, "cipher_memory_security", "ON")?;

        // The first real read is what tells a right key from a wrong one.
        let readable: Result<i64, _> = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0));
        match readable {
            Ok(_) => {}
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::NotADatabase => {
                return Err(DbError::WrongKey);
            }
            Err(e) => return Err(e.into()),
        }

        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Deleted rows are overwritten, not just unlinked: a deleted message is gone.
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "trusted_schema", "OFF")?;
        // Write-ahead log with full sync: a message we acknowledged survives a power cut.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;

        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    /// Copies the whole database to a new file at `path`, encrypted with `key`, for a backup.
    pub fn export(&self, path: &Path, key: &[u8; KEY_LEN]) -> Result<(), DbError> {
        let mut literal = Zeroizing::new(String::with_capacity(KEY_LEN * 2 + 3));
        literal.push_str("x'");
        literal.push_str(&data_encoding::HEXLOWER.encode(key));
        literal.push('\'');
        let target = path.to_str().ok_or(DbError::BadPath)?;
        self.conn.execute("ATTACH DATABASE ?1 AS backup KEY ?2", rusqlite::params![target, literal.as_str()])?;
        let exported = self
            .conn
            .query_row("SELECT sqlcipher_export('backup')", [], |_| Ok(()))
            .and_then(|()| self.conn.pragma_update(Some("backup"), "user_version", self.schema_version_raw()?));
        let detached = self.conn.execute("DETACH DATABASE backup", []);
        exported?;
        detached?;
        Ok(())
    }

    fn schema_version_raw(&self) -> rusqlite::Result<u32> {
        self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))
    }

    fn migrate(&mut self) -> Result<(), DbError> {
        let found = self.schema_version()?;
        if found > SCHEMA_VERSION {
            return Err(DbError::TooNew { found, known: SCHEMA_VERSION });
        }
        for (index, sql) in MIGRATIONS.iter().enumerate().skip(found as usize) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)?;
            let next = u32::try_from(index).unwrap_or(u32::MAX).saturating_add(1);
            tx.pragma_update(None, "user_version", next)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// The schema version of the open file.
    pub fn schema_version(&self) -> Result<u32, DbError> {
        Ok(self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// The connection, for the modules that own each table.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// The connection, for work that needs a transaction.
    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Reads a setting.
    pub fn setting(&self, key: &str) -> Result<Option<Vec<u8>>, DbError> {
        Ok(self.conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    /// Writes a setting, replacing any earlier value.
    pub fn set_setting(&self, key: &str, value: &[u8]) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![key, value],
        )?;
        Ok(())
    }

    /// Removes a setting. Removing one that isn't there is not an error.
    pub fn remove_setting(&self, key: &str) -> Result<(), DbError> {
        self.conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    /// Folds the write-ahead log into the main file and closes it, so nothing is left behind in
    /// side files when the app locks.
    pub fn close(self) -> Result<(), DbError> {
        let _: (i64, i64, i64) =
            self.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        self.conn.close().map_err(|(_, e)| DbError::Sqlite(e))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [3; 32];

    #[test]
    fn opens_through_a_symlinked_folder() {
        // Android hands apps /data/user/0/<app>/files, where /data/user/0 is a link to /data/data.
        let real = tempfile::tempdir().unwrap();
        let links = tempfile::tempdir().unwrap();
        let linked = links.path().join("linked");
        std::os::unix::fs::symlink(real.path(), &linked).unwrap();
        let db = Database::open(&linked.join("niix.db"), &[7; KEY_LEN]);
        assert!(db.is_ok(), "{db:?}");
        drop(db);
        assert!(Database::open(&linked.join("niix.db"), &[7; KEY_LEN]).is_ok());
    }

    #[test]
    fn creates_reopens_and_keeps_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("niix.db");
        let db = Database::open(&path, &KEY).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
        db.set_setting("name", b"Sam").unwrap();
        db.set_setting("name", b"Samira").unwrap();
        db.close().unwrap();

        let db = Database::open(&path, &KEY).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(db.setting("name").unwrap().as_deref(), Some(&b"Samira"[..]));
        db.remove_setting("name").unwrap();
        db.remove_setting("name").unwrap();
        assert_eq!(db.setting("name").unwrap(), None);
    }

    #[test]
    fn wrong_key_is_refused_and_nothing_is_readable_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("niix.db");
        let db = Database::open(&path, &KEY).unwrap();
        db.set_setting("marker", b"PLAINTEXT-MARKER-0123456789").unwrap();
        db.connection()
            .execute("INSERT INTO contacts (address, name, created_at) VALUES ('addr', 'CONTACT-NAME-MARKER', 1)", [])
            .unwrap();
        db.close().unwrap();

        assert!(matches!(Database::open(&path, &[4; 32]), Err(DbError::WrongKey)));
        let raw = std::fs::read(&path).unwrap();
        let has = |needle: &[u8]| raw.windows(needle.len()).any(|w| w == needle);
        assert!(!has(b"PLAINTEXT-MARKER"));
        assert!(!has(b"CONTACT-NAME-MARKER"));
        assert!(!has(b"SQLite format 3"));
        assert!(!has(b"CREATE TABLE"));
        // Still opens with the right key after the failed attempt.
        assert!(Database::open(&path, &KEY).is_ok());
    }

    #[test]
    fn refuses_a_file_from_the_future() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("niix.db");
        let db = Database::open(&path, &KEY).unwrap();
        db.connection().pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        db.close().unwrap();
        assert!(matches!(Database::open(&path, &KEY), Err(DbError::TooNew { .. })));
    }

    #[test]
    fn schema_holds_its_invariants() {
        let db = Database::open_in_memory(&KEY).unwrap();
        let c = db.connection();
        c.execute("INSERT INTO contacts (id, address, name, created_at) VALUES (1, 'a', 'A', 1)", []).unwrap();
        // The same address twice is refused.
        assert!(c.execute("INSERT INTO contacts (address, name, created_at) VALUES ('a', 'B', 1)", []).is_err());
        c.execute(
            "INSERT INTO conversations (id, kind, contact_id, title, last_activity) VALUES (1, 0, 1, 'A', 1)",
            [],
        )
        .unwrap();
        // A direct chat without a contact, or a message without a chat, can't exist.
        assert!(c.execute("INSERT INTO conversations (kind, title, last_activity) VALUES (0, 'x', 1)", []).is_err());
        assert!(
            c.execute(
                "INSERT INTO messages (conversation_id, wire_id, kind, body, sent_at, state)
                 VALUES (99, randomblob(16), 0, x'00', 1, 0)",
                [],
            )
            .is_err()
        );
        c.execute(
            "INSERT INTO messages (conversation_id, wire_id, kind, body, sent_at, state)
             VALUES (1, randomblob(16), 0, x'00', 1, 0)",
            [],
        )
        .unwrap();
        // Deleting the contact takes the chat and its messages with it.
        c.execute("DELETE FROM contacts WHERE id = 1", []).unwrap();
        let left: i64 = c.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}

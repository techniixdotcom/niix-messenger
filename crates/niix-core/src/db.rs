use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use zeroize::Zeroizing;

use crate::vault::KEY_LEN;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("the database key is wrong")]
    WrongKey,
    #[error("the database is from a newer version (schema {found}, this build knows {known})")]
    TooNew { found: u32, known: u32 },
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("the path can't be used")]
    BadPath,
}

const MIGRATIONS: &[&str] = &[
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
    "
    ALTER TABLE conversations ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE conversations ADD COLUMN left INTEGER NOT NULL DEFAULT 0 CHECK (left IN (0, 1));
    ALTER TABLE conversations ADD COLUMN accepted INTEGER NOT NULL DEFAULT 1 CHECK (accepted IN (0, 1));
    ALTER TABLE conversations ADD COLUMN admin TEXT;
    ",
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
    "
    ALTER TABLE contacts ADD COLUMN they_allow_calls INTEGER NOT NULL DEFAULT 0 CHECK (they_allow_calls IN (0, 1));
    ALTER TABLE contacts ADD COLUMN may_wipe INTEGER NOT NULL DEFAULT 0 CHECK (may_wipe IN (0, 1));
    ALTER TABLE contacts ADD COLUMN can_wipe INTEGER NOT NULL DEFAULT 0 CHECK (can_wipe IN (0, 1));
    CREATE TABLE ring_keys_out (
        device TEXT PRIMARY KEY NOT NULL,
        key    BLOB NOT NULL
    ) STRICT, WITHOUT ROWID;
    ",
    "
    ALTER TABLE messages ADD COLUMN reply_to BLOB CHECK (reply_to IS NULL OR length(reply_to) = 16);
    ALTER TABLE contacts ADD COLUMN picture BLOB;
    ALTER TABLE conversations ADD COLUMN picture BLOB;
    ",
];

pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

fn key_literal(key: &[u8; KEY_LEN]) -> Zeroizing<String> {
    let mut literal = Zeroizing::new(String::with_capacity(KEY_LEN * 2 + 3));
    literal.push_str("x'");
    literal.push_str(&data_encoding::HEXLOWER.encode(key));
    literal.push('\'');
    literal
}

pub fn get_setting(conn: &Connection, key: &str) -> rusqlite::Result<Option<Vec<u8>>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()
}

pub fn put_setting(conn: &Connection, key: &str, value: &[u8]) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![key, value],
    )
    .map(|_| ())
}

pub fn drop_setting(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM settings WHERE key = ?1", [key]).map(|_| ())
}

#[derive(Debug)]
pub struct Database {
    conn: Connection,
}

// ---- Database ----
impl Database {
    pub fn open(path: &Path, key: &[u8; KEY_LEN]) -> Result<Self, DbError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let name = path.file_name().ok_or(DbError::BadPath)?;
        let folder = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let real = std::fs::canonicalize(folder).map_err(|_| DbError::BadPath)?.join(name);
        Self::prepare(Connection::open_with_flags(&real, flags)?, key)
    }

    pub fn open_in_memory(key: &[u8; KEY_LEN]) -> Result<Self, DbError> {
        Self::prepare(Connection::open_in_memory()?, key)
    }

    fn prepare(conn: Connection, key: &[u8; KEY_LEN]) -> Result<Self, DbError> {
        let literal = key_literal(key);
        conn.pragma_update(None, "key", literal.as_str())?;
        conn.pragma_update(None, "cipher_memory_security", "ON")?;

        let readable: Result<i64, _> = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0));
        match readable {
            Ok(_) => {}
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::NotADatabase => {
                return Err(DbError::WrongKey);
            }
            Err(e) => return Err(e.into()),
        }

        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "trusted_schema", "OFF")?;
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;

        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    pub fn export(&self, path: &Path, key: &[u8; KEY_LEN]) -> Result<(), DbError> {
        let literal = key_literal(key);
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

    pub fn schema_version(&self) -> Result<u32, DbError> {
        Ok(self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn setting(&self, key: &str) -> Result<Option<Vec<u8>>, DbError> {
        Ok(get_setting(&self.conn, key)?)
    }

    pub fn set_setting(&self, key: &str, value: &[u8]) -> Result<(), DbError> {
        Ok(put_setting(&self.conn, key, value)?)
    }

    pub fn remove_setting(&self, key: &str) -> Result<(), DbError> {
        Ok(drop_setting(&self.conn, key)?)
    }

    pub fn close(self) -> Result<(), DbError> {
        let _: (i64, i64, i64) =
            self.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        self.conn.close().map_err(|(_, e)| DbError::Sqlite(e))
    }
}

// ---- Tests ----
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [3; 32];

    #[test]
    fn opens_through_a_symlinked_folder() {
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
        assert!(c.execute("INSERT INTO contacts (address, name, created_at) VALUES ('a', 'B', 1)", []).is_err());
        c.execute(
            "INSERT INTO conversations (id, kind, contact_id, title, last_activity) VALUES (1, 0, 1, 'A', 1)",
            [],
        )
        .unwrap();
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
        c.execute("DELETE FROM contacts WHERE id = 1", []).unwrap();
        let left: i64 = c.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}

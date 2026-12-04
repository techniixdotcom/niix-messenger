//! Encrypted backups.
//!
//! A backup holds everything that makes the account: the database (messages, contacts, groups,
//! keys) and the attachment files, which are already encrypted with keys in the database. Not
//! Tor's state, nor this device's preferences. It is encrypted with a passphrase of at least
//! twelve characters, stretched with Argon2id, and nothing else: it can be restored on any
//! device.
//!
//! ```text
//! "NIIXBK01" ‖ memory KiB (u32) ‖ passes (u32) ‖ lanes (u32) ‖ salt (16) ‖ nonce prefix (16)
//! then chunks: length (u32) ‖ XChaCha20-Poly1305(key, nonce prefix ‖ chunk number (u64),
//!                                                 aad = header ‖ last-chunk flag)
//! ```
//!
//! Every chunk but the last holds 64 KiB. The last is marked, so a shortened file is refused, and
//! nothing may follow it. Inside, entries: a kind (1 byte), a name (length byte, then the name),
//! the length of the data (u64) and the data. The database travels exported under a random key
//! that travels too. A restore unpacks into a folder of its own, checks everything, and only then
//! takes the place of anything; names are checked before a file is written.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::random;
use crate::vault::KdfParams;

/// The shortest passphrase a backup can have.
pub const MIN_PASSPHRASE_CHARS: usize = 12;
const MAGIC: &[u8; 8] = b"NIIXBK01";
const HEADER_LEN: usize = 8 + 12 + 16 + 16;
const CHUNK: usize = 64 * 1024;
const TAG_LEN: usize = 16;
const KIND_END: u8 = 0;
const KIND_DB_KEY: u8 = 1;
const KIND_DB: u8 = 2;
const KIND_FILE: u8 = 3;
/// The name the database is unpacked under.
pub const DB_NAME: &str = "niix.db";
/// The folder attachment files are unpacked into.
pub const FILES_DIR: &str = "files";
/// The most a file in a backup may hold: far over any attachment.
const MAX_ENTRY: u64 = 64 * 1024 * 1024 * 1024;

/// What can go wrong making or restoring a backup.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// The passphrase is shorter than [`MIN_PASSPHRASE_CHARS`].
    #[error("the passphrase is too short")]
    TooShort,
    /// The passphrase doesn't open this backup.
    #[error("wrong passphrase")]
    WrongPassphrase,
    /// It isn't a NiiX backup, or one this version can read.
    #[error("not a NiiX backup")]
    NotABackup,
    /// It opened, but is damaged or cut short.
    #[error("the backup is damaged")]
    Damaged,
    /// Reading or writing failed.
    #[error("storage error: {0}")]
    Io(#[from] io::Error),
    /// The database couldn't be copied.
    #[error("database error: {0}")]
    Database(String),
}

fn stretch(passphrase: &str, salt: &[u8; 16], params: KdfParams) -> Result<Zeroizing<[u8; 32]>, BackupError> {
    let params =
        Params::new(params.memory_kib, params.passes, params.lanes, Some(32)).map_err(|_| BackupError::NotABackup)?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|_| BackupError::NotABackup)?;
    Ok(key)
}

fn nonce(prefix: &[u8; 16], counter: u64) -> XNonce {
    let mut n = [0u8; 24];
    let (head, tail) = n.split_at_mut(16);
    head.copy_from_slice(prefix);
    tail.copy_from_slice(&counter.to_be_bytes());
    XNonce::from(n)
}

fn aad(header: &[u8], last: bool) -> Vec<u8> {
    let mut a = header.to_vec();
    a.push(u8::from(last));
    a
}

/// Writes sealed chunks.
struct ChunkWriter<W: Write> {
    out: W,
    cipher: XChaCha20Poly1305,
    header: Vec<u8>,
    prefix: [u8; 16],
    counter: u64,
    buffer: Zeroizing<Vec<u8>>,
}

impl<W: Write> ChunkWriter<W> {
    fn seal(&mut self, last: bool) -> io::Result<()> {
        let sealed = self
            .cipher
            .encrypt(&nonce(&self.prefix, self.counter), Payload { msg: &self.buffer, aad: &aad(&self.header, last) })
            .map_err(|_| io::Error::other("sealing failed"))?;
        let len = u32::try_from(sealed.len()).map_err(|_| io::Error::other("chunk too large"))?;
        self.out.write_all(&len.to_be_bytes())?;
        self.out.write_all(&sealed)?;
        self.counter = self.counter.checked_add(1).ok_or_else(|| io::Error::other("too many chunks"))?;
        self.buffer.clear();
        Ok(())
    }

    fn finish(mut self) -> io::Result<W> {
        self.seal(true)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

impl<W: Write> Write for ChunkWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let room = CHUNK.saturating_sub(self.buffer.len());
        let taken = data.len().min(room);
        self.buffer.extend_from_slice(data.get(..taken).unwrap_or_default());
        if self.buffer.len() >= CHUNK {
            self.seal(false)?;
        }
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads sealed chunks back.
struct ChunkReader<R: Read> {
    input: R,
    cipher: XChaCha20Poly1305,
    header: Vec<u8>,
    prefix: [u8; 16],
    counter: u64,
    plain: Zeroizing<Vec<u8>>,
    at: usize,
    ended: bool,
    /// Set when a chunk fails to open: the first means the wrong passphrase.
    failed: Option<BackupError>,
}

impl<R: Read> ChunkReader<R> {
    fn next_chunk(&mut self) -> io::Result<()> {
        let mut len = [0u8; 4];
        self.input.read_exact(&mut len)?;
        let len = usize::try_from(u32::from_be_bytes(len)).map_err(|_| io::Error::other("chunk"))?;
        if !(TAG_LEN..=CHUNK.saturating_add(TAG_LEN)).contains(&len) {
            self.failed = Some(BackupError::Damaged);
            return Err(io::Error::other("bad chunk"));
        }
        let mut sealed = vec![0u8; len];
        self.input.read_exact(&mut sealed)?;
        let n = nonce(&self.prefix, self.counter);
        let opened = self
            .cipher
            .decrypt(&n, Payload { msg: &sealed, aad: &aad(&self.header, false) })
            .map(|p| (p, false))
            .or_else(|_| {
                self.cipher.decrypt(&n, Payload { msg: &sealed, aad: &aad(&self.header, true) }).map(|p| (p, true))
            });
        match opened {
            Ok((plain, last)) => {
                self.plain = Zeroizing::new(plain);
                self.at = 0;
                self.ended = last;
                self.counter = self.counter.saturating_add(1);
                Ok(())
            }
            Err(_) => {
                self.failed = Some(if self.counter == 0 { BackupError::WrongPassphrase } else { BackupError::Damaged });
                Err(io::Error::other("chunk doesn't open"))
            }
        }
    }

    /// True if the last chunk was read and nothing follows it.
    fn finished_cleanly(&mut self) -> bool {
        let mut extra = [0u8; 1];
        self.ended && self.at >= self.plain.len() && matches!(self.input.read(&mut extra), Ok(0))
    }
}

impl<R: Read> Read for ChunkReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at >= self.plain.len() {
            if self.ended {
                return Ok(0);
            }
            self.next_chunk()?;
        }
        let rest = self.plain.get(self.at..).unwrap_or_default();
        let n = rest.len().min(out.len());
        if let (Some(dst), Some(src)) = (out.get_mut(..n), rest.get(..n)) {
            dst.copy_from_slice(src);
        }
        self.at = self.at.saturating_add(n);
        Ok(n)
    }
}

fn entry_head(out: &mut impl Write, kind: u8, name: &str, len: u64) -> io::Result<()> {
    let name_len = u8::try_from(name.len()).map_err(|_| io::Error::other("name too long"))?;
    out.write_all(&[kind, name_len])?;
    out.write_all(name.as_bytes())?;
    out.write_all(&len.to_be_bytes())
}

fn copy_file(out: &mut impl Write, kind: u8, name: &str, path: &Path) -> io::Result<()> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    entry_head(out, kind, name, len)?;
    let copied = io::copy(&mut (&mut file).take(len), out)?;
    if copied == len { Ok(()) } else { Err(io::Error::other("the file changed while being copied")) }
}

/// True for the names attachment files have: 64 lowercase hex digits, nothing else.
fn is_blob_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Makes a backup at `out`. `export` writes the database to the path it is given, encrypted
/// with the key it is given; `files` is where the attachment files are. `scratch` is a folder on
/// the same device where the exported database waits, encrypted, while it is copied.
pub fn write(
    passphrase: &str,
    params: KdfParams,
    out: &Path,
    scratch: &Path,
    files: &Path,
    export: impl FnOnce(&Path, &[u8; 32]) -> Result<(), String>,
) -> Result<(), BackupError> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(BackupError::TooShort);
    }
    let salt: [u8; 16] = random::array().map_err(|_| BackupError::Damaged)?;
    let prefix: [u8; 16] = random::array().map_err(|_| BackupError::Damaged)?;
    let db_key = Zeroizing::new(random::array::<32>().map_err(|_| BackupError::Damaged)?);
    let key = stretch(passphrase, &salt, params)?;
    let mut header = MAGIC.to_vec();
    for v in [params.memory_kib, params.passes, params.lanes] {
        header.extend_from_slice(&v.to_be_bytes());
    }
    header.extend_from_slice(&salt);
    header.extend_from_slice(&prefix);

    let exported =
        scratch.join(format!("backup-{:x}.db", u64::from_be_bytes(random::array().map_err(|_| BackupError::Damaged)?)));
    let result = (|| {
        export(&exported, &db_key).map_err(BackupError::Database)?;
        let target = out.with_extension("partial");
        let mut file = BufWriter::new(File::create(&target)?);
        file.write_all(&header)?;
        let mut writer = ChunkWriter {
            out: file,
            cipher: XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(|_| BackupError::Damaged)?,
            header: header.clone(),
            prefix,
            counter: 0,
            buffer: Zeroizing::new(Vec::with_capacity(CHUNK)),
        };
        entry_head(&mut writer, KIND_DB_KEY, "", 32)?;
        writer.write_all(db_key.as_ref())?;
        copy_file(&mut writer, KIND_DB, DB_NAME, &exported)?;
        if let Ok(entries) = std::fs::read_dir(files) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_blob_name(&name) && entry.file_type().is_ok_and(|t| t.is_file()) {
                    copy_file(&mut writer, KIND_FILE, &name, &entry.path())?;
                }
            }
        }
        entry_head(&mut writer, KIND_END, "", 0)?;
        let file = writer.finish()?;
        file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        std::fs::rename(&target, out)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&exported);
    if result.is_err() {
        let _ = std::fs::remove_file(out.with_extension("partial"));
    }
    result
}

/// What a restore unpacked: the database and the key it is encrypted with, and the folder of
/// attachment files.
pub struct Unpacked {
    /// The database.
    pub db: PathBuf,
    /// Its key.
    pub db_key: Zeroizing<[u8; 32]>,
    /// The attachment files.
    pub files: PathBuf,
}

/// Opens the backup at `from` and unpacks it into `into`, a new empty folder. On any error, what
/// was unpacked is left for the caller to delete with the folder.
pub fn unpack(passphrase: &str, from: &Path, into: &Path) -> Result<Unpacked, BackupError> {
    let mut input = BufReader::new(File::open(from)?);
    let mut header = [0u8; HEADER_LEN];
    input.read_exact(&mut header).map_err(|_| BackupError::NotABackup)?;
    let (magic, rest) = header.split_at(8);
    if magic != MAGIC {
        return Err(BackupError::NotABackup);
    }
    let word = |i: usize| -> u32 {
        rest.get(i..i.saturating_add(4)).and_then(|b| b.try_into().ok()).map_or(0, u32::from_be_bytes)
    };
    let params = KdfParams { memory_kib: word(0), passes: word(4), lanes: word(8) };
    // A doctored header must not be able to make opening exhaust the device.
    let sane = (8 * 1024..=1024 * 1024).contains(&params.memory_kib)
        && (1..=16).contains(&params.passes)
        && (1..=8).contains(&params.lanes);
    if !sane {
        return Err(BackupError::NotABackup);
    }
    let salt: [u8; 16] = rest.get(12..28).and_then(|b| b.try_into().ok()).ok_or(BackupError::NotABackup)?;
    let prefix: [u8; 16] = rest.get(28..44).and_then(|b| b.try_into().ok()).ok_or(BackupError::NotABackup)?;
    let key = stretch(passphrase, &salt, params)?;
    let mut reader = ChunkReader {
        input,
        cipher: XChaCha20Poly1305::new_from_slice(key.as_ref()).map_err(|_| BackupError::Damaged)?,
        header: header.to_vec(),
        prefix,
        counter: 0,
        plain: Zeroizing::new(Vec::new()),
        at: 0,
        ended: false,
        failed: None,
    };
    let files = into.join(FILES_DIR);
    std::fs::create_dir_all(&files)?;
    let db = into.join(DB_NAME);
    let mut db_key = None;
    let mut have_db = false;
    let outcome = (|| -> Result<(), BackupError> {
        loop {
            let mut head = [0u8; 2];
            reader.read_exact(&mut head)?;
            let [kind, name_len] = head;
            let mut name = vec![0u8; usize::from(name_len)];
            reader.read_exact(&mut name)?;
            let name = String::from_utf8(name).map_err(|_| BackupError::Damaged)?;
            let mut len = [0u8; 8];
            reader.read_exact(&mut len)?;
            let len = u64::from_be_bytes(len);
            if len > MAX_ENTRY {
                return Err(BackupError::Damaged);
            }
            match kind {
                KIND_END => break,
                KIND_DB_KEY if len == 32 && db_key.is_none() => {
                    let mut k = Zeroizing::new([0u8; 32]);
                    reader.read_exact(k.as_mut())?;
                    db_key = Some(k);
                }
                KIND_DB if name == DB_NAME && !have_db => {
                    write_new(&db, &mut reader, len)?;
                    have_db = true;
                }
                KIND_FILE if is_blob_name(&name) => write_new(&files.join(&name), &mut reader, len)?,
                _ => return Err(BackupError::Damaged),
            }
        }
        // Read to the end: a backup cut short, or with anything after its end, is refused.
        if !reader.finished_cleanly() {
            return Err(BackupError::Damaged);
        }
        Ok(())
    })();
    if let Err(e) = outcome {
        return Err(match (e, reader.failed.take()) {
            (_, Some(first)) => first,
            (BackupError::Io(e), None) if e.kind() == io::ErrorKind::UnexpectedEof => BackupError::Damaged,
            (other, None) => other,
        });
    }
    match (db_key, have_db) {
        (Some(db_key), true) => Ok(Unpacked { db, db_key, files }),
        _ => Err(BackupError::Damaged),
    }
}

fn write_new(path: &Path, from: &mut impl Read, len: u64) -> Result<(), BackupError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|_| BackupError::Damaged)?;
    let copied = io::copy(&mut from.take(len), &mut file)?;
    if copied != len {
        return Err(BackupError::Damaged);
    }
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    const FAST: KdfParams = KdfParams { memory_kib: 8 * 1024, passes: 1, lanes: 1 };

    fn make(dir: &Path, files: &Path, passphrase: &str) -> PathBuf {
        let out = dir.join("niix.backup");
        write(passphrase, FAST, &out, dir, files, |path, key| {
            std::fs::write(path, [&key[..], &vec![7u8; 200_000][..]].concat()).map_err(|e| e.to_string())
        })
        .unwrap();
        out
    }

    #[test]
    fn a_backup_round_trips_and_refuses_the_wrong_passphrase_and_damage() {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        std::fs::create_dir(&files).unwrap();
        let name = "ab".repeat(32);
        std::fs::write(files.join(&name), vec![9u8; 150_000]).unwrap();
        std::fs::write(files.join("not-a-blob"), b"skipped").unwrap();
        assert!(matches!(
            write("short", FAST, &dir.path().join("x"), dir.path(), &files, |_, _| Ok(())),
            Err(BackupError::TooShort)
        ));
        let out = make(dir.path(), &files, "correct horse battery");
        let raw = std::fs::read(&out).unwrap();
        assert!(!raw.windows(32).any(|w| w == [9u8; 32]), "nothing readable");

        let into = dir.path().join("restore");
        std::fs::create_dir(&into).unwrap();
        let unpacked = unpack("correct horse battery", &out, &into).unwrap();
        let db = std::fs::read(&unpacked.db).unwrap();
        assert_eq!(&db[..32], unpacked.db_key.as_ref());
        assert_eq!(db.len(), 200_032);
        assert_eq!(std::fs::read(unpacked.files.join(&name)).unwrap(), vec![9u8; 150_000]);
        assert!(!unpacked.files.join("not-a-blob").exists());

        let fresh = |n: &str| {
            let d = dir.path().join(n);
            std::fs::create_dir(&d).unwrap();
            d
        };
        assert!(matches!(unpack("wrong horse battery", &out, &fresh("a")), Err(BackupError::WrongPassphrase)));
        let cut = dir.path().join("cut");
        std::fs::write(&cut, &raw[..raw.len() - 100]).unwrap();
        assert!(matches!(unpack("correct horse battery", &cut, &fresh("b")), Err(BackupError::Damaged)));
        let mut flipped = raw.clone();
        let middle = flipped.len() / 2;
        flipped[middle] ^= 1;
        std::fs::write(&cut, &flipped).unwrap();
        assert!(matches!(unpack("correct horse battery", &cut, &fresh("c")), Err(BackupError::Damaged)));
        let mut longer = raw.clone();
        longer.push(0);
        std::fs::write(&cut, &longer).unwrap();
        assert!(matches!(unpack("correct horse battery", &cut, &fresh("d")), Err(BackupError::Damaged)));
        std::fs::write(&cut, b"not a backup at all, not even close to one").unwrap();
        assert!(matches!(unpack("correct horse battery", &cut, &fresh("e")), Err(BackupError::NotABackup)));
    }
}

//! Attachments on disk.
//!
//! A file is encrypted once, with a key of its own, when it is attached. That ciphertext is what
//! is kept on the sender's disk, what travels, and what is kept on the receiver's disk: nothing
//! is ever re-encrypted, and no attachment exists anywhere in the clear except while it is being
//! shown. The key travels inside the (Signal-encrypted) message; the ciphertext travels beside
//! it, named by its SHA-256, so the receiver knows it got exactly the bytes the message meant.
//!
//! The encryption is XChaCha20-Poly1305 over 64 KiB chunks. Each chunk's nonce carries its
//! number and whether it is the last, so chunks can't be reordered, dropped or cut off the end
//! without the decryption failing.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use sha2::{Digest, Sha256};

use crate::random;

/// Length of a file key.
pub const KEY_LEN: usize = 32;
/// Length of a ciphertext's name.
pub const DIGEST_LEN: usize = 32;
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;
const PARTIAL: &str = "part";

/// What can go wrong with a stored attachment.
#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    /// The ciphertext isn't what its name says, or doesn't decrypt with its key: damaged or
    /// tampered with.
    #[error("the attachment is damaged")]
    Damaged,
    /// The file isn't there (not received yet, or already deleted).
    #[error("the attachment isn't on this device")]
    Missing,
    /// Reading or writing failed.
    #[error("storage error: {0}")]
    Io(#[from] io::Error),
}

/// What sealing a file produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedBlob {
    /// The key it was encrypted with.
    pub key: [u8; KEY_LEN],
    /// The SHA-256 of the ciphertext: its name on disk and on the wire.
    pub digest: [u8; DIGEST_LEN],
    /// The size of the original.
    pub plain_size: u64,
    /// The size of the ciphertext.
    pub cipher_size: u64,
}

/// The size a file of `plain_size` bytes has once sealed.
pub fn cipher_size(plain_size: u64) -> u64 {
    let chunks = plain_size.div_ceil(CHUNK as u64).max(1);
    plain_size.saturating_add(chunks.saturating_mul(TAG as u64))
}

/// The directory attachments are kept in.
#[derive(Debug, Clone)]
pub struct BlobStore {
    dir: PathBuf,
}

impl BlobStore {
    /// The store in `dir`, which is created, private to this user, if it isn't there.
    pub fn new(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self { dir: dir.to_path_buf() })
    }

    /// Where the store keeps its files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, digest: &[u8; DIGEST_LEN]) -> PathBuf {
        self.dir.join(data_encoding::HEXLOWER.encode(digest))
    }

    fn partial_path(&self, digest: &[u8; DIGEST_LEN]) -> PathBuf {
        self.path(digest).with_extension(PARTIAL)
    }

    /// Encrypts everything `source` yields, under a new key, into the store. Stops with an error
    /// if the source is longer than `max_plain` bytes.
    pub fn seal(&self, source: &mut impl Read, max_plain: u64) -> Result<SealedBlob, BlobError> {
        let key: [u8; KEY_LEN] = random::array().map_err(|e| io::Error::other(e.to_string()))?;
        let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| BlobError::Damaged)?;
        let name: [u8; 8] = random::array().map_err(|e| io::Error::other(e.to_string()))?;
        let temporary = self.dir.join(format!("{}.tmp", data_encoding::HEXLOWER.encode(&name)));
        let outcome = (|| {
            let mut out = private_file(&temporary)?;
            let mut hasher = Sha256::new();
            let (mut plain_size, mut cipher_size, mut index) = (0u64, 0u64, 0u64);
            let mut current = read_chunk(source, CHUNK)?;
            loop {
                let next = read_chunk(source, CHUNK)?;
                let last = next.is_empty();
                plain_size = plain_size.saturating_add(current.len() as u64);
                if plain_size > max_plain {
                    return Err(BlobError::Io(io::Error::new(io::ErrorKind::FileTooLarge, "attachment too large")));
                }
                let sealed = cipher.encrypt(&nonce(index, last), current.as_slice()).map_err(|_| BlobError::Damaged)?;
                hasher.update(&sealed);
                out.write_all(&sealed)?;
                cipher_size = cipher_size.saturating_add(sealed.len() as u64);
                if last {
                    break;
                }
                current = next;
                index = index.saturating_add(1);
            }
            out.sync_all()?;
            let digest: [u8; DIGEST_LEN] = hasher.finalize().into();
            fs::rename(&temporary, self.path(&digest))?;
            Ok(SealedBlob { key, digest, plain_size, cipher_size })
        })();
        if outcome.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        outcome
    }

    /// Decrypts a stored attachment into `out`. Returns how many bytes were written. Nothing
    /// that fails authentication is ever written.
    pub fn open(&self, digest: &[u8; DIGEST_LEN], key: &[u8; KEY_LEN], out: &mut impl Write) -> Result<u64, BlobError> {
        let mut file = match File::open(self.path(digest)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(BlobError::Missing),
            Err(e) => return Err(e.into()),
        };
        let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| BlobError::Damaged)?;
        let (mut written, mut index) = (0u64, 0u64);
        let mut current = read_chunk(&mut file, CHUNK + TAG)?;
        loop {
            let next = read_chunk(&mut file, CHUNK + TAG)?;
            let last = next.is_empty();
            let plain = cipher.decrypt(&nonce(index, last), current.as_slice()).map_err(|_| BlobError::Damaged)?;
            out.write_all(&plain)?;
            written = written.saturating_add(plain.len() as u64);
            if last {
                return Ok(written);
            }
            current = next;
            index = index.saturating_add(1);
        }
    }

    /// True if the whole ciphertext is in the store.
    pub fn has(&self, digest: &[u8; DIGEST_LEN]) -> bool {
        self.path(digest).is_file()
    }

    /// Reads up to `len` bytes of a stored ciphertext from `offset`, for sending.
    pub fn read_at(&self, digest: &[u8; DIGEST_LEN], offset: u64, len: usize) -> Result<Vec<u8>, BlobError> {
        let mut file = match File::open(self.path(digest)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(BlobError::Missing),
            Err(e) => return Err(e.into()),
        };
        file.seek(SeekFrom::Start(offset))?;
        Ok(read_chunk(&mut file, len)?)
    }

    /// How much of an incoming ciphertext has arrived so far.
    pub fn partial_len(&self, digest: &[u8; DIGEST_LEN]) -> u64 {
        fs::metadata(self.partial_path(digest)).map(|m| m.len()).unwrap_or(0)
    }

    /// Adds `data` to an incoming ciphertext at `offset`, which must be exactly where it ends:
    /// anything else means sender and receiver disagree, and nothing is written.
    pub fn append_partial(&self, digest: &[u8; DIGEST_LEN], offset: u64, data: &[u8]) -> Result<(), BlobError> {
        let path = self.partial_path(digest);
        let mut file = if offset == 0 { private_file(&path)? } else { OpenOptions::new().append(true).open(&path)? };
        if file.metadata()?.len() != offset {
            return Err(BlobError::Damaged);
        }
        file.write_all(data)?;
        Ok(())
    }

    /// Finishes an incoming ciphertext: if it has the expected size and hashes to its name it
    /// becomes a stored attachment; otherwise what arrived is thrown away.
    pub fn finish_partial(&self, digest: &[u8; DIGEST_LEN], expected_size: u64) -> Result<(), BlobError> {
        let path = self.partial_path(digest);
        let verified = (|| {
            let mut file = File::open(&path)?;
            if file.metadata()?.len() != expected_size {
                return Ok::<_, io::Error>(false);
            }
            let mut hasher = Sha256::new();
            loop {
                let chunk = read_chunk(&mut file, CHUNK)?;
                if chunk.is_empty() {
                    break;
                }
                hasher.update(&chunk);
            }
            file.sync_all()?;
            Ok(<[u8; DIGEST_LEN]>::from(hasher.finalize()) == *digest)
        })();
        match verified {
            Ok(true) => Ok(fs::rename(&path, self.path(digest))?),
            Ok(false) => {
                let _ = fs::remove_file(&path);
                Err(BlobError::Damaged)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Throws away what has arrived of an incoming ciphertext.
    pub fn discard_partial(&self, digest: &[u8; DIGEST_LEN]) {
        let _ = fs::remove_file(self.partial_path(digest));
    }

    /// Deletes everything in the store that isn't in `keep`: the files of messages that have
    /// been deleted or have disappeared. Returns how many files went.
    pub fn collect_garbage(&self, keep: &HashSet<[u8; DIGEST_LEN]>) -> io::Result<usize> {
        let mut removed = 0usize;
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            let known = data_encoding::HEXLOWER
                .decode(stem.as_bytes())
                .ok()
                .and_then(|d| <[u8; DIGEST_LEN]>::try_from(d.as_slice()).ok())
                .is_some_and(|d| keep.contains(&d));
            if !known && path.is_file() && fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
        }
        Ok(removed)
    }
}

/// A new file only this user can read.
fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Reads up to `len` bytes, fewer only at the end of the source.
fn read_chunk(source: &mut impl Read, len: usize) -> io::Result<Vec<u8>> {
    let mut chunk = Vec::with_capacity(len);
    source.take(len as u64).read_to_end(&mut chunk)?;
    Ok(chunk)
}

/// The nonce of chunk `index`. The key is used for one file only, so a counter is enough; the
/// flag makes the last chunk different from every other, so a file can't be cut short.
fn nonce(index: u64, last: bool) -> XNonce {
    let mut bytes = [0u8; 24];
    if let Some(flag) = bytes.get_mut(15) {
        *flag = u8::from(last);
    }
    if let Some(counter) = bytes.get_mut(16..) {
        counter.copy_from_slice(&index.to_be_bytes());
    }
    XNonce::from(bytes)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, BlobStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(&dir.path().join("blobs")).unwrap();
        (dir, store)
    }

    #[test]
    fn round_trips_files_of_awkward_sizes() {
        let (_dir, store) = store();
        for size in [0usize, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK, 3 * CHUNK + 77] {
            let plain: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let sealed = store.seal(&mut plain.as_slice(), u64::MAX).unwrap();
            assert_eq!(sealed.plain_size, size as u64);
            assert_eq!(sealed.cipher_size, cipher_size(size as u64), "size {size}");
            assert!(store.has(&sealed.digest));
            let mut out = Vec::new();
            assert_eq!(store.open(&sealed.digest, &sealed.key, &mut out).unwrap(), size as u64);
            assert_eq!(out, plain);
        }
    }

    #[test]
    fn nothing_readable_on_disk_and_tampering_is_caught() {
        let (dir, store) = store();
        let plain = b"ATTACHMENT-PLAINTEXT-MARKER".repeat(6000);
        let sealed = store.seal(&mut plain.as_slice(), u64::MAX).unwrap();
        let path = dir.path().join("blobs").join(data_encoding::HEXLOWER.encode(&sealed.digest));
        let on_disk = fs::read(&path).unwrap();
        assert!(!on_disk.windows(10).any(|w| w == b"ATTACHMENT"));

        let mut sink = Vec::new();
        assert!(matches!(store.open(&sealed.digest, &[0; 32], &mut sink), Err(BlobError::Damaged)));
        assert!(matches!(store.open(&[1; 32], &sealed.key, &mut sink), Err(BlobError::Missing)));

        // A flipped bit, a missing tail, and two chunks swapped all fail.
        let mut flipped = on_disk.clone();
        flipped[CHUNK + 100] ^= 1;
        let truncated = on_disk[..CHUNK + TAG].to_vec();
        let mut swapped = on_disk.clone();
        let (a, b) = swapped.split_at_mut(CHUNK + TAG);
        a.swap_with_slice(&mut b[..CHUNK + TAG]);
        for bad in [flipped, truncated, swapped] {
            fs::write(&path, &bad).unwrap();
            assert!(matches!(store.open(&sealed.digest, &sealed.key, &mut Vec::new()), Err(BlobError::Damaged)));
        }
    }

    #[test]
    fn refuses_files_over_the_limit_and_leaves_nothing_behind() {
        let (dir, store) = store();
        let plain = vec![7u8; 3 * CHUNK];
        assert!(store.seal(&mut plain.as_slice(), 2 * CHUNK as u64).is_err());
        assert_eq!(fs::read_dir(dir.path().join("blobs")).unwrap().count(), 0);
    }

    #[test]
    fn an_incoming_file_arrives_in_pieces_and_is_verified() {
        let (_dir, sender) = store();
        let (_dir2, receiver) = store();
        let plain: Vec<u8> = (0..200_000).map(|i| (i % 199) as u8).collect();
        let sealed = sender.seal(&mut plain.as_slice(), u64::MAX).unwrap();

        // A piece at the wrong place is refused and changes nothing.
        let first = sender.read_at(&sealed.digest, 0, 50_000).unwrap();
        receiver.append_partial(&sealed.digest, 0, &first).unwrap();
        assert!(matches!(receiver.append_partial(&sealed.digest, 7, &first), Err(BlobError::Damaged)));
        assert_eq!(receiver.partial_len(&sealed.digest), 50_000);
        receiver.discard_partial(&sealed.digest);
        let mut offset = 0u64;
        // Start again properly, resuming half-way as after a dropped connection.
        loop {
            assert_eq!(receiver.partial_len(&sealed.digest), offset);
            let piece = sender.read_at(&sealed.digest, offset, 50_000).unwrap();
            if piece.is_empty() {
                break;
            }
            receiver.append_partial(&sealed.digest, offset, &piece).unwrap();
            offset += piece.len() as u64;
        }
        assert!(!receiver.has(&sealed.digest));
        receiver.finish_partial(&sealed.digest, sealed.cipher_size).unwrap();
        let mut out = Vec::new();
        receiver.open(&sealed.digest, &sealed.key, &mut out).unwrap();
        assert_eq!(out, plain);

        // Bytes that don't hash to the name never become an attachment.
        receiver.append_partial(&[9; 32], 0, b"not what was promised").unwrap();
        assert!(matches!(receiver.finish_partial(&[9; 32], 21), Err(BlobError::Damaged)));
        assert!(!receiver.has(&[9; 32]));
        assert_eq!(receiver.partial_len(&[9; 32]), 0);
    }

    #[test]
    fn garbage_collection_keeps_only_what_is_referenced() {
        let (_dir, store) = store();
        let kept = store.seal(&mut &b"keep"[..], u64::MAX).unwrap();
        let dropped = store.seal(&mut &b"drop"[..], u64::MAX).unwrap();
        store.append_partial(&[5; 32], 0, b"half").unwrap();
        assert_eq!(store.collect_garbage(&HashSet::from([kept.digest])).unwrap(), 2);
        assert!(store.has(&kept.digest));
        assert!(!store.has(&dropped.digest));
        assert_eq!(store.partial_len(&[5; 32]), 0);
    }
}

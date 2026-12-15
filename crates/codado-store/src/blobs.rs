//! Content-addressed blob files and attachment kind detection.

use crate::private;
use crate::text;
use crate::Store;
use async_trait::async_trait;
use codado_core::blob::BlobStore;
use codado_core::{AttachmentId, AttachmentKind, AttachmentMeta, SessionId};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Total time spent retrying a rename or delete that another process briefly blocks. Real-time
/// scanners usually let go within tens of milliseconds, but backup and sync agents can take
/// longer (SQLite's own Windows retry loop allows ~2.5 s).
const LOCK_RETRY_BUDGET: Duration = Duration::from_secs(2);
const MAX_LOCK_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Temp files older than this are leftovers: from a crash, or a cleanup a scanner blocked for
/// longer than [`LOCK_RETRY_BUDGET`]. No write keeps its temp file anywhere near this long.
const STALE_TEMP_AGE: Duration = Duration::from_secs(60 * 60);

/// How long a blob that was just written stays protected from garbage collection while its
/// caller records the reference in the database (see [`BlobPins`]).
const PIN_TTL: Duration = Duration::from_secs(10 * 60);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The lowercase hex sha256 of `bytes`: the digest the blob store names content by.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Accepts a 64-digit hex sha256 (any case) and returns it lowercased. Everything else is
/// rejected, which also keeps caller-supplied strings from escaping the blobs directory.
pub(crate) fn normalize_sha(sha256: &str) -> io::Result<String> {
    if sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(sha256.to_ascii_lowercase())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a sha256 hex digest: {sha256:?}"),
        ))
    }
}

/// `<blobs>/<sha[0..2]>/<sha>` for an already normalized digest.
pub(crate) fn blob_path(blobs_dir: &Path, sha: &str) -> PathBuf {
    blobs_dir.join(&sha[..2]).join(sha)
}

/// Blobs that were written moments ago and may not be recorded in the database yet. Blob files
/// are written before the row that refers to them (an attachment row, or a tool-call part that
/// names its full output), so a garbage collection in that gap would delete a blob its caller is
/// about to refer to. [`put_blocking`] pins the digest first, the writer thread releases the pin
/// once a write that records the reference has committed, and collection never unlinks a pinned
/// blob. A pin that is never released (the caller gave up) expires after [`PIN_TTL`].
///
/// Pins count writers, so two concurrent writers of the same content keep it protected until
/// both released. Releases are clamped at zero: a part upserted several times releases several
/// times, which at worst shortens the protection of an identical concurrent write.
#[derive(Default)]
pub(crate) struct BlobPins {
    pinned: Mutex<HashMap<String, Pin>>,
}

struct Pin {
    writers: u32,
    last: Instant,
}

impl BlobPins {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Pin>> {
        self.pinned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pins `sha`, then runs `f` while collection is kept from unlinking anything. `f` is where a
    /// writer looks for an existing copy: once it has seen the file, the pin keeps it there.
    pub(crate) fn pin_and<R>(&self, sha: &str, f: impl FnOnce() -> R) -> R {
        let mut map = self.lock();
        let now = Instant::now();
        map.retain(|_, pin| now.duration_since(pin.last) < PIN_TTL);
        let pin = map.entry(sha.to_owned()).or_insert(Pin { writers: 0, last: now });
        pin.writers += 1;
        pin.last = now;
        f()
    }

    /// Drops one writer's pin from each digest (digests without a pin are ignored).
    pub(crate) fn release<'a>(&self, shas: impl IntoIterator<Item = &'a str>) {
        let mut map = self.lock();
        for sha in shas {
            let unpinned = map.get_mut(sha).is_some_and(|pin| {
                pin.writers = pin.writers.saturating_sub(1);
                pin.writers == 0
            });
            if unpinned {
                map.remove(sha);
            }
        }
    }

    pub(crate) fn is_pinned(&self, sha: &str) -> bool {
        let now = Instant::now();
        self.lock().get(sha).is_some_and(|pin| now.duration_since(pin.last) < PIN_TTL)
    }

    /// Runs `f` unless `sha` is pinned. The pin check and `f` happen under the same lock that
    /// [`BlobPins::pin_and`] takes, so a writer either pinned first (nothing is unlinked) or
    /// looks for the file after it is gone and writes it again.
    pub(crate) fn unless_pinned<R>(&self, sha: &str, f: impl FnOnce() -> R) -> Option<R> {
        let map = self.lock();
        let now = Instant::now();
        if map.get(sha).is_some_and(|pin| now.duration_since(pin.last) < PIN_TTL) {
            return None;
        }
        let result = f();
        drop(map);
        Some(result)
    }
}

/// Writes `bytes` under their sha256 unless an intact copy already exists. The file appears
/// atomically: it is written and synced under a unique temp name in the same directory, then
/// renamed into place.
///
/// An existing file counts as intact only if its content hashes to the digest. A length match is
/// not enough: bit rot or a bad restore can damage a blob without changing its size, and the
/// damaged file would then be served as the content its name promises. A damaged copy is replaced.
pub(crate) fn put_blocking(blobs_dir: &Path, pins: &BlobPins, bytes: &[u8]) -> io::Result<String> {
    let sha = sha256_hex(bytes);
    let path = blob_path(blobs_dir, &sha);
    // Pin before looking, so a collection cannot unlink the copy we are about to rely on.
    let exists = pins.pin_and(&sha, || path.is_file());
    if exists && is_intact(&path, &sha, bytes.len()) {
        // A reused blob counts as freshly written for the age check of an orphan sweep.
        touch(&path);
        return Ok(sha);
    }
    let dir = path.parent().unwrap_or(blobs_dir);
    private::create_dir_all(dir)
        .map_err(|e| io::Error::new(e.kind(), format!("create {}: {e}", dir.display())))?;

    let (tmp, mut file) = create_temp(dir, &sha)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        remove_temp(&tmp);
        return Err(io::Error::new(e.kind(), format!("write blob {}: {e}", tmp.display())));
    }
    match rename_with_retry(&tmp, &path, &sha, bytes.len()) {
        Ok(()) => {
            sync_dir(dir);
            Ok(sha)
        }
        Err(e) => {
            remove_temp(&tmp);
            // A concurrent writer of the same content may have won the race (on Windows the
            // rename then fails while the other handle is open). Identical bytes either way.
            if is_intact(&path, &sha, bytes.len()) {
                Ok(sha)
            } else {
                Err(io::Error::new(e.kind(), format!("store blob {}: {e}", path.display())))
            }
        }
    }
}

/// A fresh temp file next to the final blob, owner-only on Unix. Names are unique per process
/// and call; a leftover from a crashed process that happened to have the same pid just moves us
/// to the next name.
fn create_temp(dir: &Path, sha: &str) -> io::Result<(PathBuf, fs::File)> {
    let mut attempts = 0;
    loop {
        let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{sha}.{}.{n}.tmp", std::process::id()));
        match private::owner_only(OpenOptions::new().write(true).create_new(true)).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempts < 64 => attempts += 1,
            Err(e) => {
                return Err(io::Error::new(e.kind(), format!("create {}: {e}", tmp.display())));
            }
        }
    }
}

/// Whether `path` holds exactly the `len` bytes whose sha256 is `sha`. The length is only a fast
/// way to say no; the digest decides.
fn is_intact(path: &Path, sha: &str, len: usize) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == len as u64)
        && hash_file(path).is_ok_and(|digest| digest == sha)
}

/// sha256 of a file's content, read in chunks so a large blob is never held in memory.
fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(&chunk[..n]);
    }
}

/// Checks that the blob file for the normalized digest `sha` exists and still hashes to it:
/// `NotFound` when it is missing, `InvalidData` when it is damaged.
pub(crate) fn verify_file(path: &Path, sha: &str) -> io::Result<()> {
    let digest = hash_file(path).map_err(|e| {
        let what = if e.kind() == io::ErrorKind::NotFound { "blob not found" } else { "read blob" };
        io::Error::new(e.kind(), format!("{what} {sha}: {e}"))
    })?;
    if digest == sha { Ok(()) } else { Err(corrupt(sha)) }
}

fn corrupt(sha: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("blob {sha} is corrupt: its content does not match its digest"))
}

/// Reads a blob and verifies it against its digest before handing it out.
fn read_verified(path: &Path, sha: &str) -> io::Result<Vec<u8>> {
    let bytes = fs::read(path).map_err(|e| {
        let what = if e.kind() == io::ErrorKind::NotFound { "blob not found" } else { "read blob" };
        io::Error::new(e.kind(), format!("{what} {sha}: {e}"))
    })?;
    if sha256_hex(&bytes) == sha { Ok(bytes) } else { Err(corrupt(sha)) }
}

/// Sets a blob's modification time to now. Best effort: the in-process pin already protects it.
fn touch(path: &Path) {
    let _ = OpenOptions::new().write(true).open(path).and_then(|file| file.set_modified(SystemTime::now()));
}

/// What [`unlink_blob`] did.
#[derive(Debug)]
pub(crate) enum Unlinked {
    Removed { bytes: u64 },
    /// There was no file (an earlier collection or the user already removed it).
    Gone,
    /// A writer pinned the digest in the meantime; the blob stays.
    Pinned,
    Failed(io::Error),
}

/// Deletes the blob for the normalized digest `sha` unless a writer has it pinned. A file that
/// another process holds open for a moment (Windows scanners) is retried like a rename.
pub(crate) fn unlink_blob(blobs_dir: &Path, pins: &BlobPins, sha: &str) -> Unlinked {
    let path = blob_path(blobs_dir, sha);
    let bytes = fs::metadata(&path).map_or(0, |m| m.len());
    let mut pinned = false;
    let result = retry_locked(
        || match pins.unless_pinned(sha, || fs::remove_file(&path)) {
            Some(result) => result,
            None => {
                pinned = true;
                Ok(())
            }
        },
        || false,
    );
    match result {
        Ok(()) if pinned => Unlinked::Pinned,
        Ok(()) => Unlinked::Removed { bytes },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Unlinked::Gone,
        Err(e) => Unlinked::Failed(e),
    }
}

/// Whether `e` means another process has the file open for a moment. Antivirus, indexers,
/// backup and cloud-sync agents on Windows open fresh files without `FILE_SHARE_DELETE`, which
/// makes renaming or deleting them fail with a sharing violation (os error 32) or a lock
/// violation (33) rather than access denied (5). Rust reports 32 and 33 as uncategorized
/// errors, so the raw codes are checked too.
fn is_transient_lock(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
        || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)))
}

/// Runs `op`, retrying with backoff for up to [`LOCK_RETRY_BUDGET`] while it fails because
/// another process holds the file. `settled` is checked before each retry and ends the wait
/// early when the failure no longer matters.
fn retry_locked(mut op: impl FnMut() -> io::Result<()>, settled: impl Fn() -> bool) -> io::Result<()> {
    let deadline = Instant::now() + LOCK_RETRY_BUDGET;
    let mut delay = Duration::from_millis(5);
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(e) if is_transient_lock(&e) && Instant::now() + delay < deadline && !settled() => {
                std::thread::sleep(delay);
                delay = (delay * 2).min(MAX_LOCK_RETRY_DELAY);
            }
            Err(e) => return Err(e),
        }
    }
}

fn rename_with_retry(from: &Path, to: &Path, sha: &str, len: usize) -> io::Result<()> {
    // When the rename fails because another writer already put the identical blob in place
    // (and still has it open), there is nothing to wait for: the caller accepts that copy.
    retry_locked(|| fs::rename(from, to), || is_intact(to, sha, len))
}

/// Deletes a temp file, waiting out a scanner that still holds it. One that cannot be deleted
/// even then is left to [`sweep_stale_temps`] at the next open.
fn remove_temp(tmp: &Path) {
    if let Err(e) = retry_locked(|| fs::remove_file(tmp), || false)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(path = %tmp.display(), error = %e, "cannot delete blob temp file; it is removed at a later start");
    }
}

/// Deletes the temp files that crashed processes, or cleanups a scanner blocked, left in the
/// blob shards. Only files older than [`STALE_TEMP_AGE`] go, so writes in flight (in this or a
/// concurrently running process) are never touched.
pub(crate) fn sweep_stale_temps(blobs_dir: &Path) {
    let Ok(shards) = fs::read_dir(blobs_dir) else { return };
    let now = SystemTime::now();
    for shard in shards.filter_map(Result::ok) {
        if !shard.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(shard.path()) else { continue };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let is_temp = name.starts_with('.') && name.ends_with(".tmp");
            if !is_temp {
                continue;
            }
            let age = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok());
            if age.is_some_and(|age| age >= STALE_TEMP_AGE) {
                let path = entry.path();
                match fs::remove_file(&path) {
                    Ok(()) => tracing::debug!(path = %path.display(), "removed stale blob temp file"),
                    Err(e) => {
                        tracing::debug!(path = %path.display(), error = %e, "cannot remove stale blob temp file");
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

/// Canonical mime of an image format recognized from its magic bytes. Only formats with
/// unambiguous signatures are listed, so text that happens to start with e.g. `P3` or `BM` is
/// never mistaken for an image.
pub(crate) fn sniff_image(b: &[u8]) -> Option<&'static str> {
    let u32le = |at: usize| b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else if b.starts_with(b"BM") && matches!(u32le(14), Some(12 | 40 | 52 | 56 | 64 | 108 | 124)) {
        Some("image/bmp")
    } else if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        Some("image/tiff")
    } else if b.len() >= 12 && &b[4..8] == b"ftyp" {
        match &b[8..12] {
            b"avif" | b"avis" => Some("image/avif"),
            b"heic" | b"heix" | b"heim" | b"heis" => Some("image/heic"),
            b"mif1" | b"msf1" => Some("image/heif"),
            _ => None,
        }
    } else if b.len() >= 22 && b.starts_with(&[0, 0, 1, 0]) && b[4..6] != [0, 0] {
        Some("image/x-icon")
    } else {
        None
    }
}

/// Decides the attachment kind, the mime to record and the bytes to store. For images the
/// sniffed format wins over the declared mime (vision APIs reject mismatched data URLs);
/// otherwise the declared mime is kept, defaulting by kind when empty. Text is stored as UTF-8:
/// UTF-16 and legacy Windows-1252 text come back transcoded (see [`text`]), everything else
/// comes back unchanged.
pub(crate) fn detect<'a>(bytes: &'a [u8], declared_mime: &str) -> (AttachmentKind, String, Cow<'a, [u8]>) {
    let declared = declared_mime.trim();
    let sniffed = sniff_image(bytes);
    let declared_image =
        declared.as_bytes().get(..6).is_some_and(|p| p.eq_ignore_ascii_case(b"image/"));
    if (sniffed.is_some() || declared_image)
        && let Ok(size) = imagesize::blob_size(bytes)
        && let (Ok(width), Ok(height)) = (u32::try_from(size.width), u32::try_from(size.height))
        && width > 0
        && height > 0
    {
        let mime = sniffed.map_or_else(|| declared.to_owned(), str::to_owned);
        return (AttachmentKind::Image { width, height }, mime, Cow::Borrowed(bytes));
    }
    let (kind, default_mime, stored) = match text::text_as_utf8(bytes) {
        Some(utf8) => (AttachmentKind::Text, "text/plain", utf8),
        None => (AttachmentKind::Binary, "application/octet-stream", Cow::Borrowed(bytes)),
    };
    let mime = if declared.is_empty() { default_mime.to_owned() } else { declared.to_owned() };
    (kind, mime, stored)
}

/// The [`BlobStore`] handed out by [`Store::blobs`]. Holds a `Store` clone, so it keeps the
/// database open for as long as tools hold it.
pub(crate) struct Blobs {
    pub(crate) store: Store,
}

fn join_io(e: tokio::task::JoinError) -> io::Error {
    io::Error::other(format!("blob task failed: {e}"))
}

#[async_trait]
impl BlobStore for Blobs {
    async fn put(&self, bytes: &[u8]) -> io::Result<String> {
        let dir = self.store.blobs_dir().to_path_buf();
        let pins = self.store.pins();
        let bytes = bytes.to_vec();
        tokio::task::spawn_blocking(move || put_blocking(&dir, &pins, &bytes))
            .await
            .map_err(join_io)?
    }

    /// Returns the blob, or `InvalidData` when the file no longer hashes to its digest.
    async fn get(&self, sha256: &str) -> io::Result<Vec<u8>> {
        let sha = normalize_sha(sha256)?;
        let path = blob_path(self.store.blobs_dir(), &sha);
        tokio::task::spawn_blocking(move || read_verified(&path, &sha)).await.map_err(join_io)?
    }

    async fn create_attachment(
        &self,
        session_id: Option<&SessionId>,
        name: &str,
        mime: &str,
        bytes: &[u8],
        source_path: Option<&str>,
    ) -> io::Result<AttachmentMeta> {
        let dir = self.store.blobs_dir().to_path_buf();
        let pins = self.store.pins();
        let declared = mime.to_owned();
        let owned = bytes.to_vec();
        let (sha256, kind, mime, size) = tokio::task::spawn_blocking(move || {
            // The hash and size describe what is stored, which for transcoded text is UTF-8.
            let (kind, mime, stored) = detect(&owned, &declared);
            let sha = put_blocking(&dir, &pins, &stored)?;
            Ok::<_, io::Error>((sha, kind, mime, stored.len() as u64))
        })
        .await
        .map_err(join_io)??;
        let meta = AttachmentMeta {
            id: AttachmentId::new(),
            name: name.to_owned(),
            mime,
            size,
            sha256,
            kind,
            source_path: source_path.map(str::to_owned),
        };
        self.store.insert_attachment(session_id, &meta).await?;
        Ok(meta)
    }

    async fn attachment(&self, id: &AttachmentId) -> io::Result<Option<AttachmentMeta>> {
        Ok(self.store.attachment(id).await?)
    }

    async fn attachment_bytes(&self, id: &AttachmentId) -> io::Result<Vec<u8>> {
        match self.store.attachment(id).await? {
            Some(meta) => self.get(&meta.sha256).await,
            None => Err(io::Error::new(io::ErrorKind::NotFound, format!("attachment {id} not found"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha_validation() {
        let good = "A".repeat(64);
        assert_eq!(normalize_sha(&good).unwrap(), "a".repeat(64));
        for bad in ["", "abc", "../../../../etc/passwd", &"g".repeat(64), &"a".repeat(65)] {
            assert_eq!(normalize_sha(bad).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        // Multi-byte input of the right byte length must not slip through.
        assert!(normalize_sha(&"é".repeat(32)).is_err());
    }

    #[test]
    fn sniffing_ignores_text_lookalikes() {
        assert_eq!(sniff_image(b"BMW is a car brand, not a bitmap"), None);
        assert_eq!(sniff_image(b"P3\n2 2\n255\n"), None);
        assert_eq!(sniff_image(b"GIF8"), None);
        assert_eq!(sniff_image(b"\xFF\xD8\xFF\xE0"), Some("image/jpeg"));
        assert_eq!(sniff_image(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_image(b"\0\0\0\x1cftypavif\0\0\0\0"), Some("image/avif"));
    }

    #[test]
    fn detect_falls_back_when_image_is_unparseable() {
        let (kind, mime, _) = detect(b"<svg xmlns='http://www.w3.org/2000/svg'/>", "image/svg+xml");
        assert_eq!(kind, AttachmentKind::Text);
        assert_eq!(mime, "image/svg+xml");
        let (kind, mime, _) = detect(b"\x89PNG\r\n\x1a\n", "image/png");
        assert_eq!(kind, AttachmentKind::Binary);
        assert_eq!(mime, "image/png");
        let (kind, mime, _) = detect(&[1, 2, 3, 0, 4], "");
        assert_eq!(kind, AttachmentKind::Binary);
        assert_eq!(mime, "application/octet-stream");
        let (kind, mime, _) = detect(b"hello", "  ");
        assert_eq!(kind, AttachmentKind::Text);
        assert_eq!(mime, "text/plain");
    }

    #[test]
    fn detect_stores_text_as_utf8() {
        // UTF-16 LE with a BOM, as Windows PowerShell 5.1 redirection writes it.
        let (kind, mime, stored) = detect(&[0xFF, 0xFE, b'h', 0, 0xED, 0, b'!', 0], "");
        assert_eq!(kind, AttachmentKind::Text);
        assert_eq!(mime, "text/plain");
        assert_eq!(&*stored, "hí!".as_bytes());
        // Windows-1252 keeps its declared mime and is transcoded too.
        let (kind, mime, stored) = detect(b"S\xe3o Paulo;10\r\n", "text/csv");
        assert_eq!(kind, AttachmentKind::Text);
        assert_eq!(mime, "text/csv");
        assert_eq!(&*stored, "São Paulo;10\r\n".as_bytes());
        // UTF-8 and binary data are stored as given.
        let (_, _, stored) = detect("olá".as_bytes(), "");
        assert!(matches!(stored, Cow::Borrowed(_)));
        let (_, _, stored) = detect(&[0, 1, 2, 255, 0], "");
        assert!(matches!(stored, Cow::Borrowed(_)));
    }

    #[test]
    fn put_is_idempotent_and_repairs_truncated_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = dir.path().join("blobs with spaces ü");
        let sha = put_blocking(&blobs, &BlobPins::default(), b"hello").unwrap();
        assert_eq!(sha, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
        let path = blob_path(&blobs, &sha);
        assert_eq!(fs::read(&path).unwrap(), b"hello");
        assert_eq!(put_blocking(&blobs, &BlobPins::default(), b"hello").unwrap(), sha);

        fs::write(&path, b"hel").unwrap();
        assert_eq!(put_blocking(&blobs, &BlobPins::default(), b"hello").unwrap(), sha);
        assert_eq!(fs::read(&path).unwrap(), b"hello");

        // Damage that keeps the length is repaired too (the digest decides, not the size).
        fs::write(&path, b"jello").unwrap();
        assert_eq!(put_blocking(&blobs, &BlobPins::default(), b"hello").unwrap(), sha);
        assert_eq!(fs::read(&path).unwrap(), b"hello");

        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn stale_temp_files_do_not_block_writes() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = dir.path().join("blobs");
        let bytes = b"stale temp collision";
        let sha = sha256_hex(bytes);
        let shard = blob_path(&blobs, &sha).parent().unwrap().to_path_buf();
        fs::create_dir_all(&shard).unwrap();
        // Leftovers of a crashed process that had our pid, covering the next temp names.
        let next = TEMP_SEQ.load(Ordering::Relaxed);
        for n in next..next + 8 {
            fs::write(shard.join(format!(".{sha}.{}.{n}.tmp", std::process::id())), b"junk").unwrap();
        }
        assert_eq!(put_blocking(&blobs, &BlobPins::default(), bytes).unwrap(), sha);
        assert_eq!(fs::read(blob_path(&blobs, &sha)).unwrap(), bytes);
    }

    #[test]
    fn sweep_removes_only_stale_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = dir.path().join("blobs");
        let sha = put_blocking(&blobs, &BlobPins::default(), b"keep me").unwrap();
        let shard = blob_path(&blobs, &sha).parent().unwrap().to_path_buf();
        let stale = shard.join(format!(".{sha}.1.1.tmp"));
        let fresh = shard.join(format!(".{sha}.1.2.tmp"));
        fs::write(&stale, b"left behind by a crash").unwrap();
        fs::write(&fresh, b"a write in flight").unwrap();
        let old = SystemTime::now() - STALE_TEMP_AGE - Duration::from_secs(60);
        OpenOptions::new().write(true).open(&stale).unwrap().set_modified(old).unwrap();
        // Stray files at the top level are not shards and are left alone.
        fs::write(blobs.join("notes.tmp"), b"x").unwrap();

        sweep_stale_temps(&blobs);
        assert!(!stale.exists());
        assert!(fresh.exists());
        assert!(blobs.join("notes.tmp").exists());
        assert_eq!(fs::read(blob_path(&blobs, &sha)).unwrap(), b"keep me");
        // A missing directory is not an error.
        sweep_stale_temps(&dir.path().join("missing"));
    }

    #[test]
    fn transient_lock_errors() {
        assert!(is_transient_lock(&io::Error::from(io::ErrorKind::PermissionDenied)));
        assert!(!is_transient_lock(&io::Error::from(io::ErrorKind::NotFound)));
        // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION; other errors on other systems.
        assert_eq!(is_transient_lock(&io::Error::from_raw_os_error(32)), cfg!(windows));
        assert_eq!(is_transient_lock(&io::Error::from_raw_os_error(33)), cfg!(windows));
    }

    #[test]
    fn verify_and_read_reject_a_blob_that_does_not_match_its_digest() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = dir.path().join("blobs");
        let sha = put_blocking(&blobs, &BlobPins::default(), b"original bytes").unwrap();
        let path = blob_path(&blobs, &sha);
        verify_file(&path, &sha).unwrap();
        assert_eq!(read_verified(&path, &sha).unwrap(), b"original bytes");

        fs::write(&path, b"Original bytes").unwrap();
        for err in [verify_file(&path, &sha).unwrap_err(), read_verified(&path, &sha).unwrap_err()] {
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(err.to_string().contains("corrupt"), "{err}");
        }

        fs::remove_file(&path).unwrap();
        assert_eq!(verify_file(&path, &sha).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(read_verified(&path, &sha).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_reused_blob_is_touched_so_age_checks_see_it_as_new() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = dir.path().join("blobs");
        let pins = BlobPins::default();
        let sha = put_blocking(&blobs, &pins, b"reused").unwrap();
        let path = blob_path(&blobs, &sha);
        let old = SystemTime::now() - Duration::from_secs(3 * 24 * 60 * 60);
        OpenOptions::new().write(true).open(&path).unwrap().set_modified(old).unwrap();

        put_blocking(&blobs, &pins, b"reused").unwrap();
        let age = SystemTime::now().duration_since(fs::metadata(&path).unwrap().modified().unwrap()).unwrap();
        assert!(age < Duration::from_secs(60), "mtime was not refreshed: {age:?}");
    }

    #[test]
    fn pins_protect_blobs_from_unlinking_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = dir.path().join("blobs");
        let pins = BlobPins::default();
        let sha = put_blocking(&blobs, &pins, b"just written").unwrap();
        let path = blob_path(&blobs, &sha);
        assert!(pins.is_pinned(&sha));
        assert!(matches!(unlink_blob(&blobs, &pins, &sha), Unlinked::Pinned));
        assert!(path.is_file());

        // Two writers of the same content: both must release before the blob can go.
        put_blocking(&blobs, &pins, b"just written").unwrap();
        pins.release([sha.as_str()]);
        assert!(matches!(unlink_blob(&blobs, &pins, &sha), Unlinked::Pinned));
        pins.release([sha.as_str()]);
        assert!(!pins.is_pinned(&sha));
        // Releasing a digest that is not pinned (or too often) is harmless.
        pins.release([sha.as_str(), "unknown"]);

        match unlink_blob(&blobs, &pins, &sha) {
            Unlinked::Removed { bytes } => assert_eq!(bytes, b"just written".len() as u64),
            other => panic!("{other:?}"),
        }
        assert!(!path.exists());
        assert!(matches!(unlink_blob(&blobs, &pins, &sha), Unlinked::Gone));
    }

    /// Opens `path` the way scanners and sync agents do, without `FILE_SHARE_DELETE`, so it can
    /// be neither renamed nor deleted until the handle closes after `hold`.
    #[cfg(windows)]
    fn hold_without_share_delete(path: &Path, hold: Duration) -> std::thread::JoinHandle<()> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_WRITE: u32 = 0x2;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
            .unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(hold);
            drop(file);
        })
    }

    #[cfg(windows)]
    #[test]
    fn rename_waits_out_a_scanner_holding_the_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join(".blob.tmp");
        let to = dir.path().join("blob");
        fs::write(&from, b"payload").unwrap();
        // While held, the rename fails with a sharing violation (os error 32).
        let held = hold_without_share_delete(&from, Duration::from_millis(300));
        rename_with_retry(&from, &to, &sha256_hex(b"payload"), 7).unwrap();
        held.join().unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"payload");
        assert!(!from.exists());
    }

    #[cfg(windows)]
    #[test]
    fn temp_cleanup_waits_out_a_scanner() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join(".blob.tmp");
        fs::write(&tmp, b"payload").unwrap();
        let held = hold_without_share_delete(&tmp, Duration::from_millis(300));
        remove_temp(&tmp);
        held.join().unwrap();
        assert!(!tmp.exists());
    }
}

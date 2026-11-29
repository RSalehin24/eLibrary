//! The blob store (INV-CAT-020, 021): content addressed and write-once under one root. A path
//! derives from the SHA-256 alone, so no caller input can name a place outside the root.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use platform_config::{ConfigError, ConfigSource};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const ROOT_KEY: &str = "ELIBRARY_BLOB_ROOT";
const TEMP_DIR: &str = "tmp";
/// Re-hashing reads this much at a time, so a 50 MiB EPUB never sits in memory whole.
const HASH_CHUNK_BYTES: usize = 64 * 1024;
/// A fan-out directory name: two lowercase hex digits (`ab/cd/<sha256>`).
const FANOUT_NAME_LEN: usize = 2;

/// A SHA-256 as 64 lowercase hex digits; the only way to name a blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobId(String);

impl BlobId {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let well_formed = text.len() == 64 && text.bytes().all(is_lower_hex);
        well_formed.then(|| Self(text.to_owned()))
    }

    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(hex(&Sha256::digest(bytes)))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `ab/cd/<sha256>`: where the blob lives under the store root, as recorded in `assets`.
    pub(crate) fn storage_path(&self) -> String {
        let hex = self.as_str();
        format!("{}/{}/{hex}", &hex[..2], &hex[2..4])
    }
}

/// What a re-hash of a stored blob found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Integrity {
    Intact,
    Missing,
    Altered,
}

/// One directory entry the store walks.
struct Entry {
    name: String,
    path: PathBuf,
    is_dir: bool,
}

#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

impl BlobStore {
    /// The store at `root`, which must be an existing directory.
    ///
    /// # Errors
    /// `root` is missing or not a directory.
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        let is_dir = std::fs::metadata(&root)?.is_dir();
        is_dir.then_some(Self { root }).ok_or_else(not_a_directory)
    }

    /// The store named by `ELIBRARY_BLOB_ROOT`.
    ///
    /// # Errors
    /// The setting is missing, or the directory is not usable.
    pub fn from_config(source: &impl ConfigSource) -> Result<Self, ConfigError> {
        let path = source
            .get(ROOT_KEY)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| ConfigError::Missing {
                key: ROOT_KEY.to_owned(),
            })?;
        Self::open(path).map_err(|_| ConfigError::InvalidValue {
            key: ROOT_KEY.to_owned(),
        })
    }

    /// `ab/cd/<sha256>` under the root.
    fn path_of(&self, id: &BlobId) -> PathBuf {
        self.root.join(id.storage_path())
    }

    /// Stores `bytes` and returns their id. Writing the same bytes again changes nothing; a blob
    /// is never replaced. The file is complete and synced before it appears under its name.
    ///
    /// # Errors
    /// The disk refused the write.
    pub async fn put(&self, bytes: &[u8]) -> io::Result<BlobId> {
        let id = BlobId::of(bytes);
        let target = self.path_of(&id);
        store_unless_present(&self.root, &target, bytes).await?;
        Ok(id)
    }

    /// The blob's bytes, or `None` when it is absent. A blob whose bytes no longer hash to its id
    /// is an error, never a response.
    ///
    /// # Errors
    /// The read failed, or the stored bytes do not match the id.
    pub async fn read(&self, id: &BlobId) -> io::Result<Option<Vec<u8>>> {
        let read = tokio::fs::read(self.path_of(id)).await;
        checked(id, read)
    }
}

// why: walking, hashing and removing touch many files; they run on the blocking pool as plain
// `std::fs` code instead of holding an async worker.
impl BlobStore {
    /// Whether every one of `ids` is stored.
    ///
    /// # Errors
    /// The store could not be read.
    pub async fn contains_all(&self, ids: Vec<BlobId>) -> io::Result<bool> {
        let root = self.root.clone();
        blocking(move || all_present(&root, &ids)).await
    }

    /// Re-hashes the stored bytes in chunks (the verify job).
    ///
    /// # Errors
    /// The blob exists but could not be read.
    pub async fn check(&self, id: &BlobId) -> io::Result<Integrity> {
        let (root, id) = (self.root.clone(), id.clone());
        blocking(move || integrity(&root, &id)).await
    }

    /// The blobs last written before `cutoff`. Only names the store itself would write are listed;
    /// anything else under the root is never touched.
    ///
    /// # Errors
    /// A directory could not be read.
    pub async fn written_before(&self, cutoff: SystemTime) -> io::Result<Vec<BlobId>> {
        let root = self.root.clone();
        blocking(move || old_blobs(&root, cutoff)).await
    }

    /// Removes the blobs; one already gone counts as removed. Only the orphan sweep calls this,
    /// under the sweep lock, after it found no row naming them.
    ///
    /// # Errors
    /// The disk refused a removal; the ones before it are gone.
    pub async fn remove_all(&self, ids: Vec<BlobId>) -> io::Result<()> {
        let root = self.root.clone();
        blocking(move || remove_blobs(&root, &ids)).await
    }

    /// Removes temp files last written before `cutoff`, left by a write that stopped before its
    /// rename, and returns how many went.
    ///
    /// # Errors
    /// The temp directory could not be read or a file could not be removed.
    pub async fn remove_temp_before(&self, cutoff: SystemTime) -> io::Result<usize> {
        let temp = self.root.join(TEMP_DIR);
        blocking(move || remove_old_files(&temp, cutoff)).await
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

fn all_present(root: &Path, ids: &[BlobId]) -> io::Result<bool> {
    let present = ids
        .iter()
        .map(|id| root.join(id.storage_path()).try_exists())
        .collect::<io::Result<Vec<bool>>>()?;
    Ok(present.into_iter().all(|found| found))
}

fn integrity(root: &Path, id: &BlobId) -> io::Result<Integrity> {
    match hash_file(&root.join(id.storage_path())) {
        Ok(found) if found == *id => Ok(Integrity::Intact),
        Ok(_) => Ok(Integrity::Altered),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Integrity::Missing),
        Err(error) => Err(error),
    }
}

fn hash_file(path: &Path) -> io::Result<BlobId> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; HASH_CHUNK_BYTES];
    let mut read = file.read(&mut buffer)?;
    while read > 0 {
        hasher.update(buffer.get(..read).unwrap_or_default());
        read = file.read(&mut buffer)?;
    }
    Ok(BlobId(hex(&hasher.finalize())))
}

fn old_blobs(root: &Path, cutoff: SystemTime) -> io::Result<Vec<BlobId>> {
    let mut leaves = Vec::new();
    for top in fanout_dirs(root)? {
        leaves.extend(fanout_dirs(&top)?);
    }
    let mut found = Vec::new();
    for leaf in leaves {
        found.extend(old_blobs_in(root, &leaf, cutoff)?);
    }
    Ok(found)
}

/// The blobs in one `ab/cd` directory written before `cutoff`; a name that is not the hash of
/// its own place is not a blob and is left alone.
fn old_blobs_in(root: &Path, leaf: &Path, cutoff: SystemTime) -> io::Result<Vec<BlobId>> {
    let blobs = entries(leaf)?.into_iter().filter_map(|entry| {
        let id = BlobId::parse(&entry.name)?;
        (root.join(id.storage_path()) == entry.path).then_some((id, entry.path))
    });
    let mut found = Vec::new();
    for (id, path) in blobs {
        found.extend(older_than(&path, cutoff)?.then_some(id));
    }
    Ok(found)
}

fn remove_blobs(root: &Path, ids: &[BlobId]) -> io::Result<()> {
    for id in ids {
        ignore_missing(std::fs::remove_file(root.join(id.storage_path())))?;
    }
    Ok(())
}

fn remove_old_files(dir: &Path, cutoff: SystemTime) -> io::Result<usize> {
    let mut old = Vec::new();
    for entry in entries(dir)?.into_iter().filter(|entry| !entry.is_dir) {
        old.extend(older_than(&entry.path, cutoff)?.then_some(entry.path));
    }
    for path in &old {
        ignore_missing(std::fs::remove_file(path))?;
    }
    Ok(old.len())
}

/// The two-hex-digit subdirectories of `dir`; the temp directory and strays are skipped.
fn fanout_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let is_fanout = |entry: &Entry| {
        entry.is_dir && entry.name.len() == FANOUT_NAME_LEN && entry.name.bytes().all(is_lower_hex)
    };
    Ok(entries(dir)?
        .into_iter()
        .filter(is_fanout)
        .map(|entry| entry.path)
        .collect())
}

fn is_lower_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}

/// The entries of `dir` with UTF-8 names; a missing directory has none.
fn entries(dir: &Path) -> io::Result<Vec<Entry>> {
    let reader = match std::fs::read_dir(dir) {
        Ok(reader) => reader,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in reader {
        found.extend(entry_of(&entry?)?);
    }
    Ok(found)
}

fn entry_of(entry: &std::fs::DirEntry) -> io::Result<Option<Entry>> {
    let is_dir = entry.file_type()?.is_dir();
    Ok(entry.file_name().into_string().ok().map(|name| Entry {
        name,
        path: entry.path(),
        is_dir,
    }))
}

/// Whether the file was last written before `cutoff`; a file removed meanwhile is not.
fn older_than(path: &Path, cutoff: SystemTime) -> io::Result<bool> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.modified()? < cutoff),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn not_a_directory() -> io::Error {
    io::Error::new(io::ErrorKind::NotADirectory, "blob root is not a directory")
}

fn checked(id: &BlobId, read: io::Result<Vec<u8>>) -> io::Result<Option<Vec<u8>>> {
    match read {
        Ok(bytes) if BlobId::of(&bytes) == *id => Ok(Some(bytes)),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "blob does not match its hash",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Writes through a temp file, then renames into place; rename within one volume is atomic and a
/// racing writer of the same bytes wins harmlessly.
async fn store_unless_present(root: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    if tokio::fs::try_exists(target).await? {
        return Ok(());
    }
    store_file(&root.join(TEMP_DIR), target, bytes).await
}

async fn store_file(temp_dir: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    tokio::fs::create_dir_all(temp_dir).await?;
    let temp = temp_dir.join(Uuid::now_v7().to_string());
    write_synced(&temp, bytes).await?;
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("blob path has no parent"))?;
    tokio::fs::create_dir_all(parent).await?;
    let moved = tokio::fs::rename(&temp, target).await;
    if moved.is_err() {
        drop(tokio::fs::remove_file(&temp).await);
    }
    moved
}

async fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::File::create_new(path).await?;
    file.write_all(bytes).await?;
    file.sync_all().await
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0f])
        .filter_map(|nibble| char::from_digit(u32::from(nibble), 16))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::BlobId;

    #[test]
    fn ids_accept_only_lowercase_sha256_hex() {
        assert!(BlobId::parse(&"a".repeat(64)).is_some());
        let bad = [
            "A".repeat(64),
            "a".repeat(63),
            "../etc/passwd".to_owned(),
            String::new(),
        ];
        assert!(bad.iter().all(|text| BlobId::parse(text).is_none()));
    }

    #[test]
    fn the_id_of_known_bytes_is_their_sha256() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(BlobId::of(b"").as_str(), empty);
    }
}

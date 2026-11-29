//! The reader's package files (`/data/reading`, one file per copy, not backed up: regenerable,
//! D-33). A file appears under its name only when it is complete and synced.

use std::fs::{File, OpenOptions, create_dir_all, rename};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use platform_config::{ConfigError, ConfigSource};
use uuid::Uuid;

const ROOT_KEY: &str = "ELIBRARY_READER_PACKAGE_ROOT";

#[derive(Debug, Clone)]
pub struct PackageStore {
    root: PathBuf,
}

impl PackageStore {
    /// The store at `root`, which must be an existing directory.
    ///
    /// # Errors
    /// `root` is missing or not a directory.
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        std::fs::metadata(&root)?
            .is_dir()
            .then_some(Self { root })
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotADirectory, "not a directory"))
    }

    /// The store named by `ELIBRARY_READER_PACKAGE_ROOT`.
    ///
    /// # Errors
    /// The setting is missing or the directory is not usable.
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

    /// Writes the package of `(book, version)`, replacing an earlier file of the same copy, and
    /// returns its path relative to the root. Blocking: call it from a blocking task.
    ///
    /// # Errors
    /// The disk refused the write.
    pub fn write(&self, (book, version): (Uuid, Uuid), bytes: &[u8]) -> io::Result<String> {
        let relative = format!("{book}/{version}.json");
        let target = self.root.join(&relative);
        let dir = target.parent().unwrap_or(&self.root);
        create_dir_all(dir)?;
        let temporary = dir.join(format!(".{version}.json.tmp"));
        write_synced(&temporary, bytes)?;
        rename(&temporary, &target)?;
        sync_dir(dir)?;
        Ok(relative)
    }

    /// The bytes of a stored package, or `None` when the file is absent.
    ///
    /// # Errors
    /// The read failed.
    pub fn read(&self, relative: &str) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(self.root.join(relative)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file: File = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_is_replaced_whole_and_read_back() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("reader-store-{}", std::process::id()));
        create_dir_all(&root)?;
        let store = PackageStore::open(&root)?;
        let (book, version) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let path = store.write((book, version), b"first")?;
        assert_eq!(path, format!("{book}/{version}.json"));
        store.write((book, version), b"second")?;
        assert_eq!(store.read(&path)?.as_deref(), Some(b"second".as_slice()));
        assert_eq!(store.read("missing/x.json")?, None);
        std::fs::remove_dir_all(&root)
    }

    #[test]
    fn a_missing_directory_is_refused() {
        assert!(PackageStore::open("/nonexistent/reader/root").is_err());
    }
}

//! A bounded view of an EPUB archive held in memory. Names are checked once when it is opened;
//! reads are capped, whatever the headers claim (REQ-RDR-001, INV-RDR-002).

use std::collections::HashSet;
use std::io::{Cursor, Read};

use zip::ZipArchive;

use crate::epub_error::{EpubError, ensure};

/// The caps applied while opening and reading.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_entries: usize,
    /// Sum of the declared expanded sizes.
    pub max_expanded: u64,
    /// One file read at a time.
    pub max_file: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 10_000,
            max_expanded: 512 * 1024 * 1024,
            max_file: 64 * 1024 * 1024,
        }
    }
}

/// Ratio above which a large entry is treated as a decompression bomb.
const MAX_RATIO: u64 = 200;
const RATIO_FLOOR: u64 = 1024 * 1024;

pub struct Archive<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    names: HashSet<String>,
    limits: Limits,
}

/// True for a relative path with no empty, `.` or `..` segment, no backslash and no control
/// character. A trailing slash (a directory entry) is allowed.
fn safe_name(name: &str) -> bool {
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    !trimmed.is_empty()
        && !trimmed.starts_with('/')
        && !trimmed.contains('\\')
        && !trimmed.chars().any(char::is_control)
        && trimmed
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn bomb(size: u64, compressed: u64) -> bool {
    size > RATIO_FLOOR && size / compressed.max(1) > MAX_RATIO
}

type Zip<'a> = ZipArchive<Cursor<&'a [u8]>>;

fn vet_entry(
    zip: &mut Zip<'_>,
    index: usize,
    names: &mut HashSet<String>,
) -> Result<u64, EpubError> {
    let entry = zip.by_index(index).map_err(|_| EpubError::NotAnEpub)?;
    let name = entry
        .name()
        .map_err(|_| EpubError::UnsafeName)?
        .into_owned();
    ensure(
        safe_name(&name) && names.insert(name.to_lowercase()),
        EpubError::UnsafeName,
    )?;
    ensure(
        !bomb(entry.size(), entry.compressed_size()),
        EpubError::TooLarge,
    )?;
    Ok(entry.size())
}

/// Checks every entry and returns the lower-cased names.
fn vet(zip: &mut Zip<'_>, limits: Limits) -> Result<HashSet<String>, EpubError> {
    ensure(zip.len() <= limits.max_entries, EpubError::TooManyEntries)?;
    let mut names = HashSet::new();
    let mut expanded = 0_u64;
    for index in 0..zip.len() {
        expanded = expanded.saturating_add(vet_entry(zip, index, &mut names)?);
    }
    ensure(expanded <= limits.max_expanded, EpubError::TooLarge)?;
    Ok(names)
}

fn read_capped(reader: impl Read, cap: u64) -> Result<Vec<u8>, EpubError> {
    let mut out = Vec::new();
    reader
        .take(cap.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|_| EpubError::NotAnEpub)?;
    ensure(
        u64::try_from(out.len()).is_ok_and(|len| len <= cap),
        EpubError::TooLarge,
    )?;
    Ok(out)
}

impl<'a> Archive<'a> {
    /// Opens the archive and checks every entry name and the declared sizes.
    ///
    /// # Errors
    /// [`EpubError`] for a broken archive, too many or too large entries, or an unsafe or
    /// repeated name (compared case-insensitively).
    pub fn open(bytes: &'a [u8], limits: Limits) -> Result<Self, EpubError> {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| EpubError::NotAnEpub)?;
        let names = vet(&mut zip, limits)?;
        Ok(Self { zip, names, limits })
    }

    /// True when a file of this name exists (compared case-insensitively, like the open check).
    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        self.names.contains(&path.to_lowercase())
    }

    /// Reads one file, never more than `limit` bytes (and never more than the archive limit).
    ///
    /// # Errors
    /// [`EpubError::BadReference`] for a missing file, [`EpubError::TooLarge`] past the cap.
    pub fn read(&mut self, path: &str, limit: u64) -> Result<Vec<u8>, EpubError> {
        let cap = limit.min(self.limits.max_file);
        let entry = self
            .zip
            .by_name(path)
            .map_err(|_| EpubError::BadReference)?;
        ensure(entry.size() <= cap, EpubError::TooLarge)?;
        read_capped(entry, cap)
    }
}

#[cfg(test)]
mod tests {
    use super::safe_name;

    const GOOD: [&str; 4] = ["a.xhtml", "OEBPS/text/ch1.xhtml", "OEBPS/", "বই/অধ্যায়.xhtml"];
    const BAD: [&str; 8] = [
        "",
        "/etc/passwd",
        "../x",
        "a/../b",
        "a//b",
        "a\\b",
        "./a",
        "a\u{0}b",
    ];

    #[test]
    fn names_must_be_plain_relative_paths() {
        assert!(GOOD.iter().all(|name| safe_name(name)));
        assert!(BAD.iter().all(|name| !safe_name(name)));
    }
}

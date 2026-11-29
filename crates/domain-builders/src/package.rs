//! The EPUB container as a reproducible ZIP (builder README, "Structure"): `mimetype` first,
//! stored, without an extra field; then the given files in the given order, deflated at a fixed
//! level, with a fixed timestamp and fixed permissions, so equal input gives equal bytes.

use std::collections::BTreeSet;
use std::io::{Cursor, Write};

use zip::CompressionMethod::{Deflated, Stored};
use zip::write::SimpleFileOptions;
use zip::{DateTime, ZipWriter};

/// The media type written to the `mimetype` entry.
const MIMETYPE: &[u8] = b"application/epub+zip";
/// Fixed deflate level.
const LEVEL: i64 = 6;
/// Most files in one package.
pub const MAX_FILES: usize = 10_000;

/// One file of the package, by path inside the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageError {
    /// A path that is empty, absolute, holds `..`, a backslash or a control character, or is
    /// `mimetype` (written by the writer itself).
    BadPath(String),
    /// Two paths equal after case folding.
    DuplicatePath(String),
    TooManyFiles,
    /// The archive library refused a write.
    Zip(String),
}

impl std::fmt::Display for PackageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadPath(path) => write!(f, "unsafe package path {path:?}"),
            Self::DuplicatePath(path) => write!(f, "package path {path:?} is repeated"),
            Self::TooManyFiles => f.write_str("too many files in the package"),
            Self::Zip(message) => write!(f, "archive error: {message}"),
        }
    }
}

impl std::error::Error for PackageError {}

fn is_safe(path: &str) -> bool {
    !path.is_empty()
        && path != "mimetype"
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn check_one(file: &PackageFile, seen: &mut BTreeSet<String>) -> Result<(), PackageError> {
    if !is_safe(&file.path) {
        return Err(PackageError::BadPath(file.path.clone()));
    }
    seen.insert(file.path.to_lowercase())
        .then_some(())
        .ok_or_else(|| PackageError::DuplicatePath(file.path.clone()))
}

fn check(files: &[PackageFile]) -> Result<(), PackageError> {
    if files.len() > MAX_FILES {
        return Err(PackageError::TooManyFiles);
    }
    let mut seen = BTreeSet::new();
    files.iter().try_for_each(|file| check_one(file, &mut seen))
}

fn options(method: zip::CompressionMethod) -> SimpleFileOptions {
    let level = (method == Deflated).then_some(LEVEL);
    SimpleFileOptions::default()
        .compression_method(method)
        .compression_level(level)
        .last_modified_time(DateTime::default())
        .unix_permissions(0o644)
}

fn zip_error(error: &impl std::fmt::Display) -> PackageError {
    PackageError::Zip(error.to_string())
}

fn add(writer: &mut ZipWriter<Cursor<Vec<u8>>>, file: &PackageFile) -> Result<(), PackageError> {
    writer
        .start_file(file.path.as_str(), options(Deflated))
        .map_err(|e| zip_error(&e))?;
    writer.write_all(&file.bytes).map_err(|e| zip_error(&e))
}

/// Writes the archive of `files` after the `mimetype` entry.
///
/// # Errors
/// [`PackageError`] for an unsafe or repeated path, too many files, or a write failure.
pub fn write_package(files: &[PackageFile]) -> Result<Vec<u8>, PackageError> {
    check(files)?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file("mimetype", options(Stored))
        .map_err(|e| zip_error(&e))?;
    writer.write_all(MIMETYPE).map_err(|e| zip_error(&e))?;
    for file in files {
        add(&mut writer, file)?;
    }
    let done = writer.finish().map_err(|e| zip_error(&e))?;
    Ok(done.into_inner())
}

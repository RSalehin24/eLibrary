//! The CPU and disk part of a build, run on a blocking thread: check the hash, read the
//! structure, build the sections, assemble the package and write it.

use uuid::Uuid;

use crate::build::Stop;
use crate::epub::parse;
use crate::epub_zip::Limits;
use crate::hash::sha256_hex;
use crate::package::{PARSER_VERSION, Subject, assemble};
use crate::package_store::PackageStore;
use crate::ready::Done;
use crate::sections::build_body;

/// What a build starts from: the copy and the hash its EPUB must have.
#[derive(Debug, Clone)]
pub(crate) struct Source {
    pub book: Uuid,
    pub version: Uuid,
    pub sha: String,
    /// Stands in for a title the EPUB lacks.
    pub slug: String,
}

/// Builds and stores the package; the copy is not Ready until [`crate::ready::finish`] says so.
pub(crate) fn make_package(
    bytes: &[u8],
    source: &Source,
    packages: &PackageStore,
) -> Result<Done, Stop> {
    if sha256_hex(bytes) != source.sha {
        return Err(Stop::Permanent("hash_mismatch"));
    }
    let permanent = |error: crate::epub_error::EpubError| Stop::Permanent(error.code());
    let structure = parse(bytes, Limits::default()).map_err(permanent)?;
    let body = build_body(source.book, bytes, &structure).map_err(permanent)?;
    let subject = Subject {
        book: source.book,
        version: source.version,
        fallback_title: &source.slug,
    };
    let package =
        assemble(subject, &structure, &body).map_err(|_| Stop::Permanent("internal_error"))?;
    let path = packages
        .write((source.book, source.version), &package.bytes)
        .map_err(|_| Stop::Transient)?;
    Ok(Done {
        path,
        bytes: i64::try_from(package.bytes.len())
            .map_err(|_| Stop::Permanent("package_too_large"))?,
        content_hash: sha256_hex(&package.bytes),
        title: package.title,
        language: package.language,
        section_count: i32::try_from(package.section_count)
            .map_err(|_| Stop::Permanent("package_too_large"))?,
        parser_version: i32::try_from(PARSER_VERSION).unwrap_or(i32::MAX),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(sha: String) -> Source {
        Source {
            book: Uuid::from_u128(1),
            version: Uuid::from_u128(2),
            sha,
            slug: "a-book".to_owned(),
        }
    }

    fn store() -> std::io::Result<PackageStore> {
        let dir = std::env::temp_dir().join(format!("reader-make-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        PackageStore::open(dir)
    }

    #[test]
    fn a_wrong_hash_is_permanent_and_checked_before_parsing() -> std::io::Result<()> {
        let result = make_package(b"not a zip", &source("0".repeat(64)), &store()?);
        assert_eq!(result, Err(Stop::Permanent("hash_mismatch")));
        Ok(())
    }

    #[test]
    fn a_right_hash_on_garbage_is_a_parse_failure_with_the_typed_code() -> std::io::Result<()> {
        let bytes = b"not a zip";
        let result = make_package(bytes, &source(sha256_hex(bytes)), &store()?);
        assert_eq!(result, Err(Stop::Permanent("not_an_epub")));
        Ok(())
    }
}

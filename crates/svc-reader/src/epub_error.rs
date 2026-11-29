//! Why an EPUB could not be opened; each case maps to the stored `error_code` of a failed copy.

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum EpubError {
    #[error("not a readable ZIP archive")]
    NotAnEpub,
    #[error("too many entries")]
    TooManyEntries,
    #[error("the archive or one of its files is too large when expanded")]
    TooLarge,
    #[error("an entry name is unsafe or repeated")]
    UnsafeName,
    #[error("container.xml is missing or names no package file")]
    NoPackage,
    #[error("an XML document is malformed")]
    BadXml,
    #[error("the package has no readable spine")]
    NoSpine,
    #[error("a reference points outside the archive or to a missing file")]
    BadReference,
}

impl EpubError {
    /// The stable `error_code` stored with a failed copy (reading-copy state machine).
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::NotAnEpub => "not_an_epub",
            Self::TooManyEntries | Self::TooLarge => "package_too_large",
            Self::UnsafeName | Self::BadReference => "unsafe_archive",
            Self::NoPackage | Self::BadXml | Self::NoSpine => "parse_error",
        }
    }
}

/// `Ok` when `condition` holds, else the error.
pub(crate) fn ensure(condition: bool, error: EpubError) -> Result<(), EpubError> {
    condition.then_some(()).ok_or(error)
}

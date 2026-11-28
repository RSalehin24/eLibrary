//! Preview validation at intake (planning/05-services/catalog/files.md): the declared SHA-256 is
//! checked on the bytes ingestion sent, then the HTML is re-sanitized with the shared preview
//! profile (D-119). The stored artifact is the sanitized output and its hash, so the preview route
//! can serve only what passed the allow-list (INV-CAT-019).

use domain_html::{Profile, SafeHtml, SanitizeError};

use crate::BlobId;

/// The stored preview of one version: sanitized HTML and the hash of exactly those bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewArtifact {
    html: SafeHtml,
    sha256: BlobId,
}

impl PreviewArtifact {
    #[must_use]
    pub fn html(&self) -> &SafeHtml {
        &self.html
    }

    /// The hash of the sanitized bytes (the blob that is stored), not of the declared input.
    #[must_use]
    pub fn sha256(&self) -> &BlobId {
        &self.sha256
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.html.as_str().as_bytes()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewError {
    TooLarge,
    HashMismatch,
    NotUtf8,
}

/// The sanitized preview, or the first reason it is refused.
///
/// # Errors
/// See [`PreviewError`]; checks run in order: size, hash, UTF-8.
pub fn validate(bytes: &[u8], declared: &BlobId) -> Result<PreviewArtifact, PreviewError> {
    if bytes.len() > domain_html::MAX_PREVIEW_BYTES {
        return Err(PreviewError::TooLarge);
    }
    if &BlobId::of(bytes) != declared {
        return Err(PreviewError::HashMismatch);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| PreviewError::NotUtf8)?;
    let html = domain_html::sanitize(Profile::Preview, text).map_err(|e| match e {
        SanitizeError::TooLarge => PreviewError::TooLarge,
    })?;
    let sha256 = BlobId::of(html.as_str().as_bytes());
    Ok(PreviewArtifact { html, sha256 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(bytes: &[u8]) -> Result<PreviewArtifact, PreviewError> {
        validate(bytes, &BlobId::of(bytes))
    }

    #[test]
    fn a_clean_preview_is_stored_unchanged() {
        let input = "<h1>শিরোনাম</h1><p>প্রথম অনুচ্ছেদ।</p>".as_bytes();
        let artifact = check(input).map_err(|e| format!("{e:?}"));
        assert_eq!(artifact.as_ref().map(PreviewArtifact::as_bytes), Ok(input));
        assert_eq!(artifact.map(|a| a.sha256().clone()), Ok(BlobId::of(input)));
    }

    #[test]
    fn script_and_svg_are_removed_and_the_hash_follows_the_output() {
        let input = b"<p>a</p><script>x()</script><svg onload=\"x()\"></svg>";
        let artifact = check(input).map_err(|e| format!("{e:?}"));
        assert_eq!(
            artifact.as_ref().map(PreviewArtifact::as_bytes),
            Ok(&b"<p>a</p>"[..])
        );
        assert_eq!(
            artifact.map(|a| a.sha256().clone()),
            Ok(BlobId::of(b"<p>a</p>"))
        );
    }

    #[test]
    fn an_empty_preview_is_allowed() {
        assert_eq!(check(b"").map(|a| a.as_bytes().len()), Ok(0));
    }

    #[test]
    fn refuses_a_wrong_hash() {
        assert_eq!(
            validate(b"<p>a</p>", &BlobId::of(b"other")),
            Err(PreviewError::HashMismatch)
        );
    }

    #[test]
    fn refuses_invalid_utf8() {
        assert_eq!(check(&[0x3c, 0x70, 0xff, 0x3e]), Err(PreviewError::NotUtf8));
    }

    #[test]
    fn size_limit_is_inclusive() {
        let at_limit = vec![b'a'; domain_html::MAX_PREVIEW_BYTES];
        assert!(check(&at_limit).is_ok());
        let over = vec![b'a'; domain_html::MAX_PREVIEW_BYTES + 1];
        assert_eq!(check(&over), Err(PreviewError::TooLarge));
    }
}

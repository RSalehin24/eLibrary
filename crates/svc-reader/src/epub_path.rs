//! Paths inside an EPUB: references are percent-decoded and resolved against the file that
//! holds them; one that climbs out of the archive is refused.

use crate::epub_error::{EpubError, ensure};

fn hex(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

/// Decodes `%XX` escapes; a malformed escape stays as written.
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let decoded = escaped(bytes, index);
        out.push(decoded.unwrap_or(byte));
        index += 1 + 2 * usize::from(decoded.is_some());
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn escaped(bytes: &[u8], index: usize) -> Option<u8> {
    (bytes.get(index) == Some(&b'%')).then_some(())?;
    let high = hex(*bytes.get(index + 1)?)?;
    let low = hex(*bytes.get(index + 2)?)?;
    Some(high * 16 + low)
}

/// The directory part of a path, without the final slash (empty at the root).
pub(crate) fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Joins `reference` to `base_dir`, removing `.` and resolving `..`; the optional fragment is
/// returned apart. Query strings and absolute or empty results are refused.
///
/// # Errors
/// [`EpubError::BadReference`] for anything that leaves the archive or names nothing.
pub(crate) fn resolve(
    base_dir: &str,
    reference: &str,
) -> Result<(String, Option<String>), EpubError> {
    let (path, fragment) = match reference.split_once('#') {
        Some((path, fragment)) => (path, Some(percent_decode(fragment))),
        None => (reference, None),
    };
    let decoded = percent_decode(path);
    let unusable =
        decoded.is_empty() || decoded.starts_with('/') || decoded.contains(['?', '\\', ':']);
    ensure(!unusable, EpubError::BadReference)?;
    Ok((normalize(&format!("{base_dir}/{decoded}"))?, fragment))
}

fn normalize(path: &str) -> Result<String, EpubError> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        apply(&mut parts, part)?;
    }
    if parts.is_empty() {
        return Err(EpubError::BadReference);
    }
    Ok(parts.join("/"))
}

fn apply<'a>(parts: &mut Vec<&'a str>, part: &'a str) -> Result<(), EpubError> {
    match part {
        "" | "." => Ok(()),
        ".." => parts.pop().map(drop).ok_or(EpubError::BadReference),
        other => {
            parts.push(other);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_resolve_against_their_directory() {
        let found = resolve("OEBPS/text", "../images/a%20b.png#top");
        assert_eq!(
            found,
            Ok(("OEBPS/images/a b.png".to_owned(), Some("top".to_owned())))
        );
        assert_eq!(resolve("", "ch1.xhtml"), Ok(("ch1.xhtml".to_owned(), None)));
        assert_eq!(
            resolve("OEBPS", "%E0%A6%85.xhtml").map(|found| found.0),
            Ok("OEBPS/অ.xhtml".to_owned())
        );
    }

    #[test]
    fn references_that_leave_the_archive_are_refused() {
        let bad = [
            "../../x",
            "/etc/passwd",
            "http://a/b",
            "a?b",
            "a\\b",
            "",
            "#frag",
        ];
        assert!(
            bad.iter()
                .all(|text| resolve("OEBPS", text) == Err(EpubError::BadReference))
        );
    }

    #[test]
    fn bad_escapes_stay_as_written() {
        assert_eq!(percent_decode("a%zzb%4"), "a%zzb%4");
    }
}

//! The canonical key of a book's landing page (acquisition README, "Adapter": `canonicalize`,
//! `/books/<slug>/` only). Pure: the allowed hosts come from the caller. Two spellings of one
//! page give one key, so "one active request per source URL" cannot be dodged by a trailing
//! slash, a query string, an upper-case host or a fragment.
//!
//! The key form `https://<host>/books/<slug>/` is my choice (the plan says only "canonical URL").

/// Longest accepted input, in bytes.
pub const MAX_URL_BYTES: usize = 2_048;
/// Longest slug, in bytes.
pub const MAX_SLUG_BYTES: usize = 200;

/// Why an address is not a book page of an allowed source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UrlError {
    #[error("the address is too long")]
    TooLong,
    #[error("only https addresses are accepted")]
    NotHttps,
    /// User information, a port or an empty host.
    #[error("the address has user information, a port or no host")]
    BadAuthority,
    #[error("the host is not an allowed source")]
    HostNotAllowed,
    #[error("the path is not /books/<slug>/")]
    BadPath,
}

fn is_slug_char(c: char) -> bool {
    !c.is_control() && !c.is_whitespace() && !matches!(c, '/' | '?' | '#' | '\\')
}

fn slug_of(path: &str) -> Result<&str, UrlError> {
    let rest = path.strip_prefix("/books/").ok_or(UrlError::BadPath)?;
    let slug = rest.strip_suffix('/').unwrap_or(rest);
    let fine = !slug.is_empty()
        && slug.len() <= MAX_SLUG_BYTES
        && slug != "."
        && slug != ".."
        && slug.chars().all(is_slug_char);
    if fine {
        Ok(slug)
    } else {
        Err(UrlError::BadPath)
    }
}

/// The canonical key of `input`, when it names a book page on one of `hosts` (lower-case,
/// compared exactly).
///
/// # Errors
/// [`UrlError`] naming what is wrong.
pub fn canonicalize(input: &str, hosts: &[String]) -> Result<String, UrlError> {
    if input.len() > MAX_URL_BYTES {
        return Err(UrlError::TooLong);
    }
    let rest = input
        .trim()
        .strip_prefix("https://")
        .ok_or(UrlError::NotHttps)?;
    let without_fragment = rest.split('#').next().unwrap_or_default();
    let without_query = without_fragment.split('?').next().unwrap_or_default();
    let (authority, path) = without_query
        .split_once('/')
        .map_or((without_query, "/"), |(a, _)| {
            (a, &without_query[a.len()..])
        });
    if authority.is_empty() || authority.contains(['@', ':']) {
        return Err(UrlError::BadAuthority);
    }
    let host = authority.to_lowercase();
    if !hosts.contains(&host) {
        return Err(UrlError::HostNotAllowed);
    }
    Ok(format!("https://{host}/books/{}/", slug_of(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<String> {
        vec!["books.example".to_owned()]
    }

    fn key(input: &str) -> Result<String, UrlError> {
        canonicalize(input, &hosts())
    }

    fn all_give(want: &str, inputs: &[&str]) {
        let check = |input: &&str| assert_eq!(key(input), Ok(want.to_owned()), "{input}");
        inputs.iter().for_each(check);
    }

    fn expect_refusal((input, why): &(&str, UrlError)) {
        assert_eq!(key(input), Err(*why), "{input}");
    }

    fn all_fail(cases: &[(&str, UrlError)]) {
        cases.iter().for_each(expect_refusal);
    }

    #[test]
    fn spellings_of_one_page_give_one_key() {
        all_give(
            "https://books.example/books/pather-panchali/",
            &[
                "https://books.example/books/pather-panchali/",
                "https://books.example/books/pather-panchali",
                "https://BOOKS.example/books/pather-panchali/?utm=1",
                "https://books.example/books/pather-panchali/#top",
                "  https://books.example/books/pather-panchali/ ",
            ],
        );
    }

    #[test]
    fn bengali_slugs_are_kept_as_given() {
        all_give(
            "https://books.example/books/পথের-পাঁচালী/",
            &["https://books.example/books/পথের-পাঁচালী/"],
        );
    }

    #[test]
    fn anything_else_is_refused_with_its_reason() {
        all_fail(&[
            ("http://books.example/books/a/", UrlError::NotHttps),
            ("books.example/books/a/", UrlError::NotHttps),
            (
                "https://user@books.example/books/a/",
                UrlError::BadAuthority,
            ),
            (
                "https://books.example:8443/books/a/",
                UrlError::BadAuthority,
            ),
            ("https:///books/a/", UrlError::BadAuthority),
            ("https://other.example/books/a/", UrlError::HostNotAllowed),
            (
                "https://books.example.evil/books/a/",
                UrlError::HostNotAllowed,
            ),
            ("https://books.example/", UrlError::BadPath),
            ("https://books.example", UrlError::BadPath),
            ("https://books.example/books/", UrlError::BadPath),
            ("https://books.example/books//", UrlError::BadPath),
            ("https://books.example/books/a/b/", UrlError::BadPath),
            ("https://books.example/books/../", UrlError::BadPath),
            ("https://books.example/lessons/a/", UrlError::BadPath),
            ("https://books.example/books/a b/", UrlError::BadPath),
        ]);
    }

    #[test]
    fn the_length_is_bounded() {
        let long = format!(
            "https://books.example/books/{}/",
            "a".repeat(MAX_SLUG_BYTES + 1)
        );
        assert_eq!(key(&long), Err(UrlError::BadPath));
        let huge = format!("https://books.example/books/{}/", "a".repeat(MAX_URL_BYTES));
        assert_eq!(key(&huge), Err(UrlError::TooLong));
    }

    #[test]
    fn no_allowed_host_means_nothing_is_accepted() {
        assert_eq!(
            canonicalize("https://books.example/books/a/", &[]),
            Err(UrlError::HostNotAllowed)
        );
    }
}

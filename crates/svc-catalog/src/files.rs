//! The Files tab and the EPUB download (catalog contract, signed-in surface; REQ-CAT-023,
//! INV-CAT-023, 031): `GET /api/catalog/books/{slug}/files` says what the caller may do with the
//! book's file, and `/files/epub` streams it under identity's `download` decision. A served
//! download is logged and audited before the first byte leaves.

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use serde::Serialize;

use crate::downloads::{self, Offered, Served};
use crate::internal_reads::{epub_reply, length, verified, wanted};
use crate::kindle_requests::{self, Item};
use crate::range::{self, Span};
use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, allowed, may, viewer};
use crate::slug::SlugParam;

const DOWNLOAD: &str = "download";
const KINDLE: &str = "kindle";
const EPUB_TYPE: &str = "application/epub+zip";
const PRIVATE_CACHE: &str = "private, no-store";
/// The download name when the slug is not plain ASCII; `filename*` carries the real one.
const FALLBACK_NAME: &str = "book.epub";

pub(crate) fn routes() -> Router<Arc<SignedIn>> {
    Router::new()
        .route("/api/catalog/books/{slug}/files", get(files_route))
        .route("/api/catalog/books/{slug}/files/epub", get(epub_route))
}

/// One downloadable form of the book.
#[derive(Serialize)]
struct FileEntry {
    format: &'static str,
    media_type: &'static str,
    size_bytes: i64,
}

/// What the Files tab shows; the Kindle requests only when the caller may send to Kindle.
#[derive(Serialize)]
struct FilesTab {
    formats: Vec<FileEntry>,
    may_download: bool,
    may_send_to_kindle: bool,
    kindle_requests: Vec<Item>,
}

/// The visible book at this slug; an old slug, archived, deleted and unknown are one 404.
async fn offered(signed: &SignedIn, slug: &str) -> Result<Offered, Failure> {
    let slug = SlugParam::parse(slug).ok_or(Failure::NotFound)?;
    downloads::offered(&signed.pool, &slug)
        .await?
        .ok_or(Failure::NotFound)
}

/// `GET /api/catalog/books/{slug}/files`: formats, sizes, the caller's `download` and `kindle`
/// decisions and their own Kindle requests. Reads only.
async fn files_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let book = offered(&signed, &slug).await?;
    let may_send_to_kindle = may(&signed, (user, KINDLE, book.book_id)).await?;
    let kindle_requests = if may_send_to_kindle {
        kindle_requests::own(&signed.pool, user, book.book_id).await?
    } else {
        Vec::new()
    };
    let tab = FilesTab {
        formats: vec![FileEntry {
            format: "epub",
            media_type: EPUB_TYPE,
            size_bytes: book.size_bytes,
        }],
        may_download: may(&signed, (user, DOWNLOAD, book.book_id)).await?,
        may_send_to_kindle,
        kindle_requests,
    };
    Ok(private_json(StatusCode::OK, &tab))
}

/// `GET /api/catalog/books/{slug}/files/epub`: the whole file or one `Range`, after identity
/// allowed `download` and the bytes matched their hash; logged and audited before it is sent.
async fn epub_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let book = offered(&signed, &slug).await?;
    allowed(&signed, (user, DOWNLOAD, book.book_id)).await?;
    let bytes = verified(&signed.blobs, &book.epub, book.version_id).await?;
    let span = range::span(wanted(&headers), length(&bytes));
    // why: a `416` serves nothing, so it is neither logged nor audited.
    if span != Span::Unsatisfiable {
        let served = Served {
            user_id: user,
            offered: &book,
            range: served_range(span),
            now: signed.clock.now(),
        };
        downloads::record(&signed.pool, &served).await?;
    }
    let reply = epub_reply(&book.epub.blob, Bytes::from(bytes), span);
    Ok(as_download(reply, &book.slug))
}

/// A private reply named `<slug>.epub` for saving.
fn as_download(mut reply: Response, slug: &str) -> Response {
    let headers = reply.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(PRIVATE_CACHE));
    if let Ok(value) = HeaderValue::from_str(&attachment(slug)) {
        headers.insert(CONTENT_DISPOSITION, value);
    }
    reply
}

fn served_range(span: Span) -> Option<String> {
    match span {
        Span::Part { first, last } => Some(format!("{first}-{last}")),
        Span::Whole | Span::Unsatisfiable => None,
    }
}

/// `Content-Disposition` naming `<slug>.epub` (RFC 6266): the plain name when the slug is
/// ASCII-safe, else a fallback with the UTF-8 name in `filename*` (RFC 8187).
fn attachment(slug: &str) -> String {
    let plain = slug
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    let name = if plain {
        format!("{slug}.epub")
    } else {
        FALLBACK_NAME.to_owned()
    };
    format!(
        "attachment; filename=\"{name}\"; filename*=UTF-8''{}.epub",
        encoded(slug)
    )
}

/// Percent-encodes every byte outside RFC 8187's `attr-char`.
fn encoded(text: &str) -> String {
    text.bytes().map(escaped).collect()
}

fn escaped(byte: u8) -> String {
    let kept = byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte);
    if kept {
        char::from(byte).to_string()
    } else {
        format!("%{byte:02X}")
    }
}

#[cfg(test)]
mod tests {
    use super::{attachment, encoded, served_range};
    use crate::range::Span;

    #[test]
    fn ascii_slugs_name_the_file_directly() {
        assert_eq!(
            attachment("pather-panchali"),
            "attachment; filename=\"pather-panchali.epub\"; \
             filename*=UTF-8''pather-panchali.epub"
        );
    }

    #[test]
    fn bengali_slugs_are_percent_encoded_with_an_ascii_fallback() {
        let header = attachment("পথের-পাঁচালী");
        assert!(
            header.starts_with("attachment; filename=\"book.epub\"; filename*=UTF-8''%E0%A6%AA")
        );
        assert!(header.is_ascii());
        assert_eq!(encoded("a\"b;c d"), "a%22b%3Bc%20d");
    }

    #[test]
    fn only_a_part_is_recorded_as_a_range() {
        assert_eq!(
            served_range(Span::Part { first: 0, last: 9 }).as_deref(),
            Some("0-9")
        );
        assert_eq!(served_range(Span::Whole), None);
    }
}

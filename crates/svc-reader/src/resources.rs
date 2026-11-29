//! The images of a reading copy (reading-copy.md step 6): read from the archive by manifest path,
//! media type taken from the bytes, never from the manifest, stored once per content hash.
//! SVG is not packaged until the owner decides how (open item), and fonts cannot be used while
//! publisher stylesheets are dropped (D-126, I-38), so neither appears here.

use std::collections::BTreeMap;

use crate::epub_error::{EpubError, ensure};
use crate::epub_opf::ManifestItem;
use crate::epub_zip::Archive;
use crate::hash::sha256_hex;

/// Largest single image (limits table: provisional, assistant proposal).
pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
/// Largest sum of all images read from one EPUB (provisional, assistant proposal).
pub const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// One stored image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// The SHA-256 of `bytes`, in lowercase hex: the id sections refer to.
    pub id: String,
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
}

/// Every usable image of the EPUB: by archive path and by id.
#[derive(Debug, Default)]
pub struct Resources {
    paths: BTreeMap<String, String>,
    items: BTreeMap<String, Resource>,
}

impl Resources {
    /// The id of the image stored at this archive path.
    #[must_use]
    pub fn id_at(&self, path: &str) -> Option<&str> {
        self.paths.get(path).map(String::as_str)
    }

    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.items.contains_key(id)
    }

    /// The images with these ids, in id order.
    #[must_use]
    pub fn only<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> Vec<Resource> {
        let wanted: Vec<&str> = ids.into_iter().collect();
        self.items
            .values()
            .filter(|item| wanted.contains(&item.id.as_str()))
            .cloned()
            .collect()
    }
}

/// Reads the images the manifest lists. An entry that is missing, too large for one image or not
/// an image by its bytes is skipped: the sections that point at it lose the reference.
///
/// # Errors
/// [`EpubError::TooLarge`] when the images together pass [`MAX_TOTAL_BYTES`].
pub fn collect(
    archive: &mut Archive<'_>,
    manifest: &[ManifestItem],
) -> Result<Resources, EpubError> {
    let mut found = Resources::default();
    let mut total = 0_u64;
    let images = manifest
        .iter()
        .filter(|item| item.media_type.starts_with("image/"))
        .filter_map(|item| Some((&item.path, archive.read(&item.path, MAX_IMAGE_BYTES).ok()?)));
    for (path, bytes) in images {
        total += bytes.len() as u64;
        ensure(total <= MAX_TOTAL_BYTES, EpubError::TooLarge)?;
        add(&mut found, path, bytes);
    }
    Ok(found)
}

/// Stores the image unless its bytes are not a supported image; identical bytes share one entry.
fn add(found: &mut Resources, path: &str, bytes: Vec<u8>) {
    let Some(media_type) = sniff(&bytes) else {
        return;
    };
    let id = sha256_hex(&bytes);
    found.paths.insert(path.to_owned(), id.clone());
    found.items.entry(id.clone()).or_insert(Resource {
        id,
        media_type,
        bytes,
    });
}

/// The media type of a JPEG, PNG, GIF or WebP image, by its first bytes.
#[must_use]
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_type_comes_from_the_bytes() {
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0]), Some("image/jpeg"));
        assert_eq!(
            sniff(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]),
            Some("image/png")
        );
        assert_eq!(sniff(b"GIF89a.."), Some("image/gif"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WAVEfmt "), None);
        assert_eq!(sniff(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"), None);
        assert_eq!(sniff(b""), None);
    }

    #[test]
    fn the_same_bytes_at_two_paths_are_stored_once() {
        let mut found = Resources::default();
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1];
        add(&mut found, "a/x.png", png.to_vec());
        add(&mut found, "b/y.png", png.to_vec());
        add(&mut found, "c/z.png", b"not an image".to_vec());
        let id = found.id_at("a/x.png").map(str::to_owned);
        assert_eq!(id.as_deref(), found.id_at("b/y.png"));
        assert_eq!(found.id_at("c/z.png"), None);
        assert_eq!(found.only(id.as_deref()).len(), 1);
        assert_eq!(found.only([]).len(), 0);
    }
}

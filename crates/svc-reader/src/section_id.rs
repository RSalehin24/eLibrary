//! Section ids: `UUIDv5` over the book id and the normalized spine item path (ADR-0015,
//! reading-copy.md step 3). The id survives rebuilds that keep file names, and no clock or
//! random source is involved, so two runs agree (REQ-RDR-002).

use sha1::{Digest, Sha1};
use uuid::{Builder, Uuid};

/// The id of the section stored at `path` (as the archive spells it) of `book`.
#[must_use]
pub fn section_id(book: Uuid, path: &str) -> Uuid {
    let mut hasher = Sha1::new();
    hasher.update(book.as_bytes());
    hasher.update(path.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(digest.get(..16).unwrap_or(&[0; 16]));
    Builder::from_sha1_bytes(bytes).into_uuid()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DNS: Uuid = Uuid::from_u128(0x6ba7_b810_9dad_11d1_80b4_00c0_4fd4_30c8);

    #[test]
    fn matches_the_published_uuid_v5_vector() {
        // RFC 4122 style vector: uuid5(NAMESPACE_DNS, "python.org") as computed by Python.
        assert_eq!(
            section_id(DNS, "python.org").to_string(),
            "886313e1-3b8a-5372-9b90-0c9aee199e5d"
        );
    }

    #[test]
    fn is_stable_versioned_and_depends_on_both_inputs() {
        let book = Uuid::from_u128(1);
        let id = section_id(book, "OEBPS/ch1.xhtml");
        assert_eq!(id, section_id(book, "OEBPS/ch1.xhtml"));
        assert_eq!(id.get_version_num(), 5);
        assert_ne!(id, section_id(book, "OEBPS/ch2.xhtml"));
        assert_ne!(id, section_id(Uuid::from_u128(2), "OEBPS/ch1.xhtml"));
    }
}

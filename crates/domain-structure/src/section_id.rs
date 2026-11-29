//! Section ids: `UUIDv5(book id, source key)`, stable while the source path is (structure README).

use contracts_ids::{BookId, SectionId};
use sha1::{Digest, Sha1};
use uuid::Builder;

/// The id of the section whose source key (the canonical page path) is `source_key`.
#[must_use]
pub fn section_id(book: BookId, source_key: &str) -> SectionId {
    let mut hasher = Sha1::new();
    hasher.update(book.as_uuid().as_bytes());
    hasher.update(source_key.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes
        .iter_mut()
        .zip(digest.iter())
        .for_each(|(to, from)| *to = *from);
    SectionId::from_uuid(Builder::from_sha1_bytes(bytes).into_uuid())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn stable_and_dependent_on_both_inputs() {
        let book = BookId::from_uuid(Uuid::from_u128(1));
        let id = section_id(book, "/lessons/1");
        assert_eq!(id, section_id(book, "/lessons/1"));
        assert_ne!(id, section_id(book, "/lessons/2"));
        assert_ne!(
            id,
            section_id(BookId::from_uuid(Uuid::from_u128(2)), "/lessons/1")
        );
        assert_eq!(id.as_uuid().get_version_num(), 5);
    }

    #[test]
    fn matches_the_uuid_v5_vector_for_the_dns_namespace() {
        let dns = BookId::from_uuid(Uuid::from_u128(0x6ba7_b810_9dad_11d1_80b4_00c0_4fd4_30c8));
        assert_eq!(
            section_id(dns, "python.org").as_uuid().to_string(),
            "886313e1-3b8a-5372-9b90-0c9aee199e5d"
        );
    }
}

//! EPUB validation at intake (planning/05-services/catalog/files.md): size cap, declared SHA-256,
//! the OCF `mimetype` entry, the ZIP structure and the zip-bomb bounds. Only the ZIP headers are
//! read and nothing is inflated, so the cost is bounded by the length of the file. Expanded sizes
//! are the declared ones; a decompressor that later reads an entry must stop at the declared size.

use std::collections::HashSet;

use crate::BlobId;

/// Largest accepted EPUB file (the Kindle mail limit, limits table).
pub const MAX_EPUB_BYTES: usize = 50 * 1024 * 1024;
/// Most entries in one EPUB (limits table, provisional).
pub const MAX_ENTRIES: usize = 10_000;
/// Largest declared expanded size of all entries together (limits table, provisional).
pub const MAX_EXPANDED_BYTES: u64 = 512 * 1024 * 1024;

const MIMETYPE_NAME: &[u8] = b"mimetype";
const MIMETYPE: &[u8] = b"application/epub+zip";
const CONTAINER_NAME: &str = "meta-inf/container.xml";

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const END_SIG: u32 = 0x0605_4b50;
const LOCAL_LEN: usize = 30;
const CENTRAL_LEN: usize = 46;
const END_LEN: usize = 22;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;
const ENCRYPTED_FLAG: u16 = 1;
const ZIP64_MARK: u32 = u32::MAX;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Epub {
    pub sha256: BlobId,
    pub size_bytes: u64,
    pub entries: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpubError {
    TooLarge,
    HashMismatch,
    NotZip,
    /// The first entry is not a stored, unencrypted `mimetype` without an extra field holding
    /// exactly `application/epub+zip` (OCF; epubcheck accepts a compressed one, spike S-04).
    BadMimetype,
    Malformed,
    Encrypted,
    UnsupportedMethod,
    UnsafeName,
    DuplicateName,
    TooManyEntries,
    TooLargeExpanded,
    MissingContainer,
}

/// The EPUB's identity, or the first reason it is refused.
///
/// # Errors
/// See [`EpubError`]; checks run in order: size, hash, container layout, entries.
pub fn validate(bytes: &[u8], declared: &BlobId) -> Result<Epub, EpubError> {
    if bytes.len() > MAX_EPUB_BYTES {
        return Err(EpubError::TooLarge);
    }
    let sha256 = BlobId::of(bytes);
    if &sha256 != declared {
        return Err(EpubError::HashMismatch);
    }
    if le32(bytes, 0) != Some(LOCAL_SIG) {
        return Err(EpubError::NotZip);
    }
    check_mimetype(bytes)?;
    let end = find_end(bytes).ok_or(EpubError::Malformed)?;
    let entries = check_entries(bytes, &end)?;
    Ok(Epub {
        sha256,
        size_bytes: u64::try_from(bytes.len()).map_err(|_| EpubError::TooLarge)?,
        entries,
    })
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    let raw = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(raw.try_into().ok()?))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    let raw = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(raw.try_into().ok()?))
}

fn len16(bytes: &[u8], at: usize) -> Option<usize> {
    le16(bytes, at).map(usize::from)
}

fn len32(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(le32(bytes, at)?).ok()
}

/// The local header at offset 0: name `mimetype`, stored, not encrypted, no extra field, sizes
/// equal to the content length, and the content itself.
fn check_mimetype(bytes: &[u8]) -> Result<(), EpubError> {
    let header = LocalHeader::read(bytes, 0).ok_or(EpubError::BadMimetype)?;
    let sizes_match = header.compressed == MIMETYPE.len() && header.uncompressed == MIMETYPE.len();
    let content = bytes.get(header.data_at..header.data_at.saturating_add(MIMETYPE.len()));
    let well_formed = header.name == MIMETYPE_NAME
        && header.method == STORED
        && header.flags & ENCRYPTED_FLAG == 0
        && header.extra_len == 0
        && sizes_match
        && content == Some(MIMETYPE);
    well_formed.then_some(()).ok_or(EpubError::BadMimetype)
}

struct LocalHeader<'a> {
    flags: u16,
    method: u16,
    compressed: usize,
    uncompressed: usize,
    name: &'a [u8],
    extra_len: usize,
    data_at: usize,
}

impl<'a> LocalHeader<'a> {
    fn read(bytes: &'a [u8], at: usize) -> Option<Self> {
        (le32(bytes, at)? == LOCAL_SIG).then_some(())?;
        let name_len = len16(bytes, at.checked_add(26)?)?;
        let extra_len = len16(bytes, at.checked_add(28)?)?;
        let name_at = at.checked_add(LOCAL_LEN)?;
        let name_end = name_at.checked_add(name_len)?;
        Some(Self {
            flags: le16(bytes, at.checked_add(6)?)?,
            method: le16(bytes, at.checked_add(8)?)?,
            compressed: len32(bytes, at.checked_add(18)?)?,
            uncompressed: len32(bytes, at.checked_add(22)?)?,
            name: bytes.get(name_at..name_end)?,
            extra_len,
            data_at: name_end.checked_add(extra_len)?,
        })
    }
}

/// The end-of-central-directory record. The archive ends exactly with it and its comment, so no
/// bytes trail the archive, and the central directory ends exactly where the record starts.
struct End {
    entries: usize,
    directory_at: usize,
    record_at: usize,
}

fn find_end(bytes: &[u8]) -> Option<End> {
    let last = bytes.len().checked_sub(END_LEN)?;
    let earliest = last.saturating_sub(usize::from(u16::MAX));
    (earliest..=last)
        .rev()
        .filter(|&at| le32(bytes, at) == Some(END_SIG))
        .find_map(|at| read_end(bytes, at))
}

fn read_end(bytes: &[u8], at: usize) -> Option<End> {
    let single_disk =
        le16(bytes, at.checked_add(4)?)? == 0 && le16(bytes, at.checked_add(6)?)? == 0;
    let on_disk = len16(bytes, at.checked_add(8)?)?;
    let entries = len16(bytes, at.checked_add(10)?)?;
    let directory_len = len32(bytes, at.checked_add(12)?)?;
    let directory_at = len32(bytes, at.checked_add(16)?)?;
    let comment_len = len16(bytes, at.checked_add(20)?)?;
    let ends_file = at.checked_add(END_LEN)?.checked_add(comment_len)? == bytes.len();
    let directory_fits = directory_at.checked_add(directory_len)? == at;
    (single_disk && on_disk == entries && ends_file && directory_fits).then_some(End {
        entries,
        directory_at,
        record_at: at,
    })
}

struct CentralEntry<'a> {
    flags: u16,
    method: u16,
    compressed: u32,
    uncompressed: u32,
    name: &'a [u8],
    local_at: u32,
    next_at: usize,
}

impl<'a> CentralEntry<'a> {
    fn read(bytes: &'a [u8], at: usize) -> Option<Self> {
        (le32(bytes, at)? == CENTRAL_SIG).then_some(())?;
        let name_len = len16(bytes, at.checked_add(28)?)?;
        let extra_len = len16(bytes, at.checked_add(30)?)?;
        let comment_len = len16(bytes, at.checked_add(32)?)?;
        let name_at = at.checked_add(CENTRAL_LEN)?;
        let name_end = name_at.checked_add(name_len)?;
        Some(Self {
            flags: le16(bytes, at.checked_add(8)?)?,
            method: le16(bytes, at.checked_add(10)?)?,
            compressed: le32(bytes, at.checked_add(20)?)?,
            uncompressed: le32(bytes, at.checked_add(24)?)?,
            name: bytes.get(name_at..name_end)?,
            local_at: le32(bytes, at.checked_add(42)?)?,
            next_at: name_end.checked_add(extra_len)?.checked_add(comment_len)?,
        })
    }
}

/// Walks the central directory: the count, the bounds, each entry, and the presence of
/// `META-INF/container.xml`. Returns the entry count.
fn check_entries(bytes: &[u8], end: &End) -> Result<usize, EpubError> {
    if end.entries > MAX_ENTRIES {
        return Err(EpubError::TooManyEntries);
    }
    let mut walk = Walk {
        bytes,
        end,
        at: end.directory_at,
        names: HashSet::with_capacity(end.entries),
        expanded: 0,
    };
    (0..end.entries).try_for_each(|index| walk.step(index))?;
    match (
        walk.at == end.record_at,
        walk.names.contains(CONTAINER_NAME),
    ) {
        (false, _) => Err(EpubError::Malformed),
        (true, false) => Err(EpubError::MissingContainer),
        (true, true) => Ok(end.entries),
    }
}

struct Walk<'a> {
    bytes: &'a [u8],
    end: &'a End,
    at: usize,
    names: HashSet<String>,
    expanded: u64,
}

impl Walk<'_> {
    fn step(&mut self, index: usize) -> Result<(), EpubError> {
        let entry = CentralEntry::read(self.bytes, self.at)
            .filter(|entry| entry.next_at <= self.end.record_at)
            .ok_or(EpubError::Malformed)?;
        check_position(index, &entry)?;
        let name = check_entry(self.bytes, &entry, self.end.directory_at)?;
        // OCF: names must stay distinct after case folding.
        self.names
            .insert(name.to_lowercase())
            .then_some(())
            .ok_or(EpubError::DuplicateName)?;
        self.expanded = self
            .expanded
            .checked_add(u64::from(entry.uncompressed))
            .filter(|total| *total <= MAX_EXPANDED_BYTES)
            .ok_or(EpubError::TooLargeExpanded)?;
        self.at = entry.next_at;
        Ok(())
    }
}

/// `mimetype` is the first entry, at offset 0, and appears nowhere else.
fn check_position(index: usize, entry: &CentralEntry<'_>) -> Result<(), EpubError> {
    let first = index == 0;
    let in_place = first == (entry.name == MIMETYPE_NAME) && (!first || entry.local_at == 0);
    in_place.then_some(()).ok_or(EpubError::BadMimetype)
}

/// One entry: not encrypted, no ZIP64 markers, stored or deflated, a safe name, and a local
/// header that agrees with the directory and whose data ends before the directory.
fn check_entry<'a>(
    bytes: &[u8],
    entry: &CentralEntry<'a>,
    directory_at: usize,
) -> Result<&'a str, EpubError> {
    if entry.flags & ENCRYPTED_FLAG != 0 {
        return Err(EpubError::Encrypted);
    }
    let zip64 = [entry.compressed, entry.uncompressed, entry.local_at].contains(&ZIP64_MARK);
    match entry.method {
        _ if zip64 => return Err(EpubError::Malformed),
        STORED if entry.compressed != entry.uncompressed => return Err(EpubError::Malformed),
        STORED | DEFLATED => {}
        _ => return Err(EpubError::UnsupportedMethod),
    }
    let name = safe_name(entry.name).ok_or(EpubError::UnsafeName)?;
    let local_at = usize::try_from(entry.local_at).map_err(|_| EpubError::Malformed)?;
    let compressed = usize::try_from(entry.compressed).map_err(|_| EpubError::Malformed)?;
    let local = LocalHeader::read(bytes, local_at).ok_or(EpubError::Malformed)?;
    let data_end = local.data_at.checked_add(compressed);
    let consistent = local.name == entry.name && local.method == entry.method;
    match data_end {
        Some(data_end) if consistent && data_end <= directory_at => Ok(name),
        _ => Err(EpubError::Malformed),
    }
}

/// A relative UTF-8 path inside the container: not empty, no leading slash, no backslash, no
/// control character, no `.`, `..` or empty segment except one trailing slash for a directory.
fn safe_name(name: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(name).ok()?;
    let body = text.strip_suffix('/').unwrap_or(text);
    let safe = !body.is_empty()
        && !text.chars().any(|c| c == '\\' || c.is_control())
        && body
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."));
    safe.then_some(text)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{Epub, EpubError, MAX_ENTRIES, MAX_EPUB_BYTES, MIMETYPE, STORED, validate};
    use crate::BlobId;

    const DEFLATED: u16 = 8;

    struct Entry {
        name: Vec<u8>,
        data: Vec<u8>,
        method: u16,
        flags: u16,
        extra: Vec<u8>,
        declared_uncompressed: Option<u32>,
    }

    fn size(item: &Entry) -> [u8; 4] {
        u32_of(item.data.len())
    }

    fn expanded(item: &Entry) -> [u8; 4] {
        item.declared_uncompressed
            .map_or(size(item), u32::to_le_bytes)
    }

    fn entry(name: &str, data: &[u8]) -> Entry {
        Entry {
            name: name.as_bytes().to_vec(),
            data: data.to_vec(),
            method: STORED,
            flags: 0,
            extra: Vec::new(),
            declared_uncompressed: None,
        }
    }

    fn mimetype() -> Entry {
        entry("mimetype", MIMETYPE)
    }

    fn container() -> Entry {
        entry("META-INF/container.xml", b"<container/>")
    }

    fn deflated(name: &str, declared_uncompressed: u32) -> Entry {
        Entry {
            method: DEFLATED,
            declared_uncompressed: Some(declared_uncompressed),
            ..entry(name, b"tiny")
        }
    }

    fn u16_of(len: usize) -> [u8; 2] {
        u16::try_from(len).unwrap_or(u16::MAX).to_le_bytes()
    }

    fn u32_of(len: usize) -> [u8; 4] {
        u32::try_from(len).unwrap_or(u32::MAX).to_le_bytes()
    }

    /// A local header and data; CRCs are zero because intake does not inflate.
    fn local(item: &Entry) -> Vec<u8> {
        let mut out = 0x0403_4b50_u32.to_le_bytes().to_vec();
        out.extend_from_slice(&20_u16.to_le_bytes());
        out.extend_from_slice(&item.flags.to_le_bytes());
        out.extend_from_slice(&item.method.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&size(item));
        out.extend_from_slice(&expanded(item));
        out.extend_from_slice(&u16_of(item.name.len()));
        out.extend_from_slice(&u16_of(item.extra.len()));
        out.extend_from_slice(&item.name);
        out.extend_from_slice(&item.extra);
        out.extend_from_slice(&item.data);
        out
    }

    fn central(item: &Entry, offset: usize) -> Vec<u8> {
        let mut out = 0x0201_4b50_u32.to_le_bytes().to_vec();
        out.extend_from_slice(&[20, 0, 20, 0]);
        out.extend_from_slice(&item.flags.to_le_bytes());
        out.extend_from_slice(&item.method.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&size(item));
        out.extend_from_slice(&expanded(item));
        out.extend_from_slice(&u16_of(item.name.len()));
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(&u32_of(offset));
        out.extend_from_slice(&item.name);
        out
    }

    /// Appends one entry: its local header and data to `out`, its record to `directory`.
    fn add((mut out, mut directory): (Vec<u8>, Vec<u8>), item: &Entry) -> (Vec<u8>, Vec<u8>) {
        directory.extend(central(item, out.len()));
        out.extend(local(item));
        (out, directory)
    }

    /// A ZIP archive built by hand.
    fn zip(entries: &[Entry]) -> Vec<u8> {
        let (mut out, directory) = entries.iter().fold((Vec::new(), Vec::new()), add);
        let directory_at = out.len();
        out.extend_from_slice(&directory);
        out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&u16_of(entries.len()));
        out.extend_from_slice(&u16_of(entries.len()));
        out.extend_from_slice(&u32_of(directory.len()));
        out.extend_from_slice(&u32_of(directory_at));
        out.extend_from_slice(&[0; 2]);
        out
    }

    fn check(bytes: &[u8]) -> Result<usize, EpubError> {
        validate(bytes, &BlobId::of(bytes)).map(|epub| epub.entries)
    }

    fn check_all(cases: &[Vec<u8>]) -> Vec<Result<usize, EpubError>> {
        cases.iter().map(|bytes| check(bytes)).collect()
    }

    fn minimal() -> Vec<u8> {
        zip(&[mimetype(), container(), entry("OEBPS/a.xhtml", b"<html/>")])
    }

    #[test]
    fn accepts_a_well_formed_container() {
        let bytes = minimal();
        let expected = u64::try_from(bytes.len())
            .map(|size_bytes| Epub {
                sha256: BlobId::of(&bytes),
                size_bytes,
                entries: 3,
            })
            .map_err(|_| EpubError::TooLarge);
        assert_eq!(validate(&bytes, &BlobId::of(&bytes)), expected);
    }

    #[test]
    fn accepts_deflated_entries_and_directories() {
        let text = deflated("OEBPS/a.xhtml", 4096);
        let bytes = zip(&[mimetype(), entry("META-INF/", b""), container(), text]);
        assert_eq!(check(&bytes), Ok(4));
    }

    #[test]
    fn refuses_a_declared_hash_that_differs() {
        let bytes = minimal();
        let other = BlobId::of(b"something else");
        assert_eq!(validate(&bytes, &other), Err(EpubError::HashMismatch));
    }

    #[test]
    fn refuses_a_file_over_the_cap_before_hashing() {
        let big = vec![0; MAX_EPUB_BYTES + 1];
        let any = BlobId::of(b"");
        assert_eq!(validate(&big, &any), Err(EpubError::TooLarge));
    }

    #[test]
    fn refuses_what_is_not_a_zip() {
        assert_eq!(check(b""), Err(EpubError::NotZip));
        assert_eq!(check(b"%PDF-1.7"), Err(EpubError::NotZip));
    }

    #[test]
    fn refuses_a_wrong_mimetype_entry() {
        let compressed = Entry {
            method: DEFLATED,
            ..mimetype()
        };
        let with_extra = Entry {
            extra: vec![0x55, 0x54, 0, 0],
            ..mimetype()
        };
        let cases = [
            zip(&[container(), mimetype()]),
            zip(&[compressed, container()]),
            zip(&[with_extra, container()]),
            zip(&[entry("mimetype", b"application/zip"), container()]),
            zip(&[entry("MIMETYPE", MIMETYPE), container()]),
            zip(&[mimetype(), container(), mimetype()]),
        ];
        assert_eq!(check_all(&cases), vec![Err(EpubError::BadMimetype); 6]);
    }

    #[test]
    fn refuses_a_missing_container_document() {
        let bytes = zip(&[mimetype(), entry("OEBPS/a.xhtml", b"<html/>")]);
        assert_eq!(check(&bytes), Err(EpubError::MissingContainer));
    }

    #[test]
    fn refuses_encrypted_and_unknown_methods() {
        let locked = Entry {
            flags: 1,
            ..entry("OEBPS/a.xhtml", b"x")
        };
        let bzip = Entry {
            method: 12,
            ..entry("OEBPS/a.xhtml", b"x")
        };
        let cases = [
            zip(&[mimetype(), container(), locked]),
            zip(&[mimetype(), container(), bzip]),
        ];
        let expected = vec![Err(EpubError::Encrypted), Err(EpubError::UnsupportedMethod)];
        assert_eq!(check_all(&cases), expected);
    }

    #[test]
    fn refuses_unsafe_names() {
        let names = [
            "../escape.xhtml",
            "/abs.xhtml",
            "OEBPS\\a.xhtml",
            "OEBPS//a.xhtml",
            "OEBPS/./a.xhtml",
            "a\0b",
        ];
        let mut cases: Vec<Vec<u8>> = names
            .iter()
            .map(|name| zip(&[mimetype(), container(), entry(name, b"x")]))
            .collect();
        let invalid_utf8 = Entry {
            name: vec![0xff, 0xfe],
            ..entry("a", b"x")
        };
        cases.push(zip(&[mimetype(), container(), invalid_utf8]));
        assert_eq!(check_all(&cases), vec![Err(EpubError::UnsafeName); 7]);
    }

    #[test]
    fn refuses_names_that_differ_only_in_case() {
        let bytes = zip(&[
            mimetype(),
            container(),
            entry("OEBPS/A.xhtml", b"x"),
            entry("oebps/a.xhtml", b"y"),
        ]);
        assert_eq!(check(&bytes), Err(EpubError::DuplicateName));
    }

    #[test]
    fn refuses_a_declared_expansion_over_the_bound() {
        let bomb = 300 * 1024 * 1024;
        let bytes = zip(&[
            mimetype(),
            container(),
            deflated("a", bomb),
            deflated("b", bomb),
        ]);
        assert_eq!(check(&bytes), Err(EpubError::TooLargeExpanded));
    }

    #[test]
    fn refuses_more_entries_than_the_bound() {
        let mut items = vec![mimetype(), container()];
        items.extend((0..MAX_ENTRIES).map(|n| entry(&format!("f{n}"), b"")));
        assert_eq!(check(&zip(&items)), Err(EpubError::TooManyEntries));
    }

    #[test]
    fn refuses_trailing_bytes_and_a_truncated_directory() {
        let mut trailing = minimal();
        trailing.extend_from_slice(b"junk");
        let mut cut = minimal();
        cut.truncate(cut.len().saturating_sub(5));
        let expected = vec![Err(EpubError::Malformed); 2];
        assert_eq!(check_all(&[trailing, cut]), expected);
    }

    #[test]
    fn refuses_a_stored_entry_whose_sizes_disagree() {
        let item = Entry {
            declared_uncompressed: Some(2),
            ..entry("OEBPS/a.xhtml", b"x")
        };
        let bytes = zip(&[mimetype(), container(), item]);
        assert_eq!(check(&bytes), Err(EpubError::Malformed));
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = check(&bytes);
        }

        /// CRCs, times and attribute bytes are not checked, so some changes stay valid; the rest
        /// must give a typed refusal, never a panic.
        #[test]
        fn any_single_byte_change_is_refused_or_still_well_formed(
            at in 0_usize..400,
            value in any::<u8>(),
        ) {
            let mut bytes = minimal();
            let len = bytes.len();
            bytes.get_mut(at % len).into_iter().for_each(|byte| *byte = value);
            prop_assert!(matches!(check(&bytes), Ok(3) | Err(_)));
        }
    }
}

//! Blocks: the units the pipeline reads from a source page and that every later stage places or
//! drops (block-ir README). A block id is a pure function of where the block came from, so reruns
//! on the same page give the same ids.

use std::fmt;

use domain_html::SafeHtml;
use domain_text::DisplayText;
use sha2::{Digest, Sha256};

const ID_BYTES: usize = 16;

/// The stable id of a block: the first 16 bytes of a SHA-256 over its origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId([u8; ID_BYTES]);

impl BlockId {
    /// The id of the block at `ordinal` under `dom_path` on the page named by `page`: the page's
    /// content hash, together with its url key when two pages may share a hash (see
    /// [`Origin::block_id`]).
    #[must_use]
    pub fn derive(page: &str, dom_path: &str, ordinal: u32) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(page.as_bytes());
        hasher.update([0]);
        hasher.update(dom_path.as_bytes());
        hasher.update([0]);
        hasher.update(ordinal.to_le_bytes());
        Self::from_digest(&hasher.finalize())
    }

    /// The id of line `line` of a block the classifier split at its line breaks.
    #[must_use]
    pub fn split(self, line: u32) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(self.0);
        hasher.update(line.to_le_bytes());
        Self::from_digest(&hasher.finalize())
    }

    /// The id written by `Display`: 32 lower-case hex digits; `None` for anything else.
    #[must_use]
    pub fn from_hex(text: &str) -> Option<Self> {
        let lower_hex = text.len() == ID_BYTES * 2
            && text.bytes().all(|d| matches!(d, b'0'..=b'9' | b'a'..=b'f'));
        let decoded: Option<Vec<u8>> = text
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect();
        let bytes: [u8; ID_BYTES] = decoded.filter(|_| lower_hex)?.try_into().ok()?;
        Some(Self(bytes))
    }

    fn from_digest(digest: &[u8]) -> Self {
        let mut bytes = [0_u8; ID_BYTES];
        let head = digest.get(..ID_BYTES).unwrap_or_default();
        bytes
            .iter_mut()
            .zip(head)
            .for_each(|(to, from)| *to = *from);
        Self(bytes)
    }
}

impl fmt::Display for BlockId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0
            .iter()
            .try_for_each(|byte| write!(formatter, "{byte:02x}"))
    }
}

/// A heading level from 1 to 6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HeadingLevel(u8);

impl HeadingLevel {
    /// `None` outside 1 to 6.
    #[must_use]
    pub fn new(level: u8) -> Option<Self> {
        (1..=6).contains(&level).then_some(Self(level))
    }

    #[must_use]
    pub fn get(self) -> u8 {
        self.0
    }
}

/// What a block is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockKind {
    Heading { level: HeadingLevel },
    Paragraph,
    ListItem { depth: u8 },
    Quote,
    Image,
    Separator,
    TableRow,
    Verse,
}

/// One fact about a block's markup or text the classifier uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The block is one `<strong>` and nothing else (a heading candidate).
    StrongOnly,
    /// The block holds a line break and may be split into lines.
    HasBreak,
    HasLink,
    AllCaps,
    EndsWithDanda,
    /// The source used a no-break space.
    HasNbsp,
}

impl Mark {
    fn bit(self) -> u8 {
        match self {
            Self::StrongOnly => 1,
            Self::HasBreak => 2,
            Self::HasLink => 4,
            Self::AllCaps => 8,
            Self::EndsWithDanda => 16,
            Self::HasNbsp => 32,
        }
    }
}

/// The set of marks a block carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Marks(u8);

impl Marks {
    /// This set with `mark` added.
    #[must_use]
    pub fn with(self, mark: Mark) -> Self {
        Self(self.0 | mark.bit())
    }

    /// This set with `mark` added when `on`.
    #[must_use]
    pub fn with_if(self, mark: Mark, on: bool) -> Self {
        Self(self.0 | (mark.bit() * u8::from(on)))
    }

    #[must_use]
    pub fn has(self, mark: Mark) -> bool {
        self.0 & mark.bit() != 0
    }
}

/// Which page a block came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PageRef {
    pub url_key: String,
    pub sha256: String,
}

/// Where in a page a block was found.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin {
    pub page: PageRef,
    pub dom_path: String,
    pub ordinal: u32,
}

impl Origin {
    /// The id every block with this origin carries. It covers the page's url key as well as its
    /// content hash: two chapters with identical bodies share a hash, and their blocks must
    /// still be told apart in the ledger (I-42).
    #[must_use]
    pub fn block_id(&self) -> BlockId {
        let page = format!("{}\0{}", self.page.url_key, self.page.sha256);
        BlockId::derive(&page, &self.dom_path, self.ordinal)
    }
}

/// One block of content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub id: BlockId,
    pub kind: BlockKind,
    /// NFC, whitespace-collapsed plain text.
    pub text: DisplayText,
    /// Sanitized inline markup.
    pub html: SafeHtml,
    pub marks: Marks,
    pub origin: Origin,
}

impl Block {
    /// A block whose id is derived from its origin, so the two can never disagree.
    #[must_use]
    pub fn new(origin: Origin, kind: BlockKind, (text, html): (DisplayText, SafeHtml)) -> Self {
        Self {
            id: origin.block_id(),
            kind,
            text,
            html,
            marks: Marks::default(),
            origin,
        }
    }
}

/// Why a block was recognized as page furniture rather than content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromeReason {
    Navigation,
    LoginPrompt,
    Sharing,
    Footer,
    Bookmark,
    Empty,
}

/// A block of page furniture; it counts in the ledger as dropped source chrome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeBlock {
    pub id: BlockId,
    pub reason: ChromeReason,
    pub origin: Origin,
}

/// One parsed source page: its content blocks and its chrome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub origin: PageRef,
    pub blocks: Vec<Block>,
    pub chrome: Vec<ChromeBlock>,
}

impl Page {
    /// Every block id on the page, content and chrome, in page order of each list.
    pub fn all_ids(&self) -> impl Iterator<Item = BlockId> + '_ {
        let content = self.blocks.iter().map(|block| block.id);
        content.chain(self.chrome.iter().map(|chrome| chrome.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_reads_back_from_its_text_and_nothing_else_does() {
        let id = BlockId::derive("p", "d", 3);
        assert_eq!(BlockId::from_hex(&id.to_string()), Some(id));
        let bad = [
            "",
            "zz",
            "00",
            &"A".repeat(32),
            &"0".repeat(31),
            &"0".repeat(34),
        ];
        assert!(bad.iter().all(|text| BlockId::from_hex(text).is_none()));
    }

    #[test]
    fn ids_depend_on_every_part_of_the_origin() {
        let base = BlockId::derive("abc", "html>body>p[1]", 3);
        assert_eq!(base, BlockId::derive("abc", "html>body>p[1]", 3));
        assert_ne!(base, BlockId::derive("abd", "html>body>p[1]", 3));
        assert_ne!(base, BlockId::derive("abc", "html>body>p[2]", 3));
        assert_ne!(base, BlockId::derive("abc", "html>body>p[1]", 4));
        assert_ne!(BlockId::derive("ab", "c", 0), BlockId::derive("a", "bc", 0));
    }

    #[test]
    fn identical_pages_at_different_urls_give_different_block_ids() {
        let at = |url: &str| Origin {
            page: PageRef {
                url_key: url.to_owned(),
                sha256: "same".to_owned(),
            },
            dom_path: "html>p[1]".to_owned(),
            ordinal: 0,
        };
        assert_ne!(at("/a/").block_id(), at("/b/").block_id());
        assert_eq!(at("/a/").block_id(), at("/a/").block_id());
    }

    #[test]
    fn split_ids_differ_per_line_and_from_the_parent() {
        let parent = BlockId::derive("abc", "p", 0);
        assert_ne!(parent.split(0), parent.split(1));
        assert_ne!(parent.split(0), parent);
        assert_eq!(parent.split(1), parent.split(1));
    }

    #[test]
    fn an_id_prints_as_thirty_two_hex_digits() {
        let text = BlockId::derive("abc", "p", 0).to_string();
        assert_eq!(text.len(), 32);
        assert!(text.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn marks_are_a_set() {
        let marks = Marks::default().with(Mark::StrongOnly).with(Mark::HasLink);
        assert!(marks.has(Mark::StrongOnly) && marks.has(Mark::HasLink));
        assert!(!marks.has(Mark::AllCaps));
        assert_eq!(marks.with(Mark::StrongOnly), marks);
    }

    #[test]
    fn heading_levels_are_one_to_six() {
        assert!(HeadingLevel::new(0).is_none());
        assert!(HeadingLevel::new(7).is_none());
        assert_eq!(HeadingLevel::new(3).map(HeadingLevel::get), Some(3));
    }
}

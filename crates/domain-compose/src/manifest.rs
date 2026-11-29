//! What the scrape job leaves behind, as the composer reads it. The JSON file and the
//! `scrape_pages` rows are turned into this by the service; no page text is in it.

use contracts_ids::BookId;
use domain_classify::Hints;
use domain_structure::TocEntry;

/// How a fetched page turned out (the `leaf_state` column of `scrape_pages`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeafState {
    /// The page has a body to read.
    Text,
    /// The source served the page and it has no content; the hash is the evidence.
    EmptyAtSource,
    /// The source shows a placeholder until earlier chapters are completed there.
    Locked,
    /// The page could not be fetched.
    Unreachable,
}

/// One cached page: its source path (the url key), the hash of its file and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageEntry {
    pub url_key: String,
    pub sha256: String,
    pub state: LeafState,
}

/// Everything `curate` needs to read besides the page files.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub book: BookId,
    /// The book's landing page: front matter, and back matter after the contents.
    pub landing: PageEntry,
    /// The unified contents of every contents page, in source order, from the adapter.
    pub toc: Vec<TocEntry>,
    /// The chapter pages, in any order; they are matched to the contents by `url_key`.
    pub pages: Vec<PageEntry>,
    /// The title and author the source gives, to recognise echoes in the front matter.
    pub hints: Hints,
}
